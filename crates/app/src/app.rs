use egui::{Align, Color32, Context, Layout, RichText, Sense, Stroke, Vec2};
use newtools_core::{AppConfig, ConfigStore, CoreEvent, CoreRuntime, TaskHandle};
use newtools_clipboard::{ClipboardEntry, ClipboardStore, set_clipboard_text, watch_clipboard};
use newtools_search::{SearchOptions, SearchResult, SearchSummary, search_files};
use newtools_quicklook::{PreviewDocument, inspect_file};
use crossbeam_channel::Receiver;
use std::sync::mpsc::{self, Receiver as SearchReceiver, TryRecvError};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::{modules::{self, ModuleStatus, Page}, theme};

pub struct NewToolsApp {
    page: Page,
    show_about: bool,
    config: AppConfig,
    config_store: Option<ConfigStore>,
    runtime: CoreRuntime,
    events: Receiver<CoreEvent>,
    tasks: Vec<TaskHandle>,
    runtime_status: String,
    search_query: String,
    search_results: Vec<SearchResult>,
    search_receiver: Option<SearchReceiver<Result<SearchSummary, String>>>,
    search_status: String,
    clipboard_store_path: Option<PathBuf>,
    clipboard_task: Option<TaskHandle>,
    clipboard_entries: Vec<ClipboardEntry>,
    clipboard_status: String,
    last_clipboard_refresh: Instant,
    quicklook_path: String,
    quicklook_result: Option<PreviewDocument>,
    quicklook_texture: Option<egui::TextureHandle>,
    quicklook_receiver: Option<SearchReceiver<Result<PreviewDocument, String>>>,
    quicklook_status: String,
}

impl Default for NewToolsApp {
    fn default() -> Self {
        let config_store = ConfigStore::platform_default().ok();
        let config = config_store.as_ref()
            .and_then(|store| store.load().ok())
            .unwrap_or_default();
        let runtime = CoreRuntime::new();
        let events = runtime.events();
        let clipboard_store_path = config_store.as_ref()
            .and_then(|store| store.path().parent().map(|parent| parent.join("clipboard.db")));
        let mut app = Self {
            page: Page::Overview,
            show_about: false,
            config,
            config_store,
            runtime,
            events,
            tasks: Vec::new(),
            runtime_status: "后台任务运行时已就绪".to_owned(),
            search_query: String::new(),
            search_results: Vec::new(),
            search_receiver: None,
            search_status: "输入关键词后开始搜索用户目录".to_owned(),
            clipboard_store_path,
            clipboard_task: None,
            clipboard_entries: Vec::new(),
            clipboard_status: "剪贴板历史默认关闭".to_owned(),
            last_clipboard_refresh: Instant::now(),
            quicklook_path: String::new(),
            quicklook_result: None,
            quicklook_texture: None,
            quicklook_receiver: None,
            quicklook_status: "选择或输入文件路径以查看预览".to_owned(),
        };
        if app.config.clipboard_history_enabled {
            app.start_clipboard_monitor();
            app.refresh_clipboard_entries();
        }
        app
    }
}

