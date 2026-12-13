//! 主题：炭黑（默认）与白昼两套配色 + 全局 Style 统一。
//!
//! 颜色只在这里定义，界面通过访问函数取当前色板（`theme::muted()`）；切换模式
//! 只改一次全局状态再 `apply`，不需要重建界面。语义色以「需要用户做什么」为准，
//! 一个含义只对应一个颜色：绿=已同步、琥珀=有差异、红=需处理、紫=被阻塞。
//!
//! 两套色板都受 `tests` 里的对比度闸门约束：正文/表头/次要文字在三种底色上都
//! 有下限，语义色压在自家深/浅底块上也有下限。改色板先让测试过。

use egui::{Color32, CornerRadius, Stroke, Visuals};
use std::sync::RwLock;

// ---- 字号（全局一处，界面里不再写字面数字）--------------------------------

/// 极小的辅助信息（徽章、路径细节）。
pub const FONT_TINY: f32 = 12.5;
/// 说明、时间、表头、列标题。
pub const FONT_SMALL: f32 = 13.5;
/// 正文、按钮、输入框。
pub const FONT_BODY: f32 = 15.0;
/// 页面标题、分区标题。
pub const FONT_HEADING: f32 = 17.0;
/// 等宽（日志、diff、计数）。
pub const FONT_MONO: f32 = 14.0;

// ---- 模式 -----------------------------------------------------------------

/// 外观模式。持久化在配置文件的 `[ui] theme` 里。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Dark,
    Light,
}

impl Mode {
    /// 解析配置里的字符串；无法识别时按默认（黑夜）处理。
    pub fn parse(text: &str) -> Self {
        if text.trim().eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "黑夜",
            Self::Light => "白天",
        }
    }

    /// 工具栏按钮文案：显示"切过去"的那一项，而不是当前项。
    ///
    /// 刻意只用汉字不用 ☀/🌙：egui 的 emoji 字体覆盖不全，缺字形又会变成方框，
    /// 这正是本工具之前踩过的坑。
    pub fn switch_label(self) -> &'static str {
        match self {
            Self::Dark => "白天",
            Self::Light => "黑夜",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    fn palette(self) -> &'static Palette {
        match self {
            Self::Dark => &DARK,
            Self::Light => &LIGHT,
        }
    }
}

// ---- 色板 -----------------------------------------------------------------

/// 一套完整配色。字段名同时是界面里使用的访问函数名。
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub is_dark: bool,
    /// 窗口底色（最底层）。
    pub bg: Color32,
    /// 抬升表面：表格、面板、工具栏。
    pub surface: Color32,
    /// 次级表面：斑马纹、表头、输入框内部。
    pub surface_alt: Color32,
    /// 边框。
    pub border: Color32,
    /// 正文。
    pub text: Color32,
    /// 表头 / 列标题 / 分区标题：比正文弱一档，但仍要一眼读清。
    pub soft: Color32,
    /// 次要文字（说明、路径、时间）。
    pub muted: Color32,
    /// 主色：主按钮、选中态、链接。
    pub primary: Color32,
    /// 主色底：选中行 / 选中导航项背景。
    pub primary_dim: Color32,
    /// 已同步 / 成功。
    pub success: Color32,
    pub success_bg: Color32,
    /// 有差异 / 警告。
    pub warning: Color32,
    pub warning_bg: Color32,
    /// 冲突 / 危险。
    pub danger: Color32,
    pub danger_bg: Color32,
    /// 被认证或缺失阻塞。
    pub purple: Color32,
    pub purple_bg: Color32,
    /// 主按钮上的文字色。
    pub on_primary: Color32,
}

