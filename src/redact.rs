//! 敏感信息脱敏：AI diff 与操作日志共用同一套规则。
//! 注意：启发式规则无法覆盖全部秘密，UI 必须向用户明示该限制。

/// 把常见 API Key / Token / 密码 / 私钥片段替换为占位符。
pub fn redact_secrets(input: &str) -> String {
    const PLACEHOLDER: &str = "[REDACTED]";
    let mut out = String::with_capacity(input.len());
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut i = 0usize;

    // 长标记优先，避免 "api_key" 先于 "apikey" 之类的截断冲突。
    const MARKERS: &[&str] = &[
        "authorization",
        "private_key",
        "api_key",
        "github_pat_",
        "password",
        "passwd",
        "apikey",
        "bearer ",
        "ghp_",
        "sk-",
        "token",
    ];

    while i < bytes.len() {
        let mut matched = 0usize;
        for marker in MARKERS {
            if lower_bytes[i..].starts_with(marker.as_bytes()) {
                matched = marker.len();
                break;
            }
        }
        if matched > 0 {
            out.push_str(PLACEHOLDER);
            // 跳过秘密值直到行尾或 JSON 结构分隔符。
            while i < bytes.len()
                && bytes[i] != b'\n'
                && bytes[i] != b','
                && bytes[i] != b'}'
                && bytes[i] != b'"'
            {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_keys_and_tokens() {
        let text = "Authorization: Bearer sk-abcdef\npassword=hunter2\napi_key: ghp_xyz";
        let safe = redact_secrets(text);
        assert!(!safe.contains("sk-abcdef"));
        assert!(!safe.contains("hunter2"));
        assert!(!safe.contains("ghp_xyz"));
        assert!(safe.contains("[REDACTED]"));
    }

    #[test]
    fn leaves_normal_diff_untouched() {
        let diff = "@@ -1,2 +1,2 @@\n-fn old() {}\n+fn new() {}\n";
        assert_eq!(redact_secrets(diff), diff);
    }
}