impl eframe::App for NewToolsApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        for event in self.events.try_iter() {
            match event {
                CoreEvent::TaskStarted { name, .. } => self.runtime_status = format!("任务已启动：{name}"),
                CoreEvent::TaskProgress { message, fraction, .. } => {
                    self.runtime_status = format!("{message}（{:.0}%）", fraction * 100.0);
                }
                CoreEvent::TaskFinished { .. } => self.runtime_status = "后台任务已完成".to_owned(),
                CoreEvent::TaskCancelled { .. } => self.runtime_status = "后台任务已取消".to_owned(),
                CoreEvent::TaskFailed { message, .. } => self.runtime_status = format!("后台任务失败：{message}"),
            }
        }

        let completion = self.search_receiver.as_ref().and_then(|receiver| match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err("搜索任务通道已关闭".to_owned())),
            Err(TryRecvError::Empty) => None,
        });
        if let Some(result) = completion {
            self.search_receiver = None;
            match result {
                Ok(summary) => {
                    self.search_status = format!(
                        "扫描 {} 个条目，找到 {} 个匹配项{}",
                        summary.scanned_entries,
                        summary.results.len(),
                        if summary.truncated { "（已截取前 100 项）" } else { "" }
                    );
                    self.search_results = summary.results;
                }
                Err(error) => self.search_status = format!("搜索失败：{error}"),
            }
        }
        self.tasks.retain(|task| !task.is_finished());
        let quicklook_completion = self.quicklook_receiver.as_ref().and_then(|receiver| match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err("预览任务通道已关闭".to_owned())),
            Err(TryRecvError::Empty) => None,
        });
        if let Some(result) = quicklook_completion {
            self.quicklook_receiver = None;
            match result {
                Ok(document) => {
                    self.quicklook_status = format!("预览已加载：{}", document.file_name);
                    self.quicklook_texture = document.image.as_ref().map(|image| {
                        let color_image = egui::ColorImage::from_rgba_unmultiplied(
                            [image.width as usize, image.height as usize], &image.rgba);
                        ctx.load_texture("quicklook-image", color_image, egui::TextureOptions::LINEAR)
                    });
                    self.quicklook_result = Some(document);
                }
                Err(error) => self.quicklook_status = format!("预览失败：{error}"),
            }
        }
        if self.page == Page::Clipboard
            && self.config.clipboard_history_enabled
            && self.last_clipboard_refresh.elapsed() >= Duration::from_secs(1)
        {
            self.refresh_clipboard_entries();
        }
        if self.config.clipboard_history_enabled
            && self.clipboard_task.as_ref().is_some_and(|task| task.is_finished())
        {
            self.clipboard_status = "剪贴板监控已停止，请查看运行时诊断".to_owned();
        }

        if let Some(path) = ctx.input(|input| input.raw.dropped_files.iter().find_map(|file| file.path.clone())) {
            self.quicklook_path = path.display().to_string();
            self.page = Page::QuickLook;
            self.start_quicklook_preview();
        }

        self.top_bar(ctx);
        self.sidebar(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(28)))
            .show(ctx, |ui| self.content(ui));

        if self.show_about {
            egui::Window::new("关于 NewTools3000")
                .collapsible(false)
                .resizable(false)
                .open(&mut self.show_about)
                .show(ctx, |ui| {
                    ui.label(RichText::new("NewTools3000").size(20.0).strong());
                    ui.label("Rust + egui 重构版本");
                    ui.label("独立实现，不修改原 Tools3000 仓库。");
                    ui.label(RichText::new("当前阶段：egui、Rust Core 与文件搜索").color(theme::MUTED));
                });
        }
    }
}

