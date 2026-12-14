use gpui::{div, rgb, App, Context, IntoElement, Render, Window, WindowOptions};
use newtools_clipboard::{ClipboardEntry, ClipboardStore};
use newtools_core::{AppConfig, ConfigStore, ThemeMode};
use gpui::prelude::*;
use gpui_platform::application;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppPage {
    Overview,
    Clipboard,
    Capture,
    Ocr,
    Input,
    Downloads,
    Settings,
}

impl AppPage {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "工作台",
            Self::Clipboard => "剪贴板历史",
            Self::Capture => "截图与录屏",
            Self::Ocr => "OCR 与翻译",
            Self::Input => "输入增强",
            Self::Downloads => "下载管理",
            Self::Settings => "设置",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Overview => "统一管理日常效率工具。选择左侧功能进入对应工作区。",
            Self::Clipboard => "查看本机已保存的文本记录。系统剪贴板监听尚未接入，因此不会在后台自动采集。",
            Self::Capture => "区域截图、窗口截图、标注和滚动长截图尚未实现。",
            Self::Ocr => "离线文字识别、文本提取与翻译尚未实现。",
            Self::Input => "文本扩展、鼠标手势和键盘映射尚未实现。",
            Self::Downloads => "下载引擎仍在评估阶段，尚未接入 FluxDown。",
            Self::Settings => "当前展示从 Core 配置存储读取的实际配置。配置编辑与即时应用尚未接入。",
        }
    }

    fn is_implemented(self) -> bool {
        matches!(self, Self::Overview | Self::Clipboard | Self::Settings)
    }
}

struct RootView {
    page: AppPage,
    config: AppConfig,
    config_path: String,
    config_status: String,
    clipboard_entries: Vec<ClipboardEntry>,
    clipboard_status: String,
}

fn theme_label(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Dark => "深色",
        ThemeMode::Light => "浅色",
        ThemeMode::System => "跟随系统",
    }
}

