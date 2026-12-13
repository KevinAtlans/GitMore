//! 中文字体注入。
//!
//! egui 内置字体只覆盖拉丁字母、少量符号和 emoji，任何汉字都会退化成方框（tofu），
//! 界面文字全废。
//!
//! 方案：**编译期内置** PingFang SC Regular（`assets/fonts/PingFang-Regular.ttf`，约
//! 10.5MB），与程序同在一个 exe 里，分发时不要求目标机器装有中文字体；只有内置数据
//! 不可用时才回退到系统字体目录。比例字体用内置字体整体替换（中英字形度量统一，不会
//! 出现中文字形借用另一套度量导致的上下错位），等宽字体只挂回退（保住 diff / 日志的
//! 拉丁对齐）。
//!
//! 代价：exe 增加约 10MB，且 sfnt 是已压缩的字形数据，zip 也压不动多少。
//! 许可提醒：PingFang 是苹果的系统字体，对外分发前请自行确认授权；内部使用无碍。

use egui::{FontData, FontDefinitions, FontFamily};
use std::path::PathBuf;
use std::sync::Arc;

/// 注入后中文字体在 `FontDefinitions::font_data` 里的键名。
const FONT_KEY: &str = "cjk";

/// 编译期内置字体。`include_bytes!` 把文件嵌进只读数据段，运行时零拷贝
/// （`FontData::from_static` 走 `Cow::Borrowed`），不会复制这 10MB。
static EMBEDDED_FONT: &[u8] = include_bytes!("../assets/fonts/PingFang-Regular.ttf");

/// 取第一款存在、非空且头部像字体文件的候选内容。候选顺序即优先级。
///
/// 必须校验头部：epaint 解析失败会直接 `panic!`（见 `ab_glyph_font_from_font_data`），
/// 一个改名的非字体文件就能让程序启动即崩，比显示方框更糟。
fn pick_font(candidates: &[PathBuf]) -> Option<Vec<u8>> {
    for path in candidates {
        match std::fs::read(path) {
            Ok(bytes) if looks_like_font(&bytes) => return Some(bytes),
            // 文件缺失、无读权限、空文件或不是字体：都当作不可用，继续试下一个。
            _ => continue,
        }
    }
    None
}

/// 只看 sfnt 魔数，够挡掉“改名的非字体文件”，不做完整解析。
fn looks_like_font(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    match &bytes[..4] {
        // TrueType / OpenType(CFF) / Apple true / 字体集合(ttc) / Type1
        [0x00, 0x01, 0x00, 0x00]
        | [b'O', b'T', b'T', b'O']
        | [b't', b'r', b'u', b'e']
        | [b't', b't', b'c', b'f']
        | [b't', b'y', b'p', b'1'] => true,
        _ => false,
    }
}

/// 系统字体候选，按优先级排列。
#[cfg(target_os = "windows")]
fn candidates() -> Vec<PathBuf> {
    // Windows 可能不在 C:，用 %SystemRoot% 定位字体目录。
    let windir = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let fonts = windir.join("Fonts");
    // 雅黑字形最正（.ttc 集合，第 0 个 face 即常规体），其后依次是等线、黑体、宋体。
    ["msyh.ttc", "Deng.ttf", "simhei.ttf", "simsun.ttc"]
        .iter()
        .map(|name| fonts.join(name))
        .collect()
}

