//! Git 多仓库管理工具入口。
//!
//! 线程模型：UI 线程只处理 egui 绘制与消息收发；所有 git2 操作在单个工作线程串行执行。

mod ai;
mod auth;
mod config;
mod credentials;
mod events;
mod fonts;
mod gitops;
mod journal;
mod merge;
mod models;
mod redact;
mod safety;
mod scan;
mod theme;
mod ui;
mod worker;

fn main() -> eframe::Result {
    let config_path = config::config_path();
    // 首帧之前就得知道用哪套配色，否则会先闪一次默认深灰再变白/黑。
    // 配置读不出来时按默认（黑夜）；真正的错误由 App 自己的提示条展示。
    let theme_mode = config::load(&config_path)
        .map(|cfg| theme::Mode::parse(&cfg.ui.theme))
        .unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Git 多仓库管理工具")
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "git-multi-manager",
        options,
        Box::new(move |cc| {
            // 主题与字体都必须在首帧之前装好：egui 内置字体没有汉字字形，
            // 不注入则全是方框；主题晚一帧会先闪一次默认深灰。
            theme::apply(&cc.egui_ctx, theme_mode);
            fonts::install_cjk(&cc.egui_ctx);
            Ok(Box::new(ui::GitManagerApp::new(config_path)))
        }),
    )
}
