//! egui 界面：仓库总览、筛选、任务面板、认证弹窗、冲突编辑器、AI 确认、设置与恢复预览。

use crate::config;
use crate::events::{
    AuthResponse, CommitMessageResponse, ConflictResolution, WorkerCommand, WorkerEvent,
    WorkerReply,
};
use crate::merge;
use crate::models::{
    slug_id, unique_id, AppConfig, AuthRequest, BatchSummary, CommitMessageRequest, ConflictData,
    OutcomeKind, Progress, RecoveryHint, RepoConfig, RepoStatus, RestoreItem, SafeError,
};
use crate::scan;
use crate::theme;
use crossbeam_channel::{Receiver, Sender};
use egui::{
    Align, Button, Color32, ComboBox, CornerRadius, Frame, Grid, Layout, Margin, RichText,
    ScrollArea, Stroke, TextEdit, Window,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct GitManagerApp {
    config_path: PathBuf,
    config: AppConfig,
    event_rx: Receiver<WorkerEvent>,
    cmd_tx: Sender<WorkerCommand>,
    reply_tx: Sender<WorkerReply>,

    states: BTreeMap<String, RepoStatus>,
    selected: BTreeSet<String>,
    is_working: bool,
    progress: Option<Progress>,
    logs: VecDeque<String>,
    summary: Option<BatchSummary>,
    recovery: Vec<RecoveryHint>,
    restore: Option<Vec<RestoreItem>>,

    /// 列表筛选（按名称 / 标签 / 分支）。
    filter: String,
    /// 只显示失败 / 冲突 / 未克隆仓库。
    only_problems: bool,

    auth: Option<AuthModal>,
    conflict: Option<ConflictModal>,
    commit: Option<CommitModal>,
    ai_send: Option<AiSendModal>,

    /// 当前页面。设置中心是独立页面而不是弹窗：仓库表与表单需要完整宽度。
    page: Page,
    settings_tab: SettingsTab,
    config_text: String,
    ai_key_input: String,
    /// 仓库新增 / 编辑表单；None 表示未打开。
    repo_form: Option<RepoForm>,
    /// 根目录扫描结果；None 表示未扫描或已关闭。
    scan: Option<ScanPanel>,
    /// 待确认删除的仓库下标（只删配置，不动磁盘）。
    confirm_delete: Option<usize>,
    notice: Option<String>,
    /// 上次本地状态刷新时间，用于按配置间隔定时刷新（不访问网络）。
    last_refresh: Instant,
}

/// 顶层页面。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Settings,
}

/// 设置中心的分区。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Repos,
    General,
    Auth,
    Advanced,
}

/// 仓库表单。字段与 `models::RepoConfig` 一一对应，`folder` 一个输入框
/// 同时承担「root_path 下多级子路径」与「绝对路径」两种语义。
struct RepoForm {
    /// Some(下标) 表示编辑已有仓库，None 表示新增。
    edit_index: Option<usize>,
    name: String,
    url: String,
    branch: String,
    folder: String,
    remote_name: String,
    profile: String,
    tags: String,
    enabled: bool,
    /// 校验 / 建目录 / 落盘失败的原因，就地显示，不静默丢弃。
    error: Option<String>,
}

struct AuthModal {
    req: AuthRequest,
    username: String,
    password: String,
    remember: bool,
}

struct ConflictModal {
    data: ConflictData,
    index: usize,
}

struct CommitModal {
    req: CommitMessageRequest,
    message: String,
}

struct AiSendModal {
    repo_id: String,
    task_id: String,
    endpoint: String,
    model: String,
    bytes: usize,
    file_count: usize,
    redacted: bool,
}

/// 仓库列表的一行纯数据，脱离 self 借用后再送入 egui 闭包。
struct RepoRow {
    id: String,
    label: String,
    checked: bool,
    branch: String,
    ahead: String,
    behind: String,
    changes: String,
    /// 状态徽章：文字 + 前景 + 底色，颜色语义见 theme 模块。
    badge_text: String,
    badge_fg: Color32,
    badge_bg: Color32,
    fetch: String,
    path: String,
    sub: Option<String>,
}

impl GitManagerApp {
    pub fn new(config_path: PathBuf) -> Self {
        let config = match config::load(&config_path) {
            Ok(c) => c,
            Err(e) => {
                // 校验失败（如未知版本）绝不覆盖原配置；只在文件不存在时创建默认配置。
                if !config_path.exists() {
                    let c = AppConfig::default();
                    let _ = config::save(&config_path, &c);
                    let mut app = Self::from_config(config_path, c);
                    app.notice = Some(format!(
                        "{}；已创建默认配置，请打开「配置」填写仓库信息。",
                        e
                    ));
                    return app;
                }
                let c = AppConfig::default();
                let mut app = Self::from_config(config_path, c);
                app.notice = Some(format!(
                    "{}；原配置未被修改，请在「配置」窗口修正后再保存。",
                    e
                ));
                app.config_text = std::fs::read_to_string(&app.config_path).unwrap_or_default();
                // 配置读不出来时直接落到「高级 · TOML」：那儿能看到原文并就地修正。
                app.page = Page::Settings;
                app.settings_tab = SettingsTab::Advanced;
                return app;
            }
        };
        Self::from_config(config_path, config)
    }

    fn from_config(config_path: PathBuf, config: AppConfig) -> Self {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (event_tx, event_rx) = crossbeam_channel::unbounded();
        let (reply_tx, reply_rx) = crossbeam_channel::unbounded();

        let worker_config = config.clone();
        let journal_path = config_path.with_file_name("git-multi-manager.journal.jsonl");
        std::thread::Builder::new()
            .name("git-worker".into())
            .spawn(move || {
                crate::worker::Worker::new(worker_config, cmd_rx, event_tx, reply_rx, journal_path)
                    .run();
            })
            .expect("启动工作线程失败");

        let config_text = toml::to_string_pretty(&config).unwrap_or_default();
        Self {
            config_path,
            config,
            event_rx,
            cmd_tx,
            reply_tx,
            states: BTreeMap::new(),
            selected: BTreeSet::new(),
            is_working: false,
            progress: None,
            logs: VecDeque::with_capacity(200),
            summary: None,
            recovery: Vec::new(),
            restore: None,
            filter: String::new(),
            only_problems: false,
            auth: None,
            conflict: None,
            commit: None,
            ai_send: None,
            page: Page::Overview,
            settings_tab: SettingsTab::Repos,
            repo_form: None,
            scan: None,
            confirm_delete: None,
            config_text,
            ai_key_input: String::new(),
            notice: None,
            last_refresh: Instant::now(),
        }
    }

    fn cmd(&self, command: WorkerCommand) {
        let _ = self.cmd_tx.send(command);
    }

    // ---- 根目录扫描 ----

    /// 在「仓库表为空 + 根目录可用」时自动扫描一次，结果只弹窗、不落盘。
    /// 不覆盖 notice——配置读取失败的分支也会走到这里，那里的错误提示更重要。
    fn auto_scan(&mut self) {
        if self.scan.is_some() || !self.config.repos.is_empty() {
            return;
        }
        let root = self.config.root_path.trim();
        if root.is_empty() {
            return;
        }
        let root = PathBuf::from(root);
        if !root.is_dir() {
            return;
        }
        if let Ok(report) = scan::scan(&root, &self.config, scan::DEFAULT_MAX_DEPTH) {
            if report.importable_count() > 0 {
                self.scan = Some(ScanPanel::new(report));
            }
        }
    }

    /// 用户主动触发扫描：失败原因直接进提示条，成功则弹结果窗。
    fn run_scan(&mut self) {
        let root_text = self.config.root_path.trim().to_string();
        if root_text.is_empty() {
            self.notice = Some("请先在「常规」里填写仓库根目录".into());
            return;
        }
        let root = PathBuf::from(&root_text);
        match scan::scan(&root, &self.config, scan::DEFAULT_MAX_DEPTH) {
            Ok(report) => {
                if report.items.is_empty() {
                    self.notice = Some(format!("{} 下没有发现 Git 仓库", root_text));
                    return;
                }
                let importable = report.importable_count();
                let skipped = report.skipped_count();
                self.notice = Some(format!(
                    "扫描完成：{} 个 Git 仓库，{} 个可导入{}",
                    report.items.len(),
                    importable,
                    if skipped > 0 {
                        format!("，{} 个被跳过（见弹窗原因）", skipped)
                    } else {
                        String::new()
                    }
                ));
                self.scan = Some(ScanPanel::new(report));
            }
            Err(e) => self.notice = Some(e),
        }
    }

    /// 把勾选项追加进配置。先备份再落盘，失败整体回滚，不留半套配置。
    fn import_scanned(&mut self, panel: &ScanPanel) -> Result<usize, String> {
        let backup = self.config.repos.clone();
        let mut added = 0usize;
        for (checked, item) in panel.checks.iter().zip(&panel.report.items) {
            if !*checked {
                continue;
            }
            // 用「已追加后的列表」生成 id，一次导入多个同名目录（如 a/api、b/api）
            // 才能得到 api、api-2 而不是撞 id 导致整份校验失败。
            let Some(repo) = item.to_repo_config(&self.config.repos) else {
                continue;
            };
            self.config.repos.push(repo);
            added += 1;
        }
        if added == 0 {
            return Err("没有勾选任何可导入的仓库".into());
        }
        match self.persist_config() {
            Ok(()) => Ok(added),
            Err(e) => {
                self.config.repos = backup;
                Err(e)
            }
        }
    }

