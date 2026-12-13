//! 单工作线程：串行执行所有 Git 操作，UI 线程永不触碰 git2 对象。
//! V2：所有写操作先 Preflight；每个任务写 Journal；批次逐仓库隔离。

use crate::ai;
use crate::auth::AuthBridge;
use crate::config;
use crate::credentials;
use crate::events::{
    AuthResponse, CommitMessageResponse, ConflictResolution, WorkerCommand, WorkerEvent,
    WorkerReply,
};
use crate::gitops;
use crate::journal::{self, Journal, JournalEntry};
use crate::models::{
    AppConfig, AuthRequest, BatchSummary, CommitMessageRequest, ConflictData, OutcomeKind,
    Progress, RepoStatus, SafeError,
};
use crate::safety;
use crossbeam_channel::{Receiver, Sender};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// 操作类型（稳定字符串，写入 Journal）。
const OP_FETCH: &str = "fetch";
const OP_PULL: &str = "pull_ff_only";
const OP_MERGE: &str = "merge";
const OP_PUSH: &str = "push";
const OP_COMMIT: &str = "commit";
const OP_RECOVER: &str = "restore";

pub struct Worker {
    config: AppConfig,
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: Sender<WorkerEvent>,
    reply_rx: Receiver<WorkerReply>,
    journal: Journal,
    /// UI 请求取消后，在下一个安全检查点停止批次。
    cancel_requested: bool,
    last_fetch: std::collections::BTreeMap<String, i64>,
}

impl Worker {
    pub fn new(
        config: AppConfig,
        cmd_rx: Receiver<WorkerCommand>,
        event_tx: Sender<WorkerEvent>,
        reply_rx: Receiver<WorkerReply>,
        journal_path: PathBuf,
    ) -> Self {
        Self {
            config,
            cmd_rx,
            event_tx,
            reply_rx,
            journal: Journal::new(journal_path),
            cancel_requested: false,
            last_fetch: std::collections::BTreeMap::new(),
        }
    }

    pub fn run(mut self) {
        // 启动恢复检查：只读扫描未完成任务，绝不自动续做或 abort。
        let hints = self.journal.pending();
        if !hints.is_empty() {
            let _ = self.event_tx.send(WorkerEvent::RecoveryHints(hints));
        }
        if let Ok(cfg) = std::fs::read_to_string(config::config_path()) {
            if let Ok(parsed) = toml::from_str::<AppConfig>(&cfg) {
                let validation = config::validate(&parsed);
                if !validation.warnings.is_empty() {
                    let _ = self
                        .event_tx
                        .send(WorkerEvent::ConfigWarnings(validation.warnings));
                }
            }
        }
        self.refresh();

        while let Ok(cmd) = self.cmd_rx.recv() {
            match cmd {
                WorkerCommand::Refresh => self.refresh(),
                WorkerCommand::Fetch(ids) => self.batch(&ids, OpKind::Fetch),
                WorkerCommand::Pull(ids) => self.batch(&ids, OpKind::Pull),
                WorkerCommand::Merge(ids) => self.batch(&ids, OpKind::Merge),
                WorkerCommand::Push(ids) => self.batch(&ids, OpKind::Push),
                WorkerCommand::Commit(ids) => self.batch(&ids, OpKind::Commit),
                WorkerCommand::PreviewRestore => {
                    let items = gitops::preview_restore(&self.config);
                    let _ = self.event_tx.send(WorkerEvent::RestorePreview(items));
                }
                WorkerCommand::Recover(ids) => self.recover_selected(&ids),
                WorkerCommand::SetAiKey(key) => match credentials::save_ai_key(&key) {
                    Ok(()) => self.log("AI API Key 已保存到系统密钥环"),
                    Err(e) => self.log(e),
                },
                WorkerCommand::ReloadConfig(config) => {
                    let warnings = config::validate(&config).warnings;
                    self.config = config;
                    if !warnings.is_empty() {
                        let _ = self.event_tx.send(WorkerEvent::ConfigWarnings(warnings));
                    }
                    self.log("配置已重新加载");
                    self.refresh();
                }
                WorkerCommand::CancelAll => {
                    self.cancel_requested = true;
                    self.log("已请求取消：将在下一个安全检查点停止后续任务");
                }
            }
        }
    }

