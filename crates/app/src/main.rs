use gpui::{div, App, Application, Context, IntoElement, Render, Window, WindowOptions};
use gpui::prelude::*;
use gpui_platform::application;

struct RootView;

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_6()
                    .py_4()
                    .child("NewTools3000")
                    .child("  ·  GPUI"),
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
                            .child("工作台")
                            .child("总览")
                            .child("功能模块")
                            .child("剪贴板历史")
                            .child("截图与录屏")
                            .child("OCR 与翻译")
                            .child("输入增强")
                            .child("文本扩展")
                            .child("下载管理")
                            .child("设置"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .p_6()
                            .gap_3()
                            .child("欢迎使用 NewTools3000")
                            .child("基于 GPUI 重建的桌面效率工具工作空间。")
                            .child("GPUI 界面迁移第一阶段")
                            .child("核心配置、后台任务和现有工具逻辑继续由独立 Rust crates 提供。"),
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
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| RootView))
            .expect("failed to open NewTools3000 window");
    });
}