    fn show_scan_window(&mut self, ctx: &egui::Context) {
        // 先取出（take）再用：窗口闭包里要读 self 的配置做导入，直接借用 self.scan
        // 会和 &mut self 冲突。画完不导入就放回去。
        let Some(mut panel) = self.scan.take() else {
            return;
        };
        let mut open = true;
        let mut do_import = false;

        Window::new("根目录扫描结果")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([900.0, 480.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "根目录 {} · 共 {} 个仓库 · {} 个可导入",
                            panel.report.root.display(),
                            panel.report.items.len(),
                            panel.report.importable_count()
                        ))
                        .size(theme::FONT_SMALL)
                        .color(theme::muted()),
                    );
                });
                ui.label(
                    RichText::new(
                        "只读探测：不联网、不改动任何工作区。勾选后写入配置，未勾选的保持原样。",
                    )
                    .size(theme::FONT_SMALL)
                    .color(theme::muted()),
                );
                ui.add_space(6.0);

                if !panel.report.warnings.is_empty() {
                    Frame::NONE
                        .fill(theme::warning_bg())
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            // 警告可能有几十条（深度截断），折叠起来不挤掉主表。
                            ui.collapsing(format!("扫描提示 ({})", panel.report.warnings.len()), |ui| {
                                for warning in &panel.report.warnings {
                                    ui.label(
                                        RichText::new(warning)
                                            .size(theme::FONT_SMALL)
                                            .color(theme::warning()),
                                    );
                                }
                            });
                        });
                    ui.add_space(4.0);
                }

                let height = (ui.available_height() - 56.0).max(120.0);
                ScrollArea::both()
                    .max_height(height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Grid::new("scan_results")
                            .striped(true)
                            .min_col_width(0.0)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                for title in ["导入", "子路径", "状态", "远程地址 / 说明", "分支"] {
                                    ui.label(
                                        RichText::new(title)
                                            .size(theme::FONT_SMALL)
                                            .color(theme::soft()),
                                    );
                                }
                                ui.end_row();

                                for (index, item) in panel.report.items.iter().enumerate() {
                                    let importable = item.status.can_import();
                                    let mut checked =
                                        panel.checks.get(index).copied().unwrap_or(false);
                                    // 不可导入的行禁用勾选框：允许勾选却拒绝导入是最糟的反馈。
                                    if ui
                                        .add_enabled(importable, egui::Checkbox::without_text(&mut checked))
                                        .changed()
                                    {
                                        if let Some(slot) = panel.checks.get_mut(index) {
                                            *slot = checked;
                                        }
                                    }
                                    ui.label(
                                        RichText::new(if item.subpath.is_empty() {
                                            ".".to_string()
                                        } else {
                                            item.subpath.clone()
                                        })
                                        .monospace()
                                        .size(theme::FONT_SMALL)
                                        .color(if importable {
                                            theme::text()
                                        } else {
                                            theme::muted()
                                        }),
                                    );
                                    let (fg, bg) = scan_status_colors(item.status);
                                    badge(ui, item.status.label(), fg, bg);
                                    ui.vertical(|ui| {
                                        let url = item
                                            .remote_url
                                            .clone()
                                            .unwrap_or_else(|| "—".to_string());
                                        ui.label(
                                            RichText::new(url)
                                                .size(theme::FONT_SMALL)
                                                .color(theme::muted()),
                                        );
                                        if !item.detail.is_empty() {
                                            ui.label(
                                                RichText::new(&item.detail)
                                                    .size(theme::FONT_SMALL)
                                                    .color(theme::warning()),
                                            );
                                        }
                                    });
                                    ui.label(
                                        RichText::new(
                                            item.branch.clone().unwrap_or_else(|| "默认".into()),
                                        )
                                        .size(theme::FONT_SMALL)
                                        .color(theme::muted()),
                                    );
                                    ui.end_row();
                                }
                            });
                    });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let selected = panel.selected_count();
                    if primary_button(ui, &format!("导入选中 ({})", selected), selected > 0)
                        .clicked()
                    {
                        do_import = true;
                    }
                    if secondary_button(ui, "全选可导入", true).clicked() {
                        panel.select_all(true);
                    }
                    if secondary_button(ui, "全部取消", true).clicked() {
                        panel.select_all(false);
                    }
                    if let Some(error) = &panel.error {
                        ui.label(
                            RichText::new(error)
                                .size(theme::FONT_SMALL)
                                .color(theme::danger()),
                        );
                    }
                });
            });

        if do_import {
            match self.import_scanned(&panel) {
                Ok(0) => panel.error = Some("没有勾选任何可导入的仓库".into()),
                Ok(n) => {
                    self.notice = Some(format!("已导入 {} 个仓库，配置已保存并重新加载", n));
                    return; // 导入成功后关闭窗口
                }
                Err(e) => panel.error = Some(e),
            }
        }
        if open {
            self.scan = Some(panel);
        }
    }

    fn reply(&self, reply: WorkerReply) {
        let _ = self.reply_tx.send(reply);
    }

    fn push_log(&mut self, msg: String) {
        self.logs.push_back(msg);
        while self.logs.len() > 200 {
            self.logs.pop_front();
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let mut got = false;
        while let Ok(event) = self.event_rx.try_recv() {
            got = true;
            match event {
                WorkerEvent::RepoStatus(status) => {
                    self.states.insert(status.id.clone(), status);
                }
                WorkerEvent::Progress(p) => {
                    if p.stage == "完成" {
                        self.is_working = false;
                        self.progress = None;
                    } else {
                        self.is_working = true;
                        self.progress = Some(p);
                    }
                }
                WorkerEvent::RepoResult {
                    repo_id,
                    kind,
                    message,
                    error,
                } => {
                    let icon = match kind {
                        OutcomeKind::Success => "✔",
                        OutcomeKind::Failure => "✘",
                        OutcomeKind::Cancelled => "■",
                        OutcomeKind::Conflict => "⚠",
                        OutcomeKind::Skipped => "↷",
                        OutcomeKind::NeedsRecovery => "⛔",
                    };
                    let detail = error
                        .as_ref()
                        .map(|e: &SafeError| format!(" [{}]", e.code))
                        .unwrap_or_default();
                    self.push_log(format!("{} {}: {}{}", icon, repo_id, message, detail));
                    if let Some(s) = self.states.get_mut(&repo_id) {
                        s.note = message;
                    }
                }
                WorkerEvent::BatchFinished(summary) => self.summary = Some(summary),
                WorkerEvent::Log(msg) => self.push_log(msg),
                WorkerEvent::RecoveryHints(hints) => {
                    if !hints.is_empty() {
                        self.notice = Some(format!(
                            "检测到 {} 个未完成操作，请查看启动恢复提示",
                            hints.len()
                        ));
                    }
                    self.recovery = hints;
                }
                WorkerEvent::RestorePreview(items) => self.restore = Some(items),
                WorkerEvent::ConfigWarnings(warnings) => {
                    if !warnings.is_empty() {
                        self.notice = Some(warnings.join("；"));
                    }
                }
                WorkerEvent::AuthRequired(req) => {
                    let task_id = req.task_id.clone();
                    if self.auth.is_none() {
                        let username = req.default_username.clone();
                        self.auth = Some(AuthModal {
                            req,
                            username,
                            password: String::new(),
                            remember: true,
                        });
                    } else {
                        // 已有一个认证窗口时拒绝新请求，避免响应串到别的任务。
                        let _ = task_id;
                    }
                }
                WorkerEvent::ConflictRequired(data) => {
                    self.conflict = Some(ConflictModal { data, index: 0 });
                }
                WorkerEvent::CommitMessageRequired(req) => {
                    self.commit = Some(CommitModal {
                        message: req.proposed.clone(),
                        req,
                    });
                }
                WorkerEvent::AiSendRequired {
                    repo_id,
                    task_id,
                    endpoint,
                    model,
                    bytes,
                    file_count,
                    redacted,
                } => {
                    self.ai_send = Some(AiSendModal {
                        repo_id,
                        task_id,
                        endpoint,
                        model,
                        bytes,
                        file_count,
                        redacted,
                    });
                }
            }
        }
        if got {
            ctx.request_repaint();
        }
    }

    fn selected_ids(&self) -> Vec<String> {
        self.config
            .repos
            .iter()
            .filter(|r| self.selected.contains(&r.id) && r.enabled)
            .map(|r| r.id.clone())
            .collect()
    }

    fn visible_repos(&self) -> Vec<&crate::models::RepoConfig> {
        let keyword = self.filter.trim().to_ascii_lowercase();
        self.config
            .repos
            .iter()
            .filter(|r| {
                if keyword.is_empty() {
                    true
                } else {
                    r.id.to_ascii_lowercase().contains(&keyword)
                        || r.label().to_ascii_lowercase().contains(&keyword)
                        || r.branch().to_ascii_lowercase().contains(&keyword)
                        || r.tags
                            .iter()
                            .any(|t| t.to_ascii_lowercase().contains(&keyword))
                }
            })
            .filter(|r| {
                if !self.only_problems {
                    return true;
                }
                let s = self.states.get(&r.id);
                !r.enabled
                    || s.map(|s| {
                        !s.exists || s.conflicted > 0 || s.is_dirty || s.operation_state.is_busy()
                    })
                    .unwrap_or(true)
            })
            .collect()
    }
}

