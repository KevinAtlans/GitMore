//! AI commit message：OpenAI 兼容接口，可关闭、发送前确认、脱敏、超时降级。
//! 安全约束：只处理 staged diff；不自动提交、不自动推送；日志不含 diff / Key / Authorization。

use crate::config;
use crate::credentials::load_ai_key;
use crate::models::AiConfig;
use crate::redact::redact_secrets;
use std::time::Duration;

/// 发送请求的可审计元信息（供 UI 在发送前展示）。
#[derive(Debug, Clone)]
pub struct SendPreview {
    pub endpoint: String,
    pub model: String,
    pub bytes: usize,
    pub file_count: usize,
    pub redacted: bool,
}

/// 第一步：校验配置、脱敏 diff、统计发送范围。不发起网络请求。
pub fn prepare<'a>(
    diff: &'a str,
    changed: &[String],
    config: &AiConfig,
) -> Option<(String, SendPreview)> {
    if !config.enabled {
        return None;
    }
    if config.endpoint.trim().is_empty() || config.model.trim().is_empty() {
        return None;
    }
    // 二次校验 endpoint，防止内存中的配置被绕过 UI 修改。
    if !config::validate_ai_endpoint_for_use(&config.endpoint) {
        return None;
    }

    let truncated = truncate_utf8(diff, config.max_diff_bytes);
    let (safe, changed_count) = if config.redact_secrets {
        (redact_secrets(truncated), count_redactions(truncated))
    } else {
        (truncated.to_string(), 0)
    };

    let bytes = safe.len();
    Some((
        safe,
        SendPreview {
            endpoint: config.endpoint.clone(),
            model: config.model.clone(),
            bytes,
            file_count: changed.len(),
            redacted: changed_count > 0,
        },
    ))
}

/// 第二步：实际发起请求（仅在用户确认后由 worker 调用）。
pub fn send(safe_diff: &str, config: &AiConfig) -> Option<String> {
    let api_key = load_ai_key()?;
    let body = serde_json::json!({
        "model": config.model,
        "messages": [
            {
                "role": "system",
                "content": "You are a git expert. Generate ONE Conventional Commits style commit message for the given diff. Reply only with the message, no explanation, no markdown."
            },
            { "role": "user", "content": safe_diff }
        ],
        "temperature": 0.2,
        "max_tokens": 120,
    });
    // 连接与总超时共用 8 秒；不在日志中记录 Authorization 或响应体。
    let resp = ureq::post(&config.endpoint)
        .set("Authorization", &format!("Bearer {}", api_key))
        .set("Content-Type", "application/json")
        .timeout(Duration::from_secs(8))
        .send_json(body)
        .ok()?;
    let value: serde_json::Value = resp.into_json().ok()?;
    value["choices"][0]["message"]["content"]
        .as_str()
        .map(|s| sanitize_message(s))
        .filter(|s| !s.is_empty())
}

/// 清洗输出：去 Markdown fence、去多余解释、限制标题长度、校验 Conventional 基本格式。
pub fn sanitize_message(raw: &str) -> String {
    let mut first = String::new();
    for line in raw.lines() {
        let trimmed = line.trim().trim_matches('`');
        if trimmed.starts_with("```") || trimmed.is_empty() {
            continue;
        }
        first = trimmed.to_string();
        break;
    }
    if first.chars().count() > 120 {
        first = first.chars().take(120).collect();
    }
    // Conventional Commit 基本格式校验；不符合时回退模板由调用方处理。
    let valid = first
        .split_once(": ")
        .map(|(head, _)| {
            !head.is_empty()
                && head
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_alphabetic())
        })
        .unwrap_or(false);
    if valid {
        first
    } else {
        String::new()
    }
}

/// 模板降级：只根据文件数量/路径生成保守信息，不虚构功能类型。
pub fn fallback_message(changed: &[String]) -> String {
    if changed.is_empty() {
        return "chore: update files".to_string();
    }
    if changed.len() == 1 {
        return format!("chore: modify {}", changed[0]);
    }
    let dir = changed
        .iter()
        .filter_map(|p| p.split('/').next())
        .fold(
            std::collections::HashMap::<&str, usize>::new(),
            |mut m, d| {
                *m.entry(d).or_insert(0) += 1;
                m
            },
        )
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(d, _)| d.to_string());
    match dir {
        Some(d) if !d.is_empty() => format!("chore: modify {}/...", d),
        _ => format!("chore: update {} files", changed.len()),
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn count_redactions(s: &str) -> usize {
    // 脱敏次数只用于提示，不精确统计也可接受；按占位符上界估计。
    s.matches("sk-").count()
        + s.to_ascii_lowercase().matches("password").count()
        + s.to_ascii_lowercase().matches("token").count()
}

/// 日志化 AI 结果：只记录是否降级与耗时，不记录 diff 内容。
pub fn log_ai_result(repo_id: &str, from_ai: bool) -> String {
    format!(
        "AI commit message: repo={} source={}",
        repo_id,
        if from_ai { "ai" } else { "template" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_covers_paths() {
        assert_eq!(fallback_message(&[]), "chore: update files");
        assert_eq!(
            fallback_message(&["src/a.rs".into()]),
            "chore: modify src/a.rs"
        );
        assert_eq!(
            fallback_message(&["src/a.rs".into(), "src/b.rs".into()]),
            "chore: modify src/..."
        );
    }

    #[test]
    fn truncate_respects_utf8_boundaries() {
        let s = "你好世界".repeat(10);
        let t = truncate_utf8(&s, 10);
        assert!(t.len() <= 10);
        assert!(std::str::from_utf8(t.as_bytes()).is_ok());
    }

    #[test]
    fn sanitize_strips_fences_and_checks_format() {
        assert_eq!(sanitize_message("```\nfeat: add api\n```"), "feat: add api");
        assert_eq!(sanitize_message("just words"), "");
    }
}
