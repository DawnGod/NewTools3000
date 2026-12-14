use egui::{Align, Color32, Context, Layout, RichText, Sense, Stroke, Vec2};

use crate::{modules::{self, ModuleStatus, Page}, theme};

pub struct NewToolsApp {
    page: Page,
    search: String,
    show_about: bool,
}

impl Default for NewToolsApp {
    fn default() -> Self {
        Self { page: Page::Overview, search: String::new(), show_about: false }
    }
}

impl eframe::App for NewToolsApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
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
                    ui.label(RichText::new("当前阶段：基础 UI 框架").color(theme::MUTED));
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
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin { left: 14, right: 14, top: 22, bottom: 18 }))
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
            egui::Button::new(RichText::new(format!("{icon}    {title}")).size(13.0)
                .color(if selected { Color32::WHITE } else { theme::MUTED }))
                .fill(fill).stroke(Stroke::NONE),
        );
        if response.clicked() { self.page = page; }
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        match self.page {
            Page::Overview => self.overview(ui),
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
        egui::Frame::new().fill(theme::PANEL_ALT).corner_radius(12).inner_margin(22)
            .stroke(Stroke::new(1.0, theme::BORDER)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Tools3000，重新构建").size(22.0).strong());
                        ui.add_space(8.0);
                        ui.label(RichText::new("以 Rust 为核心，以 egui 为界面。保留成熟的原生能力，逐步替换旧架构。").color(theme::MUTED));
                        ui.add_space(12.0);
                        if ui.button("查看功能模块  →").clicked() { self.page = Page::Search; }
                    });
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
        let columns = 3;
        egui::Grid::new("module_grid").num_columns(columns).spacing([12.0, 12.0]).show(ui, |ui| {
            for (index, module) in modules::MODULES.iter().enumerate() {
                self.module_card(ui, module);
                if (index + 1) % columns == 0 { ui.end_row(); }
            }
        });
    }

    fn module_card(&mut self, ui: &mut egui::Ui, module: &modules::ModuleInfo) {
        let width = (ui.available_width() - 28.0) / 3.0;
        let response = egui::Frame::new().fill(theme::PANEL).corner_radius(10)
            .stroke(Stroke::new(1.0, theme::BORDER)).inner_margin(15)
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
                    ModuleStatus::ShellReady => ("界面已就绪", theme::GREEN),
                    ModuleStatus::EnginePending => ("引擎待接入", theme::AMBER),
                    ModuleStatus::NeedsWindowsBackend => ("待接入 Windows 后端", theme::AMBER),
                };
                ui.label(RichText::new(format!("● {label}")).size(10.0).color(color));
            });
        if response.response.interact(Sense::click()).clicked() { self.page = module.page; }
    }

    fn module_page(&mut self, ui: &mut egui::Ui, page: Page) {
        if let Some(module) = modules::module_for(page) {
            Self::page_heading(ui, module.title, module.subtitle);
            egui::Frame::new().fill(theme::PANEL).corner_radius(12).stroke(Stroke::new(1.0, theme::BORDER))
                .inner_margin(22).show(ui, |ui| {
                    let (status, color) = match module.status {
                        ModuleStatus::ShellReady => ("界面框架已就绪", theme::GREEN),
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
        Self::page_heading(ui, "设置", "应用外观与运行环境。");
        egui::Frame::new().fill(theme::PANEL).corner_radius(12).stroke(Stroke::new(1.0, theme::BORDER))
            .inner_margin(20).show(ui, |ui| {
                ui.label(RichText::new("外观").strong());
                ui.label("当前版本使用深色主题。主题配置持久化尚未接入。");
                ui.add_space(16.0);
                ui.label(RichText::new("运行状态").strong());
                ui.label("Rust / egui UI shell 已启动；功能引擎尚未接入。");
            });
    }
}