impl eframe::App for GitManagerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 配置文件被外部改动（或首帧前读取失败）时，让界面配色与配置保持一致。
        // 只在启动/重载后发生一次，不会每帧 set_visuals。
        let wanted = theme::Mode::parse(&self.config.ui.theme);
        if theme::mode() != wanted {
            theme::apply(ctx, wanted);
        }

        self.drain_events(ctx);

        // 定时本地状态刷新：只发 Refresh（本地 git 状态），绝不隐式 Fetch 网络。
        let interval = self.config.status_refresh_seconds;
        if interval > 0
            && !self.is_working
            && self.last_refresh.elapsed() >= Duration::from_secs(interval)
        {
            self.cmd(WorkerCommand::Refresh);
            self.last_refresh = Instant::now();
        }
        if interval > 0 {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        // 先复制工具栏所需数据，避免闭包内 self 同时可变/不可变借用。
        let toolbar_selected = self.selected_ids();
        let toolbar_idle = !self.is_working
            && self.auth.is_none()
            && self.conflict.is_none()
            && self.commit.is_none()
            && self.ai_send.is_none();
        let toolbar_progress = self.progress.clone();
        let mut toolbar_cmds: Vec<WorkerCommand> = Vec::new();
        let mut theme_toggle: Option<theme::Mode> = None;
        egui::TopBottomPanel::top("toolbar")
            .frame(
                Frame::NONE
                    .fill(theme::surface())
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Git 多仓库管理").size(theme::FONT_HEADING).strong());
                    if self.page == Page::Settings {
                        ui.label(RichText::new("· 设置").size(theme::FONT_SMALL).color(theme::muted()));
                    }
                    ui.add_space(12.0);

                    if self.page == Page::Settings {
                        if secondary_button(ui, "返回仓库列表", true).clicked() {
                            self.page = Page::Overview;
                        }
                    } else {
                        let selected = &toolbar_selected;
                        let idle = toolbar_idle;
                        // 主操作只有「本地状态」；中间是次级；推送单独描红，避免误点。
                        if primary_button(ui, "本地状态", idle).clicked() {
                            toolbar_cmds.push(WorkerCommand::Refresh);
                        }
                        if secondary_button(ui, "Fetch", idle).clicked() {
                            toolbar_cmds.push(WorkerCommand::Fetch(selected.clone()));
                        }
                        if secondary_button(
                            ui,
                            &format!("快进拉取 ({})", selected.len()),
                            idle && !selected.is_empty(),
                        )
                        .clicked()
                        {
                            toolbar_cmds.push(WorkerCommand::Pull(selected.clone()));
                        }
                        if secondary_button(
                            ui,
                            &format!("显式合并 ({})", selected.len()),
                            idle && !selected.is_empty(),
                        )
                        .clicked()
                        {
                            toolbar_cmds.push(WorkerCommand::Merge(selected.clone()));
                        }
                        if secondary_button(
                            ui,
                            &format!("提交暂存 ({})", selected.len()),
                            idle && !selected.is_empty(),
                        )
                        .clicked()
                        {
                            toolbar_cmds.push(WorkerCommand::Commit(selected.clone()));
                        }
                        if danger_button(
                            ui,
                            &format!("推送 ({})", selected.len()),
                            idle && !selected.is_empty(),
                        )
                        .clicked()
                        {
                            toolbar_cmds.push(WorkerCommand::Push(selected.clone()));
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // 外观切换放在最右：两个页面都能用，不用进设置页找。
                        // 点一下只改内存配置，落盘在面板关闭后统一做一次。
                        if secondary_button(ui, theme::mode().switch_label(), true).clicked() {
                            theme_toggle = Some(theme::mode().toggled());
                        }
                        ui.separator();
                        if self.page == Page::Overview {
                            if secondary_button(ui, "设置", true).clicked() {
                                self.page = Page::Settings;
                                self.settings_tab = SettingsTab::General;
                            }
                            if secondary_button(ui, "仓库管理", true).clicked() {
                                self.page = Page::Settings;
                                self.settings_tab = SettingsTab::Repos;
                            }
                            if secondary_button(ui, "恢复预览", toolbar_idle).clicked() {
                                toolbar_cmds.push(WorkerCommand::PreviewRestore);
                            }
                            if secondary_button(ui, "取消任务", toolbar_idle).clicked() {
                                toolbar_cmds.push(WorkerCommand::CancelAll);
                            }
                        }
                        if let Some(p) = &toolbar_progress {
                            ui.label(
                                RichText::new(format!(
                                    "{}{} ({}/{})",
                                    p.stage,
                                    if p.repo_id.is_empty() {
                                        String::new()
                                    } else {
                                        format!(": {}", p.repo_id)
                                    },
                                    p.done,
                                    p.total
                                ))
                                .size(theme::FONT_SMALL)
                                .color(theme::primary()),
                            );
                        }
                    });
                });
            });
        for command in toolbar_cmds {
            self.cmd(command);
        }

        // 切换外观：先画（apply 只改 Style/Visuals，同一帧生效），再写回配置。
        // 落盘失败（例如 root_path 为空导致校验不过）只提示，不回滚——用户的
        // 视觉选择立刻生效，比"点了没反应"更合理。
        if let Some(next) = theme_toggle {
            theme::apply(ctx, next);
            self.config.ui.theme = next.as_str().to_string();
            if let Err(e) = self.write_config_only() {
                self.notice = Some(format!("外观已切换，但未能写入配置: {}", e));
            }
        }

        // 在闭包外把列表数据算成拥有所有权的纯数据：
        // 闭包内若既持有 self.visible_repos() 的 &self 又修改 self.selected，会触发借用冲突。
        let notice_text = self.notice.clone();
        let config_path_text = self.config_path.to_string_lossy().to_string();
        let recovery = self.recovery.clone();
        let summary = self.summary.clone();
        let repos_empty = self.config.repos.is_empty();
        let total_repos = self.config.repos.len();
        let enabled_repos = self.config.repos.iter().filter(|r| r.enabled).count();
        // 异常数只统计已启用仓库：禁用仓库不参与批量操作，算进告警只会误导。
        let problem_count = self
            .config
            .repos
            .iter()
            .filter(|r| r.enabled)
            .filter(|r| match self.states.get(&r.id) {
                Some(s) => !s.exists || s.conflicted > 0 || s.is_dirty,
                None => false,
            })
            .count();
        let rows: Vec<RepoRow> = self
            .visible_repos()
            .into_iter()
            .map(|repo| {
                let status = self.states.get(&repo.id).cloned().unwrap_or_default();
                let branch = if status.is_git_repository {
                    if status.is_detached_head {
                        "detached".into()
                    } else {
                        status.branch.clone()
                    }
                } else {
                    "未克隆".into()
                };
                let ahead = status
                    .ahead
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "?".into());
                let behind = status
                    .behind
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "?".into());
                let changes = format!(
                    "{}/{}/{}/{}/{}",
                    status.staged,
                    status.modified,
                    status.untracked,
                    status.deleted,
                    status.conflicted
                );
                let (badge_text, badge_fg, badge_bg) = status_badge(&status);
                let fetch = status
                    .last_fetch_at
                    .map(|ts| ts.to_string())
                    .unwrap_or_else(|| "从未".into());
                let path = self.config.repo_path(repo).to_string_lossy().to_string();
                let sub = if status.note.is_empty() {
                    "远程状态可能过期：请先 Fetch".into()
                } else {
                    status.note.clone()
                };
                RepoRow {
                    id: repo.id.clone(),
                    label: repo.label().to_string(),
                    checked: self.selected.contains(&repo.id),
                    branch,
                    ahead,
                    behind,
                    changes,
                    badge_text: badge_text.to_string(),
                    badge_fg,
                    badge_bg,
                    fetch,
                    path,
                    sub: if !status.note.is_empty() || !status.remote_fresh {
                        Some(sub)
                    } else {
                        None
                    },
                }
            })
            .collect();
        let mut selection_changes: Vec<(String, bool)> = Vec::new();

        // 设置页占满窗口，日志面板只在概览页出现。
        // 面板必须先于 CentralPanel 添加，否则 CentralPanel 会先占满可用区域。
        if self.page == Page::Overview {
            egui::TopBottomPanel::bottom("logs")
                .resizable(true)
                .default_height(140.0)
                .frame(
                    Frame::NONE
                        .fill(theme::surface())
                        .inner_margin(Margin::symmetric(12, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("操作日志（已脱敏）")
                                .size(theme::FONT_SMALL)
                                .color(theme::muted()),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if secondary_button(ui, "清空", !self.logs.is_empty()).clicked() {
                                self.logs.clear();
                            }
                        });
                    });
                    ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                        for line in &self.logs {
                            ui.label(
                                RichText::new(line)
                                    .monospace()
                                    .size(theme::FONT_SMALL)
                                    .color(log_color(line)),
                            );
                        }
                    });
                });
        }

        if self.page == Page::Settings {
            // 设置中心独立成页：左侧分区导航 + 右侧内容，宽度全给仓库表与表单。
            egui::SidePanel::left("settings_nav")
                .frame(
                    Frame::NONE
                        .fill(theme::surface())
                        .inner_margin(Margin::symmetric(10, 10)),
                )
                .exact_width(152.0)
                .resizable(false)
                .show(ctx, |ui| self.ui_settings_nav(ui));
            egui::CentralPanel::default()
                .frame(
                    Frame::NONE
                        .fill(theme::bg())
                        .inner_margin(Margin::symmetric(14, 10)),
                )
                .show(ctx, |ui| self.ui_settings_body(ui));
        } else {
            egui::CentralPanel::default()
                .frame(
                    Frame::NONE
                        .fill(theme::bg())
                        .inner_margin(Margin::symmetric(12, 8)),
                )
                .show(ctx, |ui| {
                    if let Some(notice) = &notice_text {
                        notice_bar(ui, notice);
                    }

                    ui.horizontal(|ui| {
                        ui.label(RichText::new("筛选").size(theme::FONT_SMALL).color(theme::muted()));
                        ui.add(
                            TextEdit::singleline(&mut self.filter)
                                .hint_text("名称 / 标签 / 分支 / 路径")
                                .desired_width(220.0),
                        );
                        ui.checkbox(&mut self.only_problems, "只看异常");
                        if !self.filter.is_empty() || self.only_problems {
                            if secondary_button(ui, "清除", true).clicked() {
                                self.filter.clear();
                                self.only_problems = false;
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("配置文件 {}", config_path_text))
                                    .size(theme::FONT_SMALL)
                                    .color(theme::muted()),
                            );
                        });
                    });

                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        count_chip(ui, "全部", total_repos, theme::text());
                        count_chip(ui, "启用", enabled_repos, theme::success());
                        count_chip(ui, "异常", problem_count, theme::warning());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(summary) = &summary {
                                ui.label(
                                    RichText::new(format!(
                                        "上次批次: 总 {} · 成功 {} · 失败 {} · 冲突 {} · 取消 {} · 跳过 {}",
                                        summary.total,
                                        summary.succeeded,
                                        summary.failed,
                                        summary.conflicted,
                                        summary.cancelled,
                                        summary.skipped
                                    ))
                                    .size(theme::FONT_SMALL)
                                    .color(theme::muted()),
                                );
                            }
                        });
                    });

                    if !recovery.is_empty() {
                        ui.collapsing(
                            RichText::new(format!("启动恢复提示 ({})", recovery.len()))
                                .size(theme::FONT_SMALL)
                                .color(theme::warning()),
                            |ui| {
                                for hint in &recovery {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&hint.repo_id).strong());
                                        ui.label(
                                            RichText::new(format!(
                                                "{} / {}",
                                                hint.operation, hint.state
                                            ))
                                            .size(theme::FONT_SMALL)
                                            .color(theme::muted()),
                                        );
                                    });
                                    ui.label(RichText::new(&hint.hint).size(theme::FONT_SMALL));
                                }
                                ui.label(
                                    RichText::new(
                                        "本工具不会自动 abort/reset/clean，请勿盲目重复执行破坏性操作。",
                                    )
                                    .size(theme::FONT_SMALL)
                                    .color(theme::danger()),
                                );
                            },
                        );
                    }

                    ui.add_space(4.0);
                    // 字号调大后 8 列在窄窗口放不下，横竖都允许滚动，别把列挤扁。
                    ScrollArea::both().auto_shrink([false, true]).show(ui, |ui| {
                        Grid::new("repositories")
                            .striped(true)
                            .min_col_width(0.0)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                for title in [
                                    "选择",
                                    "仓库",
                                    "分支",
                                    "领先 · 落后",
                                    "变更 暂/改/新/删/冲",
                                    "状态",
                                    "最近 Fetch",
                                    "本地路径",
                                ] {
                                    ui.label(
                                        RichText::new(title).size(theme::FONT_SMALL).color(theme::soft()),
                                    );
                                }
                                ui.end_row();

                                for row in &rows {
                                    let mut checked = row.checked;
                                    if ui.checkbox(&mut checked, "").changed() {
                                        selection_changes.push((row.id.clone(), checked));
                                    }
                                    ui.label(&row.label);
                                    ui.label(RichText::new(&row.branch).size(theme::FONT_SMALL));
                                    ui.label(
                                        RichText::new(format!("↑{} ↓{}", row.ahead, row.behind))
                                            .size(theme::FONT_SMALL)
                                            .monospace()
                                            .color(theme::muted()),
                                    );
                                    ui.label(RichText::new(&row.changes).size(theme::FONT_SMALL).monospace());
                                    badge(ui, &row.badge_text, row.badge_fg, row.badge_bg);
                                    ui.label(
                                        RichText::new(&row.fetch).size(theme::FONT_SMALL).color(theme::muted()),
                                    );
                                    ui.label(
                                        RichText::new(&row.path).size(theme::FONT_SMALL).color(theme::muted()),
                                    );
                                    ui.end_row();

                                    if let Some(sub) = &row.sub {
                                        ui.label("");
                                        ui.label(
                                            RichText::new(sub).size(theme::FONT_SMALL).color(theme::muted()),
                                        );
                                        for _ in 0..6 {
                                            ui.label("");
                                        }
                                        ui.end_row();
                                    }
                                }
                            });

                        if repos_empty {
                            ui.add_space(12.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("配置里还没有仓库")
                                        .size(theme::FONT_BODY)
                                        .color(theme::text()),
                                );
                                ui.label(
                                    RichText::new(
                                        "打开「仓库管理」新增：填名称、仓库地址、本地文件夹即可，文件夹不存在会自动创建。",
                                    )
                                    .size(theme::FONT_SMALL)
                                    .color(theme::muted()),
                                );
                                if primary_button(ui, "打开仓库管理", true).clicked() {
                                    self.page = Page::Settings;
                                    self.settings_tab = SettingsTab::Repos;
                                }
                            });
                        }
                    });
                });
        }

        // 闭包结束后再应用选择变更，避免与列表渲染时的不可变借用冲突。
        for (id, checked) in selection_changes {
            if checked {
                self.selected.insert(id);
            } else {
                self.selected.remove(&id);
            }
        }

        self.show_auth_window(ctx);
        self.show_conflict_window(ctx);
        self.show_commit_window(ctx);
        self.show_ai_send_window(ctx);
        self.show_restore_window(ctx);
        self.show_repo_form_window(ctx);
        self.show_scan_window(ctx);
    }
}

