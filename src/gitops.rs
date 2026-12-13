//! 所有 git2 操作集中在此模块，只在工作线程调用。
//! V2 语义：Fetch / Pull(ff_only) / Push / Commit 各自独立；
//! 不自动暂存、不自动提交、不强推、不删除锁文件。

use crate::auth::AuthBridge;
use crate::config;
use crate::events::{CommitMessageResponse, ConflictResolution, WorkerEvent, WorkerReply};
use crate::merge;
use crate::models::{
    AppConfig, CommitMessageRequest, ConflictData, GitOperationState, RepoConfig, RepoStatus,
    RestoreCategory, RestoreItem, SafeError,
};
use crate::safety;
use crossbeam_channel::{Receiver, Sender};
use git2::build::{CheckoutBuilder, RepoBuilder};
use git2::{
    Branch, DiffFormat, DiffOptions, FetchOptions, FetchPrune, Index, Oid, PushOptions,
    Repository, Signature,
};
use std::path::Path;

/// 打开配置中声明的仓库（打开前先做路径安全校验）。
pub fn open_repo(config: &AppConfig, id: &str) -> Result<(Repository, RepoConfig), String> {
    let repo_cfg = config
        .find_repo(id)
        .ok_or_else(|| format!("仓库 {} 未在配置中声明", id))?
        .clone();
    config::safe_subpath(&repo_cfg.subpath)
        .map_err(|e| format!("仓库 {} 路径不安全: {}", id, e))?;
    let path = config.repo_path(&repo_cfg);
    let repo = Repository::open(&path)
        .map_err(|e| format!("打开仓库 {} ({}) 失败: {}", id, path.display(), e))?;
    Ok((repo, repo_cfg))
}

/// 采集状态快照：分类计数、ahead/behind（未知为 None）、Git 操作状态、Fetch 新鲜度。
pub fn collect_status(
    repo: &Repository,
    repo_cfg: &RepoConfig,
    last_fetch_at: Option<i64>,
) -> Result<RepoStatus, String> {
    let head = repo.head();
    let (branch, head_oid, is_detached, upstream, ahead, behind) = match &head {
        Ok(h) => {
            let branch = h
                .shorthand()
                .map(str::to_string)
                .unwrap_or_else(|_| "(detached)".into());
            let oid = h
                .target()
                .or_else(|| h.peel_to_commit().ok().map(|c| c.id()));
            let is_detached = !h.is_branch();
            let upstream_ref = upstream_name(repo, h);
            let (ahead, behind) = match (oid, &upstream_ref) {
                (Some(local), Some(name)) => repo
                    .find_reference(name)
                    .ok()
                    .and_then(|r| r.target())
                    .and_then(|up| repo.graph_ahead_behind(local, up).ok())
                    .map(|(a, b)| (Some(a as u32), Some(b as u32)))
                    .unwrap_or((None, None)),
                _ => (None, None),
            };
            (
                branch,
                oid.map(|o| o.to_string()),
                is_detached,
                upstream_ref,
                ahead,
                behind,
            )
        }
        Err(_) => ("(未初始化)".into(), None, true, None, None, None),
    };

    // 分类计数：避免把 staged deletion 与工作区 deleted 重复计入。
    let (mut staged, mut modified, mut untracked, mut deleted, mut conflicted) = (0, 0, 0, 0, 0);
    let mut options = git2::StatusOptions::new();
    options.include_untracked(true).recurse_untracked_dirs(true);
    if let Ok(statuses) = repo.statuses(Some(&mut options)) {
        for entry in statuses.iter() {
            let s = entry.status();
            if s.contains(git2::Status::CONFLICTED) {
                conflicted += 1;
                continue;
            }
            if s.intersects(
                git2::Status::INDEX_NEW
                    | git2::Status::INDEX_MODIFIED
                    | git2::Status::INDEX_DELETED
                    | git2::Status::INDEX_RENAMED
                    | git2::Status::INDEX_TYPECHANGE,
            ) {
                staged += 1;
                continue;
            }
            if s.contains(git2::Status::WT_NEW) {
                untracked += 1;
            } else if s.intersects(
                git2::Status::WT_DELETED | git2::Status::WT_RENAMED | git2::Status::WT_TYPECHANGE,
            ) {
                deleted += 1;
            } else if s.contains(git2::Status::WT_MODIFIED) {
                modified += 1;
            }
        }
    }
    if let Ok(index) = repo.index() {
        if index.has_conflicts() && conflicted == 0 {
            conflicted = index.conflicts().map(|c| c.count() as u32).unwrap_or(0);
        }
    }

    let operation_state = map_state(repo.state());
    let is_dirty = staged + modified + untracked + deleted + conflicted > 0;
    let changes = staged + modified + untracked + deleted + conflicted;

    Ok(RepoStatus {
        id: repo_cfg.id.clone(),
        exists: true,
        is_git_repository: true,
        branch,
        head_oid,
        is_detached_head: is_detached,
        upstream,
        ahead,
        behind,
        // 只有本会话实际 Fetch 过才标记为新鲜；旧 tracking ref 不能当作实时状态。
        remote_fresh: last_fetch_at.is_some(),
        staged,
        modified,
        untracked,
        deleted,
        conflicted,
        changes,
        is_dirty,
        operation_state,
        last_fetch_at,
        note: String::new(),
    })
}