/// 炭黑（默认）。底色 #0D1117 系，文字比最初版本整体提亮。
pub const DARK: Palette = Palette {
    is_dark: true,
    bg: Color32::from_rgb(0x0D, 0x11, 0x17),
    surface: Color32::from_rgb(0x16, 0x1B, 0x22),
    surface_alt: Color32::from_rgb(0x1C, 0x21, 0x28),
    border: Color32::from_rgb(0x3A, 0x42, 0x4C),
    text: Color32::from_rgb(0xEC, 0xF2, 0xF8),
    soft: Color32::from_rgb(0xD2, 0xDA, 0xE2),
    muted: Color32::from_rgb(0xAF, 0xB9, 0xC4),
    primary: Color32::from_rgb(0x58, 0xA6, 0xFF),
    primary_dim: Color32::from_rgb(0x1C, 0x2E, 0x4C),
    success: Color32::from_rgb(0x4A, 0xC8, 0x60),
    success_bg: Color32::from_rgb(0x0F, 0x2E, 0x1B),
    warning: Color32::from_rgb(0xEC, 0xBB, 0x4C),
    warning_bg: Color32::from_rgb(0x2E, 0x24, 0x0A),
    danger: Color32::from_rgb(0xFF, 0x6B, 0x63),
    danger_bg: Color32::from_rgb(0x3D, 0x0E, 0x12),
    purple: Color32::from_rgb(0xC9, 0xA0, 0xFF),
    purple_bg: Color32::from_rgb(0x26, 0x14, 0x3F),
    on_primary: Color32::from_rgb(0x0D, 0x11, 0x17),
};

/// 白昼。底色 #FFFFFF 系，语义色按"深字浅底"重新取值，不是把黑夜色反相——
/// 反相出来的粉/荧光绿在浅底上刺眼且分不清主次。
pub const LIGHT: Palette = Palette {
    is_dark: false,
    bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    surface: Color32::from_rgb(0xF6, 0xF8, 0xFA),
    surface_alt: Color32::from_rgb(0xEA, 0xEE, 0xF2),
    border: Color32::from_rgb(0xC6, 0xCE, 0xD6),
    text: Color32::from_rgb(0x1F, 0x23, 0x28),
    soft: Color32::from_rgb(0x32, 0x3A, 0x42),
    muted: Color32::from_rgb(0x48, 0x51, 0x5A),
    primary: Color32::from_rgb(0x05, 0x50, 0xAE),
    primary_dim: Color32::from_rgb(0xDD, 0xF4, 0xFF),
    success: Color32::from_rgb(0x1A, 0x7F, 0x37),
    success_bg: Color32::from_rgb(0xDC, 0xFF, 0xE4),
    warning: Color32::from_rgb(0x7A, 0x52, 0x00),
    warning_bg: Color32::from_rgb(0xFF, 0xF8, 0xC5),
    danger: Color32::from_rgb(0xB3, 0x1A, 0x24),
    danger_bg: Color32::from_rgb(0xFF, 0xEB, 0xE9),
    purple: Color32::from_rgb(0x66, 0x39, 0xBA),
    purple_bg: Color32::from_rgb(0xF3, 0xEC, 0xFF),
    on_primary: Color32::from_rgb(0xFF, 0xFF, 0xFF),
};

/// 当前生效的色板。用 RwLock 而不是 Atomic：一次要读十多个字段，得保证同一帧
/// 内所有颜色来自同一套，切模式过程中不会出现"半深半浅"。
static CURRENT: RwLock<Palette> = RwLock::new(DARK);

pub fn palette() -> Palette {
    // 中毒（某线程持锁 panic）时不该让界面直接崩，取回内部值继续画。
    *CURRENT.read().unwrap_or_else(|e| e.into_inner())
}

pub fn mode() -> Mode {
    if palette().is_dark {
        Mode::Dark
    } else {
        Mode::Light
    }
}

