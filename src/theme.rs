//! 主题：炭黑配色（GitHub Dark 家族）+ 全局 Style 统一。
//!
//! 所有颜色集中在这里，界面代码只引用语义常量，避免再出现散落的
//! `Color32::YELLOW` 之类字面色。语义色以「需要用户做什么」为准，
//! 一个含义只对应一个颜色：绿=已同步、琥珀=有差异、红=需处理、紫=被阻塞。

use egui::{Color32, CornerRadius, Stroke, Visuals};

// ---- 底色层级 -------------------------------------------------------------

/// 窗口底色（最底层）。
pub const BG: Color32 = Color32::from_rgb(0x0D, 0x11, 0x17);
/// 抬升表面：表格、面板、工具栏。
pub const SURFACE: Color32 = Color32::from_rgb(0x16, 0x1B, 0x22);
/// 次级表面：斑马纹、表头、输入框内部。
pub const SURFACE_ALT: Color32 = Color32::from_rgb(0x1C, 0x21, 0x28);
/// 边框。
pub const BORDER: Color32 = Color32::from_rgb(0x30, 0x36, 0x3D);

/// 正文。
pub const TEXT: Color32 = Color32::from_rgb(0xE6, 0xED, 0xF3);
/// 表头 / 列标题 / 分区标题：比正文暗一档，但仍要一眼读得清。
/// 原先这类文字和次要文字共用一个颜色，导致表头看起来像"灰掉的失效控件"。
pub const SOFT: Color32 = Color32::from_rgb(0xC9, 0xD1, 0xD9);
/// 次要文字（说明、路径、时间、单位）。
///
/// 原值 0x8B959E 在 #0D1117 上算出来 5.2:1，理论上及格，但中文字形笔画细，
/// 12px 下抗锯齿会把细横竖磨掉一截，实测观感明显发灰。提到 0xA8B3BE 后约
/// 7.9:1，汉字轮廓才立得住。
pub const MUTED: Color32 = Color32::from_rgb(0xA8, 0xB3, 0xBE);

// ---- 语义色 ---------------------------------------------------------------

/// 主色：主按钮、选中态、链接。
pub const PRIMARY: Color32 = Color32::from_rgb(0x44, 0x93, 0xF8);
/// 主色暗底：选中行背景。
pub const PRIMARY_DIM: Color32 = Color32::from_rgb(0x1C, 0x2A, 0x44);
/// 已同步 / 成功。
pub const SUCCESS: Color32 = Color32::from_rgb(0x3F, 0xB9, 0x50);
pub const SUCCESS_BG: Color32 = Color32::from_rgb(0x0F, 0x2E, 0x1B);
/// 有差异 / 警告。
///
/// 原值 0xD29922 画在 WARNING_BG 上只有 4.8:1，小字发糊；提亮到 0xE3B341
/// 后约 6.9:1，同一色系仍然看得出"琥珀＝待处理"，不抢红色冲突的语义。
pub const WARNING: Color32 = Color32::from_rgb(0xE3, 0xB3, 0x41);
pub const WARNING_BG: Color32 = Color32::from_rgb(0x2E, 0x24, 0x0A);
/// 冲突 / 危险。
pub const DANGER: Color32 = Color32::from_rgb(0xF8, 0x51, 0x49);
pub const DANGER_BG: Color32 = Color32::from_rgb(0x3D, 0x0E, 0x12);
/// 被认证或缺失阻塞。
pub const PURPLE: Color32 = Color32::from_rgb(0xBC, 0x8C, 0xFF);
pub const PURPLE_BG: Color32 = Color32::from_rgb(0x26, 0x14, 0x3F);

/// 主按钮上的文字色：PRIMARY 是亮蓝，白字对比不足，用底色反衬。
pub const ON_PRIMARY: Color32 = BG;

/// 画在深色底块（`*_BG`）上的文字色：把语义色往白里推一档。
///
/// 这些底块是低亮度高饱和的色块，语义色原样画上去只有 4.6–5.7:1，12px 中文
/// 笔画细，抗锯齿会把色差磨得更暧昧（截图里的琥珀条就是这么糊掉的）。
/// 统一提亮后升到 7–8:1，语义不变、边界仍在，字才立得住。
pub fn on_dark(fg: Color32) -> Color32 {
    fg.lerp_to_gamma(Color32::WHITE, 0.32)
}

