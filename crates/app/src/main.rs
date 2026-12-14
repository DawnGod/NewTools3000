use gpui::{div, rgb, App, Context, IntoElement, Render, Window, WindowOptions};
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
            Self::Clipboard => "文本剪贴板存储引擎已具备基础能力，GPUI 页面和系统监听生命周期尚未接入。",
            Self::Capture => "区域截图、窗口截图、标注和滚动长截图尚未实现。",
            Self::Ocr => "离线文字识别、文本提取与翻译尚未实现。",
            Self::Input => "文本扩展、鼠标手势和键盘映射尚未实现。",
            Self::Downloads => "下载引擎仍在评估阶段，尚未接入 FluxDown。",
            Self::Settings => "配置存储已在 Core 中实现，设置页面和配置编辑尚未接入。",
        }
    }

    fn is_implemented(self) -> bool {
        matches!(self, Self::Overview)
    }
}

struct RootView {
    page: AppPage,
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

    application().run(|cx: &mut App| {
        cx.open_window(WindowOptions::default(), |_, cx| {
            cx.new(|_| RootView {
                page: AppPage::Overview,
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