#[cfg(target_os = "macos")]
fn candidates() -> Vec<PathBuf> {
    [
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        "/Library/Fonts/Arial Unicode.ttf",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn candidates() -> Vec<PathBuf> {
    [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

/// 选定要注入的字体数据：内置优先，内置不可用才回退系统字体。
fn font_data() -> Option<FontData> {
    // 对内置数据走同一个魔数校验：仓库里的文件万一被换成占位内容，
    // 宁可退回系统字体，也不要让 epaint 在首帧解析时 panic。
    if looks_like_font(EMBEDDED_FONT) {
        return Some(FontData::from_static(EMBEDDED_FONT));
    }
    pick_font(&candidates()).map(FontData::from_owned)
}

/// 把中文字体装进比例字体（首选）与等宽字体（回退）。返回是否成功注入。
///
/// 必须在首帧绘制之前调用（`eframe::App` 创建上下文里最合适），否则已排版的
/// 文本仍按旧字体字形缓存渲染。
pub fn install_cjk(ctx: &egui::Context) -> bool {
    let Some(data) = font_data() else {
        eprintln!("[font] 内置字体不可用且未找到系统中文字体，界面中文将显示为方框");
        return false;
    };

    let mut defs = FontDefinitions::default();
    // from_static / from_owned 已把 index 置 0：.ttf 只有 0 号 face，.ttc 取第一个。
    defs.font_data.insert(FONT_KEY.to_owned(), Arc::new(data));

    // 比例字体放在最前面：整个界面统一用内置字体，中英文字形高度一致。
    defs.families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, FONT_KEY.to_owned());
    // 等宽字体只做回退：diff / 日志的对齐靠拉丁等宽字体维持，中文字符才落到这里。
    defs.families
        .entry(FontFamily::Monospace)
        .or_default()
        .push(FONT_KEY.to_owned());

    ctx.set_fonts(defs);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_font_returns_none_when_no_file_exists() {
        let ghost = std::env::temp_dir().join("gmm-no-such-font-file.ttf");
        assert!(pick_font(&[ghost]).is_none());
        assert!(pick_font(&[]).is_none());
    }

    #[test]
    fn pick_font_skips_missing_and_takes_first_existing() {
        let dir = std::env::temp_dir().join(format!("gmm-font-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let missing = dir.join("a-missing.ttf");
        let present = dir.join("b-present.ttf");
        // 带 TrueType 魔数的占位内容，只想验证“取第一个可用项”的选取顺序。
        std::fs::write(&present, b"\x00\x01\x00\x00stub-bytes").expect("write temp font");

        let picked = pick_font(&[missing, present]).expect("second candidate exists");
        assert_eq!(picked, b"\x00\x01\x00\x00stub-bytes");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pick_font_rejects_file_without_font_header() {
        // 非字体内容必须被跳过：交给它会让 epaint 在首帧解析时 panic。
        let dir = std::env::temp_dir().join(format!("gmm-font-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let bogus = dir.join("not-a-font.ttf");
        std::fs::write(&bogus, b"plain text, definitely not a font").expect("write temp file");
        assert!(pick_font(&[bogus]).is_none());
        assert!(!looks_like_font(b""));
        assert!(!looks_like_font(b"\x00\x01\x00\x00"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidate_list_is_not_empty() {
        assert!(!candidates().is_empty());
    }

    /// 内置字体必须是合法 sfnt 且真的带汉字，否则等于没修。
    #[test]
    fn embedded_font_is_valid_sfnt() {
        assert!(looks_like_font(EMBEDDED_FONT), "内置字体不是合法的 sfnt 文件");
        // 10MB 级的字形数据，远大于魔数长度，顺手挡一下被截断的可能。
        assert!(EMBEDDED_FONT.len() > 1_000_000, "内置字体文件像是被截断了");
    }

    /// 系统字体只作兜底，但兜底路径也必须是可用的。
    #[cfg(target_os = "windows")]
    #[test]
    fn system_cjk_font_is_available() {
        let picked = pick_font(&candidates());
        assert!(picked.is_some(), "no CJK font found under %SystemRoot%\\Fonts");
    }

    /// 端到端验证：注入前汉字无字形，注入后汉字有字形。
    /// 用无窗口的 egui 上下文跑一帧，字体解析与排版照常发生，无需真实窗口。
    #[test]
    fn install_adds_chinese_glyph_coverage() {
        let ctx = egui::Context::default();
        // 字体要在第一帧之后才可访问（Context::fonts 依赖 run 初始化）。
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let font_id = egui::FontId::proportional(16.0);
        assert!(
            !ctx.fonts(|f| f.has_glyphs(&font_id, "中文仓库")),
            "egui 默认字体竟然含汉字字形，本测试前提失效"
        );

        assert!(install_cjk(&ctx), "内置字体不可用");

        let _ = ctx.run(egui::RawInput::default(), |_| {});
        assert!(
            ctx.fonts(|f| f.has_glyphs(&font_id, "中文仓库")),
            "字体已注入但汉字仍缺字形"
        );
    }
}