impl NewToolsApp {
    fn top_bar(&mut self, ctx: &Context) {
        egui::TopBottomPanel::top("top_bar")
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(22, 13)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("T").size(22.0).strong().color(theme::ACCENT));
                    ui.label(RichText::new("NewTools3000").size(17.0).strong());
                    ui.add_space(22.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("关于").clicked() { self.show_about = true; }
                        ui.label(RichText::new("EGUI EDITION  ·  0.1.0").size(10.0).color(theme::MUTED));
                    });
                });
            });
    }

    fn sidebar(&mut self, ctx: &Context) {
        egui::SidePanel::left("navigation")
            .exact_width(232.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin {
                left: 14, right: 14, top: 22, bottom: 18,
            }))
            .show(ctx, |ui| {
                ui.label(RichText::new("工作台").size(11.0).strong().color(theme::MUTED));
                ui.add_space(10.0);
                self.nav_item(ui, Page::Overview, "⌂", "总览");
                ui.add_space(18.0);
                ui.label(RichText::new("功能模块").size(11.0).strong().color(theme::MUTED));
                ui.add_space(8.0);
                for module in modules::MODULES {
                    self.nav_item(ui, module.page, module.icon, module.title);
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.separator();
                    self.nav_item(ui, Page::Settings, "⚙", "设置");
                    ui.add_space(6.0);
                    ui.label(RichText::new("Rust · egui · Windows").size(10.0).color(theme::MUTED));
                });
            });
    }

    fn nav_item(&mut self, ui: &mut egui::Ui, page: Page, icon: &str, title: &str) {
        let selected = self.page == page;
        let fill = if selected { Color32::from_rgb(39, 66, 103) } else { Color32::TRANSPARENT };
        let response = ui.add_sized(
            Vec2::new(ui.available_width(), 38.0),
            egui::Button::new(
                RichText::new(format!("{icon}    {title}"))
                    .size(13.0)
                    .color(if selected { Color32::WHITE } else { theme::MUTED }),
            )
            .fill(fill)
            .stroke(Stroke::NONE),
        );
        if response.clicked() { self.page = page; }
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        match self.page {
            Page::Overview => self.overview(ui),
            Page::Search => self.search_page(ui),
            Page::Clipboard => self.clipboard_page(ui),
            Page::QuickLook => self.quicklook_page(ui),
            Page::Settings => self.settings(ui),
            page => self.module_page(ui, page),
        }
    }

    fn page_heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
        ui.label(RichText::new(title).size(27.0).strong());
        ui.add_space(5.0);
        ui.label(RichText::new(subtitle).size(13.0).color(theme::MUTED));
        ui.add_space(22.0);
    }

    fn overview(&mut self, ui: &mut egui::Ui) {
        Self::page_heading(ui, "欢迎使用 NewTools3000", "把日常桌面效率工具整合到一个轻量、原生的工作空间。");
        egui::Frame::new()
            .fill(theme::PANEL_ALT)
            .corner_radius(12)
            .inner_margin(22)
            .stroke(Stroke::new(1.0_f32, theme::BORDER))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Tools3000，重新构建").size(22.0).strong());
                    ui.add_space(8.0);
                    ui.label(RichText::new("以 Rust 为核心，以 egui 为界面。保留成熟的原生能力，逐步替换旧架构。").color(theme::MUTED));
                    ui.add_space(12.0);
                    if ui.button("查看功能模块  →").clicked() { self.page = Page::Search; }
                });
            });
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("功能模块").size(17.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new("引擎接入状态会明确标注，不展示虚假完成度").size(10.0).color(theme::MUTED));
            });
        });
        ui.add_space(12.0);
        egui::Grid::new("module_grid").num_columns(3).spacing([12.0, 12.0]).show(ui, |ui| {
            for (index, module) in modules::MODULES.iter().enumerate() {
                self.module_card(ui, module);
                if (index + 1) % 3 == 0 { ui.end_row(); }
            }
        });
    }

    fn module_card(&mut self, ui: &mut egui::Ui, module: &modules::ModuleInfo) {
        let width = (ui.available_width() - 28.0) / 3.0;
        let response = egui::Frame::new()
            .fill(theme::PANEL)
            .corner_radius(10)
            .stroke(Stroke::new(1.0_f32, theme::BORDER))
            .inner_margin(15)
            .show(ui, |ui| {
                ui.set_min_size(Vec2::new(width.max(150.0), 105.0));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(module.icon).size(20.0).color(theme::ACCENT));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(module.title).strong());
                        ui.label(RichText::new(module.subtitle).size(10.5).color(theme::MUTED));
                    });
                });
                ui.add_space(12.0);
                let (label, color) = match module.status {
                    ModuleStatus::Available => ("已可用", theme::GREEN),
                    ModuleStatus::Partial => ("部分可用", theme::AMBER),
                    ModuleStatus::EnginePending => ("引擎待接入", theme::AMBER),
                    ModuleStatus::NeedsWindowsBackend => ("待接入 Windows 后端", theme::AMBER),
                };
                ui.label(RichText::new(format!("● {label}")).size(10.0).color(color));
            });
        if response.response.interact(Sense::click()).clicked() { self.page = module.page; }
    }

    fn start_search(&mut self) {
        let query = self.search_query.trim().to_owned();
        if query.is_empty() {
            self.search_status = "请输入要查找的文件名或路径片段".to_owned();
            return;
        }
        for task in &self.tasks {
            task.cancel();
        }
        let (sender, receiver) = mpsc::channel();
        self.search_receiver = Some(receiver);
        self.search_results.clear();
        self.search_status = "正在扫描用户目录…".to_owned();
        let options = SearchOptions::user_locations();
        self.tasks.push(self.runtime.spawn("File search", move |context| {
            let result = search_files(&query, &options, || context.is_cancelled())
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
        }));
    }

    fn search_page(&mut self, ui: &mut egui::Ui) {
        Self::page_heading(ui, "极速搜索", "在用户目录中查找文件和文件夹。搜索在后台执行，可随时取消。");
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("输入文件名、应用名或路径片段")
                    .desired_width(480.0),
            );
            let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui.button("搜索").clicked() || enter { self.start_search(); }
            if ui.button("取消").clicked() {
                for task in &self.tasks { task.cancel(); }
                self.search_status = "正在取消搜索…".to_owned();
            }
        });
        ui.add_space(10.0);
        ui.label(RichText::new(&self.search_status).size(12.0).color(theme::MUTED));
        ui.add_space(12.0);
        egui::Frame::new()
            .fill(theme::PANEL)
            .corner_radius(10)
            .stroke(Stroke::new(1.0_f32, theme::BORDER))
            .inner_margin(12)
            .show(ui, |ui| {
                if self.search_results.is_empty() {
                    ui.add_space(12.0);
                    ui.label(RichText::new("暂无搜索结果").color(theme::MUTED));
                    ui.add_space(12.0);
                } else {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for result in &self.search_results {
                            let path = result.path.clone();
                            let name = result.name.clone();
                            let is_directory = result.is_directory;
                            ui.horizontal(|ui| {
                                ui.label(if is_directory { "▰" } else { "▤" });
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&name).strong());
                                    ui.label(RichText::new(path.display().to_string()).size(10.0).color(theme::MUTED));
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.button("打开").clicked() {
                                        if let Err(error) = open::that(&path) {
                                            self.search_status = format!("无法打开：{error}");
                                        }
                                    }
                                });
                            });
                            ui.separator();
                        }
                    });
                }
            });
    }


    fn persist_config(&mut self) {
        if let Some(store) = &self.config_store {
            if let Err(error) = store.save(&self.config) {
                self.clipboard_status = format!("保存设置失败：{error}");
            }
        }
    }

    fn start_clipboard_monitor(&mut self) {
        if self.clipboard_task.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let Some(database_path) = self.clipboard_store_path.clone() else {
            self.clipboard_status = "无法确定剪贴板数据库路径".to_owned();
            return;
        };
        self.clipboard_task = Some(self.runtime.spawn("Clipboard history monitor", move |context| {
            if let Err(error) = watch_clipboard(database_path, || context.is_cancelled()) {
                tracing::error!(%error, "Clipboard monitor stopped");
            }
        }));
        self.clipboard_status = "剪贴板记录已启用；仅保存文本内容".to_owned();
    }

    fn stop_clipboard_monitor(&mut self) {
        if let Some(task) = self.clipboard_task.take() {
            task.cancel();
        }
        self.clipboard_status = "剪贴板记录已暂停".to_owned();
    }

    fn refresh_clipboard_entries(&mut self) {
        self.last_clipboard_refresh = Instant::now();
        let Some(path) = self.clipboard_store_path.as_ref() else {
            self.clipboard_status = "无法确定剪贴板数据库路径".to_owned();
            return;
        };
        match ClipboardStore::open(path).and_then(|store| store.list(100)) {
            Ok(entries) => {
                self.clipboard_entries = entries;
                self.clipboard_status = format!("已加载 {} 条记录", self.clipboard_entries.len());
            }
            Err(error) => self.clipboard_status = format!("读取剪贴板历史失败：{error}"),
        }
    }

    fn clipboard_page(&mut self, ui: &mut egui::Ui) {
        Self::page_heading(ui, "剪贴板历史", "本地保存最近复制的文本，支持固定、复制和删除。");
        ui.label(
            RichText::new("隐私提醒：剪贴板可能包含密码、验证码和个人信息。记录默认关闭；启用后文本会以明文保存在本机 SQLite 数据库中，当前不会自动识别或排除密码内容。")
                .size(11.0)
                .color(theme::AMBER),
        );
        ui.add_space(10.0);

        let mut enabled = self.config.clipboard_history_enabled;
        if ui.checkbox(&mut enabled, "启用剪贴板历史记录（仅文本）").changed() {
            self.config.clipboard_history_enabled = enabled;
            self.persist_config();
            if enabled {
                self.start_clipboard_monitor();
                self.refresh_clipboard_entries();
            } else {
                self.stop_clipboard_monitor();
            }
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new(&self.clipboard_status).size(11.0).color(theme::MUTED));
            if enabled && ui.button("刷新").clicked() {
                self.refresh_clipboard_entries();
            }
            if enabled && ui.button("清除未固定记录").clicked() {
                if let Some(path) = &self.clipboard_store_path {
                    match ClipboardStore::open(path).and_then(|store| store.clear_unpinned()) {
                        Ok(_) => self.refresh_clipboard_entries(),
                        Err(error) => self.clipboard_status = format!("清理失败：{error}"),
                    }
                }
            }
        });

        if !enabled {
            egui::Frame::new()
                .fill(theme::PANEL)
                .corner_radius(10)
                .inner_margin(20)
                .show(ui, |ui| {
                    ui.label(RichText::new("剪贴板历史当前处于关闭状态").strong());
                    ui.label(RichText::new("启用后才会开始监听和保存文本，不会读取之前的历史内容。").color(theme::MUTED));
                });
            return;
        }

        ui.add_space(12.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            for entry in self.clipboard_entries.clone() {
                let preview = if entry.text_length > 180 {
                    format!("{}…", entry.preview.chars().take(180).collect::<String>())
                } else {
                    entry.preview.clone()
                };
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .corner_radius(8)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER))
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(preview).size(12.0));
                                ui.label(RichText::new(format!("记录时间戳：{}", entry.captured_at)).size(10.0).color(theme::MUTED));
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("删除").clicked() {
                                    if let Some(path) = &self.clipboard_store_path {
                                        if let Err(error) = ClipboardStore::open(path).and_then(|store| store.delete(entry.id)) {
                                            self.clipboard_status = format!("删除失败：{error}");
                                        }
                                        self.refresh_clipboard_entries();
                                    }
                                }
                                if ui.small_button(if entry.pinned { "取消固定" } else { "固定" }).clicked() {
                                    if let Some(path) = &self.clipboard_store_path {
                                        if let Err(error) = ClipboardStore::open(path).and_then(|store| store.set_pinned(entry.id, !entry.pinned)) {
                                            self.clipboard_status = format!("更新失败：{error}");
                                        }
                                        self.refresh_clipboard_entries();
                                    }
                                }
                                if ui.small_button("复制").clicked() {
                                    if let Some(path) = &self.clipboard_store_path {
                                        match ClipboardStore::open(path).and_then(|store| store.get_text(entry.id)) {
                                            Ok(text) => match set_clipboard_text(&text) {
                                                Ok(()) => self.clipboard_status = "已复制到系统剪贴板".to_owned(),
                                                Err(error) => self.clipboard_status = format!("复制失败：{error}"),
                                            },
                                            Err(error) => self.clipboard_status = format!("读取记录失败：{error}"),
                                        }
                                    }
                                }
                            });
                        });
                    });
                ui.add_space(8.0);
            }
        });
    }


    fn start_quicklook_preview(&mut self) {
        let path = self.quicklook_path.trim().to_owned();
        if path.is_empty() {
            self.quicklook_status = "请先输入文件路径".to_owned();
            return;
        }
        for task in &self.tasks { task.cancel(); }
        let (sender, receiver) = mpsc::channel();
        self.quicklook_receiver = Some(receiver);
        self.quicklook_result = None;
        self.quicklook_status = "正在读取文件信息…".to_owned();
        self.tasks.push(self.runtime.spawn("QuickLook preview", move |context| {
            if context.is_cancelled() { return; }
            let result = inspect_file(PathBuf::from(path)).map_err(|error| error.to_string());
            let _ = sender.send(result);
        }));
    }

    fn quicklook_page(&mut self, ui: &mut egui::Ui) {
        Self::page_heading(ui, "快速预览", "选择文件或将文件拖入窗口，预览图片、文本、ZIP 与 Office 文档内容。");
        ui.horizontal(|ui| {
            if ui.button("选择文件…").clicked() {
                if let Some(path) = rfd::FileDialog::new().set_title("选择要预览的文件").pick_file() {
                    self.quicklook_path = path.display().to_string();
                    self.start_quicklook_preview();
                }
            }
            ui.label("文件路径");
            ui.add(egui::TextEdit::singleline(&mut self.quicklook_path)
                .hint_text("例如 C:\\Users\\You\\Documents\\readme.txt")
                .desired_width(520.0));
            if ui.button("预览").clicked() { self.start_quicklook_preview(); }
        });
        ui.add_space(4.0);
        ui.label(RichText::new("也可以直接把文件拖到窗口中。").size(10.0).color(theme::MUTED));
        ui.add_space(8.0);
        ui.label(RichText::new(&self.quicklook_status).size(11.0).color(theme::MUTED));
        ui.add_space(12.0);
        if let Some(document) = &self.quicklook_result {
            egui::Frame::new().fill(theme::PANEL).corner_radius(10)
                .stroke(Stroke::new(1.0_f32, theme::BORDER)).inner_margin(16)
                .show(ui, |ui| {
                    ui.label(RichText::new(&document.file_name).size(17.0).strong());
                    ui.label(RichText::new(&document.path).size(10.0).color(theme::MUTED));
                    ui.add_space(8.0);
                    ui.label(format!("类型：{}    大小：{}    修改时间：{}", document.kind_label, document.size_label, document.modified_label));
                    ui.label(RichText::new(&document.detail).size(11.0).color(theme::MUTED));
                    if document.truncated {
                        ui.label(RichText::new("内容已截断，仅显示安全预览范围。").color(theme::AMBER));
                    }
                    ui.separator();
                    if let Some(text) = &document.text {
                        egui::ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(text).monospace().size(12.0)).wrap());
                        });
                    } else if let Some(texture) = &self.quicklook_texture {
                        let available = ui.available_size();
                        let image_size = texture.size_vec2();
                        let scale = (available.x / image_size.x).min(available.y / image_size.y).min(1.0);
                        ui.centered_and_justified(|ui| {
                            ui.image((texture.id(), image_size * scale.max(0.05)));
                        });
                    } else if !document.archive_entries.is_empty() {
                        ui.label(RichText::new(format!("压缩包目录（显示 {} 项）", document.archive_entries.len())).strong());
                        egui::ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                            for entry in &document.archive_entries {
                                ui.horizontal(|ui| {
                                    ui.label(if entry.is_directory { "▰" } else { "▤" });
                                    ui.label(&entry.path);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(RichText::new(&entry.size_label).size(10.0).color(theme::MUTED));
                                    });
                                });
                                ui.separator();
                            }
                        });
                    }
                });
        } else {
            egui::Frame::new().fill(theme::PANEL).corner_radius(10).inner_margin(20).show(ui, |ui| {
                ui.label(RichText::new("尚未加载预览").strong());
                ui.label(RichText::new("当前版本支持常见位图图片、UTF-8 文本、ZIP 目录，以及 DOCX、XLSX、PPTX 的限量内容预览；PDF 与媒体格式仍待解码器接入。").color(theme::MUTED));
            });
        }
    }

    fn module_page(&mut self, ui: &mut egui::Ui, page: Page) {
        if let Some(module) = modules::module_for(page) {
            Self::page_heading(ui, module.title, module.subtitle);
            egui::Frame::new()
                .fill(theme::PANEL)
                .corner_radius(12)
                .stroke(Stroke::new(1.0_f32, theme::BORDER))
                .inner_margin(22)
                .show(ui, |ui| {
                    let (status, color) = match module.status {
                        ModuleStatus::Available => ("功能已就绪", theme::GREEN),
                        ModuleStatus::Partial => ("部分功能已就绪", theme::AMBER),
                        ModuleStatus::EnginePending => ("核心引擎尚未接入", theme::AMBER),
                        ModuleStatus::NeedsWindowsBackend => ("等待 Windows 原生后端", theme::AMBER),
                    };
                    ui.label(RichText::new(status).strong().color(color));
                    ui.add_space(8.0);
                    ui.label(RichText::new("此页面目前只提供导航与模块入口。真正的系统操作、数据读写和后台任务将在对应引擎实现后启用。").color(theme::MUTED));
                });
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        Self::page_heading(ui, "设置", "应用配置与运行时诊断。");
        egui::Frame::new()
            .fill(theme::PANEL)
            .corner_radius(12)
            .stroke(Stroke::new(1.0_f32, theme::BORDER))
            .inner_margin(20)
            .show(ui, |ui| {
                ui.label(RichText::new("配置存储").strong());
                if let Some(store) = &self.config_store {
                    ui.label(RichText::new(store.path().display().to_string()).size(11.0).color(theme::MUTED));
                    ui.label(format!("配置架构版本：{}", self.config.schema_version));
                    if ui.button("恢复默认配置").clicked() {
                        self.config = AppConfig::default();
                        if let Err(error) = store.save(&self.config) {
                            self.runtime_status = format!("保存配置失败：{error}");
                        } else {
                            self.runtime_status = "已恢复默认配置".to_owned();
                        }
                    }
                } else {
                    ui.label(RichText::new("无法确定系统配置目录，配置持久化不可用。").color(theme::AMBER));
                }
                ui.add_space(20.0);
                ui.separator();
                ui.label(RichText::new("后台任务运行时").strong());
                ui.label(RichText::new(&self.runtime_status).color(theme::MUTED));
                if ui.button("运行后台任务自检").clicked() {
                    self.tasks.push(self.runtime.spawn("Core runtime self-test", |task| {
                        task.report_progress(0.25, "任务线程已启动");
                        if task.checkpoint().is_err() { return; }
                        task.report_progress(0.75, "取消令牌与事件通道正常");
                        task.report_progress(1.0, "自检完成");
                    }));
                }
            });
    }
}

impl Drop for NewToolsApp {
    fn drop(&mut self) {
        if let Some(task) = &self.clipboard_task {
            task.cancel();
        }
        for task in &self.tasks {
            task.cancel();
        }
    }
}

