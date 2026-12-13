//! 操作日志（Operation Journal）：结构化 JSONL，原子追加，版本化。
//! 安全约束：只记录 ID / 阶段 / 状态 / 脱敏摘要；禁止写入凭证、API Key、
//! Authorization、完整私有 diff 或带查询参数的远程 URL。

use crate::models::RecoveryHint;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// 日志结构版本，便于未来迁移。
pub const JOURNAL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub version: u32,
    pub operation_id: String,
    pub task_id: String,
    pub batch_id: Option<String>,
    pub repo_id: Option<String>,
    /// 操作名与阶段都使用稳定枚举字符串，不含仓库私有数据。
    pub operation: String,
    pub stage: String,
    /// queued / running / waiting / succeeded / failed / cancelled / needs_recovery。
    pub state: String,
    pub started_at: i64,
    pub updated_at: i64,
    pub before_head: Option<String>,
    pub after_head: Option<String>,
    pub error_code: Option<String>,
    /// 已经脱敏且限制长度的用户可读摘要。
    pub error_message: Option<String>,
}

impl JournalEntry {
    pub fn new(
        operation_id: String,
        task_id: String,
        repo_id: Option<String>,
        operation: &str,
        stage: &str,
    ) -> Self {
        let now = now_secs();
        Self {
            version: JOURNAL_VERSION,
            operation_id,
            task_id,
            batch_id: None,
            repo_id,
            operation: operation.into(),
            stage: stage.into(),
            state: "running".into(),
            started_at: now,
            updated_at: now,
            before_head: None,
            after_head: None,
            error_code: None,
            error_message: None,
        }
    }
}

/// Journal 只追加，不重写历史：每条记录是一行 JSON。
pub struct Journal {
    path: PathBuf,
}

impl Journal {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[allow(dead_code)] // 供 UI 展示日志位置的后续入口
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 追加一条记录。单行写入 + flush + sync，尽量降低中断导致的半行风险。
    pub fn append(&self, entry: &JournalEntry) -> Result<(), String> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("打开操作日志失败: {}", e))?;
        // 脱敏必须在字段值上做，再序列化：直接对 JSON 文本做字符级替换
        // 会破坏引号/转义结构，导致整个条目无法反序列化。
        let mut safe_entry = entry.clone();
        if let Some(msg) = safe_entry.error_message.as_ref() {
            safe_entry.error_message = Some(redact(msg));
        }
        let line =
            serde_json::to_string(&safe_entry).map_err(|e| format!("序列化日志失败: {}", e))?;
        writeln!(file, "{}", line).map_err(|e| format!("写入操作日志失败: {}", e))?;
        file.flush()
            .map_err(|e| format!("刷新操作日志失败: {}", e))?;
        file.sync_data()
            .map_err(|e| format!("同步操作日志失败: {}", e))?;
        Ok(())
    }

    /// 启动时扫描未完成记录：只读检查，不自动执行任何 abort / reset / clean。
    pub fn pending(&self) -> Vec<RecoveryHint> {
        let Ok(file) = File::open(&self.path) else {
            return Vec::new();
        };
        let mut latest: std::collections::BTreeMap<String, JournalEntry> =
            std::collections::BTreeMap::new();
        for line in BufReader::new(file).lines().flatten() {
            let Ok(entry) = serde_json::from_str::<JournalEntry>(&line) else {
                continue;
            };
            if entry.version != JOURNAL_VERSION {
                continue;
            }
            // 同一 operation_id 以最后一条为准。
            latest.insert(entry.operation_id.clone(), entry);
        }

        let mut hints = Vec::new();
        for entry in latest.into_values() {
            let unresolved = matches!(
                entry.state.as_str(),
                "queued" | "running" | "waiting" | "needs_recovery"
            );
            if !unresolved {
                continue;
            }
            hints.push(RecoveryHint {
                repo_id: entry.repo_id.unwrap_or_default(),
                operation: entry.operation,
                state: entry.state,
                hint: format!(
                    "任务 {} 上次在「{}」阶段中断（{}）。请检查仓库当前状态后选择继续或取消，本工具不会自动 abort/reset。",
                    short_id(&entry.task_id),
                    entry.stage,
                    entry
                        .error_message
                        .unwrap_or_else(|| "无错误摘要".into())
                ),
            });
        }
        hints.sort_by(|a, b| a.repo_id.cmp(&b.repo_id));
        hints
    }
}

/// 脱敏：把疑似 token / key / password 片段替换为占位符。
/// 注意：正则无法覆盖全部秘密，UI 必须明示该限制。
pub fn redact(input: &str) -> String {
    const PLACEHOLDER: &str = "[REDACTED]";
    let mut out = String::with_capacity(input.len());
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let mut matched = 0usize;
        for marker in [
            "authorization",
            "bearer ",
            "password",
            "passwd",
            "api_key",
            "apikey",
            "private_key",
            "ghp_",
            "github_pat_",
            "sk-",
        ] {
            if lower_bytes[i..].starts_with(marker.as_bytes()) {
                matched = marker.len();
                break;
            }
        }
        if matched > 0 {
            out.push_str(PLACEHOLDER);
            // 跳过到行尾或 JSON 分隔符，避免残留紧随其后的秘密值。
            while i < bytes.len() && bytes[i] != b',' && bytes[i] != b'\n' && bytes[i] != b'}' {
                i += 1;
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn short_id(id: &str) -> &str {
    if id.len() > 8 {
        &id[..8]
    } else {
        id
    }
}

/// 生成稳定但无需外部依赖的操作 ID：时间戳 + 进程内自增计数。
pub fn next_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("op-{}-{}", now_secs(), SEQ.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secrets() {
        // redact 作用于纯文本错误摘要，而非序列化后的 JSON 文本。
        let line = "authorization=Bearer sk-abcdef, password=hunter2}";
        let safe = redact(line);
        assert!(!safe.contains("sk-abcdef"));
        assert!(!safe.contains("hunter2"));
        assert!(safe.contains("[REDACTED]"));
    }

    #[test]
    fn journal_pending_is_empty_for_missing_file() {
        let j = Journal::new(PathBuf::from("/nonexistent/gitmore-journal-test.jsonl"));
        assert!(j.pending().is_empty());
    }
}