/// 画在深/浅底块上的文字色：把语义色往"更容易读"的方向推一档。
///
/// 深色主题往白推（暗底上的暗字），浅色主题往黑推（浅底上的浅字）。语义色底块
/// （`*_bg`）与文字色距离太近时原样画上去只有 4.5–5:1，十几 px 的中文笔画细，
/// 抗锯齿会把色差磨得更暧昧。推一档后升到 7–9:1，色相不变、边界仍在。
fn tint_text(p: &Palette, fg: Color32) -> Color32 {
    if p.is_dark {
        fg.lerp_to_gamma(Color32::WHITE, 0.30)
    } else {
        fg.lerp_to_gamma(Color32::BLACK, 0.22)
    }
}

/// 当前模式下，画在语义底块上的文字色。
pub fn on_tint(fg: Color32) -> Color32 {
    tint_text(&palette(), fg)
}

// 颜色访问函数：与 `Palette` 字段一一对应，界面只写 `theme::muted()`。
macro_rules! color_accessors {
    ($($name:ident),+ $(,)?) => {
        $(
            #[inline]
            pub fn $name() -> Color32 {
                palette().$name
            }
        )+
    };
}

color_accessors!(
    bg,
    surface,
    surface_alt,
    border,
    text,
    soft,
    muted,
    primary,
    primary_dim,
    success,
    success_bg,
    warning,
    warning_bg,
    danger,
    danger_bg,
    purple,
    purple_bg,
    on_primary,
);

// ---- 应用到 egui ----------------------------------------------------------