/// 获取 HEAD 分支的 upstream 完整引用名。
fn upstream_name(repo: &Repository, head: &git2::Reference<'_>) -> Option<String> {
    let shorthand = head.shorthand().ok()?;
    if head.is_branch() {
        // 已配置 upstream 时优先返回完整引用名，避免自行拼接出现偏差。
        if let Ok(upstream) = Branch::wrap(head.clone()).upstream() {
            if let Ok(name) = upstream.get().name() {
                return Some(name.to_string());
            }
        }
    }
    let remote = repo
        .branch_upstream_remote(&format!("refs/heads/{}", shorthand))
        .ok()
        .and_then(|b| b.as_str().ok().map(str::to_string))
        .unwrap_or_else(|| "origin".into());
    Some(format!("refs/remotes/{}/{}", remote, shorthand))
}

fn map_state(state: git2::RepositoryState) -> GitOperationState {
    safety::map_state_public(state)
}

/// Fetch：不修改工作区、Index、HEAD；按配置决定是否 prune。
pub fn fetch(repo: &Repository, bridge: &AuthBridge<'_>, prune: bool) -> Result<(), String> {
    let git_config = repo.config().map_err(|e| e.to_string())?;
    let auth = bridge.authenticator();
    let callbacks = bridge.callbacks(&auth, &git_config);
    let mut options = FetchOptions::new();
    options.remote_callbacks(callbacks);
    options.prune(if prune {
        FetchPrune::On
    } else {
        FetchPrune::Off
    });
    let mut remote = bridge_remote(repo, bridge.remote_name)?;
    // 显式 refspec，避免依赖 remote 配置里的默认 fetch 规则被外部改动。
    let refspec = format!("+refs/heads/*:refs/remotes/{0}/*", bridge.remote_name);
    let refspecs = [refspec.as_str()];
    remote
        .fetch(&refspecs, Some(&mut options), None)
        .map_err(|e| format!("fetch 失败: {}", e))
}

fn bridge_remote<'a>(repo: &'a Repository, name: &str) -> Result<git2::Remote<'a>, String> {
    repo.find_remote(name)
        .map_err(|e| format!("未找到 remote {}: {}", name, e))
}