impl RootView {
    fn navigation_button(
        &self,
        label: &'static str,
        page: AppPage,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .w_full()
            .px_3()
            .py_2()
            .rounded_md()
            .when(self.page == page, |item| item.bg(rgb(0x29364a)))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.page = page;
                cx.notify();
            }))
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x11151c))
            .text_color(rgb(0xe6eaf0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_6()
                    .py_4()
                    .border_b_1()
                    .border_color(rgb(0x29313d))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child("NewTools3000")
                            .child(
                                div()
                                    .text_color(rgb(0x8290a3))
                                    .child("GPUI"),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x8290a3))
                            .child("Rust · GPUI"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .size_full()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(gpui::px(232.0))
                            .p_4()
                            .gap_2()
                            .border_r_1()
                            .border_color(rgb(0x29313d))
                            .child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .text_xs()
                                    .text_color(rgb(0x8290a3))
                                    .child("工作空间"),
                            )
                            .child(self.navigation_button("总览", AppPage::Overview, "nav-overview", cx))
                            .child(self.navigation_button("剪贴板历史", AppPage::Clipboard, "nav-clipboard", cx))
                            .child(
                                div()
                                    .px_3()
                                    .pt_4()
                                    .pb_2()
                                    .text_xs()
                                    .text_color(rgb(0x8290a3))
                                    .child("工具"),
                            )
                            .child(self.navigation_button("截图与录屏", AppPage::Capture, "nav-capture", cx))
                            .child(self.navigation_button("OCR 与翻译", AppPage::Ocr, "nav-ocr", cx))
                            .child(self.navigation_button("输入增强", AppPage::Input, "nav-input", cx))
                            .child(self.navigation_button("下载管理", AppPage::Downloads, "nav-downloads", cx))
                            .child(
                                div()
                                    .flex_1(),
                            )
                            .child(self.navigation_button("设置", AppPage::Settings, "nav-settings", cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .p_8()
                            .gap_4()
                            .child(
                                div()
                                    .text_2xl()
                                    .child(self.page.title()),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0xaab5c4))
                                    .child(self.page.description()),
                            )
                            .when(self.page == AppPage::Overview, |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .p_5()
                                        .rounded_lg()
                                        .bg(rgb(0x1b2430))
                                        .border_1()
                                        .border_color(rgb(0x303d4e))
                                        .gap_2()
                                        .child("GPUI 迁移第一阶段")
                                        .child(
                                            div()
                                                .text_color(rgb(0xaab5c4))
                                                .child("桌面窗口、基础布局和交互式导航已经建立。接下来将逐步迁移已有 Core 能力，而不是先堆叠未接通的功能入口。"),
                                        ),
                                )
                            })
                            .when(self.page == AppPage::Clipboard, |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .gap_3()
                                        .child(
                                            div()
                                                .p_4()
                                                .rounded_lg()
                                                .bg(rgb(0x1b2430))
                                                .border_1()
                                                .border_color(rgb(0x303d4e))
                                                .text_color(rgb(0xaab5c4))
                                                .child(self.clipboard_status.clone()),
                                        )
                                        .when(self.clipboard_entries.is_empty(), |list| {
                                            list.child(
                                                div()
                                                    .p_5()
                                                    .text_color(rgb(0x8290a3))
                                                    .child("暂无已保存的文本记录"),
                                            )
                                        })
                                        .children(self.clipboard_entries.iter().map(|entry| {
                                            div()
                                                .p_4()
                                                .rounded_lg()
                                                .bg(rgb(0x1b2430))
                                                .border_1()
                                                .border_color(rgb(0x303d4e))
                                                .gap_2()
                                                .child(entry.preview.clone())
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(0x8290a3))
                                                        .child(format!(
                                                            "{} 字符 · {}",
                                                            entry.text_length,
                                                            if entry.pinned { "已固定" } else { "普通记录" }
                                                        )),
                                                )
                                        })),
                                )
                            })
                            .when(self.page == AppPage::Settings, |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .p_5()
                                        .rounded_lg()
                                        .bg(rgb(0x1b2430))
                                        .border_1()
                                        .border_color(rgb(0x303d4e))
                                        .gap_3()
                                        .child(format!("配置状态：{}", self.config_status))
                                        .child(format!("配置文件：{}", self.config_path))
                                        .child(format!("主题模式：{}", theme_label(self.config.theme)))
                                        .child(format!("界面语言：{}", self.config.language))
                                        .child(format!("开机启动：{}", if self.config.launch_at_login { "开启" } else { "关闭" }))
                                        .child(format!("最小化到托盘：{}", if self.config.minimize_to_tray { "开启" } else { "关闭" }))
                                        .child(format!("系统通知：{}", if self.config.show_system_notifications { "开启" } else { "关闭" }))
                                        .child(format!("剪贴板历史开关：{}", if self.config.clipboard_history_enabled { "开启" } else { "关闭" }))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(0x8290a3))
                                                .child("以上为已读取的持久化配置；设置编辑与即时应用仍在开发中。"),
                                        ),
                                )
                            })
                            .when(!self.page.is_implemented(), |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .p_5()
                                        .rounded_lg()
                                        .bg(rgb(0x1b2430))
                                        .border_1()
                                        .border_color(rgb(0x303d4e))
                                        .gap_2()
                                        .child("尚未接入")
                                        .child(
                                            div()
                                                .text_color(rgb(0xaab5c4))
                                                .child("当前页面仅展示开发状态，不提供虚假的操作入口。功能完成并通过验收后才会开放交互。"),
                                        ),
                                )
                            }),
                    ),
            )
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let (config, config_path, config_status) = match ConfigStore::platform_default() {
        Ok(store) => {
            let path = store.path().display().to_string();
            match store.load() {
                Ok(config) => (config, path, "已从磁盘读取".to_owned()),
                Err(error) => (
                    AppConfig::default(),
                    path,
                    format!("读取失败，已使用默认值：{error}"),
                ),
            }
        }
        Err(error) => (
            AppConfig::default(),
            "不可用".to_owned(),
            format!("配置目录不可用，已使用默认值：{error}"),
        ),
    };

    let (clipboard_entries, clipboard_status) = match ClipboardStore::open_existing_platform() {
        Ok(Some(store)) => match store.list(100) {
            Ok(entries) => (entries, "已读取本机保存的记录；系统剪贴板监听尚未接入。".to_owned()),
            Err(error) => (Vec::new(), format!("读取历史记录失败：{error}")),
        },
        Ok(None) => (Vec::new(), "尚无历史数据库；系统剪贴板监听尚未接入。".to_owned()),
        Err(error) => (Vec::new(), format!("无法读取历史数据库：{error}")),
    };

    application().run(move |cx: &mut App| {
        let config = config.clone();
        let config_path = config_path.clone();
        let config_status = config_status.clone();
        let clipboard_entries = clipboard_entries.clone();
        let clipboard_status = clipboard_status.clone();
        cx.open_window(WindowOptions::default(), move |_, cx| {
            cx.new(|_| RootView {
                page: AppPage::Overview,
                config,
                config_path,
                config_status,
                clipboard_entries,
                clipboard_status,
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
