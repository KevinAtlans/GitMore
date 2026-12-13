//! 数据模型：配置契约、运行时状态快照、跨线程 DTO。
//! 所有类型都在 UI / 工作线程之间传递，必须满足 Send。
//! V2 契约在 V1 基础上扩展；V1 配置通过 serde alias 平滑迁移。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// 当前支持的配置文件版本。未知版本必须拒绝加载，不得静默覆盖。
pub const CONFIG_VERSION: u32 = 2;

/// 应用配置（对应 config.toml）。密码、PAT、私钥、API Key 均不在此结构中。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// 配置结构版本；缺省视为 V1，读取后由校验层给出迁移提示。
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    /// 所有仓库的根目录，换电脑时只需修改这一行。
    pub root_path: String,
    /// 定时本地状态刷新间隔（秒）；0 表示关闭。定时刷新绝不访问网络。
    #[serde(default = "default_refresh_seconds")]
    pub status_refresh_seconds: u64,
    #[serde(default)]
    pub repos: Vec<RepoConfig>,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub git: GitConfig,
    #[serde(default)]
    pub ai: AiConfig,
    /// 界面偏好。放在配置文件里而不是单独的状态文件，换电脑带一份配置就够。
    #[serde(default)]
    pub ui: UiConfig,
}

fn default_config_version() -> u32 {
    1
}

fn default_refresh_seconds() -> u64 {
    60
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            root_path: default_root_path(),
            status_refresh_seconds: default_refresh_seconds(),
            repos: Vec::new(),
            auth: AuthConfig::default(),
            git: GitConfig::default(),
            ai: AiConfig::default(),
            ui: UiConfig::default(),
        }
    }
}

impl AppConfig {
    /// 计算仓库路径。此处只做拼接；路径安全性由 `config::validate` 与
    /// `safety::preflight` 双重把关，避免 UI 直接拿到越界路径。
    ///
    /// `local_path`（绝对路径）优先：它的安全边界由 validate 断言「必须是绝对路径」，
    /// 不再受 root_path 约束，因此不受 subpath 穿越规则限制。
    pub fn repo_path(&self, repo: &RepoConfig) -> PathBuf {
        match repo.local_path.as_deref() {
            Some(abs) if !abs.trim().is_empty() => PathBuf::from(abs),
            _ => PathBuf::from(&self.root_path).join(&repo.subpath),
        }
    }

    pub fn find_repo(&self, id: &str) -> Option<&RepoConfig> {
        self.repos.iter().find(|r| r.id == id)
    }

    /// 按 profile_id 查找认证配置。
    pub fn find_profile(&self, id: &str) -> Option<&AuthProfile> {
        self.auth.profiles.iter().find(|p| p.id == id)
    }
}

fn default_root_path() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into())
}

/// 单个仓库声明。V1 的 `remote` / `branch` 字段通过 alias 兼容。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoConfig {
    /// 稳定唯一 ID，禁止用数组下标。
    pub id: String,
    #[serde(default, alias = "remote")]
    pub remote_url: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// 相对 root_path 的安全子路径；禁止绝对路径与 `..` 穿越。
    /// 与 `local_path` 二选一：填了 `local_path` 时本字段可为空。
    pub subpath: String,
    /// 本地目录的绝对路径（可选）。存在时优先于 root_path + subpath，
    /// 用于「不同内容放在不同盘/不同父目录」的场景；目录不存在时由
    /// `config::ensure_repo_dir` 创建。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default, alias = "branch")]
    pub default_branch: Option<String>,
    #[serde(default = "default_remote_name")]
    pub remote_name: String,
    #[serde(default)]
    pub auth_profile_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_remote_name() -> String {
    "origin".into()
}
fn default_enabled() -> bool {
    true
}

impl Default for RepoConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            remote_url: String::new(),
            display_name: None,
            subpath: String::new(),
            local_path: None,
            default_branch: None,
            remote_name: default_remote_name(),
            auth_profile_id: None,
            tags: Vec::new(),
            enabled: true,
        }
    }
}

impl RepoConfig {
    /// 默认分支偏好；未配置时给出通用默认值，不代表远程 HEAD 一定如此。
    pub fn branch(&self) -> &str {
        self.default_branch.as_deref().unwrap_or("main")
    }

    pub fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.id)
    }
}

/// 名称 → 稳定 id。保留 Unicode 字母（中文仓库名可用），其余压缩成单个 `-`。
///
/// 放在 models 而不是 UI：手工新增仓库与根目录扫描导入都要生成 id，
/// 两处各写一份必然出现「同一个目录扫两次得到不同 id」。
pub fn slug_id(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if ch.is_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "repo".into()
    } else {
        trimmed
    }
}

