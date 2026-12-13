//! 三路文本合并、冲突标记解析与二进制检测。

use crate::models::ConflictBlock;
use threeway_merge::{MergeOptions, MergeStyle};

/// 判断内容是否为二进制：包含 `\0` 字节即视为二进制，不做文本合并。
pub fn is_binary(content: &[u8]) -> bool {
    content.contains(&0)
}

/// 三路合并一段文本。冲突数为 0 时返回合并结果；否则返回带标准冲突标记的文本。
pub fn merge_text(base: &str, ours: &str, theirs: &str) -> Result<(String, usize), String> {
    let mut options = MergeOptions::default();
    options.style = MergeStyle::Diff3;
    options.base_label = Some("base".into());
    options.ours_label = Some("ours".into());
    options.theirs_label = Some("theirs".into());
    let result = threeway_merge::merge_strings(base, ours, theirs, &options)
        .map_err(|e| format!("三路合并失败: {}", e))?;
    Ok((result.content, result.conflicts))
}

/// 解析 `<<<<<<< / ||||||| / ======= / >>>>>>>` 冲突标记。
/// 兼容 Diff3（含 base 段）与普通两方标记（无 base 段）。
pub fn parse_conflict_blocks(content: &str) -> Vec<ConflictBlock> {
    let mut blocks = Vec::new();
    let bytes = content.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let line_end = find_line_end(content, pos);
        let line = &content[pos..line_end];
        if is_marker(line, "<<<<<<<") {
            let start = pos;
            let after_start = line_end;
            let mut cursor = after_start;

            let mut ours = String::new();
            let mut base = String::new();
            let mut theirs = String::new();
            let mut section = 0u8; // 0=ours, 1=base, 2=theirs

            while cursor < bytes.len() {
                let end = find_line_end(content, cursor);
                let l = &content[cursor..end];
                if is_marker(l, "|||||||") {
                    section = 1;
                } else if is_marker(l, "=======") {
                    section = 2;
                } else if is_marker(l, ">>>>>>>") {
                    let block = ConflictBlock {
                        ours,
                        base,
                        theirs,
                        resolved: String::new(),
                        start,
                        end: end,
                    };
                    blocks.push(block);
                    cursor = end;
                    break;
                } else {
                    match section {
                        0 => ours.push_str(l),
                        1 => base.push_str(l),
                        _ => theirs.push_str(l),
                    }
                }
                cursor = end;
            }
            pos = cursor;
        } else {
            pos = line_end;
        }
    }
    // 默认选择 ours，避免用户直接确认时出现空内容。
    for block in &mut blocks {
        if block.resolved.is_empty() {
            block.resolved = block.ours.clone();
        }
    }
    blocks
}

/// 将逐块选择结果写回原始文本。
pub fn apply_resolutions(content: &str, blocks: &[ConflictBlock]) -> String {
    let mut out = content.to_string();
    // 逆序替换，避免前面的替换改变后面块的下标。
    for block in blocks.iter().rev() {
        let start = block.start.min(out.len());
        let end = block.end.min(out.len()).max(start);
        out.replace_range(start..end, &block.resolved);
    }
    out
}

fn find_line_end(s: &str, from: usize) -> usize {
    match s[from..].find('\n') {
        Some(off) => from + off + 1,
        None => s.len(),
    }
}

fn is_marker(line: &str, marker: &str) -> bool {
    let trimmed = line.trim_end_matches(['\n', '\r']);
    trimmed == marker || trimmed.starts_with(&format!("{} ", marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_diff3_conflict() {
        let text = "head\n<<<<<<< ours\nlocal\n||||||| base\norig\n=======\nremote\n>>>>>>> theirs\ntail\n";
        let blocks = parse_conflict_blocks(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].ours, "local\n");
        assert_eq!(blocks[0].base, "orig\n");
        assert_eq!(blocks[0].theirs, "remote\n");
        let mut b = blocks[0].clone();
        b.resolved = b.theirs.clone();
        let out = apply_resolutions(text, &[b]);
        assert_eq!(out, "head\nremote\ntail\n");
    }

    #[test]
    fn parses_plain_two_way_conflict() {
        let text = "<<<<<<< ours\nA\n=======\nB\n>>>>>>> theirs\n";
        let blocks = parse_conflict_blocks(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].ours, "A\n");
        assert_eq!(blocks[0].base, "");
        assert_eq!(blocks[0].theirs, "B\n");
    }

    #[test]
    fn detects_binary() {
        assert!(is_binary(b"abc\0def"));
        assert!(!is_binary(b"plain text"));
    }
}