/// Fast-forward only 拉取：可 ff 则移动引用并安全检出；分叉时停止并提示。
/// 不自动 merge、不自动 commit。返回 SafeError，错误码稳定可分类。
pub fn pull_ff_only(repo: &Repository) -> Result<(), SafeError> {
    let head_ref = repo
        .head()
        .map_err(|e| SafeError::new("REPO_ERROR", format!("获取 HEAD 失败: {}", e), false))?;
    if !head_ref.is_branch() {
        return Err(SafeError::new(
            "DETACHED_HEAD",
            "处于 detached HEAD，请先选择目标分支（本工具不猜测）",
            false,
        ));
    }
    let branch = head_ref
        .shorthand()
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?
        .to_string();
    let local_oid = head_ref
        .target()
        .ok_or_else(|| SafeError::new("REPO_ERROR", "HEAD 未指向提交", false))?;
    let upstream_ref = upstream_name(repo, &head_ref).ok_or_else(|| {
        SafeError::new(
            "NO_UPSTREAM",
            format!("分支 {} 没有 upstream，请先在外部工具中设置", branch),
            false,
        )
    })?;
    let upstream_oid = repo
        .find_reference(&upstream_ref)
        .ok()
        .and_then(|r| r.target())
        .ok_or_else(|| SafeError::new("NO_UPSTREAM", "upstream 引用不可用，请重新 Fetch", true))?;

    let annotated = repo
        .find_annotated_commit(upstream_oid)
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    let (analysis, _) = repo
        .merge_analysis(&[&annotated])
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;

    if analysis.is_up_to_date() {
        return Ok(());
    }
    if !analysis.is_fast_forward() {
        return Err(SafeError::new(
            "NON_FAST_FORWARD",
            format!(
                "分支 {} 与 {} 已分叉；默认策略 ff_only 不会自动合并。请在外部工具选择 Merge/Rebase，或显式使用合并操作。",
                branch, upstream_ref
            ),
            false,
        ));
    }

    // 快进：移动分支引用，再安全检出；本地未提交改动会阻止检出而非被覆盖。
    let mut reference = repo
        .find_reference(head_ref.name().unwrap_or("HEAD"))
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    reference
        .set_target(upstream_oid, "pull: Fast-forward")
        .map_err(|e| SafeError::new("REPO_ERROR", format!("快进更新引用失败: {}", e), false))?;
    let mut checkout = CheckoutBuilder::new();
    checkout.safe();
    repo.checkout_head(Some(&mut checkout)).map_err(|e| {
        // 引用已前移但检出失败：回滚引用，避免 HEAD 与工作区不一致。
        let _ = reference.set_target(local_oid, "pull: ff aborted");
        SafeError::new(
            "DIRTY_WORKTREE",
            format!("快进检出失败（本地可能有未提交改动）: {}", e),
            false,
        )
    })?;
    Ok(())
}

/// 显式 Merge：使用 libgit2 原生 Merge，冲突交给编辑器，创建 merge commit 前必须用户确认。
pub fn merge_with_conflicts(repo: &Repository, bridge: &AuthBridge<'_>) -> Result<bool, SafeError> {
    let head_ref = repo
        .head()
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    if !head_ref.is_branch() {
        return Err(SafeError::new(
            "DETACHED_HEAD",
            "detached HEAD 不支持合并",
            false,
        ));
    }
    let branch = head_ref
        .shorthand()
        .map(str::to_string)
        .unwrap_or_else(|_| "HEAD".into());
    let local_oid = head_ref
        .target()
        .ok_or_else(|| SafeError::new("REPO_ERROR", "HEAD 未指向提交", false))?;
    let upstream_ref = upstream_name(repo, &head_ref)
        .ok_or_else(|| SafeError::new("NO_UPSTREAM", "分支没有 upstream", false))?;
    let upstream_oid = repo
        .find_reference(&upstream_ref)
        .ok()
        .and_then(|r| r.target())
        .ok_or_else(|| SafeError::new("NO_UPSTREAM", "upstream 不可用，请重新 Fetch", true))?;

    let annotated = repo
        .find_annotated_commit(upstream_oid)
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    let (analysis, _) = repo
        .merge_analysis(&[&annotated])
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    if analysis.is_up_to_date() {
        return Ok(true);
    }
    if analysis.is_fast_forward() {
        return pull_ff_only(repo).map(|_| true);
    }

    repo.merge(&[&annotated], None, None)
        .map_err(|e| SafeError::new("MERGE_FAILED", format!("原生合并失败: {}", e), false))?;

    let mut index = repo
        .index()
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    if index.has_conflicts() {
        let resolved = resolve_conflicts(repo, &mut index, bridge)?;
        if !resolved {
            // 保留 Git 冲突现场给用户/外部工具，不做硬回滚。
            return Ok(false);
        }
    }

    let tree_id = index
        .write_tree()
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    let tree = repo
        .find_tree(tree_id)
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    let local_commit = repo
        .find_commit(local_oid)
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    let upstream_commit = repo
        .find_commit(upstream_oid)
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    let sig = signature(repo).map_err(|e| SafeError::new("REPO_ERROR", e, false))?;
    let message = format!("Merge remote-tracking branch '{}'", upstream_ref);
    let message = match confirm_commit_message(
        &bridge.repo_id,
        bridge.task_id,
        message,
        vec![format!("分支 {}", branch)],
        false,
        &bridge.event_tx,
        &bridge.reply_rx,
    ) {
        Some(m) if !m.trim().is_empty() => m.trim().to_string(),
        _ => return Ok(false), // 用户拒绝创建 merge commit，保留合并现场。
    };
    repo.commit(
        Some("HEAD"),
        &sig,
        &sig,
        &message,
        &tree,
        &[&local_commit, &upstream_commit],
    )
    .map_err(|e| {
        SafeError::new(
            "REPO_ERROR",
            format!("创建 merge commit 失败: {}", e),
            false,
        )
    })?;
    index
        .write()
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
    Ok(true)
}