impl GitManagerApp {
    fn show_auth_window(&mut self, ctx: &egui::Context) {
        let Some(auth) = self.auth.as_mut() else {
            return;
        };
        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        Window::new("需要认证")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("仓库: {}", auth.req.repo_id));
                ui.label(format!("地址: {}", auth.req.url));
                ui.label(format!("域名: {}", auth.req.domain));
                ui.separator();
                ui.label("用户名");
                ui.add(TextEdit::singleline(&mut auth.username).hint_text("username"));
                ui.label("密码 / Token");
                ui.add(
                    TextEdit::singleline(&mut auth.password)
                        .password(true)
                        .hint_text("password or token"),
                );
                ui.checkbox(
                    &mut auth.remember,
                    "保存到系统密钥环（下次同 Profile 静默通过）",
                );
                ui.horizontal(|ui| {
                    submit = ui.button("确定").clicked();
                    cancel = ui.button("取消").clicked();
                });
            });
        let task_id = auth.req.task_id.clone();
        if submit {
            let user = auth.username.clone();
            let pass = auth.password.clone();
            let remember = auth.remember;
            self.reply(WorkerReply::Auth(AuthResponse::Credentials {
                username: user,
                password: pass,
                remember,
                task_id,
            }));
            self.auth = None;
            ctx.request_repaint();
        } else if cancel || !open {
            self.reply(WorkerReply::Auth(AuthResponse::Cancel { task_id }));
            self.auth = None;
            ctx.request_repaint();
        }
    }

    fn show_conflict_window(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.conflict.as_mut() else {
            return;
        };
        let mut open = true;
        let mut action: Option<ConflictAction> = None;

        Window::new(format!(
            "冲突处理 - {} / {}",
            modal.data.repo_id, modal.data.file_path
        ))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .min_size([640.0, 480.0])
            .show(ctx, |ui| {
                if modal.data.external_only {
                    ui.colored_label(
                        theme::danger(),
                        format!(
                            "{}，无法进行文本编辑。请使用外部合并工具处理。",
                            modal.data.reason
                        ),
                    );
                    ui.label(&modal.data.file_path);
                    if ui.button("标记为手动处理").clicked() {
                        action = Some(ConflictAction::Manual);
                    }
                    if ui.button("取消本次操作").clicked() {
                        action = Some(ConflictAction::Cancel);
                    }
                    return;
                }
                if modal.data.blocks.is_empty() {
                    ui.label("未解析出冲突块，请手动检查文件。");
                } else {
                    let len = modal.data.blocks.len();
                    let idx = modal.index.min(len - 1);
                    ui.label(format!("冲突 {}/{}", idx + 1, len));
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.strong("本地 (ours)");
                            ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                                ui.monospace(modal.data.blocks[idx].ours.as_str());
                            });
                        });
                        ui.separator();
                        ui.vertical(|ui| {
                            ui.strong("远程 (theirs)");
                            ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                                ui.monospace(modal.data.blocks[idx].theirs.as_str());
                            });
                        });
                    });
                    ui.separator();
                    ui.label("共同祖先 (base)");
                    ScrollArea::vertical().max_height(80.0).show(ui, |ui| {
                        ui.monospace(modal.data.blocks[idx].base.as_str());
                    });
                    ui.separator();
                    ui.label("合并结果（可编辑）");
                    ui.add(
                        TextEdit::multiline(&mut modal.data.blocks[idx].resolved)
                            .desired_rows(6)
                            .font(egui::TextStyle::Monospace),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("接受左侧").clicked() {
                            modal.data.blocks[idx].resolved = modal.data.blocks[idx].ours.clone();
                        }
                        if ui.button("接受右侧").clicked() {
                            modal.data.blocks[idx].resolved = modal.data.blocks[idx].theirs.clone();
                        }
                        if ui.button("上一块").clicked() && idx > 0 {
                            modal.index = idx - 1;
                        }
                        if ui.button("下一块").clicked() && idx + 1 < len {
                            modal.index = idx + 1;
                        }
                    });
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("完成并写回").clicked() {
                        action = Some(ConflictAction::Finish);
                    }
                    if ui.button("标记为手动处理").clicked() {
                        action = Some(ConflictAction::Manual);
                    }
                    if ui.button("取消").clicked() {
                        action = Some(ConflictAction::Cancel);
                    }
                });
            });

        let cancel = matches!(action, Some(ConflictAction::Cancel)) || !open;
        let task_id = modal.data.task_id.clone();
        match action {
            Some(ConflictAction::Finish) => {
                let content = merge::apply_resolutions(&modal.data.raw, &modal.data.blocks);
                self.reply(WorkerReply::Conflict(ConflictResolution::Edited {
                    content,
                    task_id,
                }));
                self.conflict = None;
                ctx.request_repaint();
            }
            Some(ConflictAction::Manual) => {
                self.reply(WorkerReply::Conflict(ConflictResolution::Manual {
                    task_id,
                }));
                self.conflict = None;
                ctx.request_repaint();
            }
            _ if cancel => {
                self.reply(WorkerReply::Conflict(ConflictResolution::Cancel {
                    task_id,
                }));
                self.conflict = None;
                ctx.request_repaint();
            }
            _ => {}
        }
    }

    fn show_commit_window(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.commit.as_mut() else {
            return;
        };
        let mut open = true;
        let mut accept = false;
        let mut skip = false;
        Window::new(format!("确认 Commit Message - {}", modal.req.repo_id))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .min_size([520.0, 360.0])
            .show(ctx, |ui| {
                let source = if modal.req.from_ai {
                    "AI 生成（已经用户确认发送）"
                } else {
                    "模板降级（AI 未启用 / 被拒绝 / 不可用）"
                };
                ui.label(source);
                ui.label(format!(
                    "发送字节数: {} · 脱敏: {}",
                    modal.req.sent_bytes,
                    if modal.req.redacted {
                        "是（启发式，不保证完全）"
                    } else {
                        "否"
                    }
                ));
                if !modal.req.endpoint.is_empty() {
                    ui.label(format!("AI 端点: {}", modal.req.endpoint));
                }
                ui.label(format!("变更文件数: {}", modal.req.changed_files.len()));
                ScrollArea::vertical().max_height(100.0).show(ui, |ui| {
                    for f in &modal.req.changed_files {
                        ui.monospace(f.as_str());
                    }
                });
                ui.separator();
                ui.label("Commit message（可编辑，确认后才会创建提交）");
                ui.add(TextEdit::multiline(&mut modal.message).desired_rows(4));
                ui.horizontal(|ui| {
                    accept = ui.button("确认提交").clicked();
                    skip = ui.button("跳过提交").clicked();
                });
            });
        let task_id = modal.req.task_id.clone();
        if accept {
            let msg = modal.message.clone();
            self.reply(WorkerReply::CommitMessage(CommitMessageResponse::Accept {
                message: msg,
                task_id,
            }));
            self.commit = None;
            ctx.request_repaint();
        } else if skip || !open {
            self.reply(WorkerReply::CommitMessage(CommitMessageResponse::Skip {
                task_id,
            }));
            self.commit = None;
            ctx.request_repaint();
        }
    }

    fn show_ai_send_window(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.ai_send.as_mut() else {
            return;
        };
        let mut open = true;
        let mut allow = false;
        let mut deny = false;
        Window::new(format!("AI 发送确认 - {}", modal.repo_id))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("即将把已暂存的 diff 发送到以下服务：");
                ui.label(format!("服务商 endpoint: {}", modal.endpoint));
                ui.label(format!("模型: {}", modal.model));
                ui.label(format!(
                    "文件数: {} · 字节数: {}",
                    modal.file_count, modal.bytes
                ));
                if modal.redacted {
                    ui.colored_label(
                        theme::warning(),
                        "检测到疑似凭证并已脱敏；脱敏为启发式，不保证覆盖全部秘密。",
                    );
                }
                ui.colored_label(
                    theme::muted(),
                    "日志不会记录 diff、API Key 或 Authorization。",
                );
                ui.horizontal(|ui| {
                    allow = ui.button("允许发送").clicked();
                    deny = ui.button("拒绝（用本地模板）").clicked();
                });
            });
        let task_id = modal.task_id.clone();
        if allow || deny || !open {
            self.reply(WorkerReply::AiSend {
                task_id,
                allow: allow && !deny && open,
            });
            self.ai_send = None;
            ctx.request_repaint();
        }
    }

    fn show_restore_window(&mut self, ctx: &egui::Context) {
        let Some(items) = self.restore.as_mut() else {
            return;
        };
        let mut open = true;
        let mut to_recover: Vec<String> = Vec::new();
        // 闭包内不能借用 self（items 已可变借用 self.restore），命令延后执行。
        let mut pending_cmd: Option<WorkerCommand> = None;
        Window::new("恢复预览")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([720.0, 520.0])
            .show(ctx, |ui| {
                ui.label("预览只读；只有「缺失」分类可被 Clone，其余分类不会被覆盖或改写 remote。");
                ScrollArea::vertical().show(ui, |ui| {
                    for item in items.iter() {
                        ui.horizontal(|ui| {
                            ui.strong(&item.repo_id);
                            ui.label(format!("[{}]", item.category.label()));
                            if item.category.can_clone() && ui.button("选中 Clone").clicked() {
                                to_recover.push(item.repo_id.clone());
                            }
                        });
                        ui.label(&item.path);
                        ui.colored_label(theme::muted(), &item.detail);
                        ui.separator();
                    }
                });
                if ui.button("Clone 选中的缺失仓库").clicked() && !to_recover.is_empty() {
                    pending_cmd = Some(WorkerCommand::Recover(to_recover.clone()));
                }
            });
        if !open {
            self.restore = None;
        }
        if let Some(command) = pending_cmd {
            self.cmd(command);
        }
    }

    // ------------------------------------------------------------ 设置中心 ---

    /// 左侧分区导航。校验结果就地显示，避免用户切到「高级」才知道配置坏了。
    fn ui_settings_nav(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("管理").size(theme::FONT_SMALL).color(theme::soft()));
        ui.add_space(4.0);

        let tabs = [
            (SettingsTab::Repos, format!("仓库  {}", self.config.repos.len())),
            (SettingsTab::General, "常规设置".to_string()),
            (
                SettingsTab::Auth,
                format!("认证 Profile  {}", self.config.auth.profiles.len()),
            ),
            (SettingsTab::Advanced, "高级 · TOML".to_string()),
        ];
        for (tab, label) in tabs {
            let selected = self.settings_tab == tab;
            // 选中项底色是 PRIMARY_DIM（暗蓝），主色原样画上去只有 4.6:1；
            // 提一档才和未选中项的正文白字拉开但同样清楚。
            let color = if selected {
                theme::on_tint(theme::primary())
            } else {
                theme::text()
            };
            let text = RichText::new(label).size(theme::FONT_BODY).color(color);
            if ui
                .add_sized(
                    [132.0, 26.0],
                    egui::SelectableLabel::new(selected, text),
                )
                .clicked()
            {
                self.settings_tab = tab;
            }
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        ui.label(RichText::new("状态").size(theme::FONT_SMALL).color(theme::soft()));
        let validation = config::validate(&self.config);
        if validation.ok() {
            ui.label(RichText::new("配置校验通过").size(theme::FONT_SMALL).color(theme::success()));
        } else {
            ui.label(
                RichText::new(format!("{} 项配置错误", validation.errors.len()))
                    .size(theme::FONT_SMALL)
                    .color(theme::danger()),
            );
        }
        ui.add_space(4.0);
        ui.label(RichText::new("根目录").size(theme::FONT_SMALL).color(theme::soft()));
        ui.label(
            RichText::new(&self.config.root_path)
                .size(theme::FONT_SMALL)
                .color(theme::muted()),
        );
    }

    fn ui_settings_body(&mut self, ui: &mut egui::Ui) {
        if let Some(notice) = self.notice.clone() {
            notice_bar(ui, &notice);
            ui.add_space(2.0);
        }
        match self.settings_tab {
            SettingsTab::Repos => self.ui_tab_repos(ui),
            SettingsTab::General => self.ui_tab_general(ui),
            SettingsTab::Auth => self.ui_tab_auth(ui),
            SettingsTab::Advanced => self.ui_tab_advanced(ui),
        }
    }

    /// 仓库列表：增 / 改 / 删 / 启停，全在这里完成。
    fn ui_tab_repos(&mut self, ui: &mut egui::Ui) {
        let mut actions: Vec<RepoListAction> = Vec::new();
        let mut enable_toggles: Vec<(usize, bool)> = Vec::new();

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("仓库管理").size(theme::FONT_HEADING).strong());
                ui.label(
                    RichText::new(format!("根目录 {}", self.config.root_path))
                        .size(theme::FONT_SMALL)
                        .color(theme::muted()),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if primary_button(ui, "新增仓库", true).clicked() {
                    actions.push(RepoListAction::New);
                }
                // 已有仓库的人第一次进场，用的是这个按钮而不是逐个「新增仓库」。
                if secondary_button(ui, "扫描根目录", true).clicked() {
                    actions.push(RepoListAction::Scan);
                }
            });
        });
        ui.label(
            RichText::new(
                "本地文件夹填相对路径＝根目录下的多级子目录（如 team/api）；填绝对路径（如 D:/repos/api）则原样使用。目录不存在会自动创建。",
            )
            .size(theme::FONT_SMALL)
            .color(theme::muted()),
        );
        ui.add_space(6.0);

        let table_height = (ui.available_height() - 44.0).max(120.0);
        // 同上：字号变大后「本地文件夹」「标签」容易顶到右边界，允许横向滚动。
        ScrollArea::both()
            .auto_shrink([false, true])
            .max_height(table_height)
            .show(ui, |ui| {
                Grid::new("repo_settings")
                    .striped(true)
                    .min_col_width(0.0)
                    .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    for title in [
                        "启用",
                        "名称 / 仓库地址",
                        "分支",
                        "本地文件夹",
                        "标签",
                        "操作",
                    ] {
                        ui.label(RichText::new(title).size(theme::FONT_SMALL).color(theme::soft()));
                    }
                    ui.end_row();

                    for (index, repo) in self.config.repos.iter().enumerate() {
                        let mut enabled = repo.enabled;
                        if ui.checkbox(&mut enabled, "").changed() {
                            enable_toggles.push((index, enabled));
                        }
                        ui.vertical(|ui| {
                            let color = if repo.enabled {
                                theme::text()
                            } else {
                                theme::muted()
                            };
                            ui.label(RichText::new(repo.label()).size(theme::FONT_BODY).color(color));
                            ui.label(
                                RichText::new(&repo.remote_url).size(theme::FONT_SMALL).color(theme::muted()),
                            );
                        });
                        ui.label(
                            RichText::new(repo.branch()).size(theme::FONT_SMALL).color(theme::muted()),
                        );
                        let path = self.config.repo_path(repo).to_string_lossy().to_string();
                        ui.vertical(|ui| {
                            chip(
                                ui,
                                if repo.local_path.is_some() {
                                    "绝对路径"
                                } else {
                                    "根目录 + 子路径"
                                },
                            );
                            ui.label(RichText::new(&path).size(theme::FONT_SMALL).color(theme::muted()));
                        });
                        ui.horizontal(|ui| {
                            if repo.tags.is_empty() {
                                ui.label(RichText::new("—").size(theme::FONT_SMALL).color(theme::muted()));
                            }
                            for tag in &repo.tags {
                                chip(ui, tag);
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui.link("编辑").clicked() {
                                actions.push(RepoListAction::Edit(index));
                            }
                            if ui
                                .link(RichText::new("删除").color(theme::danger()))
                                .clicked()
                            {
                                actions.push(RepoListAction::Delete(index));
                            }
                        });
                        ui.end_row();
                    }
                });
        });

        if let Some(index) = self.confirm_delete {
            if let Some(repo) = self.config.repos.get(index) {
                let name = repo.label().to_string();
                Frame::NONE
                    .fill(theme::danger_bg())
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "确认从配置里删除「{}」？磁盘目录不动。",
                                    name
                                ))
                                .size(theme::FONT_SMALL)
                                .color(theme::on_tint(theme::danger())),
                            );
                            if danger_button(ui, "确认删除", true).clicked() {
                                actions.push(RepoListAction::DeleteConfirmed(index));
                            }
                            if secondary_button(ui, "取消", true).clicked() {
                                actions.push(RepoListAction::CancelDelete);
                            }
                        });
                    });
            }
        } else {
            ui.label(
                RichText::new(format!(
                    "共 {} 个仓库 · 启用 {} 个。删除只移除配置，磁盘目录保持不变。",
                    self.config.repos.len(),
                    self.config.repos.iter().filter(|r| r.enabled).count()
                ))
                .size(theme::FONT_SMALL)
                .color(theme::muted()),
            );
        }

        for (index, enabled) in enable_toggles {
            if let Some(repo) = self.config.repos.get_mut(index) {
                repo.enabled = enabled;
            }
            if let Err(e) = self.persist_config() {
                self.notice = Some(e);
            }
        }
        for action in actions {
            match action {
                RepoListAction::New => {
                    self.repo_form = Some(RepoForm::empty());
                }
                RepoListAction::Scan => self.run_scan(),
                RepoListAction::Edit(index) => {
                    if let Some(repo) = self.config.repos.get(index) {
                        self.repo_form = Some(RepoForm::from_repo(index, repo));
                    }
                }
                RepoListAction::Delete(index) => self.confirm_delete = Some(index),
                RepoListAction::DeleteConfirmed(index) => {
                    self.delete_repo(index);
                    self.confirm_delete = None;
                }
                RepoListAction::CancelDelete => self.confirm_delete = None,
            }
        }
    }

    fn ui_tab_general(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("常规设置").size(theme::FONT_HEADING).strong());
        ui.label(
            RichText::new("未点「保存并应用」前不会生效：工作线程仍按旧配置运行。外观除外，切换即生效。")
                .size(theme::FONT_SMALL)
                .color(theme::muted()),
        );
        ui.add_space(8.0);

        Grid::new("general_settings")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("仓库根目录");
                ui.add(
                    TextEdit::singleline(&mut self.config.root_path).desired_width(420.0),
                );
                ui.end_row();

                ui.label("本地状态刷新间隔（秒，0 关闭）");
                ui.add(
                    egui::DragValue::new(&mut self.config.status_refresh_seconds)
                        .range(0..=3600)
                        .speed(1.0),
                );
                ui.end_row();

                ui.label("外观");
                ComboBox::from_id_salt("theme_mode")
                    .selected_text(theme::Mode::parse(&self.config.ui.theme).label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.config.ui.theme, "dark".to_string(), "黑夜");
                        ui.selectable_value(&mut self.config.ui.theme, "light".to_string(), "白天");
                    });
                ui.end_row();

                ui.label("拉取策略");
                ComboBox::from_id_salt("pull_strategy")
                    .selected_text(self.config.git.default_pull_strategy.clone())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.config.git.default_pull_strategy,
                            "ff_only".to_string(),
                            "ff_only（仅快进，不产生合并提交）",
                        );
                        ui.selectable_value(
                            &mut self.config.git.default_pull_strategy,
                            "merge".to_string(),
                            "merge（显式合并，冲突需确认）",
                        );
                    });
                ui.end_row();

                ui.label("Fetch 清理失效远程分支");
                ui.checkbox(&mut self.config.git.fetch_prune, "启用 prune");
                ui.end_row();

                ui.label("AI Commit");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.config.ai.enabled, "启用（默认关闭）");
                    ui.add(
                        TextEdit::singleline(&mut self.config.ai.model)
                            .desired_width(160.0)
                            .hint_text("模型名"),
                    );
                });
                ui.end_row();

                ui.label("AI endpoint");
                ui.add(
                    TextEdit::singleline(&mut self.config.ai.endpoint).desired_width(420.0),
                );
                ui.end_row();
            });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if primary_button(ui, "保存并应用", true).clicked() {
                match self.persist_config() {
                    Ok(()) => {
                        // 刚指定根目录、仓库表还是空的：此时自动扫一次，省掉用户再点
                        // 「扫描根目录」。已有仓库时不打扰。
                        self.auto_scan();
                        self.notice = Some(if self.scan.is_some() {
                            "配置已保存。根目录下发现已有仓库，请确认要导入哪些。".into()
                        } else {
                            "配置已校验、保存并重新加载".into()
                        });
                    }
                    Err(e) => self.notice = Some(e),
                }
            }
            if secondary_button(ui, "从磁盘重新加载", true).clicked() {
                self.reload_config();
            }
        });
    }

    /// 认证 Profile 只读展示：编辑全部走「高级 · TOML」，避免两套写入路径互相覆盖。
    fn ui_tab_auth(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("认证 Profile").size(theme::FONT_HEADING).strong());
        ui.label(
            RichText::new("密码 / PAT / 私钥内容不写入配置；此处只读，新增或修改请到「高级 · TOML」。")
                .size(theme::FONT_SMALL)
                .color(theme::muted()),
        );
        ui.add_space(8.0);

        if self.config.auth.profiles.is_empty() {
            ui.label(RichText::new("还没有认证 Profile。").size(theme::FONT_SMALL).color(theme::muted()));
            if secondary_button(ui, "去 TOML 添加", true).clicked() {
                self.settings_tab = SettingsTab::Advanced;
            }
            return;
        }

        ScrollArea::vertical().show(ui, |ui| {
            Grid::new("auth_profiles")
                .striped(true)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    for title in ["Profile", "host", "protocol", "凭证类型", "用户名"] {
                        ui.label(RichText::new(title).size(theme::FONT_SMALL).color(theme::soft()));
                    }
                    ui.end_row();
                    for profile in &self.config.auth.profiles {
                        ui.label(RichText::new(&profile.id).size(theme::FONT_BODY));
                        ui.label(RichText::new(&profile.host).size(theme::FONT_SMALL).color(theme::muted()));
                        ui.label(
                            RichText::new(&profile.protocol).size(theme::FONT_SMALL).color(theme::muted()),
                        );
                        chip(ui, &profile.credential_kind);
                        ui.label(
                            RichText::new(profile.username.clone().unwrap_or_else(|| "—".into()))
                                .size(theme::FONT_SMALL)
                                .color(theme::muted()),
                        );
                        ui.end_row();
                    }
                });
        });
    }

    fn ui_tab_advanced(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("高级 · TOML 原文本").size(theme::FONT_HEADING).strong());
        ui.label(
            RichText::new("表单覆盖不到的字段在这里改；保存前走同一套校验，不通过不落盘。密码 / Token / API Key 不写在这里。")
                .size(theme::FONT_SMALL)
                .color(theme::muted()),
        );
        ui.add_space(6.0);

        ScrollArea::vertical()
            .max_height((ui.available_height() - 110.0).max(160.0))
            .show(ui, |ui| {
                ui.add(
                    TextEdit::multiline(&mut self.config_text)
                        .desired_rows(18)
                        .desired_width(f32::INFINITY)
                        .font(egui::TextStyle::Monospace),
                );
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if primary_button(ui, "校验并保存", true).clicked() {
                match toml::from_str::<AppConfig>(&self.config_text) {
                    Ok(config) => match config::save(&self.config_path, &config) {
                        Ok(()) => {
                            self.config = config;
                            self.states.clear();
                            self.selected.clear();
                            self.cmd(WorkerCommand::ReloadConfig(self.config.clone()));
                            self.notice = Some("TOML 已校验、保存并重新加载".into());
                        }
                        Err(e) => self.notice = Some(e),
                    },
                    Err(e) => self.notice = Some(format!("TOML 解析失败: {}", e)),
                }
            }
            if secondary_button(ui, "恢复示例内容", true).clicked() {
                self.config_text = config::example_text();
            }
            if secondary_button(ui, "从当前配置生成", true).clicked() {
                self.config_text = toml::to_string_pretty(&self.config).unwrap_or_default();
            }
        });

        ui.add_space(8.0);
        ui.separator();
        ui.label(
            RichText::new("AI API Key（存入系统密钥环，不写入配置文件）")
                .size(theme::FONT_SMALL)
                .color(theme::muted()),
        );
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.ai_key_input)
                    .password(true)
                    .hint_text("sk-...")
                    .desired_width(280.0),
            );
            if secondary_button(ui, "保存 API Key", !self.ai_key_input.trim().is_empty()).clicked()
            {
                let key = self.ai_key_input.clone();
                self.cmd(WorkerCommand::SetAiKey(key));
                self.ai_key_input.clear();
                self.notice = Some("API Key 已提交保存".into());
            }
        });
    }

    // ------------------------------------------------------------ 仓库表单 ---

    fn show_repo_form_window(&mut self, ctx: &egui::Context) {
        let Some(form) = self.repo_form.as_mut() else {
            return;
        };
        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        let title = if form.edit_index.is_some() {
            "编辑仓库"
        } else {
            "新增仓库"
        };

        Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(480.0)
            .show(ctx, |ui| {
                Grid::new("repo_form")
                    .num_columns(2)
                    .spacing([10.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("名称");
                        ui.add(
                            TextEdit::singleline(&mut form.name)
                                .desired_width(340.0)
                                .hint_text("api-service"),
                        );
                        ui.end_row();

                        ui.label("仓库地址");
                        ui.add(
                            TextEdit::singleline(&mut form.url)
                                .desired_width(340.0)
                                .hint_text("git@github.com:acme/api-service.git"),
                        );
                        ui.end_row();

                        ui.label("本地文件夹");
                        ui.add(
                            TextEdit::singleline(&mut form.folder)
                                .desired_width(340.0)
                                .hint_text("相对 team/api　或　绝对 D:/repos/api"),
                        );
                        ui.end_row();

                        ui.label("默认分支");
                        ui.add(
                            TextEdit::singleline(&mut form.branch)
                                .desired_width(160.0)
                                .hint_text("main"),
                        );
                        ui.end_row();

                        ui.label("远程名");
                        ui.add(
                            TextEdit::singleline(&mut form.remote_name).desired_width(160.0),
                        );
                        ui.end_row();

                        ui.label("认证 Profile");
                        ComboBox::from_id_salt("repo_form_profile")
                            .selected_text(if form.profile.is_empty() {
                                "（不指定）".to_string()
                            } else {
                                form.profile.clone()
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut form.profile,
                                    String::new(),
                                    "（不指定）",
                                );
                                for profile in &self.config.auth.profiles {
                                    ui.selectable_value(
                                        &mut form.profile,
                                        profile.id.clone(),
                                        format!("{} · {}", profile.id, profile.host),
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label("标签");
                        ui.add(
                            TextEdit::singleline(&mut form.tags)
                                .desired_width(340.0)
                                .hint_text("后端, 核心（逗号分隔）"),
                        );
                        ui.end_row();

                        ui.label("启用");
                        ui.checkbox(&mut form.enabled, "参与批量操作");
                        ui.end_row();
                    });

                ui.add_space(4.0);
                ui.label(
                    RichText::new("文件夹不存在会自动创建；同名路径已是文件而非目录时直接报错。")
                        .size(theme::FONT_SMALL)
                        .color(theme::muted()),
                );
                if let Some(error) = &form.error {
                    ui.label(RichText::new(error).size(theme::FONT_SMALL).color(theme::danger()));
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    submit = primary_button(ui, "保存", true).clicked();
                    cancel = secondary_button(ui, "取消", true).clicked();
                });
            });

        if submit {
            if let Some(form) = self.repo_form.take() {
                self.commit_repo_form(form);
            }
        } else if cancel || !open {
            self.repo_form = None;
        }
    }

    /// 表单 → 配置：先建目录，全部成功才落盘；失败则回滚到提交前并就地报错。
    fn commit_repo_form(&mut self, mut form: RepoForm) {
        let repo = match self.repo_from_form(&form) {
            Ok(repo) => repo,
            Err(e) => {
                form.error = Some(e);
                self.repo_form = Some(form);
                return;
            }
        };

        let backup = self.config.repos.clone();
        let index = match form.edit_index.filter(|i| *i < self.config.repos.len()) {
            Some(i) => {
                self.config.repos[i] = repo;
                i
            }
            None => {
                self.config.repos.push(repo);
                self.config.repos.len() - 1
            }
        };

        let target = self.config.repos[index].clone();
        if let Err(e) = config::ensure_repo_dir(&self.config, &target) {
            self.config.repos = backup;
            form.error = Some(e);
            self.repo_form = Some(form);
            return;
        }

        match self.persist_config() {
            Ok(()) => {
                let path = self
                    .config
                    .repo_path(&self.config.repos[index])
                    .to_string_lossy()
                    .to_string();
                self.notice = Some(format!("仓库 {} 已保存，目录已就绪: {}", target.label(), path));
                self.repo_form = None;
            }
            Err(e) => {
                self.config.repos = backup;
                form.error = Some(e);
                self.repo_form = Some(form);
            }
        }
    }

    fn repo_from_form(&self, form: &RepoForm) -> Result<RepoConfig, String> {
        let name = form.name.trim();
        if name.is_empty() {
            return Err("名称不能为空".into());
        }
        let url = form.url.trim();
        if url.is_empty() {
            return Err("仓库地址不能为空".into());
        }
        if config::parse_remote(url).is_none() {
            return Err("仓库地址格式不受支持：需为 https://…、ssh://… 或 git@host:path".into());
        }
        let (local_path, subpath) = split_folder(&form.folder)?;

        // 编辑时沿用原 id（它可能被日志 / 密钥环 / journal 引用），新增时才派生。
        let id = match form.edit_index.and_then(|i| self.config.repos.get(i)) {
            Some(existing) => existing.id.clone(),
            None => unique_id(&slug_id(name), &self.config.repos),
        };

        let branch = form.branch.trim();
        let remote_name = form.remote_name.trim();
        let profile = form.profile.trim();

        Ok(RepoConfig {
            id,
            remote_url: url.to_string(),
            display_name: Some(name.to_string()),
            subpath,
            local_path,
            default_branch: if branch.is_empty() {
                None
            } else {
                Some(branch.to_string())
            },
            remote_name: if remote_name.is_empty() {
                "origin".into()
            } else {
                remote_name.to_string()
            },
            auth_profile_id: if profile.is_empty() {
                None
            } else {
                Some(profile.to_string())
            },
            tags: form
                .tags
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect(),
            enabled: form.enabled,
        })
    }

    /// 只落盘、不通知工作线程重载：用于外观这类不影响 git 行为的偏好。
    /// 走 persist_config 会把选中态和状态缓存全清掉——切个主题不该有这种副作用。
    fn write_config_only(&mut self) -> Result<(), String> {
        let validation = config::validate(&self.config);
        if !validation.ok() {
            return Err(validation.errors.join("；"));
        }
        config::save(&self.config_path, &self.config)?;
        self.config_text = toml::to_string_pretty(&self.config).unwrap_or_default();
        Ok(())
    }

    /// 校验 → 落盘 → 通知工作线程重载；任何一步失败都不会留下半套状态。
    fn persist_config(&mut self) -> Result<(), String> {
        let validation = config::validate(&self.config);
        if !validation.ok() {
            return Err(validation.errors.join("；"));
        }
        config::save(&self.config_path, &self.config)?;
        self.states.clear();
        self.selected.clear();
        self.config_text = toml::to_string_pretty(&self.config).unwrap_or_default();
        self.cmd(WorkerCommand::ReloadConfig(self.config.clone()));
        Ok(())
    }

    fn delete_repo(&mut self, index: usize) {
        if index >= self.config.repos.len() {
            return;
        }
        let removed = self.config.repos.remove(index);
        match self.persist_config() {
            Ok(()) => {
                self.notice = Some(format!(
                    "已删除仓库 {} 的配置；磁盘目录未改动",
                    removed.label()
                ))
            }
            Err(e) => {
                // 落盘失败就把内存改回去，避免界面显示已删、磁盘上还在。
                self.config.repos.insert(index, removed);
                self.notice = Some(format!("删除失败: {}", e));
            }
        }
    }

    fn reload_config(&mut self) {
        match config::load(&self.config_path) {
            Ok(config) => {
                self.config_text = toml::to_string_pretty(&config).unwrap_or_default();
                self.config = config;
                self.states.clear();
                self.selected.clear();
                self.cmd(WorkerCommand::ReloadConfig(self.config.clone()));
                self.notice = Some("已从磁盘重新加载配置".into());
            }
            Err(e) => self.notice = Some(e),
        }
    }
}

enum ConflictAction {
    Finish,
    Manual,
    Cancel,
}

/// 仓库列表里收集到的动作：表格渲染时只记录，渲染结束再改状态，避免借用冲突。
enum RepoListAction {
    New,
    /// 扫描 root_path 下已有的仓库并弹结果窗。
    Scan,
    Edit(usize),
    Delete(usize),
    DeleteConfirmed(usize),
    CancelDelete,
}

impl RepoForm {
    fn empty() -> Self {
        Self {
            edit_index: None,
            name: String::new(),
            url: String::new(),
            branch: String::new(),
            folder: String::new(),
            remote_name: "origin".into(),
            profile: String::new(),
            tags: String::new(),
            enabled: true,
            error: None,
        }
    }

    fn from_repo(index: usize, repo: &RepoConfig) -> Self {
        // 展示的必须是「配置里真实存的那个字段」：有 local_path 显示绝对路径，
        // 否则显示 subpath。若这里显示 root_path+subpath 的拼接结果，用户只改个
        // 分支名再保存，就会把相对配置悄悄变成绝对路径。
        let folder = repo
            .local_path
            .clone()
            .unwrap_or_else(|| repo.subpath.clone());
        Self {
            edit_index: Some(index),
            name: repo.label().to_string(),
            url: repo.remote_url.clone(),
            branch: repo.branch().to_string(),
            folder,
            remote_name: repo.remote_name.clone(),
            profile: repo.auth_profile_id.clone().unwrap_or_default(),
            tags: repo.tags.join(", "),
            enabled: repo.enabled,
            error: None,
        }
    }
}

/// 「本地文件夹」输入解析：绝对路径 → local_path；相对路径 → subpath。
///
/// 为什么一个输入框承担两种语义：用户的心智是「这个仓库放哪个文件夹」，
/// 让他先选"用根目录还是绝对路径"是多余的一步。判据只有 `Path::is_absolute`。
fn split_folder(folder: &str) -> Result<(Option<String>, String), String> {
    let folder = folder.trim();
    if folder.is_empty() {
        return Err("本地文件夹不能为空".into());
    }
    if Path::new(folder).is_absolute() {
        return Ok((Some(folder.to_string()), String::new()));
    }
    // 相对路径统一成 `/` 分隔，穿越与盘符问题交给 config::validate 统一裁决。
    Ok((None, folder.replace('\\', "/")))
}

/// 扫描结果的状态 → 徽章配色。与仓库状态同一套语义：
/// 绿=可直接用，蓝=已存在无需动作，琥珀=缺东西需补，红=不可用。
fn scan_status_colors(status: scan::ItemStatus) -> (Color32, Color32) {
    match status {
        scan::ItemStatus::Importable => (theme::success(), theme::success_bg()),
        scan::ItemStatus::Existing => (theme::on_tint(theme::primary()), theme::primary_dim()),
        scan::ItemStatus::NoRemote | scan::ItemStatus::UnsupportedRemote => {
            (theme::warning(), theme::warning_bg())
        }
        scan::ItemStatus::Bare | scan::ItemStatus::Unreadable => {
            (theme::on_tint(theme::danger()), theme::danger_bg())
        }
        scan::ItemStatus::RootItself => (theme::muted(), theme::surface_alt()),
    }
}

/// 扫描结果面板：`report` 是不可变结果，`checks` 与 `items` 等长、逐项对应。
struct ScanPanel {
    report: scan::ScanReport,
    checks: Vec<bool>,
    error: Option<String>,
}

impl ScanPanel {
    fn new(report: scan::ScanReport) -> Self {
        // 默认只勾「可导入」项：不可导入的勾上也没用，用户会以为按钮坏了。
        let checks = report.items.iter().map(|i| i.status.can_import()).collect();
        Self {
            report,
            checks,
            error: None,
        }
    }

    fn selected_count(&self) -> usize {
        self.checks
            .iter()
            .zip(&self.report.items)
            .filter(|(checked, item)| **checked && item.status.can_import())
            .count()
    }

    fn select_all(&mut self, on: bool) {
        for (checked, item) in self.checks.iter_mut().zip(&self.report.items) {
            *checked = on && item.status.can_import();
        }
    }
}

/// 名称 → 稳定 id、id 去重：手工新增与根目录扫描必须用同一套规则，
/// 因此实现在 `models::{slug_id, unique_id}`，这里直接复用。
/// 状态 → 徽章（文字, 前景, 底色）。优先级：阻断性状态 > 待办 > 干净。
fn status_badge(status: &RepoStatus) -> (&'static str, Color32, Color32) {
    if !status.exists || !status.is_git_repository {
        return ("未克隆", theme::purple(), theme::purple_bg());
    }
    if status.conflicted > 0 {
        return ("需处理冲突", theme::danger(), theme::danger_bg());
    }
    if status.operation_state.is_busy() {
        return ("进行中", theme::primary(), theme::primary_dim());
    }
    let ahead = status.ahead.unwrap_or(0);
    let behind = status.behind.unwrap_or(0);
    match (ahead > 0, behind > 0) {
        (true, true) => ("领先/落后", theme::warning(), theme::warning_bg()),
        (true, false) => ("待推送", theme::warning(), theme::warning_bg()),
        (false, true) => ("待拉取", theme::warning(), theme::warning_bg()),
        (false, false) => {
            if status.is_dirty {
                ("未提交", theme::muted(), theme::surface_alt())
            } else {
                ("已同步", theme::success(), theme::success_bg())
            }
        }
    }
}

/// 日志行按前缀上色：一眼能分清 ok / warn / err，而不是一片同色文字。
fn log_color(line: &str) -> Color32 {
    if line.starts_with('✘') || line.starts_with("[err") {
        theme::danger()
    } else if line.starts_with('⚠') || line.starts_with("[warn") {
        theme::warning()
    } else if line.starts_with('✔') || line.starts_with("[ok") {
        theme::success()
    } else {
        theme::text()
    }
}

fn notice_bar(ui: &mut egui::Ui, text: &str) {
    Frame::NONE
        .fill(theme::warning_bg())
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 7))
        // 加一圈描边：暗底 + 亮字之外再给个边界，长提示才不像"页面里的脏块"。
        .stroke(Stroke::new(1.0_f32, theme::warning().gamma_multiply(0.4)))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(theme::FONT_SMALL).color(theme::warning()));
        });
}