/// 装主题：设置色板并重建 `Visuals` / `Style`。
///
/// 首帧之前必须跑一次；之后切换模式时再跑一次即可（egui 同帧重绘）。
pub fn apply(ctx: &egui::Context, mode: Mode) {
    let p = *mode.palette();
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = p;

    let mut v = if p.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.dark_mode = p.is_dark;
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v.window_corner_radius = CornerRadius::same(10);
    v.faint_bg_color = p.surface_alt;
    v.extreme_bg_color = p.bg;
    v.code_bg_color = p.surface_alt;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.danger;
    v.hyperlink_color = p.primary;
    v.selection.bg_fill = p.primary_dim;
    v.selection.stroke = Stroke::new(1.0_f32, p.primary);

    // 控件四态：默认描边 1px 而非 egui 默认的 0，贴近设计稿的「有边界」观感。
    v.widgets.noninteractive.bg_fill = p.bg;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    // 禁用控件的文字按这个颜色淡出（`fade_out_to_color` 取自这里）。默认值接近
    // 底色，禁用按钮会糊成一团；改用抬升表面色，淡出后仍读得出字。
    v.widgets.noninteractive.weak_bg_fill = p.surface;

    v.widgets.inactive.bg_fill = p.surface;
    v.widgets.inactive.weak_bg_fill = p.surface;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);

    v.widgets.hovered.bg_fill = p.surface_alt;
    v.widgets.hovered.weak_bg_fill = p.surface_alt;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.muted);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);

    v.widgets.active.bg_fill = p.primary_dim;
    v.widgets.active.weak_bg_fill = p.primary_dim;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.primary);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);

    v.widgets.open.bg_fill = p.surface_alt;
    v.widgets.open.weak_bg_fill = p.surface_alt;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, p.border);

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
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(11.0, 6.0);
        // 字号整体上调后行高要跟着给够，否则中文上下贴边。
        style.spacing.interact_size.y = 28.0;
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Body) {
            font.size = FONT_BODY;
        }
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Button) {
            font.size = FONT_BODY;
        }
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Monospace) {
            font.size = FONT_MONO;
        }
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Heading) {
            font.size = FONT_HEADING + 3.0;
        }
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Small) {
            font.size = FONT_SMALL;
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
        // 半透明色压在各色底上不可预测，测试只接受不透明色。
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

    /// 正文 / 表头 / 次要文字画在三种底色上都要过线。
    /// 这就是"字看不清"的回归闸门：两套色板都被卡，谁调暗调浅都会在这里炸。
    #[test]
    fn both_palettes_keep_text_readable() {
        for p in [DARK, LIGHT] {
            let mode = if p.is_dark { "黑夜" } else { "白天" };
            for bg in [p.bg, p.surface, p.surface_alt] {
                assert_at_least(p.text, bg, 10.0, &format!("{} 正文", mode));
                assert_at_least(p.soft, bg, 8.0, &format!("{} 表头", mode));
                assert_at_least(p.muted, bg, 6.0, &format!("{} 次要文字", mode));
            }
        }
    }

    /// 语义色压在自己那对底块上（提示条、徽章、选中导航项）必须清得出来。
    #[test]
    fn semantic_text_on_tinted_background_is_readable() {
        for p in [DARK, LIGHT] {
            let mode = if p.is_dark { "黑夜" } else { "白天" };
            for (fg, bg, what) in [
                (p.danger, p.danger_bg, "危险底块"),
                (p.success, p.success_bg, "成功徽章"),
                (p.warning, p.warning_bg, "警告徽章"),
                (p.purple, p.purple_bg, "受阻徽章"),
                (p.primary, p.primary_dim, "选中导航项"),
                (p.muted, p.surface_alt, "中性徽章"),
            ] {
                assert_at_least(tint_text(&p, fg), bg, 6.0, &format!("{} {}", mode, what));
            }
            // 提示条正文直接用语义色，没走 tint，也要够亮。
            assert_at_least(p.warning, p.warning_bg, 6.0, &format!("{} 提示条正文", mode));
            // 主按钮：蓝底上的字。
            assert_at_least(p.on_primary, p.primary, 4.5, &format!("{} 主按钮文字", mode));
            // 计数数字直接画在窗口底色上。
            for (fg, what) in [
                (p.success, "成功数"),
                (p.warning, "异常数"),
                (p.danger, "冲突数"),
                (p.primary, "进度"),
            ] {
                assert_at_least(fg, p.bg, 4.5, &format!("{} {}", mode, what));
            }
        }
    }

    /// tint 只能往"更容易读"的方向调：黑夜变亮、白天变暗，色相不换、alpha 不丢。
    #[test]
    fn tint_moves_towards_contrast() {
        for p in [DARK, LIGHT] {
            for fg in [p.danger, p.success, p.warning, p.purple, p.primary, p.muted] {
                let tinted = tint_text(&p, fg);
                assert_eq!(tinted.a(), 255);
                if p.is_dark {
                    assert!(
                        luminance(tinted) > luminance(fg),
                        "黑夜模式应当提亮: #{:02X}{:02X}{:02X}",
                        fg.r(),
                        fg.g(),
                        fg.b()
                    );
                } else {
                    assert!(
                        luminance(tinted) < luminance(fg),
                        "白天模式应当压暗: #{:02X}{:02X}{:02X}",
                        fg.r(),
                        fg.g(),
                        fg.b()
                    );
                }
            }
        }
    }

    /// 字号必须逐级递增，否则界面层级全乱。
    #[test]
    fn font_scale_is_monotonic() {
        assert!(FONT_TINY < FONT_SMALL);
        assert!(FONT_SMALL < FONT_MONO);
        assert!(FONT_MONO < FONT_BODY);
        assert!(FONT_BODY < FONT_HEADING);
        // 下限：正文低于 14.5px 在 1080p 下中文就糊，这是反复提过的点。
        assert!(FONT_BODY >= 14.5, "正文字号偏小");
        assert!(FONT_SMALL >= 13.0, "辅助字号偏小");
    }

    /// 模式字符串与配置互转要稳定，未知值退回黑夜。
    #[test]
    fn mode_roundtrip() {
        for m in [Mode::Dark, Mode::Light] {
            assert_eq!(Mode::parse(m.as_str()), m);
            assert_eq!(m.toggled().toggled(), m);
        }
        assert_eq!(Mode::parse("  Light "), Mode::Light);
        assert_eq!(Mode::parse("weird"), Mode::Dark);
        assert_eq!(Mode::default(), Mode::Dark);
    }
}
