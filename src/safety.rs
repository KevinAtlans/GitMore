//! 写操作前的安全检查（Preflight）。
//! 核心原则：不确定就停止；不删除锁文件；不猜测用户意图。
//! 本模块只做只读检查，任何写操作都由调用方在检查通过后执行。

use crate::config;
use crate::models::{AppConfig, GitOperationState, RepoConfig};
use git2::{Repository, RepositoryState, StatusOptions};
use std::path::{Path, PathBuf};

/// 写操作前的仓库快照与检查结果。
#[derive(Debug, Clone)]
pub struct Preflight {
    pub path: PathBuf,
    pub is_repository: bool,
    pub operation_state: GitOperationState,
    /// 检测到的 Git 锁文件（相对 .git 目录）；存在即说明可能有其他 Git 进程。
    pub lock_files: Vec<String>,
    pub head_oid: Option<String>,
    pub is_detached: bool,
    pub dirty: bool,
    pub has_conflicts: bool,
    pub errors: Vec<String>,
}

impl Preflight {
    /// 是否允许执行新的写操作。
    #[allow(dead_code)] // 预留给需要区分只读/写操作的后续流程
    pub fn can_write(&self) -> bool {
        self.errors.is_empty()
            && self.is_repository
            && !self.operation_state.is_busy()
            && self.lock_files.is_empty()
            && !self.has_conflicts
    }

    /// 转成用户可读的阻止原因；调用方据此生成稳定错误码。
    pub fn block_reason(&self) -> Option<String> {
        if !self.errors.is_empty() {
            return Some(self.errors.join("；"));
        }
        if !self.is_repository {
            return Some("目标目录不是有效的 Git 仓库".into());
        }
        if self.operation_state.is_busy() {
            return Some(format!(
                "仓库处于{}状态，请先在外部工具中处理或选择继续该操作",
                self.operation_state.label()
            ));
        }
        if !self.lock_files.is_empty() {
            return Some(format!(
                "检测到 Git 锁文件 [{}]，可能有其他 Git 进程正在使用；本工具不会删除锁文件",
                self.lock_files.join(", ")
            ));
        }
        if self.has_conflicts {
            return Some("存在未解决的冲突，禁止执行新的写操作".into());
        }
        None
    }
}

/// 执行只读 Preflight：解析路径 -> 确认仓库 -> 操作状态 -> 锁文件 -> HEAD/Index/工作区。
pub fn inspect(config: &AppConfig, repo_cfg: &RepoConfig) -> Result<Preflight, String> {
    let path = config.repo_path(repo_cfg);
    let root = canonicalize_or_raw(Path::new(&config.root_path));
    let resolved = canonicalize_or_raw(&path);

    let mut result = Preflight {
        path: path.clone(),
        is_repository: false,
        operation_state: GitOperationState::Normal,
        lock_files: Vec::new(),
        head_oid: None,
        is_detached: false,
        dirty: false,
        has_conflicts: false,
        errors: Vec::new(),
    };

    // 规范化后必须仍在 root_path 内，防止符号链接把仓库指向外部目录。
    if !resolved.starts_with(&root) {
        result
            .errors
            .push("仓库路径越出 root_path（可能由符号链接导致）".into());
        return Ok(result);
    }
    if !path.exists() {
        result.errors.push("仓库目录不存在".into());
        return Ok(result);
    }

    let repo = match Repository::open(&path) {
        Ok(repo) => repo,
        Err(_) => return Ok(result),
    };
    result.is_repository = true;
    result.operation_state = map_state(repo.state());
    result.lock_files = detect_locks(&repo);

    match repo.head() {
        Ok(head) => {
            result.head_oid = head
                .target()
                .or_else(|| head.peel_to_commit().ok().map(|c| c.id()))
                .map(|oid| oid.to_string());
            result.is_detached = !head.is_branch();
        }
        Err(_) => result.is_detached = true, // 未出生或无 HEAD 分支
    }

    let mut options = StatusOptions::new();
    options.include_untracked(true).recurse_untracked_dirs(true);
    if let Ok(statuses) = repo.statuses(Some(&mut options)) {
        for entry in statuses.iter() {
            let s = entry.status();
            if s.contains(git2::Status::CONFLICTED) {
                result.has_conflicts = true;
            }
            if s.bits() != 0 && !s.contains(git2::Status::IGNORED) {
                result.dirty = true;
            }
        }
    }
    // index 中的未解决冲突是权威信号，优先于工作区文本判断。
    if let Ok(index) = repo.index() {
        if index.has_conflicts() {
            result.has_conflicts = true;
        }
    }
    Ok(result)
}

/// 将 libgit2 的 RepositoryState 映射为自有 DTO；未知变体统一降级。
pub fn map_state_public(state: RepositoryState) -> GitOperationState {
    map_state(state)
}

fn map_state(state: RepositoryState) -> GitOperationState {
    match state {
        RepositoryState::Clean => GitOperationState::Normal,
        RepositoryState::Merge => GitOperationState::MergeInProgress,
        RepositoryState::Rebase
        | RepositoryState::RebaseInteractive
        | RepositoryState::RebaseMerge => GitOperationState::RebaseInProgress,
        RepositoryState::CherryPick | RepositoryState::CherryPickSequence => {
            GitOperationState::CherryPickInProgress
        }
        RepositoryState::Revert | RepositoryState::RevertSequence => {
            GitOperationState::RevertInProgress
        }
        RepositoryState::Bisect => GitOperationState::BisectInProgress,
        _ => GitOperationState::UnknownOperation,
    }
}

/// 列举 .git 目录中的锁文件与进行中操作标记。只读，不删除。
fn detect_locks(repo: &Repository) -> Vec<String> {
    const MARKERS: &[&str] = &[
        "index.lock",
        "HEAD.lock",
        "MERGE_HEAD.lock",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "BISECT_LOG",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ];
    let mut found = Vec::new();
    let git_dir = repo.path();
    if let Ok(entries) = std::fs::read_dir(git_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if MARKERS.contains(&name.as_str()) || name.ends_with(".lock") {
                found.push(name);
            }
        }
    }
    found.sort();
    found
}

/// canonicalize 失败时退回原路径，避免把「路径尚不存在」误判为越界。
fn canonicalize_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| config::normalize_for_check(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_covers_known_states() {
        assert_eq!(map_state(RepositoryState::Clean), GitOperationState::Normal);
        assert_eq!(
            map_state(RepositoryState::Merge),
            GitOperationState::MergeInProgress
        );
        assert_eq!(
            map_state(RepositoryState::RebaseMerge),
            GitOperationState::RebaseInProgress
        );
    }
}

/// 暴露词法规范化给跨模块使用（保持单一实现）。
#[allow(dead_code)] // 预留给需要词法规范化的调用方
pub fn normalize_path(path: &Path) -> PathBuf {
    config::normalize_for_check(path)
}