fn count_chip(ui: &mut egui::Ui, label: &str, count: usize, color: Color32) {
    ui.label(RichText::new(label).size(theme::FONT_SMALL).color(theme::muted()));
    ui.label(RichText::new(count.to_string()).size(theme::FONT_SMALL).color(color));
    ui.add_space(8.0);
}

/// 状态徽章：圆角小块。文字统一提亮，避免语义色压在自己的深底上看不清。
fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(theme::FONT_SMALL).color(theme::on_tint(fg)));
        });
}

/// 中性小标签（标签列、凭证类型）。比徽章再小一号，避免和状态徽章抢注意力。
fn chip(ui: &mut egui::Ui, text: &str) {
    Frame::NONE
        .fill(theme::surface_alt())
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(theme::FONT_TINY).color(theme::muted()));
        });
}

/// 主操作：蓝底深字。禁用时退回普通按钮，避免"看起来能点"。
fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    if enabled {
        ui.add(
            Button::new(RichText::new(text).color(theme::on_primary()))
                .fill(theme::primary())
                .corner_radius(CornerRadius::same(6)),
        )
    } else {
        ui.add_enabled(false, Button::new(text))
    }
}

fn secondary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(enabled, Button::new(text))
}

/// 危险操作：描红不填充，和主/次操作拉开距离。
fn danger_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let fg = if enabled { theme::danger() } else { theme::muted() };
    let border = if enabled { theme::danger() } else { theme::border() };
    ui.add_enabled(
        enabled,
        Button::new(RichText::new(text).color(fg)).stroke(Stroke::new(1.0_f32, border)),
    )
}