/// 逐个处理 index 冲突：可自动三路的自动解决，其余交给 UI。
fn resolve_conflicts(
    repo: &Repository,
    index: &mut Index,
    bridge: &AuthBridge<'_>,
) -> Result<bool, SafeError> {
    let mut items: Vec<(String, Option<Oid>, Option<Oid>, Option<Oid>)> = Vec::new();
    for conflict in index
        .conflicts()
        .map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?
    {
        let conflict = conflict.map_err(|e| SafeError::new("REPO_ERROR", e.to_string(), false))?;
        let entry = conflict
            .our
            .as_ref()
            .or(conflict.their.as_ref())
            .or(conflict.ancestor.as_ref());
        let path = entry
            .map(|e| String::from_utf8_lossy(&e.path).to_string())
            .unwrap_or_default();
        if path.is_empty() {
            continue;
        }
        items.push((
            path,
            conflict.ancestor.as_ref().map(|e| e.id),
            conflict.our.as_ref().map(|e| e.id),
            conflict.their.as_ref().map(|e| e.id),
        ));
    }

    let mut all_resolved = true;
    for (path, base_oid, our_oid, their_oid) in items {
        let base_bytes = blob_bytes(repo, base_oid);
        let our_bytes = blob_bytes(repo, our_oid);
        let their_bytes = blob_bytes(repo, their_oid);
        let external = [&our_bytes, &their_bytes, &base_bytes]
            .iter()
            .any(|b| b.as_ref().map(|v| merge::is_binary(v)).unwrap_or(false));

        let (raw, blocks) = if external {
            (String::new(), Vec::new())
        } else {
            let base = bytes_to_text(&base_bytes);
            let ours = bytes_to_text(&our_bytes);
            let theirs = bytes_to_text(&their_bytes);
            match merge::merge_text(&base, &ours, &theirs) {
                Ok((merged, 0)) => {
                    write_and_stage(repo, index, &path, merged.as_bytes())?;
                    continue;
                }
                Ok((merged, _)) => (merged.clone(), merge::parse_conflict_blocks(&merged)),
                Err(e) => return Err(SafeError::new("MERGE_CONFLICT", e, false)),
            }
        };

        bridge
            .event_tx
            .send(WorkerEvent::ConflictRequired(ConflictData {
                repo_id: bridge.repo_id.to_string(),
                file_path: path.clone(),
                raw,
                blocks,
                external_only: external,
                reason: if external {
                    "二进制或无法安全按文本处理，请使用外部合并工具".into()
                } else {
                    String::new()
                },
                task_id: bridge.task_id.to_string(),
            }))
            .map_err(|e| SafeError::new("CHANNEL", e.to_string(), false))?;

        let resolution = bridge.reply_rx.recv().map_err(|e| {
            SafeError::new("CHANNEL", format!("等待冲突解决结果失败: {}", e), false)
        })?;
        // 回复必须携带本任务的 task_id：否则上一个任务遗留的选择会被应用到当前文件。
        let reply_task = match &resolution {
            WorkerReply::Conflict(ConflictResolution::Edited { task_id, .. })
            | WorkerReply::Conflict(ConflictResolution::Manual { task_id })
            | WorkerReply::Conflict(ConflictResolution::Cancel { task_id }) => task_id.as_str(),
            _ => "",
        };
        if reply_task != bridge.task_id {
            let _ = bridge.event_tx.send(WorkerEvent::Log(format!(
                "冲突 {} 的回复与当前任务不匹配，已忽略",
                path
            )));
            return Err(SafeError::new(
                "STALE_RESPONSE",
                "冲突解决回复已过期，请重试",
                false,
            ));
        }
        match resolution {
            WorkerReply::Conflict(ConflictResolution::Edited { content, .. }) if !external => {
                // 写回后重新检查该路径是否仍是冲突项。
                write_and_stage(repo, index, &path, content.as_bytes())?;
                if index
                    .conflicts()
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .any(|c| {
                        c.our
                            .as_ref()
                            .or(c.their.as_ref())
                            .map(|e| e.path == path.as_bytes())
                            .unwrap_or(false)
                    })
                {
                    all_resolved = false;
                    let _ = bridge.event_tx.send(WorkerEvent::Log(format!(
                        "冲突 {} 写入后仍处于冲突状态，需外部工具处理",
                        path
                    )));
                }
            }
            WorkerReply::Conflict(ConflictResolution::Manual { .. }) => {
                let _ = bridge.event_tx.send(WorkerEvent::Log(format!(
                    "冲突 {} 标记为手动处理，Git 冲突现场保留",
                    path
                )));
                all_resolved = false;
            }
            WorkerReply::Conflict(ConflictResolution::Edited { .. }) => {
                let _ = bridge.event_tx.send(WorkerEvent::Log(format!(
                    "冲突 {} 不可文本写回（二进制），请使用外部工具",
                    path
                )));
                all_resolved = false;
            }
            _ => return Err(SafeError::new("CANCELLED", "用户取消冲突处理", false)),
        }
    }
    Ok(all_resolved)
}