    fn bridge<'a>(&'a self, repo_id: &'a str, task_id: &'a str) -> AuthBridge<'a> {
        let repo_cfg = self.config.find_repo(repo_id);
        let remote_name = repo_cfg
            .map(|r| r.remote_name.as_str())
            .unwrap_or("origin");
        // 仓库显式绑定的认证 Profile；未绑定则走全局域名映射。
        let profile = repo_cfg
            .and_then(|r| r.auth_profile_id.as_deref())
            .and_then(|pid| self.config.auth.profiles.iter().find(|p| p.id == pid));
        AuthBridge {
            repo_id,
            task_id,
            remote_name,
            profile,
            default_usernames: &self.config.auth.domains,
            event_tx: &self.event_tx,
            reply_rx: &self.reply_rx,
        }
    }

    fn log(&self, msg: impl Into<String>) {
        let safe = crate::redact::redact_secrets(&msg.into());
        let _ = self.event_tx.send(WorkerEvent::Log(safe));
    }

    /// 本地状态刷新（不访问网络）。
    pub fn refresh(&self) {
        for repo_cfg in &self.config.repos {
            let mut status = RepoStatus {
                id: repo_cfg.id.clone(),
                ..Default::default()
            };
            let preflight = safety::inspect(&self.config, repo_cfg);
            let last_fetch = self.last_fetch.get(&repo_cfg.id).copied();
            match gitops::open_repo(&self.config, &repo_cfg.id) {
                Ok((repo, _)) => match gitops::collect_status(&repo, repo_cfg, last_fetch) {
                    Ok(s) => status = s,
                    Err(e) => {
                        status.exists = true;
                        status.is_git_repository = true;
                        status.note = e;
                    }
                },
                Err(e) => {
                    status.exists = preflight.as_ref().map(|p| p.path.exists()).unwrap_or(false);
                    status.note = e;
                }
            }
            // Preflight 发现的操作状态优先展示，避免状态快照掩盖进行中的 merge。
            if let Ok(p) = preflight {
                if p.operation_state.is_busy() {
                    status.operation_state = p.operation_state;
                }
            }
            let _ = self.event_tx.send(WorkerEvent::RepoStatus(status));
        }
    }

    fn refresh_one(&self, id: &str) {
        let Some(repo_cfg) = self.config.find_repo(id) else {
            return;
        };
        let mut status = RepoStatus {
            id: id.to_string(),
            ..Default::default()
        };
        let last_fetch = self.last_fetch.get(id).copied();
        match gitops::open_repo(&self.config, id) {
            Ok((repo, _)) => match gitops::collect_status(&repo, repo_cfg, last_fetch) {
                Ok(s) => status = s,
                Err(e) => {
                    status.exists = true;
                    status.is_git_repository = true;
                    status.note = e;
                }
            },
            Err(e) => {
                status.note = e;
            }
        }
        let _ = self.event_tx.send(WorkerEvent::RepoStatus(status));
    }

    /// 批量串行处理：单仓库失败不影响后续；每个仓库任务独立记录。
    fn batch(&mut self, ids: &[String], op: OpKind) {
        self.cancel_requested = false;
        let total = ids.len();
        let mut summary = BatchSummary {
            total,
            ..Default::default()
        };
        let batch_id = journal::next_id();

        for (index, id) in ids.iter().enumerate() {
            let stage = op.label();
            let _ = self.event_tx.send(WorkerEvent::Progress(Progress {
                repo_id: id.clone(),
                stage: stage.to_string(),
                done: index,
                total,
            }));

            let task_id = journal::next_id();
            let result = self.execute_one(id, &task_id, &batch_id, op);

            match &result {
                Ok(()) => {
                    summary.succeeded += 1;
                    let _ = self.event_tx.send(WorkerEvent::RepoResult {
                        repo_id: id.clone(),
                        kind: OutcomeKind::Success,
                        message: format!("{} 完成", stage),
                        error: None,
                    });
                }
                Err(e) => match e.code {
                    "CANCELLED" => {
                        summary.cancelled += 1;
                        self.record_result(&task_id, id, op, "cancelled", Some(e), None);
                        let _ = self.event_tx.send(WorkerEvent::RepoResult {
                            repo_id: id.clone(),
                            kind: OutcomeKind::Cancelled,
                            message: e.message.clone(),
                            error: Some(e.clone()),
                        });
                    }
                    "MERGE_CONFLICT" | "BINARY_CONFLICT" => {
                        summary.conflicted += 1;
                        self.record_result(&task_id, id, op, "needs_recovery", Some(e), None);
                        let _ = self.event_tx.send(WorkerEvent::RepoResult {
                            repo_id: id.clone(),
                            kind: OutcomeKind::Conflict,
                            message: e.message.clone(),
                            error: Some(e.clone()),
                        });
                    }
                    "SKIPPED" => {
                        summary.skipped += 1;
                        self.record_result(&task_id, id, op, "cancelled", Some(e), None);
                        let _ = self.event_tx.send(WorkerEvent::RepoResult {
                            repo_id: id.clone(),
                            kind: OutcomeKind::Skipped,
                            message: e.message.clone(),
                            error: Some(e.clone()),
                        });
                    }
                    _ => {
                        summary.failed += 1;
                        self.record_result(&task_id, id, op, "failed", Some(e), None);
                        let _ = self.event_tx.send(WorkerEvent::RepoResult {
                            repo_id: id.clone(),
                            kind: OutcomeKind::Failure,
                            message: e.message.clone(),
                            error: Some(e.clone()),
                        });
                    }
                },
            }
            self.refresh_one(id);

            if self.cancel_requested {
                self.log("批次已取消，后续排队任务不再执行");
                break;
            }
        }

        let _ = self.event_tx.send(WorkerEvent::Progress(Progress {
            repo_id: String::new(),
            stage: "完成".to_string(),
            done: summary.succeeded
                + summary.failed
                + summary.conflicted
                + summary.cancelled
                + summary.skipped,
            total,
        }));
        let _ = self.event_tx.send(WorkerEvent::BatchFinished(summary));
    }

    /// 执行单个仓库操作：Preflight -> 具体工作流 -> Postflight。
    fn execute_one(
        &mut self,
        id: &str,
        task_id: &str,
        batch_id: &str,
        op: OpKind,
    ) -> Result<(), SafeError> {
        if self.cancel_requested {
            return Err(SafeError::new("CANCELLED", "任务已取消", false));
        }
        let repo_cfg = self
            .config
            .find_repo(id)
            .ok_or_else(|| SafeError::new("REPO_NOT_FOUND", "仓库未在配置中声明", false))?;
        if !repo_cfg.enabled {
            return Err(SafeError::new("SKIPPED", "仓库已禁用，跳过", false));
        }

        let preflight = safety::inspect(&self.config, repo_cfg)
            .map_err(|e| SafeError::new("PATH_ESCAPE", e, false))?;
        if let Some(reason) = preflight.block_reason() {
            return Err(SafeError::new("GIT_LOCKED", reason, false));
        }
        // Fetch 需要网络，但仍要求工作区干净以避免混合状态。
        if preflight.dirty
            && matches!(
                op,
                OpKind::Pull | OpKind::Merge | OpKind::Commit | OpKind::Push
            )
        {
            return Err(SafeError::new(
                "DIRTY_WORKTREE",
                "工作区存在未提交修改，已暂停操作；本工具不会自动 Stash",
                false,
            ));
        }

        let mut entry = JournalEntry::new(
            journal::next_id(),
            task_id.to_string(),
            Some(id.to_string()),
            op.journal_name(),
            "preflight",
        );
        entry.batch_id = Some(batch_id.to_string());
        entry.before_head = preflight.head_oid.clone();
        self.record(&entry, "running");

        let (repo, _) = gitops::open_repo(&self.config, id)
            .map_err(|e| SafeError::new("REPO_ERROR", e, false))?;

        // Fetch 单独或作为网络工作流的前置步骤。Commit 是本地操作，不依赖网络。
        if matches!(
            op,
            OpKind::Fetch | OpKind::Pull | OpKind::Merge | OpKind::Push
        ) {
            let prune = self.config.git.fetch_prune;
            // 独立作用域：bridge 借用 self，出作用域后才能写 last_fetch。
            {
                let bridge = self.bridge(id, task_id);
                gitops::fetch(&repo, &bridge, prune)
                    .map_err(|e| SafeError::new("REMOTE_UNREACHABLE", e, true))?;
            }
            self.last_fetch.insert(id.to_string(), journal::now_secs());
        }

        let bridge = self.bridge(id, task_id);

        let result: Result<(), SafeError> = match op {
            OpKind::Fetch => Ok(()),
            // 恢复按仓库逐个处理，不经单仓库工作流；误入此处说明调用有 bug。
            OpKind::Recover => Err(SafeError::new(
                "INTERNAL",
                "恢复任务不应经过单仓库工作流".to_string(),
                false,
            )),
            OpKind::Pull => gitops::pull_ff_only(&repo),
            OpKind::Merge => match gitops::merge_with_conflicts(&repo, &bridge)? {
                true => Ok(()),
                false => {
                    // 用户取消或转外部处理：保留现场，标记需要恢复而非成功。
                    let _ = self.event_tx.send(WorkerEvent::RepoResult {
                        repo_id: id.to_string(),
                        kind: OutcomeKind::NeedsRecovery,
                        message: "合并已挂起，Git 现场保留，请使用外部工具处理或重试".into(),
                        error: None,
                    });
                    Err(SafeError::new(
                        "NEEDS_RECOVERY",
                        "合并已挂起，需外部处理",
                        false,
                    ))
                }
            },
            OpKind::Push => {
                let branch = repo
                    .head()
                    .ok()
                    .and_then(|h| h.shorthand().ok().map(str::to_string))
                    .unwrap_or_else(|| repo_cfg.branch().to_string());
                gitops::push(&repo, &bridge, &branch)
                    .map_err(|e| SafeError::new("PUSH_REJECTED", e, true))
            }
            OpKind::Commit => self.commit_one(id, task_id, &repo),
        };

        match &result {
            Ok(()) => self.record(&entry, "succeeded"),
            Err(e) => self.record_result(
                task_id,
                id,
                op,
                "failed",
                Some(e),
                entry.before_head.as_deref(),
            ),
        }
        result
    }

    /// 独立提交工作流：先请求用户选择暂存文件，再可选 AI，最后确认 Commit。
    fn commit_one(
        &self,
        id: &str,
        task_id: &str,
        repo: &git2::Repository,
    ) -> Result<(), SafeError> {
        let (staged_files, diff) =
            gitops::staged_diff(repo).map_err(|e| SafeError::new("REPO_ERROR", e, false))?;
        if staged_files.is_empty() {
            return Err(SafeError::new(
                "NO_STAGED_CHANGES",
                "Index 中没有已暂存改动，请先在外部工具中 git add 指定文件",
                false,
            ));
        }

        let ai_config = &self.config.ai;
        let (proposed, from_ai, preview) = if ai_config.enabled {
            match ai::prepare(&diff, &staged_files, ai_config) {
                Some((safe_diff, preview)) => {
                    // 发送前确认：拒绝时直接回退模板，不发起网络请求。
                    let allow = self.confirm_ai_send(id, task_id, &preview);
                    if allow {
                        match ai::send(&safe_diff, ai_config) {
                            Some(msg) => (msg, true, preview),
                            None => (ai::fallback_message(&staged_files), false, preview),
                        }
                    } else {
                        self.log("用户拒绝发送 diff，已回退本地模板");
                        (ai::fallback_message(&staged_files), false, preview)
                    }
                }
                None => (
                    ai::fallback_message(&staged_files),
                    false,
                    crate::ai::SendPreview {
                        endpoint: ai_config.endpoint.clone(),
                        model: ai_config.model.clone(),
                        bytes: 0,
                        file_count: staged_files.len(),
                        redacted: false,
                    },
                ),
            }
        } else {
            (
                ai::fallback_message(&staged_files),
                false,
                crate::ai::SendPreview {
                    endpoint: String::new(),
                    model: String::new(),
                    bytes: 0,
                    file_count: staged_files.len(),
                    redacted: false,
                },
            )
        };

        self.log(ai::log_ai_result(id, from_ai));
        let request = CommitMessageRequest {
            repo_id: id.to_string(),
            proposed,
            changed_files: staged_files,
            from_ai,
            sent_bytes: preview.bytes,
            endpoint: preview.endpoint,
            redacted: preview.redacted,
            task_id: task_id.to_string(),
        };
        let accepted = self.confirm_commit_message(request);
        match accepted {
            Some(msg) if !msg.trim().is_empty() => gitops::commit_index(repo, msg.trim())
                .map_err(|e| SafeError::new("COMMIT_FAILED", e, false)),
            _ => Err(SafeError::new("SKIPPED", "用户跳过本次提交", false)),
        }
    }

    fn confirm_ai_send(&self, id: &str, task_id: &str, preview: &ai::SendPreview) -> bool {
        let _ = self.event_tx.send(WorkerEvent::AiSendRequired {
            repo_id: id.to_string(),
            task_id: task_id.to_string(),
            endpoint: preview.endpoint.clone(),
            model: preview.model.clone(),
            bytes: preview.bytes,
            file_count: preview.file_count,
            redacted: preview.redacted,
        });
        match self.reply_rx.recv() {
            Ok(WorkerReply::AiSend {
                task_id: replied,
                allow,
            }) if replied == task_id => allow,
            _ => false,
        }
    }

    fn confirm_commit_message(&self, request: CommitMessageRequest) -> Option<String> {
        let task_id = request.task_id.clone();
        let _ = self
            .event_tx
            .send(WorkerEvent::CommitMessageRequired(request));
        match self.reply_rx.recv() {
            Ok(WorkerReply::CommitMessage(CommitMessageResponse::Accept {
                message,
                task_id: replied,
            })) if replied == task_id => Some(message),
            Ok(WorkerReply::CommitMessage(CommitMessageResponse::Skip { task_id: replied })) => {
                if replied != task_id {
                    self.log("Commit Message 回复已过期，按跳过处理");
                }
                None
            }
            _ => None,
        }
    }

    /// 按预览结果恢复：只 Clone Missing，其他分类报告原因。
    fn recover_selected(&self, ids: &[String]) {
        let preview = gitops::preview_restore(&self.config);
        let selected: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
        let total = preview
            .iter()
            .filter(|i| selected.contains(i.repo_id.as_str()))
            .count();
        for (index, item) in preview
            .iter()
            .filter(|i| selected.contains(i.repo_id.as_str()))
            .enumerate()
        {
            let _ = self.event_tx.send(WorkerEvent::Progress(Progress {
                repo_id: item.repo_id.clone(),
                stage: "恢复".into(),
                done: index,
                total,
            }));
            let task_id = journal::next_id();
            let repo_cfg = match self.config.find_repo(&item.repo_id) {
                Some(cfg) => cfg,
                None => continue,
            };
            let bridge = self.bridge(&item.repo_id, &task_id);
            let entry = JournalEntry::new(
                journal::next_id(),
                task_id.clone(),
                Some(item.repo_id.clone()),
                OP_RECOVER,
                "clone",
            );
            let outcome = if item.category.can_clone() {
                match gitops::recover(&self.config, repo_cfg, &bridge) {
                    Ok(_) => OutcomeKind::Success,
                    Err(e) => {
                        self.record_result(
                            &task_id,
                            &item.repo_id,
                            OpKind::Recover,
                            "failed",
                            Some(&SafeError::new("RESTORE_FAILED", e, true)),
                            None,
                        );
                        OutcomeKind::Failure
                    }
                }
            } else {
                OutcomeKind::Skipped
            };
            self.record(
                &entry,
                if outcome == OutcomeKind::Success {
                    "succeeded"
                } else {
                    "skipped"
                },
            );
            let _ = self.event_tx.send(WorkerEvent::RepoResult {
                repo_id: item.repo_id.clone(),
                kind: outcome,
                message: item.detail.clone(),
                error: None,
            });
        }
        self.refresh();
        let _ = self.event_tx.send(WorkerEvent::Progress(Progress {
            repo_id: String::new(),
            stage: "完成".to_string(),
            done: total,
            total,
        }));
    }

    fn record(&self, entry: &JournalEntry, state: &str) {
        let mut e = entry.clone();
        e.state = state.to_string();
        e.updated_at = journal::now_secs();
        if let Err(err) = self.journal.append(&e) {
            self.log(format!("写入操作日志失败: {}", err));
        }
    }

    fn record_result(
        &self,
        task_id: &str,
        repo_id: &str,
        op: OpKind,
        state: &str,
        error: Option<&SafeError>,
        before_head: Option<&str>,
    ) {
        let mut entry = JournalEntry::new(
            journal::next_id(),
            task_id.to_string(),
            Some(repo_id.to_string()),
            op.journal_name(),
            "postflight",
        );
        entry.state = state.to_string();
        entry.before_head = before_head.map(str::to_string);
        if let Some(err) = error {
            entry.error_code = Some(err.code.to_string());
            // 摘要脱敏且截断，避免把完整错误（含 URL 参数）写入日志。
            entry.error_message = Some(
                crate::redact::redact_secrets(&err.message)
                    .chars()
                    .take(300)
                    .collect(),
            );
        }
        if let Err(e) = self.journal.append(&entry) {
            self.log(format!("写入操作日志失败: {}", e));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Fetch,
    Pull,
    Merge,
    Push,
    Commit,
    Recover,
}

impl OpKind {
    fn label(self) -> &'static str {
        match self {
            Self::Fetch => "获取",
            Self::Pull => "快进拉取",
            Self::Merge => "合并",
            Self::Push => "推送",
            Self::Commit => "提交",
            Self::Recover => "恢复",
        }
    }

    fn journal_name(self) -> &'static str {
        match self {
            Self::Fetch => OP_FETCH,
            Self::Pull => OP_PULL,
            Self::Merge => OP_MERGE,
            Self::Push => OP_PUSH,
            Self::Commit => OP_COMMIT,
            Self::Recover => OP_RECOVER,
        }
    }
}

/// 保留引用，避免导入告警（这些类型供 UI 构造请求时使用）。
#[allow(dead_code)]
fn _dto_markers(_: AuthRequest, _: ConflictData, _: AuthResponse, _: ConflictResolution) {}
