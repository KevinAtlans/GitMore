//! UI 线程 <-> 工作线程之间的消息协议。
//! 所有 git2 / 认证对象只存在于工作线程，跨线程只传这些纯数据消息。
//! 每个需要 UI 回复的请求都携带 task_id，响应必须原样回传以校验关联。

use crate::models::{
    AppConfig, AuthRequest, BatchSummary, CommitMessageRequest, ConflictData, OutcomeKind,
    Progress, RecoveryHint, RepoStatus, RestoreItem, SafeError,
};

/// 工作线程 -> UI：通知类事件（无需回复）。
#[derive(Debug)]
pub enum WorkerEvent {
    RepoStatus(RepoStatus),
    Progress(Progress),
    RepoResult {
        repo_id: String,
        kind: OutcomeKind,
        message: String,
        error: Option<SafeError>,
    },
    BatchFinished(BatchSummary),
    /// 脱敏后的可读日志，不含凭证 / diff / API Key。
    Log(String),
    /// 启动恢复检查发现的未完成任务（只读，不自动续做）。
    RecoveryHints(Vec<RecoveryHint>),
    /// Restore 预览结果（只读，不执行 Clone）。
    RestorePreview(Vec<RestoreItem>),
    /// 配置校验警告（如引用了不存在的 Profile）。
    ConfigWarnings(Vec<String>),

    // ---- 以下请求需要 UI 回复，工作线程会阻塞等待 ----
    AuthRequired(AuthRequest),
    ConflictRequired(ConflictData),
    CommitMessageRequired(CommitMessageRequest),
    /// AI 发送前确认：展示 endpoint / 模型 / 字节数 / 是否脱敏。
    AiSendRequired {
        repo_id: String,
        task_id: String,
        endpoint: String,
        model: String,
        bytes: usize,
        file_count: usize,
        redacted: bool,
    },
}

/// UI -> 工作线程：命令。命令处理必须幂等或明确拒绝重复。
#[derive(Debug, Clone)]
pub enum WorkerCommand {
    /// 仅本地状态刷新，不访问网络。
    Refresh,
    /// 显式 Fetch（访问网络，更新 remote-tracking refs）。
    Fetch(Vec<String>),
    /// Fast-forward only 拉取。
    Pull(Vec<String>),
    /// 显式 Merge（ff_only 分叉时由用户确认后发起）。
    Merge(Vec<String>),
    /// 普通非强制推送（不自动 Commit/Merge）。
    Push(Vec<String>),
    /// 独立提交工作流：只读取 staged，用户确认后才 Commit。
    Commit(Vec<String>),
    /// 生成 Restore 预览（只读）。
    PreviewRestore,
    /// 按预览结果恢复：只有 Missing 会 Clone。
    Recover(Vec<String>),
    /// 保存 AI API Key 到 keyring。
    SetAiKey(String),
    /// UI 编辑配置后立即生效。
    ReloadConfig(AppConfig),
    /// 取消所有排队任务（在安全检查点生效）。
    CancelAll,
}

/// UI -> 工作线程：对上述请求的回复。
#[derive(Debug, Clone)]
pub enum WorkerReply {
    Auth(AuthResponse),
    Conflict(ConflictResolution),
    CommitMessage(CommitMessageResponse),
    /// AI 发送确认：false 表示拒绝发送，回退模板。
    AiSend {
        task_id: String,
        allow: bool,
    },
}

#[derive(Debug, Clone)]
pub enum AuthResponse {
    Credentials {
        username: String,
        password: String,
        remember: bool,
        task_id: String,
    },
    Cancel {
        task_id: String,
    },
}

/// 冲突解决结果：
/// - Edited: 使用逐块选择/手动编辑后的完整文本写回并 add；
/// - Manual: 交给外部工具，保留 Git 冲突现场；
/// - Cancel: 用户取消，任务进入 NeedsRecovery。
#[derive(Debug, Clone)]
pub enum ConflictResolution {
    Edited { content: String, task_id: String },
    Manual { task_id: String },
    Cancel { task_id: String },
}

#[derive(Debug, Clone)]
pub enum CommitMessageResponse {
    Accept { message: String, task_id: String },
    Skip { task_id: String },
}