/// 通过 merge analysis 判断是否为快进；供 Preflight 阶段决定是否允许 Pull。
#[allow(dead_code)] // 预留给 Restore / 预检查使用；主流程用 merge_analysis 判定
pub fn can_fast_forward(repo: &Repository, upstream_oid: Oid) -> Result<bool, String> {
    let annotated = repo
        .find_annotated_commit(upstream_oid)
        .map_err(|e| e.to_string())?;
    let (analysis, _) = repo
        .merge_analysis(&[&annotated])
        .map_err(|e| e.to_string())?;
    Ok(analysis.is_fast_forward() || analysis.is_up_to_date())
}

fn blob_bytes(repo: &Repository, oid: Option<Oid>) -> Option<Vec<u8>> {
    repo.find_blob(oid?).ok().map(|b| b.content().to_vec())
}

fn bytes_to_text(bytes: &Option<Vec<u8>>) -> String {
    bytes
        .as_ref()
        .map(|b| String::from_utf8_lossy(b).to_string())
        .unwrap_or_default()
}

fn write_and_stage(
    repo: &Repository,
    index: &mut Index,
    path: &str,
    content: &[u8],
) -> Result<(), SafeError> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| SafeError::new("REPO_ERROR", "裸仓库没有工作区", false))?;
    // 再次校验写入目标未越界。
    config::safe_subpath(path)
        .map_err(|e| SafeError::new("PATH_ESCAPE", format!("冲突路径不安全: {}", e), false))?;
    let full = workdir.join(path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| SafeError::new("IO", format!("创建目录失败: {}", e), false))?;
    }
    std::fs::write(&full, content)
        .map_err(|e| SafeError::new("IO", format!("写入 {} 失败: {}", path, e), false))?;
    index
        .add_path(Path::new(path))
        .map_err(|e| SafeError::new("REPO_ERROR", format!("暂存 {} 失败: {}", path, e), false))?;
    Ok(())
}