/// id 在同一份配置里必须唯一：重复会让状态映射与日志张冠李戴。
pub fn unique_id(base: &str, repos: &[RepoConfig]) -> String {
    if !repos.iter().any(|r| r.id == base) {
        return base.to_string();
    }
    for n in 2..=999 {
        let candidate = format!("{}-{}", base, n);
        if !repos.iter().any(|r| r.id == candidate) {
            return candidate;
        }
    }
    format!("{}-{}", base, repos.len() + 1)
}

/// Git 全局策略。V2 默认 ff_only；危险开关默认关闭且不被 UI 暴露。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitConfig {
    #[serde(default = "default_pull_strategy")]
    pub default_pull_strategy: String,
    #[serde(default)]
    pub fetch_prune: bool,
    #[serde(default)]
    pub auto_stash: bool,
    #[serde(default)]
    pub allow_force_push: bool,
    #[serde(default = "default_timeout")]
    pub operation_timeout_seconds: u64,
}

fn default_pull_strategy() -> String {
    "ff_only".into()
}
fn default_timeout() -> u64 {
    300
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            default_pull_strategy: default_pull_strategy(),
            fetch_prune: false,
            auto_stash: false,
            allow_force_push: false,
            operation_timeout_seconds: default_timeout(),
        }
    }
}

/// 认证配置：V1 的域名->用户名映射保留，V2 增加多账号 Profile。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthConfig {
    #[serde(default)]
    pub domains: BTreeMap<String, String>,
    #[serde(default)]
    pub profiles: Vec<AuthProfile>,
}

/// 同一 host 可有多个 Profile；凭证键包含 profile_id，避免串号。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthProfile {
    pub id: String,
    pub host: String,
    /// "ssh" 或 "https"，小写。
    pub protocol: String,
    #[serde(default)]
    pub username: Option<String>,
    /// ssh_agent / ssh_key / pat / username_password / credential_helper。
    pub credential_kind: String,
    /// 仅存路径，私钥内容永不写入配置。
    #[serde(default)]
    pub public_key_path: Option<String>,
}

/// AI commit message 配置。endpoint / model 可明文，Key 存 keyring。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfig {
    /// AI 为可选辅助功能，默认关闭。
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_endpoint")]
    pub endpoint: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_max_diff_bytes")]
    pub max_diff_bytes: usize,
    /// 发送 diff 前必须经用户确认；V2 不允许静默发送。
    #[serde(default = "default_true")]
    pub require_send_confirmation: bool,
    /// 对疑似凭证脱敏；脱敏不保证覆盖全部秘密，UI 需提示。
    #[serde(default = "default_true")]
    pub redact_secrets: bool,
}

fn default_true() -> bool {
    true
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: default_endpoint(),
            model: default_model(),
            max_diff_bytes: default_max_diff_bytes(),
            require_send_confirmation: true,
            redact_secrets: true,
        }
    }
}

fn default_endpoint() -> String {
    "https://api.openai.com/v1/chat/completions".into()
}
fn default_model() -> String {
    "gpt-4o-mini".into()
}
fn default_max_diff_bytes() -> usize {
    8192
}

/// 界面偏好。与业务配置分开成表，避免混在仓库段里难读。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    /// 外观："dark"（默认）或 "light"。无法识别的值按 dark 处理并给一条警告。
    #[serde(default = "default_theme")]
    pub theme: String,
}

fn default_theme() -> String {
    "dark".into()
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: default_theme(),
        }
    }
}

/// Git 进行中的操作状态。启动时依据 Git 元数据识别，不猜测。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitOperationState {
    #[default]
    Normal,
    MergeInProgress,
    RebaseInProgress,
    CherryPickInProgress,
    RevertInProgress,
    BisectInProgress,
    UnknownOperation,
}

impl GitOperationState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "正常",
            Self::MergeInProgress => "合并中",
            Self::RebaseInProgress => "变基中",
            Self::CherryPickInProgress => "Cherry-pick 中",
            Self::RevertInProgress => "回滚中",
            Self::BisectInProgress => "二分中",
            Self::UnknownOperation => "未知 Git 操作",
        }
    }

    /// 除当前任务显式继续该操作外，进行中的操作必须阻止新写操作。
    pub fn is_busy(self) -> bool {
        self != Self::Normal
    }
}

