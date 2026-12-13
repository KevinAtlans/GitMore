//! 认证：auth-git2 优先级链 + egui 弹窗兜底。
//!
//! auth-git2 0.6 提供了 `set_prompter`，但其 `Prompter` 方法只拿到 url/config，
//! 拿不到 repo_id 与 task_id，无法把认证结果关联回具体任务，也不便做脱敏日志。
//! 因此仍用 `AuthBridge` 把弹窗桥接在 `credentials()` 回调末端：
//! SSH agent -> 默认 SSH key -> credential helper -> keyring 凭证 -> egui 弹窗。
//! 认证日志只记录 host / 方式 / 结果，绝不记录秘密。

use crate::config::extract_domain;
use crate::events::{AuthResponse, WorkerEvent, WorkerReply};
use crate::models::{AuthProfile, AuthRequest};
use auth_git2::GitAuthenticator;
use crossbeam_channel::{Receiver, Sender};
use git2::{Cred, RemoteCallbacks};
use std::collections::BTreeMap;

/// 在 UI 线程和工作线程之间桥接用户名/密码输入。仅工作线程持有。
pub struct AuthBridge<'a> {
    pub repo_id: &'a str,
    /// 与本次任务绑定，防止 UI 旧响应被应用到新任务。
    pub task_id: &'a str,
    /// 目标 remote 名（默认 origin）。
    pub remote_name: &'a str,
    /// 仓库显式绑定的认证 Profile（可选，优先于全局域名映射）。
    pub profile: Option<&'a AuthProfile>,
    pub default_usernames: &'a BTreeMap<String, String>,
    pub event_tx: &'a Sender<WorkerEvent>,
    pub reply_rx: &'a Receiver<WorkerReply>,
}

impl<'a> AuthBridge<'a> {
    /// 构建认证器：按配置注入域名用户名与 keyring 中的密码。
    pub fn authenticator(&self) -> GitAuthenticator {
        let mut auth = GitAuthenticator::new_empty()
            .try_ssh_agent(true)
            .add_default_ssh_keys()
            .try_cred_helper(true)
            // 关闭自带终端/askpass 提示，改由 egui 弹窗处理。
            .try_password_prompt(0);

        // V1 兼容：全局 域名 -> 用户名 映射。
        for (domain, username) in self.default_usernames {
            auth = auth.add_username(domain, username);
            if let Some(password) = crate::credentials::load_credential(domain, username) {
                auth = auth.add_plaintext_credentials(domain, username, password);
            }
        }

        // V2：仓库绑定到具体 Profile 时后写入，覆盖全局映射（更具体者优先）。
        // 同一 host 的不同 Profile 用复合 key 存凭证，避免串号。
        if let Some(profile) = self.profile {
            let username = profile.username.clone().unwrap_or_default();
            if !username.is_empty() {
                auth = auth.add_username(&profile.host, &username);
            }
            if let Some(password) = crate::credentials::load_profile_credential(profile) {
                auth = auth.add_plaintext_credentials(&profile.host, &username, password);
            }
        }
        auth
    }

    /// 生成 git2 回调：先走 auth-git2 链，全部失败时弹窗。
    pub fn callbacks<'b>(
        &'b self,
        auth: &'b GitAuthenticator,
        git_config: &'b git2::Config,
    ) -> RemoteCallbacks<'b> {
        let mut callbacks = RemoteCallbacks::new();
        let mut chain = auth.credentials(git_config);
        let task_id = self.task_id.to_string();
        callbacks.credentials(move |url, username_from_url, allowed| {
            match chain(url, username_from_url, allowed) {
                Ok(cred) => Ok(cred),
                Err(chain_err) => {
                    if !allowed.is_user_pass_plaintext() {
                        return Err(chain_err);
                    }
                    let default_user = self
                        .default_usernames
                        .get(&extract_domain(url))
                        .cloned()
                        .or_else(|| username_from_url.map(str::to_string))
                        .unwrap_or_default();
                    self.prompt(url, &default_user, &task_id).ok_or(chain_err)
                }
            }
        });
        callbacks
    }

    /// 发送认证请求并阻塞等待 UI 回复；仅在用户勾选时存入 keyring。
    fn prompt(&self, url: &str, default_user: &str, task_id: &str) -> Option<Cred> {
        let domain = extract_domain(url);
        let request = AuthRequest {
            repo_id: self.repo_id.to_string(),
            url: url.to_string(),
            domain: domain.clone(),
            default_username: default_user.to_string(),
            task_id: task_id.to_string(),
        };
        self.event_tx
            .send(WorkerEvent::AuthRequired(request))
            .ok()?;
        let reply = self.reply_rx.recv();
        // 回复必须属于当前任务：旧弹窗的迟到输入不能被当前认证复用。
        let stale = match &reply {
            Ok(WorkerReply::Auth(AuthResponse::Credentials { task_id: t, .. }))
            | Ok(WorkerReply::Auth(AuthResponse::Cancel { task_id: t })) => t != task_id,
            _ => true,
        };
        if stale {
            let _ = self.event_tx.send(WorkerEvent::Log(format!(
                "认证结果: host={} profile=interactive result=stale-or-cancelled",
                domain
            )));
            return None;
        }
        match reply {
            Ok(WorkerReply::Auth(AuthResponse::Credentials {
                username,
                password,
                remember,
                ..
            })) => {
                if remember {
                    // 仓库绑定了含用户名的 Profile 时用复合 key 存储，避免同 host 多账号串号。
                    let saved = match self.profile {
                        Some(profile)
                            if profile
                                .username
                                .as_deref()
                                .is_some_and(|u| !u.trim().is_empty()) =>
                        {
                            crate::credentials::save_profile_credential(profile, &password)
                        }
                        _ => crate::credentials::save_credential(&domain, &username, &password),
                    };
                    if let Err(e) = saved {
                        // 该消息来自 keyring 层，已经不含密码本身。
                        let _ = self.event_tx.send(WorkerEvent::Log(e));
                    }
                }
                // 日志只记 host + 结果，不记用户名与密码。
                let _ = self.event_tx.send(WorkerEvent::Log(format!(
                    "认证结果: host={} profile=interactive result=provided",
                    domain
                )));
                Cred::userpass_plaintext(&username, &password).ok()
            }
            _ => {
                let _ = self.event_tx.send(WorkerEvent::Log(format!(
                    "认证结果: host={} profile=interactive result=cancelled",
                    domain
                )));
                None
            }
        }
    }
}