/// 只读取已 staged 的 diff，不执行 add_all（V2 禁止自动暂存）。
pub fn staged_diff(repo: &Repository) -> Result<(Vec<String>, String), String> {
    let head = repo.head().map_err(|e| e.to_string())?;
    let head_commit = head.peel_to_commit().map_err(|e| e.to_string())?;
    let head_tree = head_commit.tree().map_err(|e| e.to_string())?;
    let mut index = repo.index().map_err(|e| e.to_string())?;
    let index_tree_id = index.write_tree().map_err(|e| e.to_string())?;
    let index_tree = repo.find_tree(index_tree_id).map_err(|e| e.to_string())?;

    let mut files = Vec::new();
    repo.diff_tree_to_tree(Some(&head_tree), Some(&index_tree), None)
        .map_err(|e| e.to_string())?
        .deltas()
        .for_each(|d| {
            files.push(
                d.new_file()
                    .path()
                    .unwrap_or_else(|| Path::new("?"))
                    .to_string_lossy()
                    .to_string(),
            );
        });

    let mut options = DiffOptions::new();
    options.context_lines(3);
    let diff = repo
        .diff_tree_to_index(Some(&head_tree), Some(&index), Some(&mut options))
        .map_err(|e| e.to_string())?;
    let mut text = String::new();
    diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        if let Ok(s) = std::str::from_utf8(line.content()) {
            text.push_str(s);
        }
        true
    })
    .map_err(|e| e.to_string())?;
    Ok((files, text))
}

/// 暂存用户显式指定的文件（Commit 工作流由 UI 选择后调用）。
#[allow(dead_code)] // V2 不自动暂存；预留给用户显式选择路径暂存的后续入口
pub fn stage_paths(repo: &Repository, paths: &[String]) -> Result<(), String> {
    let mut index = repo.index().map_err(|e| e.to_string())?;
    for path in paths {
        config::safe_subpath(path).map_err(|e| format!("路径 {} 不安全: {}", path, e))?;
        index
            .add_path(Path::new(path))
            .map_err(|e| format!("暂存 {} 失败: {}", path, e))?;
    }
    index.write().map_err(|e| e.to_string())
}

pub fn signature(repo: &Repository) -> Result<Signature<'static>, String> {
    repo.signature()
        .or_else(|_| Signature::now("GitMore", "gitmore@localhost"))
        .map_err(|e| e.to_string())
}

/// 使用确认后的 message 创建提交（树取自当前 index）。
pub fn commit_index(repo: &Repository, message: &str) -> Result<(), String> {
    let mut index = repo.index().map_err(|e| e.to_string())?;
    if index.has_conflicts() {
        return Err("存在未解决冲突，禁止提交".into());
    }
    let tree_id = index.write_tree().map_err(|e| e.to_string())?;
    let tree = repo.find_tree(tree_id).map_err(|e| e.to_string())?;
    let head = repo.head().map_err(|e| e.to_string())?;
    let parent = head.peel_to_commit().map_err(|e| e.to_string())?;
    let sig = signature(repo)?;
    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[&parent])
        .map_err(|e| format!("提交失败: {}", e))?;
    index.write().map_err(|e| e.to_string())?;
    Ok(())
}

/// Push：非强制、不自动 Commit/Merge；detached HEAD 与冲突状态直接拒绝。
pub fn push(repo: &Repository, bridge: &AuthBridge<'_>, branch: &str) -> Result<(), String> {
    if repo.head_detached().unwrap_or(true) {
        return Err("detached HEAD 不允许 Push，请先选择目标分支".into());
    }
    if let Ok(index) = repo.index() {
        if index.has_conflicts() {
            return Err("存在未解决冲突，禁止 Push".into());
        }
    }
    let git_config = repo.config().map_err(|e| e.to_string())?;
    let auth = bridge.authenticator();
    let callbacks = bridge.callbacks(&auth, &git_config);
    let mut options = PushOptions::new();
    options.remote_callbacks(callbacks);
    let mut remote = bridge_remote(repo, bridge.remote_name)?;
    let refspec = format!("refs/heads/{}:refs/heads/{}", branch, branch);
    remote
        .push(&[refspec.as_str()], Some(&mut options))
        .map_err(|e| {
            if e.to_string()
                .to_ascii_lowercase()
                .contains("non-fast-forward")
                || e.to_string().contains("rejected")
            {
                "远端被拒绝（NonFastForward）：请先 Fetch 并分析差异，本工具不会强制推送".into()
            } else {
                format!("push 失败: {}", e)
            }
        })
}