/// 工作线程采集的仓库状态快照（发往 UI）。
/// ahead / behind 为 None 表示未知（无 upstream 或未计算），绝不能显示为 0。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoStatus {
    pub id: String,
    pub exists: bool,
    pub is_git_repository: bool,
    pub branch: String,
    pub head_oid: Option<String>,
    pub is_detached_head: bool,
    pub upstream: Option<String>,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    /// 本地 remote-tracking 是否已通过 Fetch 更新过。
    pub remote_fresh: bool,
    pub staged: u32,
    pub modified: u32,
    pub untracked: u32,
    pub deleted: u32,
    pub conflicted: u32,
    /// 兼容汇总数：staged/modified/untracked/deleted/conflicted 之和。
    pub changes: u32,
    pub is_dirty: bool,
    pub operation_state: GitOperationState,
    /// Unix 秒；None 表示本会话尚未 Fetch。
    pub last_fetch_at: Option<i64>,
    /// 最近一次操作的可读结果。
    pub note: String,
}

/// 单个仓库操作的结果类别。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutcomeKind {
    Success,
    Failure,
    Cancelled,
    Conflict,
    Skipped,
    NeedsRecovery,
}

/// 稳定错误码 + 用户可读摘要，禁止携带凭证与完整 diff。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeError {
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
}

impl SafeError {
    pub fn new(code: &'static str, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code,
            message: message.into(),
            retryable,
        }
    }
}

/// 认证请求（工作线程 -> UI）。
#[derive(Debug, Clone)]
pub struct AuthRequest {
    pub repo_id: String,
    pub url: String,
    pub domain: String,
    pub default_username: String,
    /// 认证挑战绑定 task_id，防止旧响应应用到新任务。
    pub task_id: String,
}

/// 冲突编辑器所需的完整数据（工作线程 -> UI）。
#[derive(Debug, Clone)]
pub struct ConflictData {
    pub repo_id: String,
    pub file_path: String,
    /// 原始带冲突标记的完整文本，用于手动编辑。
    pub raw: String,
    pub blocks: Vec<ConflictBlock>,
    /// 二进制/符号链接/子模块等无法安全文本编辑的场景。
    pub external_only: bool,
    pub reason: String,
    pub task_id: String,
}

/// 一个冲突块：本地 / 远程 / 共同祖先文本。
#[derive(Debug, Clone, Default)]
pub struct ConflictBlock {
    pub ours: String,
    pub theirs: String,
    pub base: String,
    /// UI 中当前选择的合并结果，默认先放 ours。
    pub resolved: String,
    /// 冲突标记区域在原始文本中的字节范围，用于回写。
    pub start: usize,
    pub end: usize,
}

/// AI commit message 确认请求（工作线程 -> UI）。
#[derive(Debug, Clone)]
pub struct CommitMessageRequest {
    pub repo_id: String,
    pub proposed: String,
    pub changed_files: Vec<String>,
    /// message 的来源，便于 UI 标注「AI 生成」或「模板降级」。
    pub from_ai: bool,
    /// 发送范围与字节数，供用户在发送前判断。
    pub sent_bytes: usize,
    pub endpoint: String,
    pub redacted: bool,
    pub task_id: String,
}

/// 整体进度（工作线程 -> UI）。
#[derive(Debug, Clone)]
pub struct Progress {
    pub repo_id: String,
    pub stage: String,
    pub done: usize,
    pub total: usize,
}

/// 批次汇总（工作线程 -> UI）。
#[derive(Debug, Clone, Default)]
pub struct BatchSummary {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub conflicted: usize,
    pub cancelled: usize,
    pub skipped: usize,
}

/// Restore 预览分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreCategory {
    Missing,
    ExistingMatching,
    ExistingDifferentRemote,
    ExistingNonGitDirectory,
    ExistingDirty,
    InvalidPath,
    Disabled,
}

impl RestoreCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "缺失（可 Clone）",
            Self::ExistingMatching => "已存在且匹配",
            Self::ExistingDifferentRemote => "Remote 不匹配",
            Self::ExistingNonGitDirectory => "非 Git 目录",
            Self::ExistingDirty => "有本地修改",
            Self::InvalidPath => "路径无效",
            Self::Disabled => "已禁用",
        }
    }

    /// 只有 Missing 允许 Clone；其余分类一律不覆盖、不改写。
    pub fn can_clone(self) -> bool {
        self == Self::Missing
    }
}

/// 单个仓库的恢复预览条目。
#[derive(Debug, Clone)]
pub struct RestoreItem {
    pub repo_id: String,
    pub category: RestoreCategory,
    pub path: String,
    pub detail: String,
}

/// 启动恢复检查发现的未完成任务。
#[derive(Debug, Clone)]
pub struct RecoveryHint {
    pub repo_id: String,
    pub operation: String,
    pub state: String,
    pub hint: String,
}