/// 把炭黑主题装进 egui。必须在建 App 前调用一次。
pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0_f32, BORDER);
    v.window_corner_radius = CornerRadius::same(10);
    v.faint_bg_color = SURFACE_ALT;
    v.extreme_bg_color = BG;
    v.code_bg_color = SURFACE_ALT;
    v.warn_fg_color = WARNING;
    v.error_fg_color = DANGER;
    v.hyperlink_color = PRIMARY;
    v.selection.bg_fill = PRIMARY_DIM;
    v.selection.stroke = Stroke::new(1.0_f32, PRIMARY);

    // 控件四态：默认描边 1px 而非 egui 默认的 0，贴近设计稿的「有边界」观感。
    v.widgets.noninteractive.bg_fill = BG;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    // 禁用控件的文字是按这个颜色淡出的（fade_out_to_color 取自这里）。
    // 默认值接近纯黑，禁用按钮会糊成一团；改用抬升表面色，淡出后仍读得出字。
    v.widgets.noninteractive.weak_bg_fill = SURFACE;

    v.widgets.inactive.bg_fill = SURFACE;
    v.widgets.inactive.weak_bg_fill = SURFACE;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);

    v.widgets.hovered.bg_fill = SURFACE_ALT;
    v.widgets.hovered.weak_bg_fill = SURFACE_ALT;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, MUTED);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);

    v.widgets.active.bg_fill = PRIMARY_DIM;
    v.widgets.active.weak_bg_fill = PRIMARY_DIM;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, PRIMARY);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT);

    v.widgets.open.bg_fill = SURFACE_ALT;
    v.widgets.open.weak_bg_fill = SURFACE_ALT;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, BORDER);

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(6);
    }

    ctx.set_visuals(v);

    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        // 字号略微放大：12px 在 1080p 下偏小，中文字形尤其糊。
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Body) {
            font.size = 13.5;
        }
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Button) {
            font.size = 13.0;
        }
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Monospace) {
            font.size = 12.5;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG 相对亮度（sRGB 线性化后加权）。
    fn luminance(c: Color32) -> f32 {
        fn channel(v: u8) -> f32 {
            let v = v as f32 / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        // 半透明色按在底上不可预测，测试只接受不透明色。
        assert_eq!(c.a(), 255, "对比度只对不透明色有定义");
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    fn contrast(fg: Color32, bg: Color32) -> f32 {
        let (a, b) = (luminance(fg), luminance(bg));
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn assert_at_least(fg: Color32, bg: Color32, min: f32, what: &str) {
        let got = contrast(fg, bg);
        assert!(
            got >= min,
            "{} 对比度 {:.2}:1 低于下限 {:.1}:1（fg #{:02X}{:02X}{:02X} / bg #{:02X}{:02X}{:02X}）",
            what,
            got,
            min,
            fg.r(),
            fg.g(),
            fg.b(),
            bg.r(),
            bg.g(),
            bg.b()
        );
    }

    /// 正文、表头、次要文字画在三种底色上都要过 AA（小字中文另按更高线卡）。
    /// 这条测试就是"字看不清"的回归闸门：以后谁调暗色板都会在这里炸。
    #[test]
    fn text_on_neutral_backgrounds_is_readable() {
        for bg in [BG, SURFACE, SURFACE_ALT] {
            assert_at_least(TEXT, bg, 9.0, "正文");
            assert_at_least(SOFT, bg, 8.0, "表头 / 分区标题");
            assert_at_least(MUTED, bg, 6.0, "次要文字");
        }
    }

    /// 语义色压在自家深色底块上（提示条、徽章、选中的导航项）必须清得出来。
    #[test]
    fn semantic_text_on_tinted_background_is_readable() {
        assert_at_least(on_dark(DANGER), DANGER_BG, 6.0, "危险底块上的文字");
        assert_at_least(on_dark(SUCCESS), SUCCESS_BG, 6.0, "成功徽章");
        assert_at_least(on_dark(WARNING), WARNING_BG, 6.0, "警告徽章");
        assert_at_least(on_dark(PURPLE), PURPLE_BG, 6.0, "受阻徽章");
        assert_at_least(on_dark(PRIMARY), PRIMARY_DIM, 6.0, "选中的导航项");
        // 提示条正文没走 on_dark，用的是 WARNING 本色，同样要够亮。
        assert_at_least(WARNING, WARNING_BG, 6.0, "提示条正文");
        // 中性徽章（未提交）与标签块。
        assert_at_least(on_dark(MUTED), SURFACE_ALT, 8.0, "中性徽章");
        // 主按钮：深字压在亮蓝上。
        assert_at_least(ON_PRIMARY, PRIMARY, 4.5, "主按钮文字");
        // 计数数字：语义色直接画在窗口底色上。
        for fg in [SUCCESS, WARNING, DANGER, PRIMARY] {
            assert_at_least(fg, BG, 4.5, "计数数字");
        }
    }

    /// on_dark 只能提亮、不能变色相，也不能把 alpha 弄丢。
    #[test]
    fn on_dark_only_brightens() {
        for fg in [DANGER, SUCCESS, WARNING, PURPLE, PRIMARY, MUTED] {
            let lifted = on_dark(fg);
            assert_eq!(lifted.a(), 255);
            assert!(luminance(lifted) > luminance(fg), "on_dark 应当只提亮");
            for (a, b) in [
                (fg.r(), lifted.r()),
                (fg.g(), lifted.g()),
                (fg.b(), lifted.b()),
            ] {
                assert!(b >= a, "通道不允许变暗: {} -> {}", a, b);
            }
        }
    }
}