/// 请求 UI 确认 commit message。
pub fn confirm_commit_message(
    id: &str,
    task_id: &str,
    proposed: String,
    changed_files: Vec<String>,
    from_ai: bool,
    event_tx: &Sender<WorkerEvent>,
    reply_rx: &Receiver<WorkerReply>,
) -> Option<String> {
    event_tx
        .send(WorkerEvent::CommitMessageRequired(CommitMessageRequest {
            repo_id: id.to_string(),
            proposed,
            changed_files,
            from_ai,
            sent_bytes: 0,
            endpoint: String::new(),
            redacted: false,
            task_id: task_id.to_string(),
        }))
        .ok()?;
    match reply_rx.recv() {
        Ok(WorkerReply::CommitMessage(CommitMessageResponse::Accept {
            message,
            task_id: replied,
        })) if replied == task_id => Some(message),
        _ => None,
    }
}

/// 恢复预览：逐仓库分类，只读，不 Clone、不覆盖。
pub fn preview_restore(config: &AppConfig) -> Vec<RestoreItem> {
    config
        .repos
        .iter()
        .map(|repo_cfg| {
            let path = config.repo_path(repo_cfg);
            let (category, detail) = classify_restore(config, repo_cfg, &path);
            RestoreItem {
                repo_id: repo_cfg.id.clone(),
                category,
                path: path.to_string_lossy().to_string(),
                detail,
            }
        })
        .collect()
}

fn classify_restore(
    config: &AppConfig,
    repo_cfg: &RepoConfig,
    path: &Path,
) -> (RestoreCategory, String) {
    if !repo_cfg.enabled {
        return (RestoreCategory::Disabled, "配置中已禁用".into());
    }
    if config::safe_subpath(&repo_cfg.subpath).is_err() {
        return (
            RestoreCategory::InvalidPath,
            "subpath 不安全或不可访问".into(),
        );
    }
    if !path.exists() {
        return (RestoreCategory::Missing, "目标目录不存在，可 Clone".into());
    }
    let repo = match Repository::open(path) {
        Ok(repo) => repo,
        Err(_) => {
            return (
                RestoreCategory::ExistingNonGitDirectory,
                "目录已存在且非空但不是 Git 仓库，停止：不覆盖、不删除".into(),
            )
        }
    };
    let remote_ok = repo
        .find_remote(&repo_cfg.remote_name)
        .ok()
        .and_then(|r| r.url().ok().map(str::to_string))
        .map(|url| {
            url == repo_cfg.remote_url
                || crate::config::extract_domain(&url)
                    == crate::config::extract_domain(&repo_cfg.remote_url)
        })
        .unwrap_or(false);
    if !remote_ok {
        return (
            RestoreCategory::ExistingDifferentRemote,
            "仓库已存在但 remote 不匹配，停止：不自动改写 remote".into(),
        );
    }
    let check = safety::inspect(config, repo_cfg);
    let dirty = check
        .as_ref()
        .map(|p| p.dirty || p.has_conflicts || p.operation_state.is_busy())
        .unwrap_or(true);
    if dirty {
        return (
            RestoreCategory::ExistingDirty,
            "仓库已存在但有本地修改/冲突/进行中操作，停止：不自动 Pull".into(),
        );
    }
    (
        RestoreCategory::ExistingMatching,
        "仓库已存在且 remote 匹配，仅刷新状态".into(),
    )
}

/// 按预览结果恢复：只有 Missing 允许 Clone；其余分类只报告，不覆盖。
pub fn recover(
    config: &AppConfig,
    repo_cfg: &RepoConfig,
    bridge: &AuthBridge<'_>,
) -> Result<RestoreCategory, String> {
    let path = config.repo_path(repo_cfg);
    let (category, detail) = classify_restore(config, repo_cfg, &path);
    if !category.can_clone() {
        return Err(format!("{}：{}", category.label(), detail));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败: {}", parent.display(), e))?;
    }
    let git_config = git2::Config::open_default().map_err(|e| e.to_string())?;
    let auth = bridge.authenticator();
    let callbacks = bridge.callbacks(&auth, &git_config);
    let mut fetch_options = FetchOptions::new();
    fetch_options.remote_callbacks(callbacks);

    let mut builder = RepoBuilder::new();
    builder.branch(repo_cfg.branch());
    builder.fetch_options(fetch_options);
    builder
        .clone(&repo_cfg.remote_url, &path)
        .map_err(|e| format!("clone {} 失败: {}", repo_cfg.id, e))?;
    Ok(RestoreCategory::Missing)
}
