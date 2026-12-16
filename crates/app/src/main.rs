use anyhow::Context as AnyhowContext;
use std::{cell::RefCell, collections::{HashSet, VecDeque}, ops::Range, path::PathBuf, rc::Rc, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}, time::Duration};

use gpui::{Bounds, Pixels, canvas, div, img, px, rgb, rgba, App, Context, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, KeyDownEvent, Render, Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind, WindowOptions, AnyWindowHandle, WindowHandle, FocusHandle, InputHandler, ShapedLine, TextRun, UTF16Selection, Point as GpuiPoint};
use gpui::prelude::*;
use gpui_platform::application;
use newtools_capture::annotation::{Annotation, AnnotationCanvasTransform, AnnotationDocument, AnnotationEditor, AnnotationTool, TextAlignment, TextEmphasis, TextFontFamily};
use newtools_capture::{capture_desktop_region, capture_monitor_by_id, capture_primary_region, capture_primary_screen, capture_window_by_id, stitch_vertical_capture_files, DesktopPoint, DesktopSelectionSession, list_capturable_monitors, list_capturable_windows, match_display_coordinate_maps, LogicalDisplayBounds, MonitorInfo, WindowInfo};
use newtools_clipboard::{ClipboardCaptureOptions, ClipboardEntry, ClipboardGroup, ClipboardKind, ClipboardStore, get_clipboard_text, set_clipboard_text, watch_clipboard_with_options_and_callback};
use newtools_download::{DownloadManager, DownloadRecord, DownloadStatus, SegmentDownloadOptions, spawn_download_with_options_and_speed_limit};
use newtools_ocr::{ImageRect, OcrDocument, OcrModelBundleManifest, OcrModelFiles, OcrTask, OcrOptions, OcrPreprocessOptions, OcrRotation, PP_OCR_V6_SMALL_MODEL_ID, PP_OCR_V6_SMALL_MODEL_VERSION, download_and_install_model_bundle_with_manager, spawn_ocr_file_with_options, spawn_ocr_region_file_with_options};
use newtools_input::{RuleSet, RuleStore, TemplateContext, TextRule, TriggerEnd, TriggerMode, render_template};
use newtools_input::platform::SystemInputAdapter;
use newtools_core::{AppConfig, ConfigStore, CoreEvent, CoreRuntime, TaskHandle, ThemeMode};

fn clipboard_file_icon(path: &str) -> &'static str {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" => "🖼",
        "mp4" | "mkv" | "mov" | "avi" | "webm" => "🎬",
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" => "🎵",
        "pdf" => "📕",
        "doc" | "docx" | "odt" | "rtf" => "📝",
        "xls" | "xlsx" | "csv" | "ods" => "📊",
        "ppt" | "pptx" | "odp" => "📽",
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" => "🗜",
        "rs" | "c" | "h" | "cpp" | "hpp" | "py" | "js" | "ts" | "go" | "java" | "kt" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "md" | "sh" | "bat" | "ps1" => "💻",
        "exe" | "msi" | "dmg" | "app" | "deb" | "rpm" | "apk" => "⚙",
        _ => "📄",
    }
}

fn show_system_notification(summary: String, body: String) {
    std::thread::spawn(move || {
        if let Err(error) = notify_rust::Notification::new()
            .appname("NewTools3000")
            .summary(&summary)
            .body(&body)
            .show()
        {
            tracing::debug!("Unable to show desktop notification: {error}");
        }
    });
}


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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputRuleField {
    Name,
    Trigger,
    Replacement,
    Applications,
    ExcludedApplications,
    Hotkey,
    OcrText,
}

impl InputRuleField {
    fn label(self) -> &'static str {
        match self {
            Self::Name => "规则名称",
            Self::Trigger => "触发词",
            Self::Replacement => "展开内容",
            Self::Applications => "适用应用（每行一个）",
            Self::ExcludedApplications => "排除应用（每行一个）",
            Self::Hotkey => "快捷键（例如 Ctrl+Shift+M；macOS 也可用 Cmd+Shift+M）",
            Self::OcrText => "OCR 识别文本",
        }
    }
}

impl AppPage {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "工作台",
            Self::Clipboard => "剪贴板历史",
            Self::Capture => "截图与标注",
            Self::Ocr => "OCR 文字识别",
            Self::Input => "输入增强",
            Self::Downloads => "下载管理",
            Self::Settings => "设置",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Overview => "统一管理日常效率工具。选择左侧功能进入对应工作区。",
            Self::Clipboard => "管理本机文本、富文本、图片与文件历史；支持搜索、固定、收藏、分组和合并粘贴。各类内容采集权限独立控制，默认只记录文本。",
            Self::Capture => "支持主显示器全屏、坐标区域、多显示器拖拽选区、窗口截图和手动滚动长截图；标注编辑器支持五种绘图工具、文字输入法输入、文字对象编辑/移动/复制/删除/图层管理、字体预设、字间距、对齐、颜色、字号、换行宽度、撤销/重做和后台导出；跨平台指针路由仍需实机验收。",
            Self::Ocr => "使用本地 PP-OCRv6 small 模型识别截图或导入的 PNG/JPEG 图片；支持后台进度/取消、方向与图像预处理参数、原图区域双向定位、选区追加识别、结果编辑/排序/批量操作，以及 TXT/JSON 导出。识别内容不会上传；翻译服务尚未接入。",
            Self::Input => "管理文本扩展规则与手动模板。支持应用范围、规则校验、搜索与变量模板；Windows 支持 UI Automation 自动缩写展开和快捷键模板；macOS、Linux X11 支持全局快捷键模板插入；Linux Wayland 通过 XDG Global Shortcuts Portal 注册全局快捷键。macOS/Linux 自动缩写展开因缺少可靠 IME 组合态信号而保持关闭。",
            Self::Downloads => "管理 HTTP/HTTPS 下载任务：持久化队列、多连接分段、动态分块调度、断点续传、全局限速与安全文件命名。",
            Self::Settings => "修改应用偏好并立即保存到 Core 配置存储。",
        }
    }

    fn is_implemented(self) -> bool {
        matches!(self, Self::Overview | Self::Clipboard | Self::Capture | Self::Ocr | Self::Input | Self::Downloads | Self::Settings)
    }
}

struct RootView {
    page: AppPage,
    input_rules: RuleSet,
    input_rule_store: Option<RuleStore>,
    input_status: String,
    input_adapter: Option<SystemInputAdapter>,
    input_adapter_status: String,
    input_json_editing: bool,
    input_json_previous_text_state: Option<AnnotationTextInputState>,
    input_search_active: bool,
    input_search_previous_text_state: Option<AnnotationTextInputState>,
    input_field_editing: Option<(String, InputRuleField)>,
    input_field_previous_text_state: Option<AnnotationTextInputState>,
    config: AppConfig,
    config_path: String,
    config_status: String,
    clipboard_entries: Vec<ClipboardEntry>,
    clipboard_groups: Vec<ClipboardGroup>,
    clipboard_selected_ids: Vec<i64>,
    clipboard_group_filter: Option<Option<i64>>,
    clipboard_favorites_only: bool,
    clipboard_status: String,
    clipboard_search_active: bool,
    clipboard_search_previous_text_state: Option<AnnotationTextInputState>,
    clipboard_group_rename: Option<i64>,
    clipboard_group_rename_previous_text_state: Option<AnnotationTextInputState>,
    clipboard_database_path: Option<PathBuf>,
    download_manager: Option<DownloadManager>,
    download_records: Vec<DownloadRecord>,
    download_status: String,
    download_tasks: Vec<(i64, TaskHandle)>,
    download_pending: VecDeque<i64>,
    download_delete_pending: HashSet<i64>,
    config_store: Option<ConfigStore>,
    runtime: Arc<CoreRuntime>,
    overlay_open_task: Option<Box<dyn std::any::Any>>,
    main_window_handle: Option<AnyWindowHandle>,
    watch_task: Option<TaskHandle>,
    watch_task_id: Option<u64>,
    action_tasks: Vec<TaskHandle>,
    watch_status: String,
    capture_status: String,
    long_capture_active: bool,
    long_capture_capturing: bool,
    long_capture_stitching: bool,
    long_capture_generation: u64,
    long_capture_frames: Vec<PathBuf>,
    long_capture_status: String,
    latest_capture_path: Option<Arc<std::path::Path>>,
    annotation_editor: Arc<Mutex<Option<AnnotationEditor>>>,
    annotation_status: String,
    annotation_dimensions: Option<(u32, u32)>,
    annotation_preview_path: Option<Arc<std::path::Path>>,
    annotation_canvas_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    annotation_preview_generation: Arc<AtomicU64>,
    annotation_preview_running: Arc<AtomicBool>,
    annotation_text_input: Arc<Mutex<AnnotationTextInputState>>,
    annotation_text_focus: FocusHandle,
    annotation_text_input_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    annotation_text_layout: Rc<RefCell<Option<ShapedLine>>>,
    annotation_text_armed: bool,
    annotation_text_move_armed: bool,
    annotation_selected_text: Option<usize>,
    annotation_text_position: Option<(u32, u32)>,
    annotation_text_font_size: u16,
    annotation_text_max_width: u32,
    annotation_text_bold: bool,
    annotation_text_italic: bool,
    annotation_text_font_family: TextFontFamily,
    annotation_text_letter_spacing: i16,
    annotation_text_alignment: TextAlignment,
    capturable_windows: Vec<WindowInfo>,
    window_status: String,
    capturable_monitors: Vec<MonitorInfo>,
    monitor_status: String,
    region_x: u32,
    region_y: u32,
    region_width: u32,
    region_height: u32,
    ocr_model_directory: PathBuf,
    ocr_options: OcrOptions,
    ocr_model_available: bool,
    ocr_status: String,
    ocr_progress: f32,
    ocr_document: Option<OcrDocument>,
    ocr_selected_region: Option<usize>,
    ocr_selected_regions: HashSet<usize>,
    ocr_task: Option<OcrTask>,
    ocr_task_id: Option<u64>,
    ocr_region_target: Option<usize>,
    ocr_region_append: bool,
    ocr_selection_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    ocr_selection_armed: bool,
    ocr_selection_start: Option<(u32, u32)>,
    ocr_selection_current: Option<(u32, u32)>,
    ocr_selection_rect: Option<ImageRect>,
    ocr_model_install_task: Option<TaskHandle>,
    ocr_model_install_task_id: Option<u64>,
}

fn selection_image_rect(start: (u32, u32), end: (u32, u32)) -> ImageRect {
    let x = start.0.min(end.0);
    let y = start.1.min(end.1);
    ImageRect {
        x,
        y,
        width: start.0.abs_diff(end.0).saturating_add(1),
        height: start.1.abs_diff(end.1).saturating_add(1),
    }
}

fn is_supported_ocr_image_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
}

#[derive(Clone, Default)]
struct AnnotationTextInputState {
    text: String,
    selection: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    selection_anchor: Option<usize>,
    is_selecting: bool,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn utf16_range_to_bytes(text: &str, range: Range<usize>) -> Range<usize> {
    let length = utf16_len(text);
    let start = utf16_offset_to_byte(text, range.start.min(length));
    let end = utf16_offset_to_byte(text, range.end.max(range.start).min(length));
    start..end
}

fn previous_utf16_boundary(text: &str, offset: usize) -> usize {
    let mut previous = 0;
    let mut units = 0;
    for character in text.chars() {
        let next = units + character.len_utf16();
        if next >= offset {
            return previous;
        }
        previous = next;
        units = next;
    }
    previous
}

fn next_utf16_boundary(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for character in text.chars() {
        units += character.len_utf16();
        if units > offset {
            return units;
        }
    }
    units
}

fn move_text_selection(state: &mut AnnotationTextInputState, direction: Option<bool>, extend: bool) {
    end_text_mouse_selection(state);
    let (anchor, cursor) = if state.selection_reversed {
        (state.selection.end, state.selection.start)
    } else {
        (state.selection.start, state.selection.end)
    };
    let target = match direction {
        Some(false) => {
            if !extend && state.selection.start != state.selection.end {
                state.selection.start
            } else {
                previous_utf16_boundary(&state.text, cursor)
            }
        }
        Some(true) => {
            if !extend && state.selection.start != state.selection.end {
                state.selection.end
            } else {
                next_utf16_boundary(&state.text, cursor)
            }
        }
        None => 0,
    };
    let target = if direction.is_none() { 0 } else { target };
    if extend {
        state.selection = anchor.min(target)..anchor.max(target);
        state.selection_reversed = target < anchor;
    } else {
        state.selection = target..target;
        state.selection_reversed = false;
    }
    state.marked_range = None;
}

fn clear_text_input(state: &mut AnnotationTextInputState) {
    state.text.clear();
    state.selection = 0..0;
    state.selection_reversed = false;
    state.marked_range = None;
    end_text_mouse_selection(state);
}

fn delete_text_selection(state: &mut AnnotationTextInputState, backward: bool) {
    let length = utf16_len(&state.text);
    let (start, end) = if state.selection.start != state.selection.end {
        (state.selection.start, state.selection.end)
    } else if backward && state.selection.start > 0 {
        (previous_utf16_boundary(&state.text, state.selection.start), state.selection.end)
    } else if !backward && state.selection.end < length {
        (state.selection.start, next_utf16_boundary(&state.text, state.selection.end))
    } else {
        return;
    };
    replace_utf16_range(state, start..end, "");
}



struct AnnotationTextInputHandler {
    state: Arc<Mutex<AnnotationTextInputState>>,
    bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    layout: Rc<RefCell<Option<ShapedLine>>>,
}

fn utf16_offset_to_byte(text: &str, offset: usize) -> usize {
    let mut units = 0usize;
    for (byte, character) in text.char_indices() {
        if units >= offset {
            return byte;
        }
        units = units.saturating_add(character.len_utf16());
        if units >= offset {
            return byte + character.len_utf8();
        }
    }
    text.len()
}

fn byte_offset_to_utf16(text: &str, byte_offset: usize) -> usize {
    let boundary = byte_offset.min(text.len());
    let mut utf16 = 0usize;
    for (byte, character) in text.char_indices() {
        if byte >= boundary { break; }
        utf16 = utf16.saturating_add(character.len_utf16());
    }
    utf16
}

fn set_text_selection(state: &mut AnnotationTextInputState, anchor: usize, active: usize) {
    let length = utf16_len(&state.text);
    let anchor = anchor.min(length);
    let active = active.min(length);
    state.selection = anchor.min(active)..anchor.max(active);
    state.selection_reversed = active < anchor;
    state.marked_range = None;
}

fn begin_text_mouse_selection(state: &mut AnnotationTextInputState, offset: usize, extend: bool) {
    let anchor = if extend {
        if state.selection_reversed { state.selection.end } else { state.selection.start }
    } else { offset };
    state.selection_anchor = Some(anchor);
    state.is_selecting = true;
    set_text_selection(state, anchor, offset);
}

fn update_text_mouse_selection(state: &mut AnnotationTextInputState, offset: usize) -> bool {
    if !state.is_selecting { return false; }
    let anchor = state.selection_anchor.unwrap_or(state.selection.start);
    set_text_selection(state, anchor, offset);
    true
}

fn end_text_mouse_selection(state: &mut AnnotationTextInputState) {
    state.is_selecting = false;
    state.selection_anchor = None;
}

fn replace_utf16_range(state: &mut AnnotationTextInputState, range: Range<usize>, replacement: &str) {
    let length = state.text.encode_utf16().count();
    let start = range.start.min(length);
    let end = range.end.max(start).min(length);
    let start_byte = utf16_offset_to_byte(&state.text, start);
    let end_byte = utf16_offset_to_byte(&state.text, end);
    state.text.replace_range(start_byte..end_byte, replacement);
    let cursor = start.saturating_add(replacement.encode_utf16().count());
    state.selection = cursor..cursor;
    state.selection_reversed = false;
    state.marked_range = None;
    state.selection_anchor = None;
    state.is_selecting = false;
}

impl InputHandler for AnnotationTextInputHandler {
    fn selected_text_range(&mut self, _ignore_disabled_input: bool, _window: &mut Window, _cx: &mut App) -> Option<UTF16Selection> {
        let state = self.state.lock().ok()?;
        Some(UTF16Selection { range: state.selection.clone(), reversed: state.selection_reversed })
    }

    fn marked_text_range(&mut self, _window: &mut Window, _cx: &mut App) -> Option<Range<usize>> {
        self.state.lock().ok()?.marked_range.clone()
    }

    fn text_for_range(&mut self, range: Range<usize>, actual_range: &mut Option<Range<usize>>, _window: &mut Window, _cx: &mut App) -> Option<String> {
        let state = self.state.lock().ok()?;
        let length = state.text.encode_utf16().count();
        let start = range.start.min(length);
        let end = range.end.max(start).min(length);
        *actual_range = Some(start..end);
        let start_byte = utf16_offset_to_byte(&state.text, start);
        let end_byte = utf16_offset_to_byte(&state.text, end);
        Some(state.text[start_byte..end_byte].to_owned())
    }

    fn replace_text_in_range(&mut self, replacement_range: Option<Range<usize>>, text: &str, _window: &mut Window, _cx: &mut App) {
        if let Ok(mut state) = self.state.lock() {
            let range = replacement_range.unwrap_or_else(|| state.selection.clone());
            replace_utf16_range(&mut state, range, text);
        }
    }

    fn replace_and_mark_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new_text: &str, new_marked_range: Option<Range<usize>>, _window: &mut Window, _cx: &mut App) {
        if let Ok(mut state) = self.state.lock() {
            let range = range_utf16.unwrap_or_else(|| state.selection.clone());
            let start = range.start.min(state.text.encode_utf16().count());
            replace_utf16_range(&mut state, range, new_text);
            state.marked_range = new_marked_range.map(|marked| start.saturating_add(marked.start)..start.saturating_add(marked.end));
        }
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut App) {
        if let Ok(mut state) = self.state.lock() {
            state.marked_range = None;
        }
    }

    fn bounds_for_range(&mut self, _range_utf16: Range<usize>, _window: &mut Window, _cx: &mut App) -> Option<Bounds<Pixels>> {
        self.bounds.borrow().as_ref().copied()
    }

    fn apple_press_and_hold_enabled(&mut self) -> bool { false }

    fn character_index_for_point(&mut self, point: GpuiPoint<Pixels>, _window: &mut Window, _cx: &mut App) -> Option<usize> {
        let bounds = self.bounds.borrow().as_ref().copied()?;
        let layout = self.layout.borrow();
        let line = layout.as_ref()?;
        let utf8_offset = line.closest_index_for_x(point.x - bounds.left());
        let state = self.state.lock().ok()?;
        Some(byte_offset_to_utf16(&state.text, utf8_offset))
    }
}

struct SelectionOverlayCoordinator {
    session: DesktopSelectionSession,
    windows: Vec<WindowHandle<SelectionOverlay>>,
    ready: bool,
    finished: bool,
}

struct SelectionOverlay {
    coordinator: Entity<SelectionOverlayCoordinator>,
    display_index: usize,
    is_primary: bool,
    runtime: Arc<CoreRuntime>,
    main_window: AnyWindowHandle,
    _subscription: Subscription,
}

impl Render for SelectionOverlay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.coordinator.read(cx);
        let ready = state.ready && !state.finished;
        let segment = state.session.display_segments().ok()
            .and_then(|segments| segments.into_iter().find(|(index, _)| *index == self.display_index))
            .map(|(_, rect)| rect);
        let selection = segment.map(|rect| {
            div()
                .absolute()
                .left(px(rect.x))
                .top(px(rect.y))
                .w(px(rect.width))
                .h(px(rect.height))
                .border_2()
                .border_color(rgb(0x60a5fa))
                .bg(rgba(0x2260a5fa))
        });
        let begin_coordinator = self.coordinator.clone();
        let move_coordinator = self.coordinator.clone();
        let display_index = self.display_index;
        div()
            .size_full()
            .bg(rgba(0x990b1220))
            .on_mouse_down(MouseButton::Left, cx.listener(move |_this, event: &MouseDownEvent, _window, cx| {
                let point = (event.position.x.as_f32(), event.position.y.as_f32());
                begin_coordinator.update(cx, |state, cx| {
                    if state.ready && !state.finished && !state.session.is_active() {
                        // Ignore an invalid down event; the user can retry
                        // without tearing down the prepared overlay windows.
                        match state.session.begin(display_index, point) {
                            Ok(()) => tracing::debug!(display_index, x = point.0, y = point.1, "Desktop selection started"),
                            Err(error) => tracing::warn!(display_index, %error, "Ignoring invalid desktop selection start"),
                        }
                        cx.notify();
                    }
                });
            }))
            .on_mouse_move(cx.listener(move |_this, event: &MouseMoveEvent, _window, cx| {
                let point = (event.position.x.as_f32(), event.position.y.as_f32());
                move_coordinator.update(cx, |state, cx| {
                    if state.ready && !state.finished && state.session.is_active() {
                        // Retain the last valid point if a transient native
                        // event falls outside representable desktop coordinates.
                        if let Err(error) = state.session.update(display_index, point) {
                            tracing::debug!(display_index, %error, "Ignoring invalid desktop selection movement");
                        }
                        cx.notify();
                    }
                });
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                let point = (event.position.x.as_f32(), event.position.y.as_f32());
                let completed = this.coordinator.update(cx, |state, cx| {
                    if !state.ready || state.finished || !state.session.is_active() {
                        return None;
                    }
                    if let Err(error) = state.session.update(this.display_index, point) {
                        tracing::warn!(display_index = this.display_index, %error, "Desktop selection ended with an invalid pointer position");
                        state.session.cancel();
                        state.finished = true;
                        cx.notify();
                        return Some(Err(error));
                    }
                    let result = state.session.finish();
                    match &result {
                        Ok(selection) => tracing::info!(x = selection.x, y = selection.y, width = selection.width, height = selection.height, "Desktop selection completed"),
                        Err(error) => tracing::warn!(%error, "Desktop selection could not be completed"),
                    }
                    state.finished = true;
                    cx.notify();
                    Some(result)
                });
                let Some(completed) = completed else {
                    return;
                };
                let windows = this.coordinator.read(cx).windows.clone();
                for handle in windows {
                    let _ = handle.update(cx, |_, overlay_window, _| overlay_window.remove_window());
                }
                let main_window = this.main_window;
                if let Some(root) = main_window.downcast::<RootView>() {
                    let _ = root.update(cx, |root, _, cx| {
                        // Keep the main window minimized until capture finishes,
                        // otherwise it could appear in the screenshot itself.
                        root.capture_status = "正在生成跨显示器截图…".to_owned();
                        cx.notify();
                    });
                }
                match completed {
                    Ok(selection) => {
                        let runtime = this.runtime.clone();
                        let runtime_on_spawn_error = runtime.clone();
                        if let Err(error) = std::thread::Builder::new()
                            .name("newtools-selection-capture".to_owned())
                            .spawn(move || {
                                std::thread::sleep(Duration::from_millis(150));
                                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    let end_x = i32::try_from(selection.width)
                                        .ok()
                                        .and_then(|width| selection.x.checked_add(width));
                                    let end_y = i32::try_from(selection.height)
                                        .ok()
                                        .and_then(|height| selection.y.checked_add(height));
                                    match (end_x, end_y) {
                                        (Some(x), Some(y)) => match capture_desktop_region(
                                            DesktopPoint { x: selection.x, y: selection.y },
                                            DesktopPoint { x, y },
                                        ) {
                                            Ok(output) => {
                                                tracing::info!(
                                                    path = %output.path.display(),
                                                    width = output.width,
                                                    height = output.height,
                                                    "Saved desktop selection screenshot"
                                                );
                                                format!(
                                                    "selection-capture-success:{} · {}×{} · {}",
                                                    output.path.display(),
                                                    output.width,
                                                    output.height,
                                                    output.monitor_name
                                                )
                                            }
                                            Err(error) => {
                                                tracing::error!(%error, "Failed to capture desktop selection");
                                                format!("selection-capture-error:{error}")
                                            }
                                        },
                                        _ => "selection-capture-error:选区坐标溢出".to_owned(),
                                    }
                                }));
                                let message = result.unwrap_or_else(|_| {
                                    tracing::error!("Desktop selection capture worker panicked");
                                    "selection-capture-error:截图捕获过程异常终止".to_owned()
                                });
                                runtime.report_external(message);
                            })
                        {
                            tracing::error!(%error, "Failed to start desktop selection capture worker");
                            runtime_on_spawn_error.report_external(format!("selection-capture-error:无法启动截图任务：{error}"));
                        }
                    }
                    Err(error) => this.runtime.report_external(format!("selection-capture-error:{error}")),
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key.eq_ignore_ascii_case("escape") {
                    let newly_cancelled = this.coordinator.update(cx, |state, cx| {
                        if state.finished {
                            return false;
                        }
                        state.session.cancel();
                        state.finished = true;
                        cx.notify();
                        true
                    });
                    if !newly_cancelled {
                        return;
                    }
                    // Handles are registered as soon as each window opens. A
                    // preparation-time Escape closes those already created;
                    // the opener removes any windows that arrive afterwards.
                    let windows = this.coordinator.read(cx).windows.clone();
                    tracing::info!(display_index = this.display_index, "Desktop selection cancelled");
                    for handle in windows {
                        let _ = handle.update(cx, |_, overlay_window, _| overlay_window.remove_window());
                    }
                    let main_window = this.main_window;
                    if let Some(root) = main_window.downcast::<RootView>() {
                        let _ = root.update(cx, |root, main, cx| {
                            root.capture_status = "截图选区已取消".to_owned();
                            root.main_window_handle = None;
                            main.activate_window();
                            cx.notify();
                        });
                    } else {
                        let _ = main_window.update(cx, |_, main, _| main.activate_window());
                    }
                }
            }))
            .when(ready && self.is_primary, |element| element.child(
                div()
                    .absolute()
                    .top(px(20.0))
                    .left(px(20.0))
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(0x1e293b))
                    .text_color(rgb(0xffffff))
                    .child("拖动选择区域 · 可跨显示器 · 松开完成 · Esc 取消"),
            ))
            .children(selection)
    }
}

#[derive(Clone)]
enum ClipboardAction { Copy(i64), Pin(i64, bool), Favorite(i64, bool), AssignGroup(i64, Option<i64>), RenameGroup(i64, String), DeleteGroup(i64), Delete(i64), ClearUnpinned, CreateGroup, MergeSelected(Vec<i64>) }

#[derive(Clone, Copy)]
enum RegionAxis { X, Y, Width, Height }

fn theme_label(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Dark => "深色",
        ThemeMode::Light => "浅色",
        ThemeMode::System => "跟随系统",
    }
}

impl RootView {

    fn reset_annotation_for_new_capture(&mut self) {
        self.annotation_text_armed = false;
        if let Ok(mut state) = self.annotation_editor.lock() {
            *state = None;
        }
        self.annotation_dimensions = None;
        self.annotation_preview_generation.fetch_add(1, Ordering::AcqRel);
        if let Some(previous_preview) = self.annotation_preview_path.take() {
            let _ = self.runtime.spawn("annotation-preview-cleanup", move |_| {
                let _ = std::fs::remove_file(previous_preview.as_ref());
            });
        }
        self.annotation_status = "新截图已就绪，打开当前截图即可开始标注".to_owned();
    }

    fn open_annotation_editor(&mut self) {
        self.annotation_text_armed = false;
        self.annotation_text_move_armed = false;
        self.annotation_selected_text = None;
        self.annotation_text_position = None;
        self.annotation_text_bold = false;
        self.annotation_text_italic = false;
        self.annotation_text_font_family = TextFontFamily::SansSerif;
        self.annotation_text_letter_spacing = 0;
        self.annotation_text_alignment = TextAlignment::Left;
        let Some(path) = self.latest_capture_path.as_ref().map(|path| path.as_ref().to_path_buf()) else {
            self.annotation_status = "请先完成一张截图，再打开标注编辑器".to_owned();
            return;
        };
        self.annotation_status = "正在后台加载截图…".to_owned();
        let generation = self.annotation_preview_generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut state) = self.annotation_editor.lock() {
            *state = None;
        }
        self.annotation_dimensions = None;
        if let Some(previous_preview) = self.annotation_preview_path.take() {
            let _ = self.runtime.spawn("annotation-preview-cleanup", move |_| {
                let _ = std::fs::remove_file(previous_preview.as_ref());
            });
        }
        let editor_state = self.annotation_editor.clone();
        let current_generation = self.annotation_preview_generation.clone();
        let task = self.runtime.spawn("annotation-open", move |context| {
            let result = AnnotationDocument::open(&path);
            if current_generation.load(Ordering::Acquire) != generation {
                return;
            }
            match result {
                Ok(document) => {
                    let dimensions = document.dimensions();
                    match editor_state.lock() {
                        Ok(mut state) => {
                            if current_generation.load(Ordering::Acquire) != generation {
                                return;
                            }
                            *state = Some(AnnotationEditor::new(document));
                            context.report_progress(1.0, format!("annotation-open-success:{generation}:{}×{}", dimensions.0, dimensions.1));
                        }
                        Err(_) => context.report_progress(1.0, format!("annotation-open-error:{generation}:编辑器状态锁不可用")),
                    }
                }
                Err(error) => context.report_progress(1.0, format!("annotation-open-error:{generation}:{error}")),
            }
        });
        self.action_tasks.retain(|task| !task.is_finished());
        self.action_tasks.push(task);
    }

    fn set_annotation_tool(&mut self, tool: AnnotationTool) {
        self.annotation_text_armed = false;
        self.annotation_text_move_armed = false;
        match self.annotation_editor.lock() {
            Ok(mut state) => match state.as_mut() {
                Some(editor) => {
                    editor.set_tool(tool);
                    self.annotation_status = if tool == AnnotationTool::Number && !editor.can_add_number() {
                        "当前编辑会话的 99 个序号标注已用完".to_owned()
                    } else if tool == AnnotationTool::Number {
                        format!("当前工具：序号（下一个：{}）", editor.next_number())
                    } else {
                        format!("当前工具：{tool:?}")
                    };
                }
                None => self.annotation_status = "请先打开一张截图进行标注".to_owned(),
            },
            Err(_) => self.annotation_status = "编辑器状态锁不可用".to_owned(),
        }
    
        self.render_annotation_preview();
    }

    fn select_annotation_text(&mut self, index: usize) {
        let selected = self.annotation_editor.lock().ok().and_then(|state| {
            let editor = state.as_ref()?;
            match editor.document().operations().get(index)? {
                Annotation::Text { x, y, text, font_size, max_width, color, bold, italic, font_family, letter_spacing, alignment } => {
                    Some((*x, *y, text.clone(), *font_size, *max_width, *color, *bold, *italic, *font_family, *letter_spacing, *alignment))
                }
                _ => None,
            }
        });
        let Some((x, y, text, font_size, max_width, color, bold, italic, font_family, letter_spacing, alignment)) = selected else {
            self.annotation_selected_text = None;
            self.annotation_text_position = None;
            self.annotation_text_bold = false;
            self.annotation_text_italic = false;
            self.annotation_text_font_family = TextFontFamily::SansSerif;
            self.annotation_text_letter_spacing = 0;
            self.annotation_text_alignment = TextAlignment::Left;
            self.annotation_status = "所选文字标注不存在或已被删除".to_owned();
            return;
        };

        self.annotation_selected_text = Some(index);
        self.annotation_text_position = Some((x, y));
        self.annotation_text_armed = false;
        self.annotation_text_move_armed = false;
        self.annotation_text_font_size = font_size;
        self.annotation_text_max_width = max_width;
        self.annotation_text_bold = bold;
        self.annotation_text_italic = italic;
        self.annotation_text_font_family = font_family;
        self.annotation_text_letter_spacing = letter_spacing;
        self.annotation_text_alignment = alignment;
        if let Ok(mut input) = self.annotation_text_input.lock() {
            input.text = text;
            let end = utf16_len(&input.text);
            input.selection = end..end;
            input.selection_reversed = false;
            input.marked_range = None;
            end_text_mouse_selection(&mut input);
        }
        if let Ok(mut state) = self.annotation_editor.lock() {
            if let Some(editor) = state.as_mut() {
                editor.set_color(color);
            }
        }
        self.annotation_status = format!("已选择文字标注 #{}，编辑内容或属性后点击“应用修改”", index + 1);
    }

    fn apply_selected_text_edit(&mut self) {
        let Some(index) = self.annotation_selected_text else {
            self.annotation_status = "请先从文字标注列表中选择一项".to_owned();
            return;
        };
        let text = self.annotation_text_input.lock()
            .map(|state| state.text.clone())
            .unwrap_or_default();
        if text.trim().is_empty() {
            self.annotation_status = "文字内容不能为空".to_owned();
            return;
        }

        let result = self.annotation_editor.lock()
            .map_err(|_| anyhow::anyhow!("编辑器状态锁不可用"))
            .and_then(|mut state| {
                let editor = state.as_mut().ok_or_else(|| anyhow::anyhow!("请先打开截图"))?;
                let (image_width, _) = editor.document().dimensions();
                let current_x = match editor.document().operations().get(index) {
                    Some(Annotation::Text { x, .. }) => *x,
                    _ => anyhow::bail!("所选文字标注不存在或已被删除"),
                };
                let width = self.annotation_text_max_width.min(image_width.saturating_sub(current_x)).max(1);
                let color = editor.color();
                editor.update_text_annotation_with_style(
                    index, text, self.annotation_text_font_size, width, color,
                    TextEmphasis { bold: self.annotation_text_bold, italic: self.annotation_text_italic, font_family: self.annotation_text_font_family, letter_spacing: self.annotation_text_letter_spacing, alignment: self.annotation_text_alignment },
                )?;
                Ok(width)
            });
        match result {
            Ok(width) => {
                self.annotation_text_max_width = width;
                self.annotation_status = "文字内容和属性已更新，正在刷新预览…".to_owned();
                self.render_annotation_preview();
            }
            Err(error) => self.annotation_status = format!("文字修改失败：{error}"),
        }
    }

    /// Nudge the selected text object in screenshot pixels. Position changes
    /// are committed as ordinary undoable document edits.
    fn nudge_selected_text(&mut self, dx: i32, dy: i32) {
        let Some(index) = self.annotation_selected_text else {
            self.annotation_status = "请先选择要调整位置的文字标注".to_owned();
            return;
        };
        let result = self.annotation_editor.lock()
            .map_err(|_| anyhow::anyhow!("编辑器状态锁不可用"))
            .and_then(|mut state| {
                let editor = state.as_mut().ok_or_else(|| anyhow::anyhow!("请先打开截图"))?;
                let (width, height) = editor.document().dimensions();
                let Some(Annotation::Text { x, y, .. }) = editor.document().operations().get(index) else {
                    anyhow::bail!("所选文字标注不存在或已被删除");
                };
                let next_x = (i64::from(*x) + i64::from(dx)).clamp(0, i64::from(width.saturating_sub(1))) as u32;
                let next_y = (i64::from(*y) + i64::from(dy)).clamp(0, i64::from(height.saturating_sub(1))) as u32;
                editor.move_text_annotation(index, (next_x, next_y))?;
                let Some(Annotation::Text { x, y, max_width, .. }) = editor.document().operations().get(index) else {
                    anyhow::bail!("移动后的文字标注无法读取");
                };
                Ok((*x, *y, *max_width))
            });
        match result {
            Ok((x, y, width)) => {
                self.annotation_text_position = Some((x, y));
                self.annotation_text_max_width = width;
                self.annotation_status = format!("文字位置：X {x} · Y {y}（截图像素）");
                self.render_annotation_preview();
            }
            Err(error) => self.annotation_status = format!("调整文字位置失败：{error}"),
        }
    }

    fn move_selected_text_layer(&mut self, raise: bool) {
        let Some(index) = self.annotation_selected_text else {
            self.annotation_status = "请先选择要调整图层的文字标注".to_owned();
            return;
        };
        let result = self.annotation_editor.lock()
            .map_err(|_| anyhow::anyhow!("编辑器状态锁不可用"))
            .and_then(|mut state| {
                state.as_mut().ok_or_else(|| anyhow::anyhow!("请先打开截图"))?
                    .move_text_annotation_layer(index, raise)
            });
        match result {
            Ok(new_index) => {
                self.annotation_selected_text = Some(new_index);
                let position = self.annotation_editor.lock().ok().and_then(|state| {
                    let editor = state.as_ref()?;
                    match editor.document().operations().get(new_index)? {
                        Annotation::Text { x, y, .. } => Some((*x, *y)),
                        _ => None,
                    }
                });
                self.annotation_text_position = position;
                self.annotation_status = if new_index == index {
                    if raise { "该文字已经位于最上层" } else { "该文字已经位于最下层" }.to_owned()
                } else if raise {
                    "文字标注已上移一层".to_owned()
                } else {
                    "文字标注已下移一层".to_owned()
                };
                self.render_annotation_preview();
            }
            Err(error) => self.annotation_status = format!("调整文字图层失败：{error}"),
        }
    }

    fn adjust_annotation_text_letter_spacing(&mut self, increase: bool) {
        self.annotation_text_letter_spacing = if increase {
            self.annotation_text_letter_spacing.saturating_add(5).min(300)
        } else {
            self.annotation_text_letter_spacing.saturating_sub(5).max(-100)
        };
        self.annotation_status = "字间距已更改，点击“应用修改”写入标注历史".to_owned();
    }

    fn set_annotation_text_alignment(&mut self, alignment: TextAlignment) {
        self.annotation_text_alignment = alignment;
        self.annotation_status = "对齐方式已更改，点击“应用修改”写入标注历史".to_owned();
    }

    fn set_annotation_text_font_family(&mut self, family: TextFontFamily) {
        self.annotation_text_font_family = family;
        self.annotation_status = "字体已更改；若当前系统未安装该字体，将使用字体回退".to_owned();
    }

    fn toggle_selected_text_style(&mut self, bold: bool) {
        if bold { self.annotation_text_bold = !self.annotation_text_bold; }
        else { self.annotation_text_italic = !self.annotation_text_italic; }
        self.annotation_status = if self.annotation_selected_text.is_some() {
            "字体样式已更改，点击“应用修改”写入标注历史".to_owned()
        } else {
            "新文字将使用当前字体样式".to_owned()
        };
    }

    fn delete_selected_text(&mut self) {
        let Some(index) = self.annotation_selected_text else {
            self.annotation_status = "请先选择要删除的文字标注".to_owned();
            return;
        };
        let result = self.annotation_editor.lock()
            .map_err(|_| anyhow::anyhow!("编辑器状态锁不可用"))
            .and_then(|mut state| {
                state.as_mut().ok_or_else(|| anyhow::anyhow!("请先打开截图"))?
                    .delete_text_annotation(index)
            });
        match result {
            Ok(()) => {
                self.annotation_selected_text = None;
                self.annotation_text_position = None;
                self.annotation_text_bold = false;
                self.annotation_text_italic = false;
                self.annotation_text_armed = false;
                self.annotation_text_move_armed = false;
                self.annotation_status = "文字标注已删除，正在刷新预览…".to_owned();
                self.render_annotation_preview();
            }
            Err(error) => self.annotation_status = format!("删除文字失败：{error}"),
        }
    }

    fn duplicate_selected_text(&mut self) {
        let Some(index) = self.annotation_selected_text else {
            self.annotation_status = "请先选择要复制的文字标注".to_owned();
            return;
        };
        let result = self.annotation_editor.lock()
            .map_err(|_| anyhow::anyhow!("编辑器状态锁不可用"))
            .and_then(|mut state| {
                state.as_mut().ok_or_else(|| anyhow::anyhow!("请先打开截图"))?
                    .duplicate_text_annotation(index)
            });
        match result {
            Ok(new_index) => {
                self.select_annotation_text(new_index);
                self.annotation_status = "文字标注已复制，可继续编辑副本".to_owned();
                self.render_annotation_preview();
            }
            Err(error) => self.annotation_status = format!("复制文字失败：{error}"),
        }
    }

    fn arm_selected_text_move(&mut self) {
        if self.annotation_selected_text.is_none() {
            self.annotation_status = "请先从文字标注列表中选择一项".to_owned();
            return;
        }
        self.annotation_text_armed = false;
        self.annotation_text_move_armed = true;
        self.annotation_status = "请在截图上点击新的文字位置".to_owned();
    }

    fn annotation_text_index_for_point(&self, point: GpuiPoint<Pixels>) -> Option<usize> {
        let bounds = self.annotation_text_input_bounds.borrow().as_ref().copied()?;
        let layout = self.annotation_text_layout.borrow();
        let line = layout.as_ref()?;
        let utf8_offset = line.closest_index_for_x(point.x - bounds.left());
        let state = self.annotation_text_input.lock().ok()?;
        Some(byte_offset_to_utf16(&state.text, utf8_offset))
    }

    fn annotation_text_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key.eq_ignore_ascii_case("escape") && self.clipboard_group_rename.is_some() {
            self.cancel_clipboard_group_rename();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key.eq_ignore_ascii_case("enter") && self.clipboard_group_rename.is_some() {
            self.save_clipboard_group_rename();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key.eq_ignore_ascii_case("escape") && self.clipboard_search_active {
            self.close_clipboard_search();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key.eq_ignore_ascii_case("escape") && self.input_field_editing.is_some() {
            self.cancel_input_rule_field_edit();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key.eq_ignore_ascii_case("escape") && self.input_search_active {
            self.close_input_template_search();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key.eq_ignore_ascii_case("escape") && (self.annotation_text_armed || self.annotation_text_move_armed) {
            let was_moving = self.annotation_text_move_armed;
            self.annotation_text_armed = false;
            self.annotation_text_move_armed = false;
            self.annotation_status = if was_moving { "已取消文字移动" } else { "已取消文字放置" }.to_owned();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let shift = modifiers.shift;
        let command = modifiers.control || modifiers.platform;
        let handled = if let Ok(mut state) = self.annotation_text_input.lock() {
            match key {
                "left" if !command => {
                    move_text_selection(&mut state, Some(false), shift);
                    true
                }
                "right" if !command => {
                    move_text_selection(&mut state, Some(true), shift);
                    true
                }
                "home" => {
                    move_text_selection(&mut state, None, shift);
                    true
                }
                "end" => {
                    end_text_mouse_selection(&mut state);
                    let end = utf16_len(&state.text);
                    let anchor = if state.selection_reversed { state.selection.end } else { state.selection.start };
                    if shift {
                        state.selection = anchor.min(end)..anchor.max(end);
                        state.selection_reversed = false;
                    } else {
                        state.selection = end..end;
                        state.selection_reversed = false;
                    }
                    state.marked_range = None;
                    true
                }
                "backspace" => {
                    delete_text_selection(&mut state, true);
                    true
                }
                "delete" => {
                    delete_text_selection(&mut state, false);
                    true
                }
                "a" if command => {
                    end_text_mouse_selection(&mut state);
                    state.selection = 0..utf16_len(&state.text);
                    state.selection_reversed = false;
                    state.marked_range = None;
                    true
                }
                _ => false,
            }
        } else {
            false
        };
        if handled {
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn clear_annotation_text(&mut self) {
        if let Ok(mut state) = self.annotation_text_input.lock() {
            clear_text_input(&mut state);
        }
        self.annotation_status = "文字输入已清空".to_owned();
    }

    fn adjust_annotation_text_size(&mut self, increase: bool) {
        let next = if increase {
            self.annotation_text_font_size.saturating_add(2).min(256)
        } else {
            self.annotation_text_font_size.saturating_sub(2).max(8)
        };
        self.annotation_text_font_size = next;
        self.annotation_status = format!("文字字号：{next}");
    }

    fn adjust_annotation_text_width(&mut self, increase: bool) {
        let next = if increase {
            self.annotation_text_max_width.saturating_add(64).min(4096)
        } else {
            self.annotation_text_max_width.saturating_sub(64).max(80)
        };
        self.annotation_text_max_width = next;
        self.annotation_status = format!("文字换行宽度：{next} px");
    }

    fn set_annotation_color(&mut self, color: [u8; 4]) {
        match self.annotation_editor.lock() {
            Ok(mut state) => match state.as_mut() {
                Some(editor) => {
                    editor.set_color(color);
                    self.annotation_status = "标注颜色已更新".to_owned();
                }
                None => self.annotation_status = "请先打开一张截图进行标注".to_owned(),
            },
            Err(_) => self.annotation_status = "编辑器状态锁不可用".to_owned(),
        }
    
        self.render_annotation_preview();
    }

    fn adjust_annotation_thickness(&mut self, increase: bool) {
        match self.annotation_editor.lock() {
            Ok(mut state) => match state.as_mut() {
                Some(editor) => {
                    let current = editor.thickness();
                    let next = if increase { current.saturating_add(1).min(64) } else { current.saturating_sub(1).max(1) };
                    if let Err(error) = editor.set_thickness(next) {
                        self.annotation_status = format!("笔画设置失败：{error}");
                    } else {
                        self.annotation_status = format!("笔画粗细：{next}");
                    }
                }
                None => self.annotation_status = "请先打开一张截图进行标注".to_owned(),
            },
            Err(_) => self.annotation_status = "编辑器状态锁不可用".to_owned(),
        }
        self.render_annotation_preview();
    }

    fn adjust_annotation_mosaic(&mut self, increase: bool) {
        match self.annotation_editor.lock() {
            Ok(mut state) => match state.as_mut() {
                Some(editor) => {
                    let current = editor.mosaic_block_size();
                    let next = if increase { current.saturating_add(2).min(256) } else { current.saturating_sub(2).max(2) };
                    if let Err(error) = editor.set_mosaic_block_size(next) {
                        self.annotation_status = format!("马赛克设置失败：{error}");
                    } else {
                        self.annotation_status = format!("马赛克块尺寸：{next}");
                    }
                }
                None => self.annotation_status = "请先打开一张截图进行标注".to_owned(),
            },
            Err(_) => self.annotation_status = "编辑器状态锁不可用".to_owned(),
        }
        self.render_annotation_preview();
    }

    fn change_annotation_history(&mut self, undo: bool) {
        match self.annotation_editor.lock() {
            Ok(mut state) => match state.as_mut() {
                Some(editor) => {
                    let changed = if undo { editor.undo() } else { editor.redo() };
                    self.annotation_status = if changed {
                        if undo { "已撤销上一步标注" } else { "已恢复下一步标注" }.to_owned()
                    } else if undo { "没有可撤销的操作".to_owned() } else { "没有可恢复的操作".to_owned() };
                }
                None => self.annotation_status = "请先打开一张截图进行标注".to_owned(),
            },
            Err(_) => self.annotation_status = "编辑器状态锁不可用".to_owned(),
        }
    
        self.annotation_selected_text = None;
        self.annotation_text_position = None;
        self.annotation_text_bold = false;
        self.annotation_text_italic = false;
        self.annotation_text_move_armed = false;
        self.render_annotation_preview();
    }

    fn annotation_point(&self, point: (f32, f32)) -> Option<(u32, u32)> {
        let dimensions = self.annotation_dimensions?;
        let bounds = self.annotation_canvas_bounds.borrow().as_ref().copied()?;
        let transform = AnnotationCanvasTransform::fit(
            dimensions,
            (bounds.origin.x.as_f32(), bounds.origin.y.as_f32(),
             bounds.size.width.as_f32(), bounds.size.height.as_f32()),
        ).ok()?;
        transform.map_point(point)
    }

    fn render_annotation_preview(&mut self) {
        static PREVIEW_ID: AtomicU64 = AtomicU64::new(1);
        self.annotation_preview_generation.fetch_add(1, Ordering::AcqRel);
        if self.annotation_preview_running.swap(true, Ordering::AcqRel) {
            return;
        }

        let editor_state = self.annotation_editor.clone();
        let generation = self.annotation_preview_generation.clone();
        let running = self.annotation_preview_running.clone();
        let task = self.runtime.spawn("annotation-preview", move |context| {
            loop {
                let target_generation = generation.load(Ordering::Acquire);
                let editor = match editor_state.lock() {
                    Ok(state) => state.as_ref().cloned(),
                    Err(_) => {
                        running.store(false, Ordering::Release);
                        context.report_progress(1.0, "annotation-preview-error:编辑器状态锁不可用");
                        break;
                    }
                };
                let Some(editor) = editor else {
                    running.store(false, Ordering::Release);
                    break;
                };
                let path = std::env::temp_dir().join(format!(
                    "newtools3000-annotation-preview-{}-{}.png",
                    std::process::id(), PREVIEW_ID.fetch_add(1, Ordering::Relaxed)
                ));
                let result = editor.save_preview_to(&path);
                if generation.load(Ordering::Acquire) != target_generation {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }

                match result {
                    Ok(()) => context.report_progress(1.0, format!("annotation-preview-success:{target_generation}:{}", path.display())),
                    Err(error) => context.report_progress(1.0, format!("annotation-preview-error:{target_generation}:{error}")),
                }

                running.store(false, Ordering::Release);
                if generation.load(Ordering::Acquire) != target_generation
                    && running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
                {
                    continue;
                }
                break;
            }
        });
        self.action_tasks.retain(|task| !task.is_finished());
        self.action_tasks.push(task);
    }

    fn annotation_pointer_down(&mut self, point: (f32, f32)) {
        let Some(point) = self.annotation_point(point) else { return; };
        if self.annotation_text_move_armed {
            let Some(index) = self.annotation_selected_text else {
                self.annotation_text_move_armed = false;
                self.annotation_status = "请先选择要移动的文字标注".to_owned();
                return;
            };
            let result = self.annotation_editor.lock()
                .map_err(|_| anyhow::anyhow!("编辑器状态锁不可用"))
                .and_then(|mut state| {
                    let editor = state.as_mut().ok_or_else(|| anyhow::anyhow!("请先打开截图"))?;
                    editor.move_text_annotation(index, point)
                });
            match result {
                Ok(()) => {
                    self.annotation_text_move_armed = false;
                    self.select_annotation_text(index);
                    self.annotation_status = "文字标注已移动，正在刷新预览…".to_owned();
                    self.render_annotation_preview();
                }
                Err(error) => self.annotation_status = format!("移动文字失败：{error}"),
            }
            return;
        }
        if self.annotation_text_armed {
            let text = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
            if text.trim().is_empty() {
                self.annotation_status = "先在文字输入框中输入内容，再点击截图放置文字".to_owned();
                return;
            }
            let result = self.annotation_editor.lock().map_err(|_| anyhow::anyhow!("编辑器状态锁不可用"))
                .and_then(|mut state| {
                    let editor = state.as_mut().ok_or_else(|| anyhow::anyhow!("请先打开截图"))?;
                    let available_width = self.annotation_dimensions.map(|size| size.0.saturating_sub(point.0)).unwrap_or(0);
                    let width = self.annotation_text_max_width.min(available_width);
                    let index = editor.document().operations().len();
                    editor.add_text_with_style(
                        point, text, self.annotation_text_font_size, width,
                        TextEmphasis {
                            bold: self.annotation_text_bold,
                            italic: self.annotation_text_italic,
                            font_family: self.annotation_text_font_family,
                            letter_spacing: self.annotation_text_letter_spacing,
                            alignment: self.annotation_text_alignment,
                        },
                    )?;
                    Ok(index)
                });
            match result {
                Ok(index) => {
                    self.annotation_text_armed = false;
                    self.annotation_selected_text = Some(index);
                    self.annotation_status = "文字已放置并选中，可继续修改内容或属性".to_owned();
                    self.render_annotation_preview();
                }
                Err(error) => self.annotation_status = format!("文字放置失败：{error}"),
            }
            return;
        }
        match self.annotation_editor.lock() {
            Ok(mut state) => if let Some(editor) = state.as_mut() {
                if let Err(error) = editor.pointer_down(point) {
                    self.annotation_status = format!("无法开始标注：{error}");
                } else {
                    self.annotation_status = "正在绘制…".to_owned();
                }
            },
            Err(_) => self.annotation_status = "编辑器状态锁不可用".to_owned(),
        }
    }

    fn annotation_pointer_move(&mut self, point: (f32, f32)) -> bool {
        let Some(point) = self.annotation_point(point) else { return false; };
        let changed = match self.annotation_editor.lock() {
            Ok(mut state) => match state.as_mut() {
                Some(editor) if editor.is_gesture_active() => {
                    if let Err(error) = editor.pointer_move(point) {
                        tracing::debug!(%error, "Ignoring annotation pointer movement outside image");
                        false
                    } else {
                        true
                    }
                }
                _ => false,
            },
            Err(_) => {
                self.annotation_status = "编辑器状态锁不可用".to_owned();
                false
            }
        };
        if changed {
            self.render_annotation_preview();
        }
        changed
    }

    fn annotation_pointer_up(&mut self, point: (f32, f32)) {
        let Some(point) = self.annotation_point(point) else {
            if let Ok(mut state) = self.annotation_editor.lock() {
                if let Some(editor) = state.as_mut() {
                    editor.cancel_gesture();
                }
            }
            self.annotation_status = "指针释放位置超出图片范围，已取消本次标注".to_owned();
            self.render_annotation_preview();
            return;
        };
        let result = match self.annotation_editor.lock() {
            Ok(mut state) => match state.as_mut() {
                Some(editor) if editor.is_gesture_active() => editor.pointer_up(point).map(|_| true),
                _ => Ok(false),
            },
            Err(_) => {
                self.annotation_status = "编辑器状态锁不可用".to_owned();
                return;
            }
        };
        match result {
            Ok(true) => {
                let number_status = self.annotation_editor.lock().ok().and_then(|state| {
                    state.as_ref().filter(|editor| editor.tool() == AnnotationTool::Number)
                        .map(|editor| if editor.can_add_number() {
                            format!("序号标注已添加，下一个：{}", editor.next_number())
                        } else {
                            "序号标注已添加，已达到 99 个序号上限".to_owned()
                        })
                });
                self.annotation_status = number_status.unwrap_or_else(|| "标注已添加，正在刷新预览…".to_owned());
                self.render_annotation_preview();
            }
            Ok(false) => {}
            Err(error) => self.annotation_status = format!("标注操作失败：{error}"),
        }
    }

    fn save_annotation(&mut self) {
        let editor = match self.annotation_editor.lock() {
            Ok(state) => match state.as_ref() {
                Some(editor) => editor.clone(),
                None => {
                    self.annotation_status = "请先打开一张截图进行标注".to_owned();
                    return;
                }
            },
            Err(_) => {
                self.annotation_status = "编辑器状态锁不可用".to_owned();
                return;
            }
        };
        self.annotation_status = "正在后台渲染并导出标注截图…".to_owned();
        let generation = self.annotation_preview_generation.load(Ordering::Acquire);
        let current_generation = self.annotation_preview_generation.clone();
        let task = self.runtime.spawn("annotation-save", move |context| {
            match editor.save() {
                Ok(output) if current_generation.load(Ordering::Acquire) == generation => {
                    context.report_progress(
                        1.0,
                        format!("annotation-save-success:{generation}:{} · {}×{}", output.path.display(), output.width, output.height),
                    );
                }
                Ok(output) => {
                    let _ = std::fs::remove_file(output.path);
                }
                Err(error) if current_generation.load(Ordering::Acquire) == generation => {
                    context.report_progress(1.0, format!("annotation-save-error:{generation}:{error}"));
                }
                Err(_) => {}
            }
        });
        self.action_tasks.retain(|task| !task.is_finished());
        self.action_tasks.push(task);
    }

    fn start_clipboard_watch(&mut self) {
        if self.watch_task.is_some() {
            return;
        }
        let Some(database_path) = self.clipboard_database_path.clone() else {
            self.watch_status = "无法确定剪贴板数据库目录".to_owned();
            return;
        };

        self.watch_status = "正在启动监听…".to_owned();
        let options = ClipboardCaptureOptions {
            rich_text: self.config.clipboard_capture_rich_text_enabled,
            images: self.config.clipboard_capture_images_enabled,
            files: self.config.clipboard_capture_files_enabled,
        };
        let task = self.runtime.spawn("clipboard-watch", move |context| {
            let result = watch_clipboard_with_options_and_callback(
                database_path,
                options,
                || context.is_cancelled(),
                || context.report_progress(0.0, "clipboard-captured"),
            );
            if let Err(error) = result {
                context.report_progress(0.0, format!("clipboard-error:{error}"));
            }
        });
        self.watch_task_id = Some(task.id());
        self.watch_task = Some(task);
    }

    fn stop_clipboard_watch(&mut self) {
        if let Some(task) = self.watch_task.take() {
            task.cancel();
        }
        self.watch_task_id = None;
        self.watch_status = "监听已关闭".to_owned();
    }

    fn restart_clipboard_watch(&mut self) {
        self.stop_clipboard_watch();
        if self.config.clipboard_history_enabled {
            self.start_clipboard_watch();
        }
    }

    fn adjust_region(&mut self, axis: RegionAxis, increase: bool) {
        const STEP: u32 = 50;
        match axis {
            RegionAxis::X => self.region_x = if increase { self.region_x.saturating_add(STEP) } else { self.region_x.saturating_sub(STEP) },
            RegionAxis::Y => self.region_y = if increase { self.region_y.saturating_add(STEP) } else { self.region_y.saturating_sub(STEP) },
            RegionAxis::Width => self.region_width = if increase { self.region_width.saturating_add(STEP) } else { self.region_width.saturating_sub(STEP).max(1) },
            RegionAxis::Height => self.region_height = if increase { self.region_height.saturating_add(STEP) } else { self.region_height.saturating_sub(STEP).max(1) },
        }
    }

    fn refresh_monitors(&mut self) {
        self.monitor_status = "正在枚举显示器…".to_owned();
        let task = self.runtime.spawn("monitor-list", move |context| {
            let message = match list_capturable_monitors() {
                Ok(monitors) => match serde_json::to_string(&monitors) {
                    Ok(json) => format!("monitor-list-success:{json}"),
                    Err(error) => format!("monitor-list-error:{error}"),
                },
                Err(error) => format!("monitor-list-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.retain(|task| !task.is_finished());
        self.action_tasks.push(task);
    }

    fn start_monitor_capture(&mut self, monitor_id: u32) {
        self.capture_status = format!("正在截取显示器 {monitor_id}…");
        self.action_tasks.retain(|task| !task.is_finished());
        let task = self.runtime.spawn("monitor-capture", move |context| {
            let message = match capture_monitor_by_id(monitor_id) {
                Ok(output) => format!(
                    "capture-success:{} · {}×{} · {}",
                    output.path.display(), output.width, output.height, output.monitor_name
                ),
                Err(error) => format!("capture-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn refresh_windows(&mut self) {
        self.window_status = "正在枚举可捕获窗口…".to_owned();
        let task = self.runtime.spawn("window-list", move |context| {
            let message = match list_capturable_windows() {
                Ok(windows) => match serde_json::to_string(&windows) {
                    Ok(json) => format!("window-list-success:{json}"),
                    Err(error) => format!("window-list-error:{error}"),
                },
                Err(error) => format!("window-list-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.retain(|task| !task.is_finished());
        self.action_tasks.push(task);
    }

    fn start_window_capture(&mut self, window_id: u32) {
        self.capture_status = format!("正在捕获窗口 {window_id}…");
        self.action_tasks.retain(|task| !task.is_finished());
        let task = self.runtime.spawn("window-capture", move |context| {
            let message = match capture_window_by_id(window_id) {
                Ok(output) => format!("capture-success:{} · {}×{} · {}", output.path.display(), output.width, output.height, output.monitor_name),
                Err(error) => format!("capture-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn open_selection_overlay(&mut self, main_window: AnyWindowHandle, cx: &mut Context<Self>) {
        if self.main_window_handle.is_some() {
            self.capture_status = "截图选区正在准备或处理中，请稍候…".to_owned();
            return;
        }
        let displays = cx.displays();
        tracing::info!(display_count = displays.len(), monitor_count = self.capturable_monitors.len(), "Preparing multi-display selection overlays");
        if displays.is_empty() {
            self.capture_status = "无法获取显示器信息".to_owned();
            return;
        }
        let logical_displays: Vec<_> = displays.iter().map(|display| {
            let bounds = display.bounds();
            LogicalDisplayBounds {
                x: bounds.origin.x.as_f32(),
                y: bounds.origin.y.as_f32(),
                width: bounds.size.width.as_f32(),
                height: bounds.size.height.as_f32(),
            }
        }).collect();
        let Some(primary_display_index) = displays.iter().position(|display| {
            cx.primary_display().is_some_and(|primary| primary.id() == display.id())
        }) else {
            self.capture_status = "主显示器不在 GPUI 显示器快照中".to_owned();
            return;
        };
        let coordinate_maps = match match_display_coordinate_maps(&logical_displays, &self.capturable_monitors) {
            Ok(maps) => maps,
            Err(error) => {
                tracing::warn!(%error, "Unable to match GPUI displays with capture monitors");
                self.capture_status = format!("无法建立完整的多显示器坐标映射：{error}");
                return;
            }
        };
        let session = match DesktopSelectionSession::new(coordinate_maps) {
            Ok(session) => session,
            Err(error) => {
                self.capture_status = format!("无法初始化多显示器选区：{error}");
                return;
            }
        };
        let coordinator = cx.new(|_| SelectionOverlayCoordinator {
            session,
            windows: Vec::new(),
            ready: false,
            finished: false,
        });
        self.main_window_handle = Some(main_window);
        self.capture_status = "正在准备所有显示器的选区遮罩…".to_owned();

        let mut display_order: Vec<usize> = (0..displays.len()).collect();
        display_order.sort_by_key(|index| *index != primary_display_index);
        let mut open_tasks = Vec::with_capacity(displays.len());
        for display_index in display_order {
            let display = &displays[display_index];
            let bounds = display.bounds();
            let display_id = display.id();
            let coordinator_for_window = coordinator.clone();
            let runtime = self.runtime.clone();
            let primary = display_index == primary_display_index;
            let task = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Fullscreen(bounds)),
                    display_id: Some(display_id),
                    titlebar: None,
                    focus: primary,
                    show: true,
                    kind: WindowKind::PopUp,
                    is_resizable: false,
                    is_minimizable: false,
                    window_background: WindowBackgroundAppearance::Transparent,
                    window_decorations: Some(WindowDecorations::Client),
                    ..Default::default()
                },
                move |_window, cx| {
                    if primary {
                        let _ = main_window.update(cx, |_, main, _| main.minimize_window());
                    }
                    let observed = coordinator_for_window.clone();
                    cx.new(|cx| {
                        let subscription = cx.observe(&observed, |_, _, cx| cx.notify());
                        SelectionOverlay {
                            coordinator: coordinator_for_window,
                            display_index,
                            is_primary: primary,
                            runtime,
                            main_window,
                            _subscription: subscription,
                        }
                    })
                },
            );
            open_tasks.push(task);
        }

        let coordinator_for_task = coordinator.clone();
        let main_for_task = main_window;
        let task = cx.spawn(async move |_weak, cx| {
            let mut open_error = None;
            for open_task in open_tasks {
                match open_task.await {
                    Ok(handle) => {
                        let handle_for_state = handle;
                        let cancelled = cx.update(|cx| {
                            coordinator_for_task.update(cx, |state, cx| {
                                if state.finished {
                                    true
                                } else {
                                    state.windows.push(handle_for_state);
                                    cx.notify();
                                    false
                                }
                            })
                        });
                        if cancelled {
                            let _ = cx.update(|cx| {
                                handle.update(cx, |_, window, _| window.remove_window())
                            });
                        }
                    }
                    Err(error) => {
                        let (already_finished, handles) = cx.update(|cx| {
                            coordinator_for_task.update(cx, |state, cx| {
                                if state.finished {
                                    (true, Vec::new())
                                } else {
                                    state.session.cancel();
                                    state.finished = true;
                                    cx.notify();
                                    (false, state.windows.clone())
                                }
                            })
                        });
                        if !already_finished {
                            for handle in handles {
                                let _ = cx.update(|cx| {
                                    handle.update(cx, |_, window, _| window.remove_window())
                                });
                            }
                            if open_error.is_none() {
                                open_error = Some(error);
                            }
                        }
                    }
                }
            }

            if let Some(error) = open_error {
                cx.update(|cx| {
                    if let Some(root) = main_for_task.downcast::<RootView>() {
                        let _ = root.update(cx, |root, main, cx| {
                            tracing::error!(%error, "Failed to create all multi-display selection overlays");
                            root.capture_status = format!("创建多显示器遮罩失败：{error}");
                            root.main_window_handle = None;
                            main.activate_window();
                            cx.notify();
                        });
                    } else {
                        let _ = main_for_task.update(cx, |_, main, _| main.activate_window());
                    }
                });
                return Err(error);
            }

            cx.update(|cx| {
                let overlay_count = coordinator_for_task.read(cx).windows.len();
                coordinator_for_task.update(cx, |state, cx| {
                    if !state.finished {
                        state.ready = true;
                    }
                    cx.notify();
                });
                if coordinator_for_task.read(cx).finished {
                    tracing::debug!(overlay_count, "Discarded late selection overlays after cancellation");
                    return;
                }
                tracing::info!(overlay_count, "All multi-display selection overlays are ready");
                if let Some(root) = main_for_task.downcast::<RootView>() {
                    let _ = root.update(cx, |root, _, cx| {
                        root.capture_status = "所有显示器选区遮罩已就绪，可从任意显示器开始拖动".to_owned();
                        cx.notify();
                    });
                }
            });
            Ok(())
        });
        self.overlay_open_task = Some(Box::new(task));
    }

    fn start_region_capture(&mut self) {
        let (x, y, width, height) = (self.region_x, self.region_y, self.region_width, self.region_height);
        self.action_tasks.retain(|task| !task.is_finished());
        self.capture_status = format!("正在截取区域 ({x}, {y}) {width}×{height}…");
        let task = self.runtime.spawn("screen-region-capture", move |context| {
            let message = match capture_primary_region(x, y, width, height) {
                Ok(output) => format!("capture-success:{} · {}×{} · {}", output.path.display(), output.width, output.height, output.monitor_name),
                Err(error) => format!("capture-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn begin_long_capture(&mut self, main_window: AnyWindowHandle) {
        if self.long_capture_active || self.long_capture_stitching {
            self.long_capture_status = "长截图正在进行，请继续采集或完成拼接".to_owned();
            return;
        }
        self.main_window_handle = Some(main_window);
        self.long_capture_generation = self.long_capture_generation.wrapping_add(1);
        self.long_capture_frames.clear();
        self.long_capture_active = true;
        self.long_capture_capturing = true;
        self.long_capture_status = "正在采集首帧；应用最小化后会自动截图".to_owned();
        self.capture_long_frame(self.long_capture_generation);
    }

    fn capture_next_long_frame(&mut self, main_window: AnyWindowHandle) {
        if !self.long_capture_active || self.long_capture_stitching || self.long_capture_capturing {
            self.long_capture_status = "请等待当前帧采集完成后再继续".to_owned();
            return;
        }
        self.main_window_handle = Some(main_window);
        self.long_capture_capturing = true;
        self.long_capture_status = "正在采集下一帧；请保持与上一帧相同的页面宽度".to_owned();
        self.capture_long_frame(self.long_capture_generation);
    }

    fn capture_long_frame(&mut self, generation: u64) {
        self.action_tasks.retain(|task| !task.is_finished());
        let task = self.runtime.spawn("long-capture-frame", move |context| {
            // Let the main window minimize and the previously active target window
            // become visible before asking the OS for a screen capture.
            std::thread::sleep(Duration::from_millis(650));
            let capture_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(capture_primary_screen));
            match capture_result {
                Ok(Ok(output)) => {
                    let payload = serde_json::json!({
                        "generation": generation,
                        "path": output.path.display().to_string(),
                        "width": output.width,
                        "height": output.height
                    });
                    context.report_progress(1.0, format!("long-capture-frame-success:{payload}"));
                }
                Ok(Err(error)) => {
                    let payload = serde_json::json!({"generation": generation, "error": error.to_string()});
                    context.report_progress(1.0, format!("long-capture-frame-error:{payload}"));
                }
                Err(_) => {
                    let payload = serde_json::json!({"generation": generation, "error": "截图线程发生异常"});
                    context.report_progress(1.0, format!("long-capture-frame-error:{payload}"));
                }
            }
        });
        self.action_tasks.push(task);
    }

    fn finish_long_capture(&mut self) {
        if self.long_capture_stitching {
            self.long_capture_status = "长截图正在拼接，请稍候".to_owned();
            return;
        }
        if !self.long_capture_active || self.long_capture_capturing || self.long_capture_frames.len() < 2 {
            self.long_capture_status = "至少采集两帧后才能完成长截图".to_owned();
            return;
        }
        self.long_capture_stitching = true;
        self.long_capture_status = "正在匹配重叠区域并拼接长截图…".to_owned();
        let paths = self.long_capture_frames.clone();
        let generation = self.long_capture_generation;
        let task = self.runtime.spawn("long-capture-stitch", move |context| {
            let stitch_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stitch_vertical_capture_files(&paths)));
            match stitch_result {
                Ok(Ok(output)) => {
                    for path in &paths { let _ = std::fs::remove_file(path); }
                    let payload = serde_json::json!({
                        "generation": generation,
                        "path": output.path.display().to_string(),
                        "width": output.width,
                        "height": output.height
                    });
                    context.report_progress(1.0, format!("long-capture-finish-success:{payload}"));
                }
                Ok(Err(error)) => {
                    let payload = serde_json::json!({"generation": generation, "error": error.to_string()});
                    context.report_progress(1.0, format!("long-capture-finish-error:{payload}"));
                }
                Err(_) => {
                    let payload = serde_json::json!({"generation": generation, "error": "长截图拼接线程发生异常"});
                    context.report_progress(1.0, format!("long-capture-finish-error:{payload}"));
                }
            }
        });
        self.action_tasks.push(task);
    }

    fn cancel_long_capture(&mut self) {
        if self.long_capture_stitching {
            self.long_capture_status = "拼接正在进行，完成后再开始新的长截图".to_owned();
            return;
        }
        self.long_capture_generation = self.long_capture_generation.wrapping_add(1);
        let paths = std::mem::take(&mut self.long_capture_frames);
        self.long_capture_active = false;
        self.long_capture_capturing = false;
        self.long_capture_status = "长截图已取消".to_owned();
        let _ = self.runtime.spawn("long-capture-cleanup", move |_| {
            for path in paths { let _ = std::fs::remove_file(path); }
        });
    }

    fn start_screen_capture(&mut self) {
        self.action_tasks.retain(|task| !task.is_finished());
        self.capture_status = "正在截取主显示器…".to_owned();
        let task = self.runtime.spawn("screen-capture", move |context| {
            let message = match capture_primary_screen() {
                Ok(output) => format!(
                    "capture-success:{} · {}×{} · {}",
                    output.path.display(),
                    output.width,
                    output.height,
                    output.monitor_name
                ),
                Err(error) => format!("capture-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn is_ocr_text_editing(&self) -> bool {
        self.input_field_editing
            .as_ref()
            .is_some_and(|(_, field)| *field == InputRuleField::OcrText)
    }

    /// Keep OCR result indices stable while a text editor is bound to one region.
    fn reject_ocr_action_during_text_edit(&mut self, action: &str) -> bool {
        if self.is_ocr_text_editing() {
            self.ocr_status = format!("请先保存或取消当前文本编辑，再{action}。");
            true
        } else {
            false
        }
    }

    fn reset_ocr_for_new_capture(&mut self) {
        if self.is_ocr_text_editing() {
            self.input_field_editing = None;
            self.restore_input_rule_field_text_state();
        }
        if let Some(task) = self.ocr_task.take() {
            task.cancel();
        }
        self.ocr_task_id = None;
        self.ocr_region_target = None;
        self.ocr_region_append = false;
        self.ocr_selection_armed = false;
        self.ocr_selection_start = None;
        self.ocr_selection_current = None;
        self.ocr_selection_rect = None;
        self.ocr_document = None;
        self.ocr_selected_region = None;
        self.ocr_selected_regions.clear();
        self.ocr_progress = 0.0;
        self.ocr_status = "识别图片已更新，请重新开始识别。".to_owned();
    }

    fn select_ocr_image(&mut self) {
        if self.reject_ocr_action_during_text_edit("更换识别图片") { return; }
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished()) {
            self.ocr_status = "当前已有 OCR 任务正在执行，请先取消或等待完成。".to_owned();
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择需要识别的图片")
            .add_filter("图片", &["png", "jpg", "jpeg"])
            .pick_file() else {
            self.ocr_status = "已取消选择图片。".to_owned();
            return;
        };
        if !is_supported_ocr_image_path(&path) {
            self.ocr_status = "目前仅支持 PNG 和 JPEG 图片。".to_owned();
            return;
        }
        match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() && metadata.len() > 0 => {}
            Ok(_) => {
                self.ocr_status = "所选路径不是有效的非空图片文件。".to_owned();
                return;
            }
            Err(error) => {
                self.ocr_status = format!("无法读取所选图片：{error}");
                return;
            }
        }
        self.latest_capture_path = Some(Arc::from(path));
        self.reset_ocr_for_new_capture();
    }


    fn ocr_preview_point(&self, point: (f32, f32)) -> Option<(u32, u32)> {
        let document = self.ocr_document.as_ref()?;
        let bounds = self.ocr_selection_bounds.borrow().as_ref().copied()?;
        let width = bounds.size.width.as_f32();
        let height = bounds.size.height.as_f32();
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 { return None; }
        let local_x = point.0 - bounds.origin.x.as_f32();
        let local_y = point.1 - bounds.origin.y.as_f32();
        if !local_x.is_finite() || !local_y.is_finite() || local_x < 0.0 || local_y < 0.0 || local_x > width || local_y > height {
            return None;
        }
        let x = ((local_x / width) * document.image_width as f32).floor()
            .clamp(0.0, document.image_width.saturating_sub(1) as f32) as u32;
        let y = ((local_y / height) * document.image_height as f32).floor()
            .clamp(0.0, document.image_height.saturating_sub(1) as f32) as u32;
        Some((x, y))
    }

    fn arm_ocr_region_selection(&mut self) {
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished()) {
            self.ocr_status = "OCR 任务执行期间不能更改选区。".to_owned();
            return;
        }
        if self.ocr_document.is_none() || self.latest_capture_path.is_none() {
            self.ocr_status = "请先完成一次 OCR 识别，再框选需要补充识别的区域。".to_owned();
            return;
        }
        if self.input_field_editing.as_ref().is_some_and(|(_, field)| *field == InputRuleField::OcrText) {
            self.ocr_status = "请先保存或取消当前文本编辑，再框选区域。".to_owned();
            return;
        }
        self.ocr_selection_armed = true;
        self.ocr_selection_start = None;
        self.ocr_selection_current = None;
        self.ocr_selection_rect = None;
        self.ocr_status = "请在原图预览中按住鼠标并拖动，框选需要识别的区域。".to_owned();
    }

    fn ocr_selection_pointer_down(&mut self, point: (f32, f32)) {
        let Some(mapped) = self.ocr_preview_point(point) else {
            if self.ocr_selection_armed {
                self.ocr_status = "选区起点必须位于原图预览内部。".to_owned();
            }
            return;
        };
        if !self.ocr_selection_armed {
            if let Some(index) = self.ocr_document.as_ref().and_then(|document| document.region_at(mapped.0, mapped.1)) {
                self.ocr_selected_region = Some(index);
                self.ocr_status = format!("已从原图定位第 {} 条识别文本。", index + 1);
            }
            return;
        }
        self.ocr_selection_start = Some(mapped);
        self.ocr_selection_current = Some(mapped);
        self.ocr_selection_rect = None;
        self.ocr_status = "正在框选 OCR 区域…".to_owned();
    }

    fn ocr_selection_pointer_move(&mut self, point: (f32, f32)) -> bool {
        let Some(start) = self.ocr_selection_start else { return false; };
        let Some(current) = self.ocr_preview_point(point) else { return false; };
        self.ocr_selection_current = Some(current);
        self.ocr_selection_rect = Some(selection_image_rect(start, current));
        true
    }

    fn ocr_selection_pointer_up(&mut self, point: (f32, f32)) {
        let Some(start) = self.ocr_selection_start.take() else { return; };
        let Some(end) = self.ocr_preview_point(point).or(self.ocr_selection_current) else {
            self.ocr_selection_current = None;
            self.ocr_selection_rect = None;
            self.ocr_selection_armed = false;
            self.ocr_status = "选区未完成，请重新框选。".to_owned();
            return;
        };
        let rect = selection_image_rect(start, end);
        self.ocr_selection_current = None;
        self.ocr_selection_armed = false;
        if rect.width < 4 || rect.height < 4 {
            self.ocr_selection_rect = None;
            self.ocr_status = "选区太小，请至少框选 4×4 像素。".to_owned();
            return;
        }
        self.ocr_selection_rect = Some(rect);
        self.ocr_status = format!("已选择区域：x={} y={} · {}×{}，可以开始识别。", rect.x, rect.y, rect.width, rect.height);
    }

    fn run_ocr_selection(&mut self) {
        if self.input_field_editing.as_ref().is_some_and(|(_, field)| *field == InputRuleField::OcrText) {
            self.ocr_status = "请先保存或取消当前文本编辑，再识别选区。".to_owned();
            return;
        }
        let Some(bounds) = self.ocr_selection_rect else {
            self.ocr_status = "请先在原图预览中框选一个区域。".to_owned();
            return;
        };
        let Some(image_path) = self.latest_capture_path.as_ref().map(|path| path.to_path_buf()) else {
            self.ocr_status = "找不到本次识别对应的原始图片。".to_owned();
            return;
        };
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished()) {
            self.ocr_status = "当前已有 OCR 任务正在执行。".to_owned();
            return;
        }
        let models = OcrModelFiles::pp_ocr_v6_small(&self.ocr_model_directory);
        if let Err(error) = models.validate() {
            self.ocr_model_available = false;
            self.ocr_status = format!("模型未就绪：{error}");
            return;
        }
        self.ocr_model_available = true;
        self.ocr_region_target = None;
        self.ocr_region_append = true;
        self.ocr_progress = 0.0;
        self.ocr_status = "正在识别所选区域，结果将追加到当前列表…".to_owned();
        let task = spawn_ocr_region_file_with_options(&self.runtime, models, image_path, bounds, self.ocr_options.clone());
        self.ocr_task_id = Some(task.id());
        self.ocr_task = Some(task);
    }

    fn install_ocr_model_bundle(&mut self) {
        let Some(manifest_path) = rfd::FileDialog::new()
            .set_title("选择经过审核的 OCR 模型清单")
            .add_filter("JSON", &["json"])
            .pick_file() else {
            self.ocr_status = "已取消选择模型清单。".to_owned();
            return;
        };
        let manifest_bytes = match std::fs::read(&manifest_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.ocr_status = format!("模型清单读取失败：{error}");
                return;
            }
        };
        let manifest = match serde_json::from_slice::<OcrModelBundleManifest>(&manifest_bytes) {
            Ok(manifest) => manifest,
            Err(error) => {
                self.ocr_status = format!("模型清单 JSON 无效：{error}");
                return;
            }
        };
        self.install_ocr_model_manifest(manifest);
    }

    fn install_default_ocr_model_bundle(&mut self) {
        let manifest = match serde_json::from_str::<OcrModelBundleManifest>(include_str!(
            "../../../docs/PP_OCRV6_SMALL_MANIFEST.json"
        )) {
            Ok(manifest) => manifest,
            Err(error) => {
                self.ocr_status = format!("内置 PP-OCRv6 small 清单无效：{error}");
                return;
            }
        };
        self.install_ocr_model_manifest(manifest);
    }

    fn install_ocr_model_manifest(&mut self, manifest: OcrModelBundleManifest) {
        if self.ocr_model_install_task.as_ref().is_some_and(|task| !task.is_finished()) {
            self.ocr_status = "模型安装任务正在执行。".to_owned();
            return;
        }
        if manifest.id != PP_OCR_V6_SMALL_MODEL_ID || manifest.version != PP_OCR_V6_SMALL_MODEL_VERSION {
            self.ocr_status = "模型清单 ID 或版本与当前 PP-OCRv6 small 配置不匹配。".to_owned();
            return;
        }
        if let Err(error) = manifest.validate() {
            self.ocr_status = format!("模型清单校验失败：{error}");
            return;
        }
        let Some(model_root) = self.ocr_model_directory.parent().and_then(|path| path.parent()).map(PathBuf::from) else {
            self.ocr_status = "无法确定模型安装目录。".to_owned();
            return;
        };
        let Some(download_manager) = self.download_manager.clone() else {
            self.ocr_status = "下载数据库不可用，无法安全安装 OCR 模型。".to_owned();
            return;
        };
        self.ocr_progress = 0.0;
        self.ocr_status = "正在通过下载管理器获取并校验 OCR 模型…".to_owned();
        let task = self.runtime.spawn("ocr-model-install", move |context| {
            let result = download_and_install_model_bundle_with_manager(
                &manifest,
                model_root,
                &download_manager,
                || context.is_cancelled(),
                |fraction, file_name| {
                    context.report_progress(
                        fraction,
                        format!("ocr-model-install-progress:{}:{file_name}", (fraction * 100.0).round() as u8),
                    );
                },
            );
            match result {
                Ok(_) => context.report_progress(1.0, "ocr-model-install-success"),
                Err(error) => context.report_progress(1.0, format!("ocr-model-install-error:{error}")),
            }
        });
        self.ocr_model_install_task_id = Some(task.id());
        self.ocr_model_install_task = Some(task);
    }

    fn persist_ocr_options(&mut self) -> bool {
        self.config.ocr_rotation = match self.ocr_options.rotation {
            OcrRotation::None => "none",
            OcrRotation::Clockwise90 => "clockwise90",
            OcrRotation::HalfTurn => "halfturn",
            OcrRotation::CounterClockwise90 => "counterclockwise90",
        }.to_owned();
        self.config.ocr_grayscale = self.ocr_options.preprocess.grayscale;
        self.config.ocr_contrast = self.ocr_options.preprocess.contrast;
        self.config.ocr_upscale = self.ocr_options.preprocess.upscale;
        self.config.ocr_max_dimension = self.ocr_options.preprocess.max_dimension;
        self.config.ocr_binarize_threshold = self.ocr_options.preprocess.binarize_threshold;
        let Some(store) = self.config_store.as_ref() else {
            self.ocr_status = "OCR 参数已修改，但配置存储不可用，无法持久化。".to_owned();
            return false;
        };
        if let Err(error) = store.save(&self.config) {
            self.ocr_status = format!("OCR 参数已修改，但配置保存失败：{error}");
            return false;
        }
        true
    }

    fn reset_ocr_options(&mut self) {
        self.ocr_options = OcrOptions::default();
        if self.persist_ocr_options() { self.ocr_status = "已恢复并保存 OCR 默认参数。".to_owned(); }
    }

    fn cycle_ocr_rotation(&mut self) {
        self.ocr_options.rotation = match self.ocr_options.rotation {
            OcrRotation::None => OcrRotation::Clockwise90,
            OcrRotation::Clockwise90 => OcrRotation::HalfTurn,
            OcrRotation::HalfTurn => OcrRotation::CounterClockwise90,
            OcrRotation::CounterClockwise90 => OcrRotation::None,
        };
        if self.persist_ocr_options() { self.ocr_status = "已更新识别方向并保存；下次识别生效。".to_owned(); }
    }

    fn toggle_ocr_grayscale(&mut self) {
        self.ocr_options.preprocess.grayscale = !self.ocr_options.preprocess.grayscale;
        if self.persist_ocr_options() { self.ocr_status = "已更新并保存灰度预处理设置；下次识别生效。".to_owned(); }
    }

    fn cycle_ocr_contrast(&mut self) {
        self.ocr_options.preprocess.contrast = match self.ocr_options.preprocess.contrast as i32 {
            -20 => 0.0, 0 => 12.0, 12 => 25.0, _ => -20.0,
        };
        if self.persist_ocr_options() { self.ocr_status = "已更新并保存对比度设置；下次识别生效。".to_owned(); }
    }

    fn cycle_ocr_upscale(&mut self) {
        self.ocr_options.preprocess.upscale = match (self.ocr_options.preprocess.upscale * 10.0).round() as i32 {
            10 => 1.5, 15 => 2.0, _ => 1.0,
        };
        if self.persist_ocr_options() { self.ocr_status = "已更新并保存小字放大设置；下次识别生效。".to_owned(); }
    }

    fn cycle_ocr_binarization(&mut self) {
        self.ocr_options.preprocess.binarize_threshold = match self.ocr_options.preprocess.binarize_threshold {
            None => Some(160),
            Some(160) => Some(190),
            Some(190) => Some(220),
            _ => None,
        };
        if self.persist_ocr_options() { self.ocr_status = "已更新并保存二值化设置；适合扫描件，普通照片建议关闭。".to_owned(); }
    }

    fn cycle_ocr_max_dimension(&mut self) {
        self.ocr_options.preprocess.max_dimension = match self.ocr_options.preprocess.max_dimension {
            4096 => 6144,
            6144 => 8192,
            _ => 4096,
        };
        if self.persist_ocr_options() { self.ocr_status = "已更新并保存最大处理边长；较高值会增加内存占用。".to_owned(); }
    }

    fn run_ocr(&mut self) {
        if self.reject_ocr_action_during_text_edit("开始新的识别") { return; }
        let Some(image_path) = self.latest_capture_path.as_ref().map(|path| path.to_path_buf()) else {
            self.ocr_status = "请先在“截图与标注”页面截取一张图片。".to_owned();
            return;
        };
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished()) {
            self.ocr_status = "当前已有 OCR 任务正在执行。".to_owned();
            return;
        }
        let models = OcrModelFiles::pp_ocr_v6_small(&self.ocr_model_directory);
        if let Err(error) = models.validate() {
            self.ocr_model_available = false;
            self.ocr_status = format!("模型未就绪：{error}");
            return;
        }
        self.ocr_model_available = true;
        self.ocr_region_target = None;
        self.ocr_region_append = false;
        self.ocr_selection_rect = None;
        self.ocr_selection_armed = false;
        self.ocr_selection_start = None;
        self.ocr_selection_current = None;
        self.ocr_document = None;
        self.ocr_selected_region = None;
        self.ocr_selected_regions.clear();
        self.ocr_progress = 0.0;
        self.ocr_status = "正在准备离线识别…".to_owned();
        let task = spawn_ocr_file_with_options(&self.runtime, models, image_path, self.ocr_options.clone());
        self.ocr_task_id = Some(task.id());
        self.ocr_task = Some(task);
    }

    fn run_ocr_region(&mut self, index: usize) {
        if self.input_field_editing.as_ref().is_some_and(|(_, field)| *field == InputRuleField::OcrText) {
            self.ocr_status = "请先保存或取消当前文本编辑，再重新识别区域。".to_owned();
            return;
        }
        let Some(bounds) = self.ocr_document.as_ref()
            .and_then(|document| document.regions.get(index))
            .map(|region| region.bounds) else {
            self.ocr_status = "该文本区域已不存在，请刷新识别结果。".to_owned();
            return;
        };
        let Some(image_path) = self.latest_capture_path.as_ref().map(|path| path.to_path_buf()) else {
            self.ocr_status = "找不到本次识别对应的原始图片。".to_owned();
            return;
        };
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished()) {
            self.ocr_status = "当前已有 OCR 任务正在执行。".to_owned();
            return;
        }
        let models = OcrModelFiles::pp_ocr_v6_small(&self.ocr_model_directory);
        if let Err(error) = models.validate() {
            self.ocr_model_available = false;
            self.ocr_status = format!("模型未就绪：{error}");
            return;
        }
        self.ocr_model_available = true;
        self.ocr_region_target = Some(index);
        self.ocr_region_append = false;
        self.ocr_selection_armed = false;
        self.ocr_selection_start = None;
        self.ocr_selection_current = None;
        self.ocr_selection_rect = None;
        self.ocr_selected_region = Some(index);
        self.ocr_progress = 0.0;
        self.ocr_status = format!("正在重新识别第 {} 个文本区域…", index + 1);
        let task = spawn_ocr_region_file_with_options(&self.runtime, models, image_path, bounds, self.ocr_options.clone());
        self.ocr_task_id = Some(task.id());
        self.ocr_task = Some(task);
    }

    fn remove_ocr_region(&mut self, index: usize) {
        if self.reject_ocr_action_during_text_edit("删除识别结果") { return; }
        if (self.ocr_region_target.is_some() || self.ocr_region_append)
            && self.ocr_task.as_ref().is_some_and(|task| !task.is_finished())
        {
            self.ocr_status = "区域重新识别期间暂不能删除或调整结果顺序。".to_owned();
            return;
        }
        let Some(document) = self.ocr_document.as_mut() else { return; };
        match document.remove_region(index) {
            Ok(_) => {
                self.ocr_selected_region = match self.ocr_selected_region {
                    Some(selected) if selected == index => None,
                    Some(selected) if selected > index => Some(selected - 1),
                    selected => selected,
                };
                self.ocr_selected_regions.clear();
                self.ocr_status = format!("已删除第 {} 条识别文本。", index + 1);
            }
            Err(error) => self.ocr_status = format!("删除识别文本失败：{error}"),
        }
    }

    fn toggle_ocr_region_selection(&mut self, index: usize) {
        if self.reject_ocr_action_during_text_edit("调整批量选择") { return; }
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished())
            && (self.ocr_region_target.is_some() || self.ocr_region_append)
        {
            self.ocr_status = "区域识别期间暂不能调整批量选择。".to_owned();
            return;
        }
        let exists = self.ocr_document.as_ref().is_some_and(|document| index < document.regions.len());
        if !exists { return; }
        if !self.ocr_selected_regions.insert(index) {
            self.ocr_selected_regions.remove(&index);
        }
        self.ocr_status = format!("已选择 {} 条识别文本。", self.ocr_selected_regions.len());
    }

    fn select_all_ocr_regions(&mut self) {
        if self.reject_ocr_action_during_text_edit("调整批量选择") { return; }
        let count = self.ocr_document.as_ref().map_or(0, |document| document.regions.len());
        if self.ocr_selected_regions.len() == count {
            self.ocr_selected_regions.clear();
        } else {
            self.ocr_selected_regions = (0..count).collect();
        }
        self.ocr_status = format!("已选择 {} 条识别文本。", self.ocr_selected_regions.len());
    }

    fn copy_selected_ocr_regions(&mut self) {
        if self.reject_ocr_action_during_text_edit("复制识别结果") { return; }
        let Some(document) = self.ocr_document.as_ref() else { return; };
        let indices = self.ocr_selected_regions.iter().copied().collect::<Vec<_>>();
        let text = document.selected_text(&indices);
        if text.is_empty() {
            self.ocr_status = "请先选择要复制的识别文本。".to_owned();
            return;
        }
        match set_clipboard_text(&text) {
            Ok(()) => self.ocr_status = format!("已复制 {} 条识别文本。", self.ocr_selected_regions.len()),
            Err(error) => self.ocr_status = format!("复制所选识别文本失败：{error}"),
        }
    }

    fn delete_selected_ocr_regions(&mut self) {
        if self.reject_ocr_action_during_text_edit("批量删除结果") { return; }
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished())
            && (self.ocr_region_target.is_some() || self.ocr_region_append)
        {
            self.ocr_status = "区域识别期间暂不能批量删除结果。".to_owned();
            return;
        }
        let indices = self.ocr_selected_regions.iter().copied().collect::<Vec<_>>();
        if indices.is_empty() {
            self.ocr_status = "请先选择要删除的识别文本。".to_owned();
            return;
        }
        let result = (|| -> anyhow::Result<usize> {
            let document = self.ocr_document.as_mut().context("OCR 结果已清空")?;
            let removed = document.remove_regions(&indices)?.len();
            Ok(removed)
        })();
        match result {
            Ok(removed) => {
                self.ocr_selected_regions.clear();
                self.ocr_selected_region = None;
                self.ocr_status = format!("已批量删除 {removed} 条识别文本。");
            }
            Err(error) => self.ocr_status = format!("批量删除识别文本失败：{error}"),
        }
    }

    fn move_ocr_region(&mut self, index: usize, target: usize) {
        if self.reject_ocr_action_during_text_edit("调整结果顺序") { return; }
        if self.ocr_task.as_ref().is_some_and(|task| !task.is_finished())
            && (self.ocr_region_target.is_some() || self.ocr_region_append)
        {
            self.ocr_status = "区域识别期间暂不能调整结果顺序。".to_owned();
            return;
        }
        let result = self.ocr_document.as_mut()
            .ok_or_else(|| anyhow::anyhow!("OCR 结果已清空"))
            .and_then(|document| document.move_region(index, target));
        match result {
            Ok(()) => {
                self.ocr_selected_region = Some(target);
                self.ocr_selected_regions.clear();
                self.ocr_status = format!("已将第 {} 条识别文本移动到第 {} 位。", index + 1, target + 1);
            }
            Err(error) => self.ocr_status = format!("调整识别文本顺序失败：{error}"),
        }
    }

    fn copy_ocr_text(&mut self) {
        if self.reject_ocr_action_during_text_edit("复制识别结果") { return; }
        let Some(document) = self.ocr_document.as_ref() else { return; };
        let text = document.plain_text();
        if text.is_empty() {
            self.ocr_status = "没有可复制的识别文本。".to_owned();
            return;
        }
        let task = self.runtime.spawn("ocr-copy", move |context| {
            let message = match set_clipboard_text(&text) {
                Ok(()) => "ocr-copy-success:已复制识别文本".to_owned(),
                Err(error) => format!("ocr-copy-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn copy_ocr_region(&mut self, index: usize) {
        if self.reject_ocr_action_during_text_edit("复制识别结果") { return; }
        let Some(region) = self.ocr_document.as_ref().and_then(|document| document.regions.get(index)) else { return; };
        let text = region.text.clone();
        let task = self.runtime.spawn("ocr-copy-region", move |context| {
            let message = match set_clipboard_text(&text) {
                Ok(()) => "ocr-copy-success:已复制当前文本区域".to_owned(),
                Err(error) => format!("ocr-copy-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn export_ocr_text(&mut self) {
        if self.reject_ocr_action_during_text_edit("导出识别结果") { return; }
        let Some(document) = self.ocr_document.as_ref() else { return; };
        let Some(source) = self.latest_capture_path.as_ref() else {
            self.ocr_status = "找不到本次识别对应的图片路径。".to_owned();
            return;
        };
        if let Err(error) = document.validate() {
            self.ocr_status = format!("OCR 结果校验失败，已阻止 TXT 导出：{error}");
            return;
        }
        let text = document.plain_text();
        if text.trim().is_empty() {
            self.ocr_status = "没有可导出的识别文本。".to_owned();
            return;
        }
        let source = source.to_path_buf();
        let task = self.runtime.spawn("ocr-export", move |context| {
            let result = (|| -> anyhow::Result<PathBuf> {
                use std::io::Write;
                let stem = source.file_stem().and_then(|value| value.to_str()).unwrap_or("ocr-result");
                let parent = source.parent().unwrap_or_else(|| std::path::Path::new("."));
                for suffix in 1_u32..=10_000 {
                    let name = if suffix == 1 { format!("{stem}.ocr.txt") } else { format!("{stem}.ocr-{suffix}.txt") };
                    let path = parent.join(name);
                    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                        Ok(mut file) => {
                            file.write_all(text.as_bytes())?;
                            file.sync_all()?;
                            return Ok(path);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
                anyhow::bail!("无法为 OCR 导出结果分配不冲突的文件名");
            })();
            let message = match result {
                Ok(path) => format!("ocr-export-success:{}", path.display()),
                Err(error) => format!("ocr-export-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn export_ocr_json(&mut self) {
        if self.reject_ocr_action_during_text_edit("导出识别结果") { return; }
        let Some(document) = self.ocr_document.as_ref() else { return; };
        let Some(source) = self.latest_capture_path.as_ref() else { return; };
        if let Err(error) = document.validate() {
            self.ocr_status = format!("OCR 结果校验失败，已阻止 JSON 导出：{error}");
            return;
        }
        let payload = match serde_json::to_vec_pretty(document) {
            Ok(payload) => payload,
            Err(error) => {
                self.ocr_status = format!("准备 JSON 导出失败：{error}");
                return;
            }
        };
        let source = source.to_path_buf();
        let task = self.runtime.spawn("ocr-export-json", move |context| {
            let result = (|| -> anyhow::Result<PathBuf> {
                use std::io::Write;
                let stem = source.file_stem().and_then(|value| value.to_str()).unwrap_or("ocr-result");
                let parent = source.parent().unwrap_or_else(|| std::path::Path::new("."));
                for suffix in 1_u32..=10_000 {
                    let name = if suffix == 1 { format!("{stem}.ocr.json") } else { format!("{stem}.ocr-{suffix}.json") };
                    let path = parent.join(name);
                    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                        Ok(mut file) => {
                            file.write_all(&payload)?;
                            file.sync_all()?;
                            return Ok(path);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
                anyhow::bail!("无法为 OCR JSON 分配不冲突的文件名");
            })();
            let message = match result {
                Ok(path) => format!("ocr-export-success:{}", path.display()),
                Err(error) => format!("ocr-export-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
    }

    fn begin_clipboard_group_rename(&mut self, group_id: i64, name: &str) {
        if self.clipboard_search_active || self.input_json_editing || self.input_search_active || self.input_field_editing.is_some() {
            self.clipboard_status = "请先关闭当前编辑状态，再重命名分组。".to_owned();
            return;
        }
        self.clipboard_group_rename_previous_text_state = self.annotation_text_input.lock().ok().map(|state| state.clone());
        if let Ok(mut state) = self.annotation_text_input.lock() {
            state.text = name.to_owned();
            let end = utf16_len(&state.text);
            state.selection = 0..end;
            state.selection_reversed = false;
            state.marked_range = None;
            end_text_mouse_selection(&mut state);
        }
        self.clipboard_group_rename = Some(group_id);
        self.clipboard_status = "正在重命名分组".to_owned();
    }

    fn cancel_clipboard_group_rename(&mut self) {
        self.clipboard_group_rename = None;
        if let Some(previous) = self.clipboard_group_rename_previous_text_state.take() {
            if let Ok(mut state) = self.annotation_text_input.lock() { *state = previous; }
        }
    }

    fn save_clipboard_group_rename(&mut self) {
        let Some(group_id) = self.clipboard_group_rename else { return; };
        let name = self.annotation_text_input.lock().map(|state| state.text.trim().to_owned()).unwrap_or_default();
        if name.is_empty() || name.chars().count() > 48 {
            self.clipboard_status = "分组名称必须为 1 到 48 个字符。".to_owned();
            return;
        }
        self.cancel_clipboard_group_rename();
        self.run_clipboard_action(ClipboardAction::RenameGroup(group_id, name));
    }

    fn run_clipboard_action(&mut self, action: ClipboardAction) {
        let Some(path) = self.clipboard_database_path.clone() else {
            self.clipboard_status = "剪贴板数据库路径不可用".to_owned();
            return;
        };
        self.action_tasks.retain(|task| !task.is_finished());
        let task = self.runtime.spawn("clipboard-action", move |context| {
            let result = (|| -> anyhow::Result<String> {
                let store = ClipboardStore::open(path)?;
                let message = match action {
                    ClipboardAction::Copy(id) => {
                        store.copy_to_system_clipboard(id)?;
                        "已按原始内容类型复制到系统剪贴板".to_owned()
                    }
                    ClipboardAction::Pin(id, pinned) => {
                        store.set_pinned(id, pinned)?;
                        if pinned { "已固定记录" } else { "已取消固定" }.to_owned()
                    }
                    ClipboardAction::Favorite(id, favorite) => {
                        store.set_favorite(id, favorite)?;
                        if favorite { "已加入收藏" } else { "已取消收藏" }.to_owned()
                    }
                    ClipboardAction::AssignGroup(id, group_id) => {
                        store.assign_group(id, group_id)?;
                        if group_id.is_some() { "已加入分组" } else { "已移出分组" }.to_owned()
                    }
                    ClipboardAction::RenameGroup(id, name) => {
                        store.rename_group(id, &name)?;
                        format!("分组已重命名为 {name}")
                    }
                    ClipboardAction::DeleteGroup(id) => {
                        store.delete_group(id)?;
                        "分组已删除，记录已保留并移至未分组".to_owned()
                    }
                    ClipboardAction::CreateGroup => {
                        let groups = store.list_groups()?;
                        let mut suffix = groups.len() + 1;
                        let name = loop {
                            let candidate = format!("分组 {suffix}");
                            if !groups.iter().any(|group| group.name == candidate) { break candidate; }
                            suffix += 1;
                        };
                        store.create_group(&name)?;
                        format!("已创建 {name}")
                    }
                    ClipboardAction::MergeSelected(ids) => {
                        let merged = store.merge_text_entries(&ids, "\n\n")?;
                        set_clipboard_text(&merged)?;
                        format!("已合并 {} 条文本并复制", ids.len())
                    }
                    ClipboardAction::Delete(id) => { store.delete(id)?; "记录已删除".to_owned() }
                    ClipboardAction::ClearUnpinned => {
                        let count = store.clear_unpinned()?;
                        format!("已清理 {count} 条未固定且未收藏的记录")
                    }
                };
                Ok(message)
            })();
            let message = match result {
                Ok(message) => format!("clipboard-action:success:{message}"),
                Err(error) => format!("clipboard-action:error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
        self.clipboard_status = "正在处理剪贴板操作…".to_owned();
    }

    fn begin_input_rule_field_edit(&mut self, id: &str, field: InputRuleField) {
        if field == InputRuleField::OcrText {
            if self.is_ocr_text_editing() {
                self.ocr_status = "请先保存或取消当前文本编辑，再编辑其他识别区域。".to_owned();
                return;
            }
            if self.ocr_region_target.is_some()
                && self.ocr_task.as_ref().is_some_and(|task| !task.is_finished())
            {
                self.ocr_status = "区域重新识别期间暂不能编辑结果。".to_owned();
                return;
            }
            let Ok(index) = id.parse::<usize>() else {
                self.ocr_status = "无效的 OCR 文本区域索引。".to_owned();
                return;
            };
            let Some(region) = self.ocr_document.as_ref().and_then(|document| document.regions.get(index)) else {
                self.ocr_status = "该 OCR 文本区域已不存在。".to_owned();
                return;
            };
            self.input_field_previous_text_state = self.annotation_text_input.lock().ok().map(|state| state.clone());
            if let Ok(mut state) = self.annotation_text_input.lock() {
                state.text = region.text.clone();
                let end = utf16_len(&state.text);
                state.selection = end..end;
                state.selection_reversed = false;
                state.marked_range = None;
                end_text_mouse_selection(&mut state);
            }
            self.input_field_editing = Some((id.to_owned(), field));
            self.ocr_status = format!("正在编辑第 {} 条识别文本", index + 1);
            return;
        }
        if self.input_json_editing || self.input_search_active {
            self.input_status = "请先关闭当前编辑界面。".to_owned();
            return;
        }
        let Some(rule) = self.input_rules.get(id) else {
            self.input_status = "找不到要编辑的规则。".to_owned();
            return;
        };
        if field == InputRuleField::Trigger && matches!(rule.mode, TriggerMode::Manual | TriggerMode::Hotkey) {
            self.input_status = "手动模板和快捷键规则不使用文本触发词。".to_owned();
            return;
        }
        let value = match field {
            InputRuleField::Name => rule.name.clone(),
            InputRuleField::Trigger => rule.trigger.clone(),
            InputRuleField::Replacement => rule.replacement.clone(),
            InputRuleField::Applications => rule.applications.join("\n"),
            InputRuleField::ExcludedApplications => rule.excluded_applications.join("\n"),
            InputRuleField::Hotkey => rule.hotkey.clone().unwrap_or_default(),
            InputRuleField::OcrText => unreachable!("OCR text editing is handled before rule lookup"),
        };
        self.input_field_previous_text_state = self.annotation_text_input.lock().ok().map(|state| state.clone());
        if let Ok(mut state) = self.annotation_text_input.lock() {
            state.text = value;
            let end = utf16_len(&state.text);
            state.selection = end..end;
            state.selection_reversed = false;
            state.marked_range = None;
            end_text_mouse_selection(&mut state);
        }
        self.input_field_editing = Some((id.to_owned(), field));
        self.input_status = format!("正在编辑：{}", field.label());
    }

    fn save_input_rule_field_edit(&mut self) {
        let Some((id, field)) = self.input_field_editing.clone() else { return; };
        let value = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
        if field == InputRuleField::OcrText {
            let Ok(index) = id.parse::<usize>() else {
                self.ocr_status = "无效的 OCR 文本区域索引。".to_owned();
                return;
            };
            let Some(document) = self.ocr_document.as_mut() else {
                self.ocr_status = "OCR 结果已清空，无法保存。".to_owned();
                return;
            };
            if let Err(error) = document.update_region_text(index, value) {
                self.ocr_status = format!("保存识别文本失败：{error}");
                return;
            }
            self.input_field_editing = None;
            self.restore_input_rule_field_text_state();
            self.ocr_status = "识别文本已更新；复制和导出将使用修改后的内容。".to_owned();
            return;
        }
        let Some(mut rule) = self.input_rules.get(&id).cloned() else {
            self.input_status = "规则已不存在，无法保存。".to_owned();
            return;
        };
        match field {
            InputRuleField::Name => rule.name = value,
            InputRuleField::Trigger => rule.trigger = value,
            InputRuleField::Replacement => rule.replacement = value,
            InputRuleField::Applications => rule.applications = value.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect(),
            InputRuleField::ExcludedApplications => rule.excluded_applications = value.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect(),
            InputRuleField::Hotkey => rule.hotkey = if value.trim().is_empty() { None } else { Some(value.trim().to_owned()) },
            InputRuleField::OcrText => unreachable!("OCR text editing is handled before rule lookup"),
        }
        let mut candidate = self.input_rules.clone();
        if let Err(error) = candidate.upsert(rule) {
            self.input_status = format!("保存失败：{error}");
            return;
        }
        if let Some(store) = &self.input_rule_store {
            if let Err(error) = store.save(&candidate) {
                self.input_status = format!("保存失败，原规则未更改：{error}");
                return;
            }
        }
        self.input_rules = candidate;
        if let Some(adapter) = self.input_adapter.as_ref() {
            adapter.update_rules(self.input_rules.clone());
        }
        self.input_field_editing = None;
        self.restore_input_rule_field_text_state();
        self.input_status = if self.input_rule_store.is_some() {
            "规则字段已保存到本机配置。".to_owned()
        } else {
            "规则字段已更新，但配置目录不可用；本次运行结束后不会保留。".to_owned()
        };
    }

    fn cancel_input_rule_field_edit(&mut self) {
        let editing_ocr_text = self.input_field_editing
            .as_ref()
            .is_some_and(|(_, field)| *field == InputRuleField::OcrText);
        self.input_field_editing = None;
        self.restore_input_rule_field_text_state();
        if editing_ocr_text {
            self.ocr_status = "已取消 OCR 文本编辑，识别结果保持不变。".to_owned();
        } else {
            self.input_status = "已取消字段编辑，原规则保持不变。".to_owned();
        }
    }

    fn restore_input_rule_field_text_state(&mut self) {
        if let Some(previous) = self.input_field_previous_text_state.take() {
            if let Ok(mut state) = self.annotation_text_input.lock() {
                *state = previous;
            }
        }
    }

    fn begin_input_template_search(&mut self) {
        if self.input_json_editing {
            self.input_status = "请先退出 JSON 编辑再搜索模板。".to_owned();
            return;
        }
        self.input_search_previous_text_state = self.annotation_text_input.lock().ok().map(|state| state.clone());
        if let Ok(mut state) = self.annotation_text_input.lock() {
            state.text.clear();
            state.selection = 0..0;
            state.selection_reversed = false;
            state.marked_range = None;
            end_text_mouse_selection(&mut state);
        }
        self.input_search_active = true;
        self.input_status = "输入模板名称或内容进行筛选。".to_owned();
    }

    fn close_input_template_search(&mut self) {
        self.input_search_active = false;
        if let Some(previous) = self.input_search_previous_text_state.take() {
            if let Ok(mut state) = self.annotation_text_input.lock() {
                *state = previous;
            }
        }
        self.input_status = "已关闭模板搜索。".to_owned();
    }

    fn begin_input_json_edit(&mut self) {
        self.input_json_previous_text_state = self.annotation_text_input.lock().ok().map(|state| state.clone());
        match serde_json::to_string_pretty(&self.input_rules) {
            Ok(json) => {
                if let Ok(mut state) = self.annotation_text_input.lock() {
                    state.text = json;
                    let end = utf16_len(&state.text);
                    state.selection = end..end;
                    state.selection_reversed = false;
                    state.marked_range = None;
                    end_text_mouse_selection(&mut state);
                }
                self.input_json_editing = true;
                self.input_status = "正在编辑规则 JSON。修改后点击验证并保存；未保存的修改不会覆盖现有规则。".to_owned();
            }
            Err(error) => self.input_status = format!("无法生成规则 JSON：{error}"),
        }
    }

    fn save_input_json_edit(&mut self) {
        let json = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
        let Some(store) = self.input_rule_store.clone() else {
            self.input_status = "规则配置目录不可用，无法保存。".to_owned();
            return;
        };
        match store.import_json(&json) {
            Ok(rules) => match store.save(&rules) {
                Ok(()) => {
                    self.input_rules = rules;
                    if let Some(adapter) = self.input_adapter.as_ref() {
                        adapter.update_rules(self.input_rules.clone());
                    }
                    self.input_status = format!("规则已保存到 {}", store.path().display());
                    self.input_json_editing = false;
                    self.restore_input_json_previous_text_state();
                }
                Err(error) => self.input_status = format!("规则保存失败，原规则未更改：{error}"),
            },
            Err(error) => self.input_status = format!("JSON 校验失败，原规则未更改：{error}"),
        }
    }

    fn cancel_input_json_edit(&mut self) {
        self.input_json_editing = false;
        self.restore_input_json_previous_text_state();
        self.input_status = "已取消 JSON 编辑，原规则保持不变。".to_owned();
    }

    fn restore_input_json_previous_text_state(&mut self) {
        if let Some(previous) = self.input_json_previous_text_state.take() {
            if let Ok(mut state) = self.annotation_text_input.lock() {
                *state = previous;
            }
        }
    }

    fn toggle_input_expansion(&mut self) {
        if self.config.input_expansion_enabled {
            if let Some(mut adapter) = self.input_adapter.take() {
                adapter.stop();
            }
            self.config.input_expansion_enabled = false;
            self.input_adapter_status = "系统级输入监听已关闭".to_owned();
            self.persist_config();
            return;
        }

        let mut adapter = SystemInputAdapter::new(self.input_rules.clone());
        match adapter.start() {
            Ok(()) => {
                adapter.set_enabled(true);
                self.input_adapter_status = format!("系统输入功能已启用：{}", adapter.status());
                self.input_adapter = Some(adapter);
                self.config.input_expansion_enabled = true;
                self.persist_config();
            }
            Err(error) => {
                self.config.input_expansion_enabled = false;
                self.input_adapter_status = format!("无法启用系统输入功能：{error}");
                self.persist_config();
            }
        }
    }

    fn persist_input_rules(&mut self, candidate: RuleSet) {
        if let Err(error) = candidate.validate() {
            self.input_status = format!("规则校验失败，原规则保持不变：{error}");
            return;
        }
        if let Some(store) = &self.input_rule_store {
            if let Err(error) = store.save(&candidate) {
                self.input_status = format!("规则保存失败，原规则保持不变：{error}");
                return;
            }
        }
        self.input_rules = candidate;
        if let Some(adapter) = self.input_adapter.as_ref() {
            adapter.update_rules(self.input_rules.clone());
        }
        self.input_status = match &self.input_rule_store {
            Some(store) => format!("规则已保存到 {}", store.path().display()),
            None => "规则目录不可用，修改仅在本次运行期间有效。".to_owned(),
        };
    }

    fn import_input_rules_file(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON 规则文件", &["json"])
            .pick_file()
        else {
            self.input_status = "已取消导入。".to_owned();
            return;
        };
        let Some(store) = self.input_rule_store.clone() else {
            self.input_status = "规则配置目录不可用，无法导入。".to_owned();
            return;
        };
        match store.import_file(&path) {
            Ok(rules) => match store.save(&rules) {
                Ok(()) => {
                    self.input_rules = rules;
                    if let Some(adapter) = self.input_adapter.as_ref() { adapter.update_rules(self.input_rules.clone()); }
                    self.input_status = format!("已从 {} 导入并保存规则", path.display());
                }
                Err(error) => self.input_status = format!("导入校验通过，但保存失败；当前规则未更改：{error}"),
            },
            Err(error) => self.input_status = format!("导入失败，当前规则未更改：{error}"),
        }
    }

    fn export_input_rules_file(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON 规则文件", &["json"])
            .set_file_name("input-rules.json")
            .save_file()
        else {
            self.input_status = "已取消导出。".to_owned();
            return;
        };
        let Some(store) = self.input_rule_store.clone() else {
            self.input_status = "规则配置目录不可用，无法导出。".to_owned();
            return;
        };
        match store.export_file(&self.input_rules, &path) {
            Ok(()) => self.input_status = format!("规则已导出到 {}", path.display()),
            Err(error) => self.input_status = format!("导出失败：{error}"),
        }
    }

    fn copy_input_rules_json(&mut self) {
        let Some(store) = self.input_rule_store.clone() else {
            self.input_status = "规则配置目录不可用，无法导出。".to_owned();
            return;
        };
        let rules = self.input_rules.clone();
        let task = self.runtime.spawn("input-rules-export", move |context| {
            let message = match store.export_json(&rules).and_then(|json| {
                set_clipboard_text(&json)?;
                Ok(())
            }) {
                Ok(()) => "input-rules-export:规则 JSON 已复制到剪贴板".to_owned(),
                Err(error) => format!("input-rules-export-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
        self.input_status = "正在导出规则 JSON…".to_owned();
    }

    fn add_input_example(&mut self) {
        let rule = TextRule {
            id: "example-email".to_owned(), name: "邮箱地址示例".to_owned(), trigger: "myemail".to_owned(),
            replacement: "name@example.com".to_owned(), mode: TriggerMode::Abbreviation,
            end: TriggerEnd::SpaceOrEnter, enabled: true, applications: Vec::new(), excluded_applications: Vec::new(), hotkey: None,
        };
        let mut candidate = self.input_rules.clone();
        match candidate.upsert(rule) {
            Ok(()) => self.persist_input_rules(candidate),
            Err(error) => self.input_status = format!("添加失败：{error}"),
        }
    }

    fn toggle_input_rule(&mut self, id: &str) {
        let mut candidate = self.input_rules.clone();
        if let Some(rule) = candidate.rules.iter_mut().find(|rule| rule.id == id) {
            rule.enabled = !rule.enabled;
            self.persist_input_rules(candidate);
        }
    }

    fn delete_input_rule(&mut self, id: &str) {
        let mut candidate = self.input_rules.clone();
        if candidate.remove(id) { self.persist_input_rules(candidate); }
    }

    fn add_input_hotkey_example(&mut self) {
        let rule = TextRule {
            id: "example-hotkey-template".to_owned(),
            name: "快捷键模板示例".to_owned(),
            trigger: String::new(),
            replacement: "此致\\nDream".to_owned(),
            mode: TriggerMode::Hotkey,
            end: TriggerEnd::Immediate,
            enabled: false,
            applications: Vec::new(),
            excluded_applications: Vec::new(),
            hotkey: Some("Ctrl+Shift+M".to_owned()),
        };
        let mut candidate = self.input_rules.clone();
        match candidate.upsert(rule) {
            Ok(()) => self.persist_input_rules(candidate),
            Err(error) => self.input_status = format!("添加失败：{error}"),
        }
    }

    fn add_input_manual_example(&mut self) {
        let rule = TextRule {
            id: "example-manual-signature".to_owned(),
            name: "手动签名模板示例".to_owned(),
            trigger: String::new(),
            replacement: "此致\nDream".to_owned(),
            mode: TriggerMode::Manual,
            end: TriggerEnd::Immediate,
            enabled: true,
            applications: Vec::new(),
            excluded_applications: Vec::new(),
            hotkey: None,
        };
        let mut candidate = self.input_rules.clone();
        match candidate.upsert(rule) {
            Ok(()) => self.persist_input_rules(candidate),
            Err(error) => self.input_status = format!("添加失败：{error}"),
        }
    }

    fn copy_input_rule_replacement(&mut self, id: &str) {
        let Some(rule) = self.input_rules.get(id) else {
            self.input_status = "找不到所选模板。".to_owned();
            return;
        };
        let replacement = rule.replacement.clone();
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let time = chrono::Local::now().format("%H:%M:%S").to_string();
        let allow_clipboard = self.config.clipboard_template_variable_enabled;
        let task = self.runtime.spawn("input-manual-snippet-copy", move |context| {
            let result = (|| -> anyhow::Result<String> {
                let clipboard_text = if allow_clipboard {
                    Some(get_clipboard_text().map_err(|error| anyhow::anyhow!("已启用剪贴板模板变量，但无法读取剪贴板：{error}"))?)
                } else {
                    None
                };
                render_template(&replacement, TemplateContext {
                    date: Some(&date),
                    time: Some(&time),
                    clipboard: clipboard_text.as_deref(),
                }).map_err(|error| anyhow::anyhow!("模板渲染失败：{error:?}"))
            })();
            let message = match result.and_then(|rendered| {
                set_clipboard_text(&rendered)?;
                Ok(())
            }) {
                Ok(()) => "input-manual-snippet-copy:模板内容已渲染并复制".to_owned(),
                Err(error) => format!("input-manual-snippet-copy-error:{error}"),
            };
            context.report_progress(1.0, message);
        });
        self.action_tasks.push(task);
        self.input_status = "正在复制模板内容…".to_owned();
    }

    fn add_input_prefix_example(&mut self) {
        let rule = TextRule {
            id: "example-address-prefix".to_owned(),
            name: "地址模板前缀示例".to_owned(),
            trigger: ";;addr".to_owned(),
            replacement: "请在这里填写常用地址".to_owned(),
            mode: TriggerMode::Prefix,
            end: TriggerEnd::Tab,
            enabled: true,
            applications: Vec::new(),
            excluded_applications: Vec::new(),
            hotkey: None,
        };
        let mut candidate = self.input_rules.clone();
        match candidate.upsert(rule) {
            Ok(()) => self.persist_input_rules(candidate),
            Err(error) => self.input_status = format!("添加失败：{error}"),
        }
    }

    fn cycle_input_end(&mut self, id: &str) {
        let mut candidate = self.input_rules.clone();
        if let Some(rule) = candidate.rules.iter_mut().find(|rule| rule.id == id) {
            rule.end = match rule.end {
                TriggerEnd::SpaceOrEnter => TriggerEnd::SpaceEnterOrPunctuation,
                TriggerEnd::SpaceEnterOrPunctuation => TriggerEnd::Tab,
                TriggerEnd::Tab => TriggerEnd::Immediate,
                TriggerEnd::Immediate => TriggerEnd::SpaceOrEnter,
            };
            self.persist_input_rules(candidate);
        }
    }

    fn toggle_input_trigger_mode(&mut self, id: &str) {
        let mut candidate = self.input_rules.clone();
        if let Some(rule) = candidate.rules.iter_mut().find(|rule| rule.id == id) {
            match rule.mode {
                TriggerMode::Abbreviation => {
                    rule.mode = TriggerMode::Prefix;
                    if !rule.trigger.starts_with(";;") { rule.trigger = format!(";;{}", rule.trigger); }
                }
                TriggerMode::Prefix => {
                    rule.mode = TriggerMode::Abbreviation;
                    rule.trigger = rule.trigger.trim_start_matches(";;").to_owned();
                }
                TriggerMode::Hotkey | TriggerMode::Manual => return,
            }
            self.persist_input_rules(candidate);
        }
    }


    fn begin_clipboard_search(&mut self) {
        if self.input_json_editing || self.input_search_active || self.input_field_editing.is_some() {
            self.clipboard_status = "请先关闭当前编辑界面。".to_owned();
            return;
        }
        if self.clipboard_search_active { return; }
        self.clipboard_search_previous_text_state = self.annotation_text_input.lock().ok().map(|state| state.clone());
        if let Ok(mut state) = self.annotation_text_input.lock() {
            state.text.clear();
            state.selection = 0..0;
            state.selection_reversed = false;
            state.marked_range = None;
            end_text_mouse_selection(&mut state);
        }
        self.clipboard_search_active = true;
        self.clipboard_status = "输入关键词筛选剪贴板记录（搜索每条记录前 1024 个字符）。".to_owned();
    }

    fn close_clipboard_search(&mut self) {
        self.clipboard_search_active = false;
        if let Some(previous) = self.clipboard_search_previous_text_state.take() {
            if let Ok(mut state) = self.annotation_text_input.lock() { *state = previous; }
        }
    }

    fn refresh_download_records(&mut self) {
        if let Some(manager) = &self.download_manager {
            match manager.list(500) {
                Ok(records) => self.download_records = records,
                Err(error) => self.download_status = format!("读取下载任务失败：{error}"),
            }
        }
    }

    fn add_download_from_clipboard(&mut self) {
        let url = match get_clipboard_text() {
            Ok(value) => value.trim().to_owned(),
            Err(error) => { self.download_status = format!("读取剪贴板失败：{error}"); return; }
        };
        if url.is_empty() {
            self.download_status = "剪贴板没有可用的下载链接".to_owned();
            return;
        }
        let Some(directory) = rfd::FileDialog::new().set_title("选择下载保存目录").pick_folder() else {
            self.download_status = "已取消添加下载".to_owned();
            return;
        };
        let Some(manager) = &self.download_manager else {
            self.download_status = "下载数据库不可用".to_owned();
            return;
        };
        match manager.enqueue(&url, directory) {
            Ok(record) => {
                self.download_status = format!("已加入下载队列：#{} {}", record.id, record.file_name);
                self.refresh_download_records();
            }
            Err(error) => self.download_status = format!("添加下载失败：{error}"),
        }
    }

    fn start_download(&mut self, id: i64) {
        self.reap_pending_download_deletions();
        if self.download_delete_pending.contains(&id) {
            self.download_status = format!("下载任务 #{id} 正在等待删除，不能重新启动");
            return;
        }
        if self.download_tasks.iter().any(|(task_id, task)| *task_id == id && !task.is_finished()) {
            self.download_status = format!("下载任务 #{id} 正在运行");
            return;
        }
        let active = self.download_tasks.iter().filter(|(_, task)| !task.is_finished()).count();
        let max_concurrent = self.config.download_max_concurrent_tasks.clamp(1, 8) as usize;
        if active >= max_concurrent {
            if !self.download_pending.contains(&id) {
                self.download_pending.push_back(id);
            }
            self.download_status = format!("下载任务 #{id} 已加入等待队列（最多 {max_concurrent} 个并发）");
            return;
        }
        let Some(manager) = self.download_manager.clone() else {
            self.download_status = "下载数据库不可用".to_owned();
            return;
        };
        match manager.get(id) {
            Ok(Some(_)) => {}
            Ok(None) => {
                self.download_status = format!("下载任务 #{id} 已不存在");
                return;
            }
            Err(error) => {
                self.download_status = format!("读取下载任务 #{id} 失败：{error}");
                return;
            }
        }
        let speed_limit = (self.config.download_speed_limit_kib > 0)
            .then_some(self.config.download_speed_limit_kib as u64 * 1024);
        let connections = match self.config.download_connections { 2 | 4 | 8 | 16 => self.config.download_connections as usize, _ => 4 };
        let task = spawn_download_with_options_and_speed_limit(
            &self.runtime,
            manager,
            id,
            SegmentDownloadOptions { connections },
            speed_limit,
        );
        self.download_tasks.retain(|(_, task)| !task.is_finished());
        self.download_tasks.push((id, task));
        self.download_status = format!("已启动下载任务 #{id}");
    }

    fn queue_all_downloads(&mut self) {
        self.download_pending.clear();
        for record in &self.download_records {
            if matches!(record.status, DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed)
                && !self.download_delete_pending.contains(&record.id)
                && !self.download_tasks.iter().any(|(id, task)| *id == record.id && !task.is_finished())
            {
                self.download_pending.push_back(record.id);
            }
        }
        self.pump_download_queue();
        self.download_status = format!("队列已调度，等待中的任务：{}", self.download_pending.len());
    }

    fn reap_pending_download_deletions(&mut self) {
        let finished_pending_deletions = self.download_tasks.iter()
            .filter(|(download_id, task)| task.is_finished() && self.download_delete_pending.contains(download_id))
            .map(|(_, task)| task.id())
            .collect::<Vec<_>>();
        for runtime_task_id in finished_pending_deletions {
            self.reap_download_task(runtime_task_id);
        }
    }

    fn pump_download_queue(&mut self) {
        self.reap_pending_download_deletions();
        self.download_tasks.retain(|(_, task)| !task.is_finished());
        let max_concurrent = self.config.download_max_concurrent_tasks.clamp(1, 8) as usize;
        while self.download_tasks.len() < max_concurrent {
            let Some(id) = self.download_pending.pop_front() else { break; };
            self.start_download(id);
        }
    }

    fn cancel_download(&mut self, id: i64) {
        if let Some((_, task)) = self.download_tasks.iter().find(|(task_id, task)| *task_id == id && !task.is_finished()) {
            task.cancel();
            self.download_status = format!("正在暂停下载任务 #{id}…");
        }
    }

    fn delete_download(&mut self, id: i64) {
        self.download_pending.retain(|pending_id| *pending_id != id);
        if let Some((_, task)) = self.download_tasks.iter().find(|(task_id, task)| *task_id == id && !task.is_finished()) {
            self.download_delete_pending.insert(id);
            task.cancel();
            self.download_status = format!("正在停止下载任务 #{id}，停止后会删除任务及未完成数据…");
            return;
        }
        let Some(manager) = &self.download_manager else { return; };
        match manager.delete(id, true) {
            Ok(true) => self.download_status = format!("已删除下载任务 #{id}（不会删除已完成文件）"),
            Ok(false) => self.download_status = format!("下载任务 #{id} 不存在"),
            Err(error) => self.download_status = format!("删除下载任务失败：{error}"),
        }
        self.refresh_download_records();
    }

    fn reap_download_task(&mut self, runtime_task_id: u64) -> bool {
        let Some(index) = self.download_tasks.iter().position(|(_, task)| task.id() == runtime_task_id) else {
            return false;
        };
        let (download_id, task) = self.download_tasks.remove(index);
        drop(task);
        if self.download_delete_pending.remove(&download_id) {
            match self.download_manager.as_ref().map(|manager| manager.delete(download_id, true)) {
                Some(Ok(true)) => self.download_status = format!("已删除下载任务 #{download_id}（已完成文件保留）"),
                Some(Ok(false)) => self.download_status = format!("下载任务 #{download_id} 已不存在"),
                Some(Err(error)) => self.download_status = format!("删除下载任务 #{download_id} 失败：{error}"),
                None => self.download_status = "下载数据库不可用，无法完成删除".to_owned(),
            }
        }
        true
    }

    fn finish_download_task(&mut self, runtime_task_id: u64) {
        if self.reap_download_task(runtime_task_id) {
            self.pump_download_queue();
        }
    }

    fn persist_config(&mut self) {
        match &self.config_store {
            Some(store) => match store.save(&self.config) {
                Ok(()) => self.config_status = "配置已保存".to_owned(),
                Err(error) => self.config_status = format!("保存配置失败：{error}"),
            },
            None => self.config_status = "配置目录不可用，修改仅在本次运行有效".to_owned(),
        }
    }

    fn clipboard_action_button(
        &self,
        label: &'static str,
        action: ClipboardAction,
        id: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div().id(id).px_2().py_1().rounded_md().bg(rgb(0x29364a)).text_xs().child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.run_clipboard_action(action.clone());
                cx.notify();
            }))
    }

    fn region_adjust_button(
        &self, label: &'static str, axis: RegionAxis, increase: bool, id: &'static str, cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div().id(id).px_3().py_2().rounded_md().bg(rgb(0x29364a)).child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.adjust_region(axis, increase);
                cx.notify();
            }))
    }

    fn setting_button(        &self,
        label: String,
        id: &'static str,
        cx: &mut Context<Self>,
        update: impl Fn(&mut AppConfig) + 'static,
    ) -> impl IntoElement {
        div().id(id).px_3().py_2().rounded_md().bg(rgb(0x29364a)).child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                let previous_speed_limit = this.config.download_speed_limit_kib;
                update(&mut this.config);
                if previous_speed_limit != this.config.download_speed_limit_kib {
                    if let Some(manager) = this.download_manager.as_ref() {
                        let limit = (this.config.download_speed_limit_kib > 0)
                            .then_some(this.config.download_speed_limit_kib as u64 * 1024);
                        if let Err(error) = manager.set_global_speed_limit(limit) {
                            this.download_status = format!("更新全局下载限速失败：{error}");
                        } else {
                            this.download_status = if limit.is_some() {
                                format!("全局下载限速已更新为 {} KiB/s（运行中的任务同步生效）", this.config.download_speed_limit_kib)
                            } else {
                                "全局下载限速已取消（运行中的任务同步生效）".to_owned()
                            };
                        }
                    }
                }
                this.persist_config();
                cx.notify();
            }))
    }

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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main_window_handle = window.window_handle();
        let long_capture_start_handle = main_window_handle;
        let long_capture_next_handle = main_window_handle;
        window.handle_input(
            &self.annotation_text_focus,
            AnnotationTextInputHandler {
                state: self.annotation_text_input.clone(),
                bounds: self.annotation_text_input_bounds.clone(),
                layout: self.annotation_text_layout.clone(),
            },
            cx,
        );
        let (annotation_text, annotation_text_selection, annotation_text_reversed) = self.annotation_text_input.lock()
            .map(|state| (state.text.clone(), state.selection.clone(), state.selection_reversed))
            .unwrap_or_default();
        let text_style = window.text_style();
        let text_run = TextRun {
            len: annotation_text.len(),
            font: text_style.font(),
            color: text_style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text_layout = window.text_system().shape_line(
            annotation_text.clone().into(),
            text_style.font_size.to_pixels(window.rem_size()),
            &[text_run],
            None,
        );
        *self.annotation_text_layout.borrow_mut() = Some(text_layout);
        let annotation_text_display = if annotation_text.is_empty() {
            div().child("文字内容（支持系统输入法）")
        } else {
            let byte_range = utf16_range_to_bytes(&annotation_text, annotation_text_selection.clone());
            let before = annotation_text[..byte_range.start].to_owned();
            let selected = annotation_text[byte_range.clone()].to_owned();
            let after = annotation_text[byte_range.end..].to_owned();
            let caret = div().w(px(1.0)).h(px(18.0)).bg(rgb(0x3b82f6));
            let selection = div().bg(rgb(0x2563eb)).text_color(rgb(0xffffff)).child(selected);
            if annotation_text_reversed {
                div().flex().items_center()
                    .child(before)
                    .child(caret)
                    .child(selection)
                    .child(after)
            } else {
                div().flex().items_center()
                    .child(before)
                    .child(selection)
                    .child(caret)
                    .child(after)
            }
        };
        let dark = match self.config.theme {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => matches!(
                window.appearance(),
                gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
            ),
        };
        let (background, panel, border, foreground, muted, secondary, accent, panel_border) =
            if dark {
                (
                    rgb(0x11151c), rgb(0x1b2430), rgb(0x29313d), rgb(0xe6eaf0),
                    rgb(0x8290a3), rgb(0xaab5c4), rgb(0x29364a), rgb(0x303d4e),
                )
            } else {
                (
                    rgb(0xf4f6f9), rgb(0xffffff), rgb(0xd9dee7), rgb(0x202733),
                    rgb(0x667085), rgb(0x475467), rgb(0xe6ebf2), rgb(0xe1e6ee),
                )
            };
        let (annotation_tool, annotation_color, annotation_thickness, annotation_mosaic_block, annotation_can_add_number) =
            self.annotation_editor.lock().ok().and_then(|state| state.as_ref().map(|editor| (
                editor.tool(), editor.color(), editor.thickness(), editor.mosaic_block_size(), editor.can_add_number()
            ))).unwrap_or((AnnotationTool::Rectangle, [239, 68, 68, 255], 3, 12, true));
        let annotation_text_items = self.annotation_editor.lock().ok()
            .and_then(|state| state.as_ref().map(|editor| {
                editor.document().operations().iter().enumerate().filter_map(|(index, operation)| {
                    if let Annotation::Text { text, .. } = operation {
                        let label = text.lines().next().unwrap_or("").chars().take(24).collect::<String>();
                        Some((index, label, self.annotation_selected_text == Some(index)))
                    } else {
                        None
                    }
                }).collect::<Vec<_>>()
            }))
            .unwrap_or_default();
        let capture_preview = self.latest_capture_path.clone()
            .map(|path| img(path).w(px(560.0)).into_any_element())
            .unwrap_or_else(|| div().text_color(muted).child("完成截图后将在此显示预览").into_any_element());
        let annotation_canvas = match (
            self.annotation_dimensions,
            self.annotation_preview_path.clone().or_else(|| self.latest_capture_path.clone()),
        ) {
            (Some((source_width, source_height)), Some(path)) if source_width > 0 && source_height > 0 => {
                let scale = (560.0_f32 / source_width as f32).min(680.0_f32 / source_height as f32);
                let canvas_width = source_width as f32 * scale;
                let canvas_height = source_height as f32 * scale;
                let bounds_store = self.annotation_canvas_bounds.clone();
                Some(
                    div()
                        .relative()
                        .w(px(canvas_width))
                        .h(px(canvas_height))
                        .bg(rgb(0x080b10))
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                            this.annotation_pointer_down((event.position.x.as_f32(), event.position.y.as_f32()));
                            cx.notify();
                        }))
                        .child(img(path).w(px(canvas_width)).h(px(canvas_height)))
                        .child(
                            canvas(
                                move |bounds, _, _| { *bounds_store.borrow_mut() = Some(bounds); },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .w(px(canvas_width))
                            .h(px(canvas_height)),
                        )
                        .into_any_element()
                )
            }
            _ => Some(div().text_color(muted).child("打开当前截图后，此处显示可交互标注画布").into_any_element()),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if this.annotation_pointer_move((event.position.x.as_f32(), event.position.y.as_f32())) {
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                this.annotation_pointer_up((event.position.x.as_f32(), event.position.y.as_f32()));
                cx.notify();
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                this.annotation_pointer_up((event.position.x.as_f32(), event.position.y.as_f32()));
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_6()
                    .py_4()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child("NewTools3000")
                            .child(
                                div()
                                    .text_color(muted)
                                    .child("GPUI"),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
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
                            .border_color(border)
                            .child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .text_xs()
                                    .text_color(muted)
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
                                    .text_color(muted)
                                    .child("工具"),
                            )
                            .child(self.navigation_button("截图与标注", AppPage::Capture, "nav-capture", cx))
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
                                    .text_color(secondary)
                                    .child(self.page.description()),
                            )
                            .when(self.page == AppPage::Overview, |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .p_5()
                                        .rounded_lg()
                                        .bg(panel)
                                        .border_1()
                                        .border_color(panel_border)
                                        .gap_2()
                                        .child("GPUI 迁移第一阶段")
                                        .child(
                                            div()
                                                .text_color(secondary)
                                                .child("桌面窗口、基础布局和交互式导航已经建立。接下来将逐步迁移已有 Core 能力，而不是先堆叠未接通的功能入口。"),
                                        ),
                                )
                            })
                            .when(self.page == AppPage::Capture, |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .p_5()
                                        .rounded_lg()
                                        .bg(panel)
                                        .border_1()
                                        .border_color(panel_border)
                                        .gap_3()
                                        .child("主显示器全屏截图")
                                        .child("截图会保存到系统图片目录下的 NewTools3000/Captures 文件夹。")
                                        .child(
                                            div()
                                                .id("capture-primary-screen")
                                                .px_3()
                                                .py_2()
                                                .rounded_md()
                                                .bg(accent)
                                                .child("立即截图")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.start_screen_capture();
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div().mt_3().p_4().rounded_lg().bg(background).border_1().border_color(panel_border).gap_3()
                                                .child("滚动长截图")
                                                .child("手动滚动采集：仅截取主显示器。开始或采集下一帧时应用会自动最小化并截取当前屏幕，采集完成后自动恢复。请在同一页面、相同窗口宽度下向下滚动，每帧保留明显重叠区域（建议约三分之一），至少采集两帧。")
                                                .child(div().flex().gap_2().flex_wrap()
                                                    .child(div().id("long-capture-start").px_3().py_2().rounded_md().bg(accent)
                                                        .child("开始长截图")
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            if !this.long_capture_active && !this.long_capture_stitching {
                                                                this.begin_long_capture(long_capture_start_handle);
                                                                window.minimize_window();
                                                                cx.notify();
                                                            }
                                                        })))
                                                    .child(div().id("long-capture-next").px_3().py_2().rounded_md().bg(if self.long_capture_active { accent } else { panel_border })
                                                        .child("采集下一帧")
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            if this.long_capture_active && !this.long_capture_stitching {
                                                                this.capture_next_long_frame(long_capture_next_handle);
                                                                window.minimize_window();
                                                                cx.notify();
                                                            }
                                                        })))
                                                    .child(div().id("long-capture-finish").px_3().py_2().rounded_md().bg(panel_border)
                                                        .child("完成并拼接")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.finish_long_capture(); cx.notify(); })))
                                                    .child(div().id("long-capture-cancel").px_3().py_2().rounded_md().bg(panel_border)
                                                        .child("取消")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.cancel_long_capture(); cx.notify(); }))))
                                                .child(format!("采集帧数：{} · {}", self.long_capture_frames.len(), self.long_capture_status))
                                        )
                                        .child(
                                            div()
                                                .mt_3()
                                                .p_4()
                                                .rounded_lg()
                                                .bg(background)
                                                .border_1()
                                                .border_color(panel_border)
                                                .gap_3()
                                                .child("区域截图")
                                                .child("通过坐标与尺寸调整捕获矩形；每次点击调整 50 像素。坐标原点位于主显示器左上角。")
                                                .child(format!("X：{} px", self.region_x))
                                                .child(
                                                    div().flex().gap_2()
                                                        .child(self.region_adjust_button("X −", RegionAxis::X, false, "region-x-minus", cx))
                                                        .child(self.region_adjust_button("X +", RegionAxis::X, true, "region-x-plus", cx)),
                                                )
                                                .child(format!("Y：{} px", self.region_y))
                                                .child(
                                                    div().flex().gap_2()
                                                        .child(self.region_adjust_button("Y −", RegionAxis::Y, false, "region-y-minus", cx))
                                                        .child(self.region_adjust_button("Y +", RegionAxis::Y, true, "region-y-plus", cx)),
                                                )
                                                .child(format!("宽度：{} px", self.region_width))
                                                .child(
                                                    div().flex().gap_2()
                                                        .child(self.region_adjust_button("宽度 −", RegionAxis::Width, false, "region-width-minus", cx))
                                                        .child(self.region_adjust_button("宽度 +", RegionAxis::Width, true, "region-width-plus", cx)),
                                                )
                                                .child(format!("高度：{} px", self.region_height))
                                                .child(
                                                    div().flex().gap_2()
                                                        .child(self.region_adjust_button("高度 −", RegionAxis::Height, false, "region-height-minus", cx))
                                                        .child(self.region_adjust_button("高度 +", RegionAxis::Height, true, "region-height-plus", cx)),
                                                )
                                                .child(
                                                    div()
                                                        .id("capture-region")
                                                        .px_3()
                                                        .py_2()
                                                        .rounded_md()
                                                        .bg(accent)
                                                        .child("截取此区域")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.start_region_capture();
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(
                                                    div()
                                                        .id("capture-drag-selection")
                                                        .px_3()
                                                        .py_2()
                                                        .rounded_md()
                                                        .bg(rgb(0x2563eb))
                                                        .child("拖拽选区截图")
                                                        .on_click(cx.listener(move |this, _, _window, cx| {
                                                            this.open_selection_overlay(main_window_handle, cx);
                                                            cx.notify();
                                                        })),
                                                ),
                                        )
                                        .child(
                                            div().mt_3().p_4().rounded_lg().bg(background).border_1().border_color(panel_border).gap_3()
                                                .child(div().flex().items_center().justify_between()
                                                    .child("显示器")
                                                    .child(div().id("refresh-capturable-monitors").px_3().py_2().rounded_md().bg(accent)
                                                        .child("刷新显示器")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.refresh_monitors(); cx.notify(); }))))
                                                .child(self.monitor_status.clone())
                                                .when(self.capturable_monitors.is_empty(), |list| list.child(div().text_color(muted).child("未发现显示器信息，请刷新。")))
                                                .children(self.capturable_monitors.iter().map(|monitor| {
                                                    let id = monitor.id;
                                                    div().p_3().rounded_md().bg(panel).border_1().border_color(panel_border).gap_1()
                                                        .child(format!("{}{}", monitor.name, if monitor.is_primary { " · 主显示器" } else { "" }))
                                                        .child(div().text_xs().text_color(muted).child(format!(
                                                            "桌面位置 ({}, {}) · {}×{} · 缩放 {:.2}× · ID {}",
                                                            monitor.x, monitor.y, monitor.width, monitor.height, monitor.scale_factor, monitor.id
                                                        )))
                                                        .child(div().id(format!("capture-monitor-{id}")).px_3().py_2().rounded_md().bg(accent)
                                                            .child("截取此显示器")
                                                            .on_click(cx.listener(move |this, _, _, cx| { this.start_monitor_capture(id); cx.notify(); })))
                                                }))
                                        )
                                        .child(
                                             div().mt_3().p_4().rounded_lg().bg(background).border_1().border_color(panel_border).gap_3()
                                                 .child(div().flex().items_center().justify_between()
                                                     .child("窗口截图")
                                                     .child(div().id("refresh-capturable-windows").px_3().py_2().rounded_md().bg(accent)
                                                         .child("刷新窗口")
                                                         .on_click(cx.listener(|this, _, _, cx| { this.refresh_windows(); cx.notify(); }))))
                                                 .child(self.window_status.clone())
                                                 .when(self.capturable_windows.is_empty(), |list| list.child(div().text_color(muted).child("没有可捕获的窗口，点击“刷新窗口”重新枚举。")))
                                                 .children(self.capturable_windows.iter().map(|window| {
                                                     let id = window.id;
                                                     div().p_3().rounded_md().bg(panel).border_1().border_color(panel_border).gap_1()
                                                         .child(window.title.clone())
                                                         .child(div().text_xs().text_color(muted).child(format!("{} · {}×{} · ID {}", window.app_name, window.width, window.height, window.id)))
                                                         .child(div().id(format!("capture-window-{id}")).px_3().py_2().rounded_md().bg(accent)
                                                             .child("截取此窗口")
                                                             .on_click(cx.listener(move |this, _, _, cx| { this.start_window_capture(id); cx.notify(); })))
                                                 }))
                                         )
                                         .child(self.capture_status.clone())
                                        .child(capture_preview)
                                        .child(
                                            div().mt_3().p_4().rounded_lg().bg(background).border_1().border_color(panel_border).gap_3()
                                                .child("截图标注")
                                                .child("从当前截图创建独立编辑文档。原始截图保持不变，导出会生成新的 PNG 文件。")
                                                .child(div().flex().gap_2().flex_wrap()
                                                    .child(div().id("annotation-open").px_3().py_2().rounded_md().bg(accent)
                                                        .child("打开当前截图")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.open_annotation_editor(); cx.notify(); })))
                                                    .child(div().id("annotation-undo").px_3().py_2().rounded_md().bg(panel_border)
                                                        .child("撤销")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.change_annotation_history(true); cx.notify(); })))
                                                    .child(div().id("annotation-redo").px_3().py_2().rounded_md().bg(panel_border)
                                                        .child("重做")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.change_annotation_history(false); cx.notify(); })))
                                                    .child(div().id("annotation-save").px_3().py_2().rounded_md().bg(accent)
                                                        .child("导出 PNG")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.save_annotation(); cx.notify(); }))))
                                                .child(
                                                    div().relative().w(px(520.0)).min_h(px(40.0)).px_3().py_2()
                                                        .rounded_md().bg(panel).border_1().border_color(panel_border)
                                                        .track_focus(&self.annotation_text_focus)
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                                            window.focus(&this.annotation_text_focus, cx);
                                                            if let Some(offset) = this.annotation_text_index_for_point(event.position) {
                                                                if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                    begin_text_mouse_selection(&mut state, offset, event.modifiers.shift);
                                                                }
                                                            }
                                                            cx.notify();
                                                        }))
                                                        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                                                            if let Some(offset) = this.annotation_text_index_for_point(event.position) {
                                                                if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                    if update_text_mouse_selection(&mut state, offset) {
                                                                        cx.notify();
                                                                    }
                                                                }
                                                            }
                                                        }))
                                                        .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| {
                                                            if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                end_text_mouse_selection(&mut state);
                                                            }
                                                        }))
                                                        .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| {
                                                            if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                end_text_mouse_selection(&mut state);
                                                            }
                                                        }))
                                                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                                            this.annotation_text_key_down(event, cx);
                                                        }))
                                                        .child(annotation_text_display)
                                                        .child({
                                                            let bounds = self.annotation_text_input_bounds.clone();
                                                            canvas(move |rect, _, _| { *bounds.borrow_mut() = Some(rect); }, |_, _, _, _| {})
                                                                .absolute().top_0().left_0().size_full()
                                                        })
                                                )
                                                .child(div().flex().items_center().gap_2()
                                                    .child(div().id("annotation-text-clear").px_3().py_2().rounded_md().bg(panel_border).child("清空文字")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.clear_annotation_text(); cx.notify(); })))
                                                    .child("文字字号")
                                                    .child(div().id("annotation-text-size-minus").px_3().py_2().rounded_md().bg(panel_border).child("−")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_text_size(false); cx.notify(); })))
                                                    .child(div().id("annotation-text-size-value").child(self.annotation_text_font_size.to_string()))
                                                    .child(div().id("annotation-text-size-plus").px_3().py_2().rounded_md().bg(panel_border).child("+")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_text_size(true); cx.notify(); })))
                                                    .child(div().flex().items_center().gap_2()
                                                        .child(div().id("annotation-text-bold").px_3().py_2().rounded_md()
                                                            .bg(if self.annotation_text_bold { accent } else { panel_border })
                                                            .child("B 粗体")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.toggle_selected_text_style(true); cx.notify(); })))
                                                        .child(div().id("annotation-text-italic").px_3().py_2().rounded_md()
                                                            .bg(if self.annotation_text_italic { accent } else { panel_border })
                                                            .child("I 斜体")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.toggle_selected_text_style(false); cx.notify(); })))
                                                        .child("字体")
                                                        .child(div().id("annotation-font-sans").px_2().py_1().rounded_md()
                                                            .bg(if self.annotation_text_font_family == TextFontFamily::SansSerif { accent } else { panel_border })
                                                            .child("无衬线")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.annotation_text_font_family = TextFontFamily::SansSerif; this.annotation_status = "字体族已更改，点击“应用修改”写入标注历史".to_owned(); cx.notify(); })))
                                                        .child(div().id("annotation-font-serif").px_2().py_1().rounded_md()
                                                            .bg(if self.annotation_text_font_family == TextFontFamily::Serif { accent } else { panel_border })
                                                            .child("衬线")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.annotation_text_font_family = TextFontFamily::Serif; this.annotation_status = "字体族已更改，点击“应用修改”写入标注历史".to_owned(); cx.notify(); })))
                                                        .child(div().id("annotation-font-mono").px_2().py_1().rounded_md()
                                                            .bg(if self.annotation_text_font_family == TextFontFamily::Monospace { accent } else { panel_border })
                                                            .child("等宽")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.annotation_text_font_family = TextFontFamily::Monospace; this.annotation_status = "字体族已更改，点击“应用修改”写入标注历史".to_owned(); cx.notify(); }))))
                                                    .child(div().flex().items_center().gap_2().flex_wrap()
                                                        .child("字间距")
                                                        .child(div().id("annotation-letter-spacing-minus").px_2().py_1().rounded_md().bg(panel_border).child("−")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_text_letter_spacing(false); cx.notify(); })))
                                                        .child(div().id("annotation-letter-spacing-value").child(format!("{:.2} em", self.annotation_text_letter_spacing as f32 / 100.0)))
                                                        .child(div().id("annotation-letter-spacing-plus").px_2().py_1().rounded_md().bg(panel_border).child("+")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_text_letter_spacing(true); cx.notify(); })))
                                                        .child("对齐")
                                                        .child(div().id("annotation-align-left").px_2().py_1().rounded_md().bg(if self.annotation_text_alignment == TextAlignment::Left { accent } else { panel_border }).child("左")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_text_alignment(TextAlignment::Left); cx.notify(); })))
                                                        .child(div().id("annotation-align-center").px_2().py_1().rounded_md().bg(if self.annotation_text_alignment == TextAlignment::Center { accent } else { panel_border }).child("中")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_text_alignment(TextAlignment::Center); cx.notify(); })))
                                                        .child(div().id("annotation-align-right").px_2().py_1().rounded_md().bg(if self.annotation_text_alignment == TextAlignment::Right { accent } else { panel_border }).child("右")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_text_alignment(TextAlignment::Right); cx.notify(); }))))
                                                    .child(div().flex().items_center().gap_2().flex_wrap()
                                                        .child("字体预设")
                                                        .child(div().id("annotation-font-arial").px_2().py_1().rounded_md().bg(if self.annotation_text_font_family == TextFontFamily::Arial { accent } else { panel_border }).child("Arial")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_text_font_family(TextFontFamily::Arial); cx.notify(); })))
                                                        .child(div().id("annotation-font-segoe").px_2().py_1().rounded_md().bg(if self.annotation_text_font_family == TextFontFamily::SegoeUi { accent } else { panel_border }).child("Segoe UI")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_text_font_family(TextFontFamily::SegoeUi); cx.notify(); })))
                                                        .child(div().id("annotation-font-noto").px_2().py_1().rounded_md().bg(if self.annotation_text_font_family == TextFontFamily::NotoSansCjk { accent } else { panel_border }).child("Noto CJK")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_text_font_family(TextFontFamily::NotoSansCjk); cx.notify(); })))
                                                        .child(div().id("annotation-font-yugothic").px_2().py_1().rounded_md().bg(if self.annotation_text_font_family == TextFontFamily::YuGothic { accent } else { panel_border }).child("Yu Gothic")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_text_font_family(TextFontFamily::YuGothic); cx.notify(); }))))
.child("文本宽度")
                                                    .child(div().id("annotation-text-width-minus").px_3().py_2().rounded_md().bg(panel_border).child("−")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_text_width(false); cx.notify(); })))
                                                    .child(div().id("annotation-text-width-value").child(self.annotation_text_max_width.to_string()))
                                                    .child(div().id("annotation-text-width-plus").px_3().py_2().rounded_md().bg(panel_border).child("+")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_text_width(true); cx.notify(); })))
                                                    .child(div().flex().items_center().gap_2().flex_wrap()
                                                        .child("位置 X")
                                                        .child(div().id("annotation-text-x-minus-10").px_2().py_1().rounded_md().bg(panel_border).child("−10")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(-10, 0); cx.notify(); })))
                                                        .child(div().id("annotation-text-x-minus-1").px_2().py_1().rounded_md().bg(panel_border).child("−1")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(-1, 0); cx.notify(); })))
                                                        .child(div().id("annotation-text-x-value").child(self.annotation_text_position.map(|(x, _)| x.to_string()).unwrap_or_else(|| "—".to_owned())))
                                                        .child(div().id("annotation-text-x-plus-1").px_2().py_1().rounded_md().bg(panel_border).child("+1")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(1, 0); cx.notify(); })))
                                                        .child(div().id("annotation-text-x-plus-10").px_2().py_1().rounded_md().bg(panel_border).child("+10")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(10, 0); cx.notify(); })))
                                                        .child("位置 Y")
                                                        .child(div().id("annotation-text-y-minus-10").px_2().py_1().rounded_md().bg(panel_border).child("−10")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(0, -10); cx.notify(); })))
                                                        .child(div().id("annotation-text-y-minus-1").px_2().py_1().rounded_md().bg(panel_border).child("−1")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(0, -1); cx.notify(); })))
                                                        .child(div().id("annotation-text-y-value").child(self.annotation_text_position.map(|(_, y)| y.to_string()).unwrap_or_else(|| "—".to_owned())))
                                                        .child(div().id("annotation-text-y-plus-1").px_2().py_1().rounded_md().bg(panel_border).child("+1")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(0, 1); cx.notify(); })))
                                                        .child(div().id("annotation-text-y-plus-10").px_2().py_1().rounded_md().bg(panel_border).child("+10")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.nudge_selected_text(0, 10); cx.notify(); }))))
                                                    .child(div().id("annotation-place-text").px_3().py_2().rounded_md()
                                                        .bg(if self.annotation_text_armed { accent } else { panel_border })
                                                        .child(if self.annotation_text_armed { "点击画布放置文字…" } else { "放置文字" })
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.annotation_text_move_armed = false;
                                                            this.annotation_text_armed = true;
                                                            window.focus(&this.annotation_text_focus, cx);
                                                            this.annotation_status = "输入文字后，在截图上点击放置位置".to_owned();
                                                            cx.notify();
                                                        })))
                                                    .child(div().id("annotation-text-apply-edit").px_3().py_2().rounded_md()
                                                        .bg(if self.annotation_selected_text.is_some() { accent } else { panel_border })
                                                        .child("应用修改")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.apply_selected_text_edit();
                                                            cx.notify();
                                                        })))
                                                    .child(div().id("annotation-text-move-selected").px_3().py_2().rounded_md()
                                                        .bg(if self.annotation_text_move_armed { accent } else { panel_border })
                                                        .child(if self.annotation_text_move_armed { "点击画布移动…" } else { "移动所选文字" })
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.arm_selected_text_move();
                                                            cx.notify();
                                                        })))
                                                    .child(div().id("annotation-text-duplicate-selected").px_3().py_2().rounded_md()
                                                        .bg(if self.annotation_selected_text.is_some() { panel_border } else { panel })
                                                        .child("复制所选文字")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.duplicate_selected_text();
                                                            cx.notify();
                                                        })))
                                                    .child(div().id("annotation-text-layer-up").px_3().py_2().rounded_md()
                                                        .bg(if self.annotation_selected_text.is_some() { panel_border } else { panel })
                                                        .child("上移一层")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.move_selected_text_layer(true);
                                                            cx.notify();
                                                        })))
                                                    .child(div().id("annotation-text-layer-down").px_3().py_2().rounded_md()
                                                        .bg(if self.annotation_selected_text.is_some() { panel_border } else { panel })
                                                        .child("下移一层")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.move_selected_text_layer(false);
                                                            cx.notify();
                                                        })))
                                                    .child(div().id("annotation-text-delete-selected").px_3().py_2().rounded_md()
                                                        .bg(if self.annotation_selected_text.is_some() { rgb(0x7f1d1d) } else { panel })
                                                        .child("删除所选文字")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.delete_selected_text();
                                                            cx.notify();
                                                        }))))
                                                .child(div().flex().items_center().gap_2().flex_wrap()
                                                    .child("已放置文字")
                                                    .children(annotation_text_items.iter().map(|(index, label, selected)| {
                                                        let index = *index;
                                                        div().id(format!("annotation-text-item-{index}")).px_3().py_2().rounded_md()
                                                            .bg(if *selected { accent } else { panel_border })
                                                            .child(label.clone())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.select_annotation_text(index);
                                                                cx.notify();
                                                            }))
                                                    }))
                                                    .when(annotation_text_items.is_empty(), |row| row.child("暂无文字标注"))
                                                )
                                                .child(div().flex().gap_2().flex_wrap()
                                                    .child(div().id("annotation-color-red").px_3().py_2().rounded_md().bg(rgb(0xef4444)).border_2().border_color(if annotation_color == [239, 68, 68, 255] { foreground } else { panel_border }).child("红色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([239, 68, 68, 255]); cx.notify(); })))
                                                    .child(div().id("annotation-color-blue").px_3().py_2().rounded_md().bg(rgb(0x2563eb)).border_2().border_color(if annotation_color == [37, 99, 235, 255] { foreground } else { panel_border }).child("蓝色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([37, 99, 235, 255]); cx.notify(); })))
                                                    .child(div().id("annotation-color-green").px_3().py_2().rounded_md().bg(rgb(0x16a34a)).border_2().border_color(if annotation_color == [22, 163, 74, 255] { foreground } else { panel_border }).child("绿色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([22, 163, 74, 255]); cx.notify(); })))
                                                    .child(div().id("annotation-color-black").px_3().py_2().rounded_md().bg(rgb(0x111827)).border_2().border_color(if annotation_color == [17, 24, 39, 255] { foreground } else { panel_border }).child("黑色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([17, 24, 39, 255]); cx.notify(); })))
                                                    .child(div().id("annotation-color-orange").px_3().py_2().rounded_md().bg(rgb(0xea580c)).border_2().border_color(if annotation_color == [234, 88, 12, 255] { foreground } else { panel_border }).child("橙色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([234, 88, 12, 255]); cx.notify(); })))
                                                    .child(div().id("annotation-color-purple").px_3().py_2().rounded_md().bg(rgb(0x9333ea)).border_2().border_color(if annotation_color == [147, 51, 234, 255] { foreground } else { panel_border }).child("紫色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([147, 51, 234, 255]); cx.notify(); })))
                                                    .child(div().id("annotation-color-yellow").px_3().py_2().rounded_md().bg(rgb(0xfacc15)).border_2().border_color(if annotation_color == [250, 204, 21, 255] { foreground } else { panel_border }).child("黄色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([250, 204, 21, 255]); cx.notify(); })))
                                                    .child(div().id("annotation-color-white").px_3().py_2().rounded_md().bg(rgb(0xf8fafc)).text_color(rgb(0x111827)).border_2().border_color(if annotation_color == [248, 250, 252, 255] { foreground } else { panel_border }).child("白色")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_color([248, 250, 252, 255]); cx.notify(); }))))
                                                .child(div().flex().items_center().gap_2().flex_wrap()
                                                    .child("笔画粗细")
                                                    .child(div().id("annotation-thickness-minus").px_3().py_2().rounded_md().bg(panel_border).child("−")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_thickness(false); cx.notify(); })))
                                                    .child(div().id("annotation-thickness-value").child(annotation_thickness.to_string()))
                                                    .child(div().id("annotation-thickness-plus").px_3().py_2().rounded_md().bg(panel_border).child("+")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_thickness(true); cx.notify(); })))
                                                    .child("马赛克块")
                                                    .child(div().id("annotation-mosaic-minus").px_3().py_2().rounded_md().bg(panel_border).child("−")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_mosaic(false); cx.notify(); })))
                                                    .child(div().id("annotation-mosaic-value").child(annotation_mosaic_block.to_string()))
                                                    .child(div().id("annotation-mosaic-plus").px_3().py_2().rounded_md().bg(panel_border).child("+")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.adjust_annotation_mosaic(true); cx.notify(); }))))
                                                .child(div().flex().gap_2().flex_wrap()
                                                    .child(div().id("annotation-tool-line").px_3().py_2().rounded_md().bg(if annotation_tool == AnnotationTool::Line { accent } else { panel_border }).child("直线")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_tool(AnnotationTool::Line); cx.notify(); })))
                                                    .child(div().id("annotation-tool-rectangle").px_3().py_2().rounded_md().bg(if annotation_tool == AnnotationTool::Rectangle { accent } else { panel_border }).child("矩形")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_tool(AnnotationTool::Rectangle); cx.notify(); })))
                                                    .child(div().id("annotation-tool-arrow").px_3().py_2().rounded_md().bg(if annotation_tool == AnnotationTool::Arrow { accent } else { panel_border }).child("箭头")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_tool(AnnotationTool::Arrow); cx.notify(); })))
                                                    .child(div().id("annotation-tool-mosaic").px_3().py_2().rounded_md().bg(if annotation_tool == AnnotationTool::Mosaic { accent } else { panel_border }).child("马赛克")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_tool(AnnotationTool::Mosaic); cx.notify(); })))
                                                    .child(div().id("annotation-tool-number").px_3().py_2().rounded_md().bg(if annotation_tool == AnnotationTool::Number { accent } else { panel_border }).text_color(if !annotation_can_add_number { muted } else { foreground }).child("序号")
                                                        .on_click(cx.listener(|this, _, _, cx| { this.set_annotation_tool(AnnotationTool::Number); cx.notify(); }))))
                                                .child(self.annotation_status.clone())
                                                .child(annotation_canvas.unwrap_or_else(|| div().text_color(muted).child("标注画布尚未准备好").into_any_element()))
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child("当前版本支持主显示器全屏、坐标区域、多显示器统一遮罩拖拽选区、显示器/窗口捕获和手动滚动长截图；文字标注提供字体族与命名字体预设、字间距、对齐、字号、颜色和宽度属性。跨屏拖拽事件路由仍需在 Windows、macOS、X11 与 Wayland 实机验收。"),
                                        ),
                                )
                            })
                            .when(self.page == AppPage::Clipboard, |content| {
                                let clipboard_query = if self.clipboard_search_active {
                                    self.annotation_text_input.lock().map(|state| state.text.to_lowercase()).unwrap_or_default()
                                } else { String::new() };
                                let group_filter = self.clipboard_group_filter;
                                let favorites_only = self.clipboard_favorites_only;
                                let filtered_entries: Vec<_> = self.clipboard_entries.iter()
                                    .filter(|entry| clipboard_query.is_empty() || entry.preview.to_lowercase().contains(&clipboard_query))
                                    .filter(|entry| match group_filter {
                                        None => true,
                                        Some(None) => entry.group_id.is_none(),
                                        Some(Some(group_id)) => entry.group_id == Some(group_id),
                                    })
                                    .filter(|entry| !favorites_only || entry.favorite)
                                    .collect();
                                content.child(
                                    div()
                                        .mt_4()
                                        .gap_3()
                                        .child(
                                            div()
                                                .p_4()
                                                .rounded_lg()
                                                .bg(panel)
                                                .border_1()
                                                .border_color(panel_border)
                                                .text_color(secondary)
                                                .child(format!("{}  ·  {}", self.clipboard_status, self.watch_status))
                                                .child(div().flex().gap_2()
                                                    .child(self.clipboard_action_button("新建分组", ClipboardAction::CreateGroup, "clipboard-create-group".to_owned(), cx))
                                                    .child(self.clipboard_action_button("合并所选并复制", ClipboardAction::MergeSelected(self.clipboard_selected_ids.clone()), "clipboard-merge-selected".to_owned(), cx))
                                                    .child(div().id("clipboard-favorites-filter").px_2().py_1().rounded_md().bg(if self.clipboard_favorites_only { accent } else { panel_border })
                                                        .child(if self.clipboard_favorites_only { "显示全部" } else { "仅收藏" })
                                                        .on_click(cx.listener(|this, _, _, cx| { this.clipboard_favorites_only = !this.clipboard_favorites_only; cx.notify(); })))
                                                    .child(div().id("clipboard-search-toggle").px_3().py_2().rounded_md().bg(panel_border)
                                                        .child(if self.clipboard_search_active { "关闭搜索" } else { "搜索历史" })
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            if this.clipboard_search_active { this.close_clipboard_search(); }
                                                            else { this.begin_clipboard_search(); window.focus(&this.annotation_text_focus, cx); }
                                                            cx.notify();
                                                        })))
                                                    .when(self.clipboard_search_active, |row| row.child(div().text_xs().text_color(muted).child(format!("匹配 {} 条", filtered_entries.len()))))
                                                    .child(div().id("clipboard-filter-all").px_2().py_1().rounded_md().bg(panel_border).child("全部").on_click(cx.listener(|this, _, _, cx| { this.clipboard_group_filter = None; cx.notify(); })))
                                                    .child(div().id("clipboard-filter-ungrouped").px_2().py_1().rounded_md().bg(panel_border).child("未分组").on_click(cx.listener(|this, _, _, cx| { this.clipboard_group_filter = Some(None); cx.notify(); })))
                                                    .children(self.clipboard_groups.iter().map(|group| {
                                                        let group_id = group.id;
                                                        let label = group.name.clone();
                                                        if self.clipboard_group_rename == Some(group_id) {
                                                            let text = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
                                                            div().flex().gap_1().items_center()
                                                                .child(div().id(format!("clipboard-group-rename-input-{group_id}")).min_w(px(100.0)).px_2().py_1().rounded_md().bg(panel).border_1().border_color(accent)
                                                                    .track_focus(&self.annotation_text_focus)
                                                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                                        window.focus(&this.annotation_text_focus, cx);
                                                                        if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                            let end = utf16_len(&state.text);
                                                                            state.selection = end..end;
                                                                            state.selection_reversed = false;
                                                                        }
                                                                    }))
                                                                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| { this.annotation_text_key_down(event, cx); }))
                                                                    .child(if text.is_empty() { "输入分组名称…" .to_owned() } else { text })
                                                                    .child({
                                                                        let bounds = self.annotation_text_input_bounds.clone();
                                                                        canvas(move |rect, _, _| { *bounds.borrow_mut() = Some(rect); }, |_, _, _, _| {})
                                                                            .absolute().top_0().left_0().size_full()
                                                                    }))
                                                                .child(div().id(format!("clipboard-group-rename-save-{group_id}")).px_2().py_1().rounded_md().bg(accent).child("保存")
                                                                    .on_click(cx.listener(|this, _, _, cx| { this.save_clipboard_group_rename(); cx.notify(); })))
                                                                .child(div().id(format!("clipboard-group-rename-cancel-{group_id}")).px_2().py_1().rounded_md().bg(panel_border).child("取消")
                                                                    .on_click(cx.listener(|this, _, _, cx| { this.cancel_clipboard_group_rename(); cx.notify(); })))
                                                        } else {
                                                            div().flex().gap_1()
                                                                .child(div().id(format!("clipboard-group-filter-{group_id}")).px_2().py_1().rounded_md().bg(panel_border).child(label.clone())
                                                                    .on_click(cx.listener(move |this, _, _, cx| { this.clipboard_group_filter = Some(Some(group_id)); cx.notify(); })))
                                                                .child(div().id(format!("clipboard-group-rename-{group_id}")).px_2().py_1().rounded_md().bg(panel_border).child("重命名")
                                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                                        this.begin_clipboard_group_rename(group_id, &label);
                                                                        window.focus(&this.annotation_text_focus, cx);
                                                                        cx.notify();
                                                                    })))
                                                                .child(div().id(format!("clipboard-group-delete-{group_id}")).px_2().py_1().rounded_md().bg(panel_border).child("×")
                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                        this.run_clipboard_action(ClipboardAction::DeleteGroup(group_id));
                                                                        if this.clipboard_group_filter == Some(Some(group_id)) { this.clipboard_group_filter = None; }
                                                                        cx.notify();
                                                                    })))
                                                        }
                                                    }))),
                                        )
                                        .when(self.clipboard_search_active, |container| {
                                            let text = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
                                            container.child(div().w_full().min_h(px(42.0)).p_3().rounded_md().bg(panel).border_1().border_color(panel_border)
                                                .track_focus(&self.annotation_text_focus)
                                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                    window.focus(&this.annotation_text_focus, cx);
                                                    if let Ok(mut state) = this.annotation_text_input.lock() {
                                                        let end = utf16_len(&state.text);
                                                        state.selection = end..end;
                                                        state.selection_reversed = false;
                                                    }
                                                }))
                                                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| { this.annotation_text_key_down(event, cx); }))
                                                .child(if text.is_empty() { "搜索剪贴板文本…".to_owned() } else { text })
                                                .child({
                                                    let bounds = self.annotation_text_input_bounds.clone();
                                                    canvas(move |rect, _, _| { *bounds.borrow_mut() = Some(rect); }, |_, _, _, _| {})
                                                        .absolute().top_0().left_0().size_full()
                                                }))
                                        })
                                        .when(filtered_entries.is_empty(), |list| {
                                            list.child(
                                                div()
                                                    .p_5()
                                                    .text_color(muted)
                                                    .child(if self.clipboard_entries.is_empty() { "暂无剪贴板记录" } else { "没有匹配的剪贴板记录" }),
                                            )
                                        })
                                        .children(filtered_entries.iter().map(|entry| {
                                            let entry_id = entry.id;
                                            div()
                                                .p_4()
                                                .rounded_lg()
                                                .bg(panel)
                                                .border_1()
                                                .border_color(panel_border)
                                                .gap_2()
                                                .when(entry.thumbnail_path.is_some(), |card| {
                                                    let path = Arc::<std::path::Path>::from(entry.thumbnail_path.clone().unwrap());
                                                    card.child(img(path).w(px(192.0)).h(px(128.0)))
                                                })
                                                .when(entry.kind == ClipboardKind::Files, |card| {
                                                    let paths = entry.preview.lines().collect::<Vec<_>>();
                                                    card.child(div().gap_1().children(paths.iter().take(6).map(|path| {
                                                        let name = std::path::Path::new(path).file_name()
                                                            .map(|name| name.to_string_lossy().into_owned())
                                                            .filter(|name| !name.is_empty())
                                                            .unwrap_or_else(|| (*path).to_owned());
                                                        div().flex().gap_2().items_center()
                                                            .child(div().text_color(secondary).child(clipboard_file_icon(path)))
                                                            .child(div().text_sm().child(name))
                                                    })))
                                                    .when(paths.len() > 6, |list| list.child(div().text_xs().text_color(muted)
                                                        .child(format!("另有 {} 个文件", paths.len() - 6))))
                                                })
                                                .when(entry.kind != ClipboardKind::Files, |card| card.child(entry.preview.clone()))
                                                .child(div().text_xs().text_color(muted).child(format!(
                                                    "{} · {} 字符 · {} · {}{}",
                                                    entry.kind.label(),
                                                    entry.text_length,
                                                    if entry.pinned { "已固定" } else { "普通记录" },
                                                    if entry.favorite { "已收藏" } else { "未收藏" },
                                                    entry.group_id.and_then(|id| self.clipboard_groups.iter().find(|group| group.id == id).map(|group| format!(" · {}", group.name))).unwrap_or_default()
                                                )))
                                                .child(
                                                    div().flex().gap_2()
                                                        .child(self.clipboard_action_button("复制", ClipboardAction::Copy(entry.id), format!("clipboard-copy-{}", entry.id), cx))
                                                        .child(div().id(format!("clipboard-select-{}", entry.id)).px_2().py_1().rounded_md().bg(rgb(0x29364a))
                                                            .child(if self.clipboard_selected_ids.contains(&entry.id) { "取消选择" } else { "选择合并" })
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if this.clipboard_selected_ids.contains(&entry_id) {
                                                                    this.clipboard_selected_ids.retain(|id| *id != entry_id);
                                                                } else if this.clipboard_selected_ids.len() < 100 {
                                                                    this.clipboard_selected_ids.push(entry_id);
                                                                }
                                                                cx.notify();
                                                            })))
                                                        .child(self.clipboard_action_button(
                                                            if entry.favorite { "取消收藏" } else { "收藏" },
                                                            ClipboardAction::Favorite(entry.id, !entry.favorite),
                                                            format!("clipboard-favorite-{}", entry.id),
                                                            cx,
                                                        ))
                                                        .children(self.clipboard_groups.iter().map(|group| {
                                                            let group_id = group.id;
                                                            let entry_id = entry.id;
                                                            let label = format!("加入 {}", group.name);
                                                            div().id(format!("clipboard-entry-{}-group-{}", entry_id, group_id))
                                                                .px_2().py_1().rounded_md().bg(rgb(0x29364a)).text_xs().child(label)
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.run_clipboard_action(ClipboardAction::AssignGroup(entry_id, Some(group_id)));
                                                                    cx.notify();
                                                                }))
                                                        }))
                                                        .when(entry.group_id.is_some(), |actions| actions.child(self.clipboard_action_button(
                                                            "移出分组",
                                                            ClipboardAction::AssignGroup(entry.id, None),
                                                            format!("clipboard-unassign-group-{}", entry.id),
                                                            cx,
                                                        )))
                                                        .child(self.clipboard_action_button(
                                                            if entry.pinned { "取消固定" } else { "固定" },
                                                            ClipboardAction::Pin(entry.id, !entry.pinned),
                                                            format!("clipboard-pin-{}", entry.id),
                                                            cx,
                                                        ))
                                                        .child(self.clipboard_action_button("删除", ClipboardAction::Delete(entry.id), format!("clipboard-delete-{}", entry.id), cx)),
                                                )
                                        }))
                                        .child(
                                            div().flex().justify_end()
                                                .child(self.clipboard_action_button("清理未固定且未收藏记录", ClipboardAction::ClearUnpinned, "clipboard-clear-unpinned".to_owned(), cx)),
                                        ),
                                )
                            })
                            .when(self.page == AppPage::Ocr, |content| {
                                content.child(
                                    div().mt_4().p_5().rounded_lg().bg(panel).border_1().border_color(panel_border).gap_3()
                                        .child("离线 OCR · PP-OCRv6 small")
                                        .child(format!("模型目录：{}", self.ocr_model_directory.display()))
                                        .child(format!("模型状态：{}", if self.ocr_model_available { "已安装（文件检查通过）" } else { "未检测或文件不完整；点击识别时会校验" }))
                                        .child(div().flex().gap_2()
                                            .child(div().id("ocr-install-default-model").px_3().py_2().rounded_md().bg(accent).child("安装默认 PP-OCRv6 small")
                                                .on_click(cx.listener(|this, _, _, cx| { this.install_default_ocr_model_bundle(); cx.notify(); })))
                                            .child(div().id("ocr-install-model").px_3().py_2().rounded_md().bg(panel_border).child("导入其他模型清单")
                                                .on_click(cx.listener(|this, _, _, cx| { this.install_ocr_model_bundle(); cx.notify(); })))
                                            .when(self.ocr_model_install_task.is_some(), |panel| panel.child(div().id("ocr-cancel-model-install").px_3().py_2().rounded_md().bg(panel_border).child("取消模型安装")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(task) = this.ocr_model_install_task.as_ref() { task.cancel(); }
                                                    this.ocr_status = "正在取消模型安装…".to_owned();
                                                    cx.notify();
                                                })))))
                                        .child(format!("当前图片：{}", self.latest_capture_path.as_ref().map(|path| path.display().to_string()).unwrap_or_else(|| "尚未选择图片".to_owned())))
                                        .child(div().flex().gap_2()
                                            .child(div().id("ocr-select-image").px_3().py_2().rounded_md().bg(panel_border).child("选择图片")
                                                .on_click(cx.listener(|this, _, _, cx| { this.select_ocr_image(); cx.notify(); })))
                                            .child(div().id("ocr-run").px_3().py_2().rounded_md().bg(accent).child("开始识别")
                                                .on_click(cx.listener(|this, _, _, cx| { this.run_ocr(); cx.notify(); }))))
                                        .child(div().p_3().rounded_md().bg(background).border_1().border_color(panel_border).gap_2()
                                            .child("识别参数与图像预处理")
                                            .child(div().flex().flex_wrap().gap_2()
                                                .child(div().id("ocr-option-rotation").px_3().py_2().rounded_md().bg(panel_border).child(format!("方向：{}", match self.ocr_options.rotation { OcrRotation::None => "原图", OcrRotation::Clockwise90 => "顺时针 90°", OcrRotation::HalfTurn => "旋转 180°", OcrRotation::CounterClockwise90 => "逆时针 90°" }))
                                                    .on_click(cx.listener(|this, _, _, cx| { this.cycle_ocr_rotation(); cx.notify(); })))
                                                .child(div().id("ocr-option-grayscale").px_3().py_2().rounded_md().bg(if self.ocr_options.preprocess.grayscale { accent } else { panel_border }).child(if self.ocr_options.preprocess.grayscale { "灰度：开启" } else { "灰度：关闭" })
                                                    .on_click(cx.listener(|this, _, _, cx| { this.toggle_ocr_grayscale(); cx.notify(); })))
                                                .child(div().id("ocr-option-contrast").px_3().py_2().rounded_md().bg(panel_border).child(format!("对比度：{:.0}", self.ocr_options.preprocess.contrast))
                                                    .on_click(cx.listener(|this, _, _, cx| { this.cycle_ocr_contrast(); cx.notify(); })))
                                                .child(div().id("ocr-option-upscale").px_3().py_2().rounded_md().bg(panel_border).child(format!("小字放大：{:.1}×", self.ocr_options.preprocess.upscale))
                                                    .on_click(cx.listener(|this, _, _, cx| { this.cycle_ocr_upscale(); cx.notify(); })))
                                                .child(div().id("ocr-option-binarize").px_3().py_2().rounded_md().bg(panel_border).child(format!("二值化：{}", self.ocr_options.preprocess.binarize_threshold.map_or("关闭".to_owned(), |value| value.to_string())))
                                                    .on_click(cx.listener(|this, _, _, cx| { this.cycle_ocr_binarization(); cx.notify(); })))
                                                .child(div().id("ocr-option-max-dimension").px_3().py_2().rounded_md().bg(panel_border).child(format!("处理上限：{}px", self.ocr_options.preprocess.max_dimension))
                                                    .on_click(cx.listener(|this, _, _, cx| { this.cycle_ocr_max_dimension(); cx.notify(); })))
                                                .child(div().id("ocr-option-reset").px_3().py_2().rounded_md().bg(panel_border).child("恢复默认")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.reset_ocr_options(); cx.notify(); }))))
                                            .child(div().text_xs().text_color(muted).child("参数自动保存并应用于后续识别。二值化适合扫描件；高分辨率处理会增加内存占用。")))
                                        .child(format!("任务状态：{} · {:.0}%", self.ocr_status, self.ocr_progress * 100.0))
                                        .when(self.ocr_task.is_some(), |panel_content| {
                                            panel_content.child(
                                                div().id("ocr-cancel").px_3().py_2().rounded_md().bg(panel_border).child("取消识别")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if let Some(task) = this.ocr_task.as_ref() { task.cancel(); }
                                                        this.ocr_status = "正在取消识别…".to_owned();
                                                        cx.notify();
                                                    }))
                                            )
                                        })
                                        .child(
                                            div().text_xs().text_color(muted)
                                                .child("应用不内置未经审核的模型文件。请导入经过来源与 SHA-256 校验的 PP-OCRv6 small JSON 清单进行安装；未安装模型时不会返回伪造结果。")
                                        )
                                        .when(self.ocr_document.is_some(), |panel_content| {
                                            let document = self.ocr_document.as_ref().expect("checked above");
                                            panel_content
                                                .child(format!("识别完成：{}×{}，{} 条文本 · 平均置信度 {:.1}%", document.image_width, document.image_height, document.regions.len(), document.average_confidence().unwrap_or(0.0) * 100.0))
                                                .when(self.latest_capture_path.is_some(), |panel| {
                                                    let path = self.latest_capture_path.as_ref().expect("checked above").clone();
                                                    let scale = (560.0_f32 / document.image_width.max(1) as f32)
                                                        .min(420.0_f32 / document.image_height.max(1) as f32);
                                                    let preview_width = document.image_width as f32 * scale;
                                                    let preview_height = document.image_height as f32 * scale;
                                                    let bounds_store = self.ocr_selection_bounds.clone();
                                                    let mut preview = div().relative()
                                                        .w(px(preview_width)).h(px(preview_height))
                                                        .bg(rgb(0x080b10))
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                                            this.ocr_selection_pointer_down((event.position.x.as_f32(), event.position.y.as_f32()));
                                                            cx.notify();
                                                        }))
                                                        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                                                            if this.ocr_selection_pointer_move((event.position.x.as_f32(), event.position.y.as_f32())) { cx.notify(); }
                                                        }))
                                                        .on_mouse_up(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, _, cx| {
                                                            this.ocr_selection_pointer_up((event.position.x.as_f32(), event.position.y.as_f32()));
                                                            cx.notify();
                                                        }))
                                                        .on_mouse_up_out(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, _, cx| {
                                                            this.ocr_selection_pointer_up((event.position.x.as_f32(), event.position.y.as_f32()));
                                                            cx.notify();
                                                        }))
                                                        .child(img(path).w(px(preview_width)).h(px(preview_height)))
                                                        .child(
                                                            canvas(
                                                                move |bounds, _, _| { *bounds_store.borrow_mut() = Some(bounds); },
                                                                |_, _, _, _| {},
                                                            )
                                                            .absolute().top_0().left_0().size_full()
                                                        );
                                                    if let Some(bounds) = self.ocr_selection_rect.or_else(|| {
                                                        self.ocr_selection_start.zip(self.ocr_selection_current)
                                                            .map(|(start, current)| selection_image_rect(start, current))
                                                    }) {
                                                        preview = preview.child(
                                                            div().absolute()
                                                                .left(px(bounds.x as f32 * scale))
                                                                .top(px(bounds.y as f32 * scale))
                                                                .w(px(bounds.width as f32 * scale))
                                                                .h(px(bounds.height as f32 * scale))
                                                                .border_2().border_color(rgb(0x22c55e))
                                                                .bg(rgba(0x2222c55e))
                                                        );
                                                    }
                                                    if let Some(bounds) = self.ocr_selected_region
                                                        .and_then(|index| document.regions.get(index))
                                                        .map(|region| region.bounds)
                                                    {
                                                        preview = preview.child(
                                                            div().absolute()
                                                                .left(px(bounds.x as f32 * scale))
                                                                .top(px(bounds.y as f32 * scale))
                                                                .w(px(bounds.width as f32 * scale))
                                                                .h(px(bounds.height as f32 * scale))
                                                                .border_2().border_color(accent)
                                                        );
                                                    }
                                                    panel.child(div().gap_2()
                                                        .child("原图区域定位与补充识别（点击文字框可定位结果；拖动可框选任意区域并追加识别）")
                                                        .child(div().flex().gap_2()
                                                            .child(div().id("ocr-arm-region-selection").px_3().py_2().rounded_md().bg(if self.ocr_selection_armed { accent } else { panel_border }).child(if self.ocr_selection_armed { "请在原图中拖动框选…" } else { "框选识别区域" })
                                                                .on_click(cx.listener(|this, _, _, cx| { this.arm_ocr_region_selection(); cx.notify(); })))
                                                            .when(self.ocr_selection_rect.is_some(), |controls| controls
                                                                .child(div().id("ocr-run-selected-region").px_3().py_2().rounded_md().bg(accent).child("识别选区并追加")
                                                                    .on_click(cx.listener(|this, _, _, cx| { this.run_ocr_selection(); cx.notify(); })))
                                                                .child(div().id("ocr-clear-region-selection").px_3().py_2().rounded_md().bg(panel_border).child("清除选区")
                                                                    .on_click(cx.listener(|this, _, _, cx| { this.ocr_selection_rect = None; this.ocr_status = "已清除选区。".to_owned(); cx.notify(); })))))
                                                        .child(preview))
                                                })
                                                .when(self.input_field_editing.as_ref().is_some_and(|(_, field)| *field == InputRuleField::OcrText), |ocr_content| {
                                                    let text = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
                                                    ocr_content.child(div().p_3().rounded_md().bg(background).border_1().border_color(panel_border).gap_2()
                                                        .child("编辑识别文本")
                                                        .child(div().w_full().min_h(px(120.0)).p_3().rounded_md().bg(panel).border_1().border_color(panel_border)
                                                            .track_focus(&self.annotation_text_focus)
                                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                                window.focus(&this.annotation_text_focus, cx);
                                                                if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                    let end = utf16_len(&state.text);
                                                                    state.selection = end..end;
                                                                    state.selection_reversed = false;
                                                                }
                                                            }))
                                                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| { this.annotation_text_key_down(event, cx); }))
                                                            .child(text)
                                                            .child({
                                                                let bounds = self.annotation_text_input_bounds.clone();
                                                                canvas(move |rect, _, _| { *bounds.borrow_mut() = Some(rect); }, |_, _, _, _| {})
                                                                    .absolute().top_0().left_0().size_full()
                                                            }))
                                                        .child(div().flex().gap_2()
                                                            .child(div().id("ocr-save-edited-text").px_3().py_2().rounded_md().bg(accent).child("保存文本")
                                                                .on_click(cx.listener(|this, _, _, cx| { this.save_input_rule_field_edit(); cx.notify(); })))
                                                            .child(div().id("ocr-cancel-edited-text").px_3().py_2().rounded_md().bg(panel_border).child("取消")
                                                                .on_click(cx.listener(|this, _, _, cx| { this.cancel_input_rule_field_edit(); cx.notify(); })))))
                                                })
                                                .child(
                                                    div().flex().flex_wrap().gap_2()
                                                        .child(div().id("ocr-select-all-regions").px_3().py_2().rounded_md().bg(panel_border).child(if self.ocr_document.as_ref().is_some_and(|document| self.ocr_selected_regions.len() == document.regions.len()) { "取消全选" } else { "全选文本" })
                                                            .on_click(cx.listener(|this, _, _, cx| { this.select_all_ocr_regions(); cx.notify(); })))
                                                        .when(!self.ocr_selected_regions.is_empty(), |actions| actions
                                                            .child(div().id("ocr-copy-selected-regions").px_3().py_2().rounded_md().bg(panel_border).child(format!("复制所选（{}）", self.ocr_selected_regions.len()))
                                                                .on_click(cx.listener(|this, _, _, cx| { this.copy_selected_ocr_regions(); cx.notify(); })))
                                                            .child(div().id("ocr-delete-selected-regions").px_3().py_2().rounded_md().bg(panel_border).child("删除所选")
                                                                .on_click(cx.listener(|this, _, _, cx| { this.delete_selected_ocr_regions(); cx.notify(); }))))
                                                        .child(div().id("ocr-copy-all").px_3().py_2().rounded_md().bg(panel_border).child("复制全部文本")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.copy_ocr_text(); cx.notify(); })))
                                                        .child(div().id("ocr-export-text").px_3().py_2().rounded_md().bg(panel_border).child("导出 TXT")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.export_ocr_text(); cx.notify(); })))
                                                        .child(div().id("ocr-export-json").px_3().py_2().rounded_md().bg(panel_border).child("导出 JSON")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.export_ocr_json(); cx.notify(); })))
                                                )
                                                .children(document.regions.iter().enumerate().map(|(index, region)| {
                                                    div().p_3().rounded_md().bg(panel_border).gap_1()
                                                        .child(region.text.clone())
                                                        .child(div().flex().items_center().justify_between()
                                                            .child(div().text_xs().text_color(muted).child(format!("置信度 {:.1}% · x:{} y:{} · {}×{}", region.confidence * 100.0, region.bounds.x, region.bounds.y, region.bounds.width, region.bounds.height)))
                                                            .child(div().id(format!("ocr-select-region-{index}")).px_2().py_1().rounded_md().bg(if self.ocr_selected_regions.contains(&index) { accent } else { panel }).child(if self.ocr_selected_regions.contains(&index) { "已选择" } else { "选择" })
                                                                 .on_click(cx.listener(move |this, _, _, cx| { this.toggle_ocr_region_selection(index); cx.notify(); })))
                                                             .when(index > 0, |actions| actions.child(div().id(format!("ocr-move-up-{index}")).px_2().py_1().rounded_md().bg(panel).child("上移")
                                                                 .on_click(cx.listener(move |this, _, _, cx| { this.move_ocr_region(index, index - 1); cx.notify(); }))))
                                                             .when(index + 1 < document.regions.len(), |actions| actions.child(div().id(format!("ocr-move-down-{index}")).px_2().py_1().rounded_md().bg(panel).child("下移")
                                                                 .on_click(cx.listener(move |this, _, _, cx| { this.move_ocr_region(index, index + 1); cx.notify(); }))))
                                                             .child(div().id(format!("ocr-locate-region-{index}")).px_2().py_1().rounded_md().bg(panel).child("定位原图")
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.ocr_selected_region = if this.ocr_selected_region == Some(index) { None } else { Some(index) };
                                                                    this.ocr_status = if this.ocr_selected_region.is_some() {
                                                                        format!("已定位第 {} 条文本区域。", index + 1)
                                                                    } else {
                                                                        "已取消原图区域定位。".to_owned()
                                                                    };
                                                                    cx.notify();
                                                                })))
                                                            .child(div().id(format!("ocr-copy-region-{index}")).px_2().py_1().rounded_md().bg(panel).child("复制此条")
                                                                .on_click(cx.listener(move |this, _, _, cx| { this.copy_ocr_region(index); cx.notify(); })))
                                                            .child(div().id(format!("ocr-edit-region-{index}")).px_2().py_1().rounded_md().bg(panel).child("编辑文本")
                                                                .on_click(cx.listener(move |this, _, window, cx| { this.begin_input_rule_field_edit(&index.to_string(), InputRuleField::OcrText); window.focus(&this.annotation_text_focus, cx); cx.notify(); })))
                                                            .child(div().id(format!("ocr-remove-region-{index}")).px_2().py_1().rounded_md().bg(panel).child("删除此条")
                                                                .on_click(cx.listener(move |this, _, _, cx| { this.remove_ocr_region(index); cx.notify(); })))
                                                            .child(div().id(format!("ocr-rerun-region-{index}")).px_2().py_1().rounded_md().bg(panel).child("重新识别")
                                                                .on_click(cx.listener(move |this, _, _, cx| { this.run_ocr_region(index); cx.notify(); }))))
                                                }))
                                        })
                                )
                            })

                            .when(self.page == AppPage::Downloads, |content| {
                                content.child(
                                    div().mt_4().p_5().rounded_lg().bg(panel).border_1().border_color(panel_border).gap_3()
                                        .child("HTTP / HTTPS 下载")
                                        .child(format!("将下载链接复制到剪贴板，然后添加到本地队列。每个任务使用 {} 路连接动态领取下载分块；任务记录会持久化，暂停或程序异常退出后可继续下载。", self.config.download_connections))
                                        .child(format!("{} · 共 {} 个任务", self.download_status, self.download_records.len()))
                                        .child(div().flex().gap_2().flex_wrap()
                                            .child(div().id("download-add-from-clipboard").px_3().py_2().rounded_md().bg(accent).child("从剪贴板添加链接")
                                                .on_click(cx.listener(|this, _, _, cx| { this.add_download_from_clipboard(); cx.notify(); })))
                                            .child(div().id("download-start-queue").px_3().py_2().rounded_md().bg(panel_border).child(format!("启动队列（最多 {} 个并发）", self.config.download_max_concurrent_tasks))
                                                .on_click(cx.listener(|this, _, _, cx| { this.queue_all_downloads(); cx.notify(); })))
                                            .child(div().id("download-refresh").px_3().py_2().rounded_md().bg(panel_border).child("刷新")
                                                .on_click(cx.listener(|this, _, _, cx| { this.refresh_download_records(); cx.notify(); }))))
                                        .when(self.download_records.is_empty(), |panel| panel.child(div().p_3().text_color(muted).child("暂无下载任务")))
                                        .children(self.download_records.iter().map(|record| {
                                            let id = record.id;
                                            let active = self.download_tasks.iter().any(|(task_id, task)| *task_id == id && !task.is_finished());
                                            div().p_3().rounded_md().bg(background).border_1().border_color(panel_border).gap_2()
                                                .child(format!("#{} · {}", record.id, record.file_name))
                                                .child(format!("{:?} · {} / {} bytes", record.status, record.downloaded_bytes, record.total_bytes.map(|v| v.to_string()).unwrap_or_else(|| "?".to_owned())))
                                                .child(format!("保存位置：{}", record.destination.display()))
                                                .when(record.error.is_some(), |row| row.child(div().text_xs().text_color(muted).child(record.error.clone().unwrap_or_default())))
                                                .child(div().flex().gap_2()
                                                    .when(!active && record.status != DownloadStatus::Completed, |row| row.child(div().id(format!("download-run-{id}")).px_3().py_2().rounded_md().bg(accent).child(if record.status == DownloadStatus::Paused || record.status == DownloadStatus::Failed { "继续" } else { "开始" })
                                                        .on_click(cx.listener(move |this, _, _, cx| { this.start_download(id); cx.notify(); }))))
                                                    .when(active, |row| row.child(div().id(format!("download-pause-{id}")).px_3().py_2().rounded_md().bg(panel_border).child("暂停")
                                                        .on_click(cx.listener(move |this, _, _, cx| { this.cancel_download(id); cx.notify(); }))))
                                                    .child(div().id(format!("download-delete-{id}")).px_3().py_2().rounded_md().bg(panel_border).child("删除任务")
                                                        .on_click(cx.listener(move |this, _, _, cx| { this.delete_download(id); cx.notify(); }))))
                                        }))
                                )
                            })
                            .when(self.page == AppPage::Input, |content| {

                                content.child(
                                    div().mt_4().p_5().rounded_lg().bg(panel).border_1().border_color(panel_border).gap_3()
                                        .child("文本扩展规则")
                                        .child("普通缩写不需要特殊符号；输入完整缩写后按空格或回车才会触发。需要特殊前缀时，可以在规则中自行设置，不会强制使用 /。")
                                        .child(format!("规则数量：{} · {}", self.input_rules.rules.len(), self.input_status))
                                        .child(format!("系统输入状态：{} · {}", self.input_adapter_status, self.input_adapter.as_ref().map(SystemInputAdapter::hotkey_status).unwrap_or_else(|| "快捷键监听未启动".to_owned())))
                                        .child("自动缩写展开目前仅在 Windows 上可用，且要求标准 Edit 控件提供 TextEdit、Text、Value UI Automation 模式（单次文档不超过 64 KiB）；密码/只读控件、选中文本、IME 组合中的文本、终端/远程桌面会话、无法验证焦点或无法恢复光标的控件都会被跳过。macOS 需授予辅助功能权限；Linux X11 需桌面 AT-SPI2 服务；Linux Wayland 通过 XDG Portal 请求快捷键授权。macOS/Linux 暂不启用自动缩写展开，因为通用无障碍事件无法可靠区分 IME 预编辑文本与已提交文本。")
                                        .when(!self.input_json_editing && !self.input_search_active && self.input_field_editing.is_none(), |panel_content| panel_content.child(
                                            div().flex().gap_2()
                                                .child(div().id("input-add-example").px_3().py_2().rounded_md().bg(accent).child("添加邮箱缩写示例")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.add_input_example(); cx.notify(); })))
                                                .child(div().id("input-add-prefix-example").px_3().py_2().rounded_md().bg(panel).child("添加自定义前缀示例")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.add_input_prefix_example(); cx.notify(); })))
                                                .child(div().id("input-add-hotkey-example").px_3().py_2().rounded_md().bg(panel).child("添加快捷键模板示例")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.add_input_hotkey_example(); cx.notify(); })))
                                                .child(div().id("input-add-manual-example").px_3().py_2().rounded_md().bg(panel).child("添加手动模板示例")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.add_input_manual_example(); cx.notify(); })))
                                                .child(div().id("input-search-manual").px_3().py_2().rounded_md().bg(panel).child("搜索手动模板")
                                                    .on_click(cx.listener(|this, _, window, cx| { this.begin_input_template_search(); window.focus(&this.annotation_text_focus, cx); cx.notify(); })))
                                                .child(div().id("input-export-json").px_3().py_2().rounded_md().bg(panel).child("复制规则 JSON")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.copy_input_rules_json(); cx.notify(); })))
                                                .child(div().id("input-import-file").px_3().py_2().rounded_md().bg(panel).child("导入 JSON 文件")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.import_input_rules_file(); cx.notify(); })))
                                                .child(div().id("input-export-file").px_3().py_2().rounded_md().bg(panel).child("导出 JSON 文件")
                                                    .on_click(cx.listener(|this, _, _, cx| { this.export_input_rules_file(); cx.notify(); })))
                                        ))
                                        .when(self.input_search_active, |panel_content| {
                                            let search_text = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
                                            let query = search_text.trim().to_owned();
                                            let matches: Vec<(String, String, String)> = self.input_rules
                                                .manual_templates_matching(&query)
                                                .into_iter()
                                                .map(|rule| (rule.id.clone(), rule.name.clone(), rule.replacement.clone()))
                                                .collect();
                                            panel_content.child(
                                                div().mt_3().p_3().rounded_md().bg(background).border_1().border_color(panel_border).gap_2()
                                                    .child("选择手动模板")
                                                    .child("输入模板名称或内容进行实时筛选；按 Esc 关闭搜索。")
                                                    .child(div().w_full().min_h(px(42.0)).p_3().rounded_md().bg(panel).border_1().border_color(panel_border)
                                                        .track_focus(&self.annotation_text_focus)
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                            window.focus(&this.annotation_text_focus, cx);
                                                            if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                let end = utf16_len(&state.text);
                                                                state.selection = end..end;
                                                                state.selection_reversed = false;
                                                            }
                                                        }))
                                                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| { this.annotation_text_key_down(event, cx); }))
                                                        .child(if search_text.is_empty() { "搜索模板名称或内容…".to_owned() } else { search_text })
                                                        .child({
                                                            let bounds = self.annotation_text_input_bounds.clone();
                                                            canvas(move |rect, _, _| { *bounds.borrow_mut() = Some(rect); }, |_, _, _, _| {})
                                                                .absolute().top_0().left_0().size_full()
                                                        }))
                                                    .child(format!("找到 {} 个启用的手动模板", matches.len()))
                                                    .when(matches.is_empty(), |content| content.child(
                                                        div().p_3().rounded_md().bg(panel).text_color(muted)
                                                            .child("没有匹配的手动模板。请检查搜索词，或先创建手动模板规则。")
                                                    ))
                                                    .children(matches.into_iter().map(|(id, name, replacement)| {
                                                        let copy_id = id.clone();
                                                        div().p_3().rounded_md().bg(panel).gap_2()
                                                            .child(name)
                                                            .child(replacement)
                                                            .child(div().flex().justify_end()
                                                                .child(div().id(format!("input-search-copy-{id}")).px_3().py_2().rounded_md().bg(accent).child("复制模板内容")
                                                                    .on_click(cx.listener(move |this, _, _, cx| { this.copy_input_rule_replacement(&copy_id); cx.notify(); }))))
                                                    }))
                                                    .child(div().flex().justify_end()
                                                        .child(div().id("input-search-close").px_3().py_2().rounded_md().bg(panel_border).child("关闭搜索")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.close_input_template_search(); cx.notify(); }))))
                                            )
                                        })
                                        .when(self.input_field_editing.is_some(), |panel_content| {
                                            let text = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
                                            let label = self.input_field_editing.as_ref().map(|(_, field)| field.label()).unwrap_or("规则字段");
                                            panel_content.child(
                                                div().mt_3().p_3().rounded_md().bg(background).border_1().border_color(panel_border).gap_2()
                                                    .child(format!("编辑：{label}"))
                                                    .child(if self.input_field_editing.as_ref().is_some_and(|(_, field)| matches!(field, InputRuleField::Applications | InputRuleField::ExcludedApplications)) {
                                                        "每行填写一个应用标识；留空表示不限制/不排除应用。".to_owned()
                                                    } else {
                                                        "修改后保存前会重新校验整条规则；如果保存失败，原规则保持不变。".to_owned()
                                                    })
                                                    .child(div().w_full().min_h(px(56.0)).max_h(px(180.0)).overflow_hidden().p_3().rounded_md().bg(panel).border_1().border_color(panel_border)
                                                        .track_focus(&self.annotation_text_focus)
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                            window.focus(&this.annotation_text_focus, cx);
                                                            if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                let end = utf16_len(&state.text);
                                                                state.selection = end..end;
                                                                state.selection_reversed = false;
                                                            }
                                                        }))
                                                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| { this.annotation_text_key_down(event, cx); }))
                                                        .child(text)
                                                        .child({
                                                            let bounds = self.annotation_text_input_bounds.clone();
                                                            canvas(move |rect, _, _| { *bounds.borrow_mut() = Some(rect); }, |_, _, _, _| {})
                                                                .absolute().top_0().left_0().size_full()
                                                        }))
                                                    .child(div().flex().gap_2()
                                                        .child(div().id("input-field-save").px_3().py_2().rounded_md().bg(accent).child("保存字段")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.save_input_rule_field_edit(); cx.notify(); })))
                                                        .child(div().id("input-field-cancel").px_3().py_2().rounded_md().bg(panel_border).child("取消")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.cancel_input_rule_field_edit(); cx.notify(); }))))
                                            )
                                        })
                                        .when(self.input_json_editing, |panel_content| {
                                            let text = self.annotation_text_input.lock().map(|state| state.text.clone()).unwrap_or_default();
                                            panel_content.child(
                                                div().mt_3().p_3().rounded_md().bg(background).border_1().border_color(panel_border).gap_2()
                                                    .child("高级规则 JSON 编辑")
                                                    .child("可在此编辑全部规则字段，包括触发词、展开文本、结束条件、启用状态、适用应用和排除应用。建议先复制备份；保存前会完整校验，失败不会覆盖当前规则。")
                                                    .child(div().w_full().min_h(px(56.0)).max_h(px(180.0)).overflow_hidden().p_3().rounded_md().bg(panel).border_1().border_color(panel_border)
                                                        .track_focus(&self.annotation_text_focus)
                                                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                                            window.focus(&this.annotation_text_focus, cx);
                                                            if let Ok(mut state) = this.annotation_text_input.lock() {
                                                                let end = utf16_len(&state.text);
                                                                state.selection = end..end;
                                                                state.selection_reversed = false;
                                                            }
                                                        }))
                                                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| { this.annotation_text_key_down(event, cx); }))
                                                        .child(text)
                                                        .child({
                                                            let bounds = self.annotation_text_input_bounds.clone();
                                                            canvas(move |rect, _, _| { *bounds.borrow_mut() = Some(rect); }, |_, _, _, _| {})
                                                                .absolute().top_0().left_0().size_full()
                                                        }))
                                                    .child(div().flex().gap_2()
                                                        .child(div().id("input-json-save").px_3().py_2().rounded_md().bg(accent).child("验证并保存")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.save_input_json_edit(); cx.notify(); })))
                                                        .child(div().id("input-json-cancel").px_3().py_2().rounded_md().bg(panel_border).child("取消")
                                                            .on_click(cx.listener(|this, _, _, cx| { this.cancel_input_json_edit(); cx.notify(); }))))
                                            )
                                        })
                                        .when(!self.input_json_editing && !self.input_search_active && self.input_rules.rules.is_empty(), |panel_content| {
                                            panel_content.child(div().p_4().rounded_md().bg(background).text_color(muted)
                                                .child("暂无规则。添加示例后，可以查看和管理触发方式、应用范围与状态。"))
                                        })
                                        .when(!self.input_json_editing && !self.input_search_active && self.input_field_editing.is_none(), |panel_content| panel_content.children(self.input_rules.rules.iter().map(|rule| {
                                            let id = rule.id.clone();
                                            let toggle_id = id.clone();
                                            let delete_id = id.clone();
                                            let cycle_id = id.clone();
                                            let mode_id = id.clone();
                                            let mode = match rule.mode {
                                                TriggerMode::Abbreviation => "缩写自动展开",
                                                TriggerMode::Prefix => "自定义前缀",
                                                TriggerMode::Hotkey => "快捷键",
                                                TriggerMode::Manual => "手动选择",
                                            };
                                            let end = match rule.end {
                                                TriggerEnd::SpaceOrEnter => "空格或回车",
                                                TriggerEnd::SpaceEnterOrPunctuation => "空格、回车或标点",
                                                TriggerEnd::Tab => "Tab",
                                                TriggerEnd::Immediate => "立即触发",
                                            };
                                            div().p_4().rounded_md().bg(background).border_1().border_color(panel_border).gap_2()
                                                .child(div().flex().items_center().justify_between()
                                                    .child(rule.name.clone())
                                                    .child(if rule.enabled { "已启用" } else { "已停用" }))
                                                .child(format!("触发内容：{}", if rule.trigger.is_empty() { "无".to_owned() } else { rule.trigger.clone() }))
                                                .child(format!("触发方式：{mode} · 结束条件：{end}"))
                                                .when(rule.mode == TriggerMode::Hotkey, |card| card.child(format!("快捷键：{}", rule.hotkey.as_deref().unwrap_or("未配置"))))
                                                .child(format!("展开内容：{}", rule.replacement))
                                                .child(format!("适用应用：{} · 排除应用：{}", if rule.applications.is_empty() { "全部应用".to_owned() } else { rule.applications.join(", ") }, if rule.excluded_applications.is_empty() { "无".to_owned() } else { rule.excluded_applications.join(", ") }))
                                                .child(div().flex().gap_2().flex_wrap()
                                                    .when(matches!(rule.mode, TriggerMode::Abbreviation | TriggerMode::Prefix), |actions| {
                                                        let edit_trigger_id = id.clone();
                                                        actions.child(div().id(format!("input-edit-trigger-{id}")).px_3().py_2().rounded_md().bg(panel).child("编辑触发词")
                                                            .on_click(cx.listener(move |this, _, window, cx| { this.begin_input_rule_field_edit(&edit_trigger_id, InputRuleField::Trigger); window.focus(&this.annotation_text_focus, cx); cx.notify(); })))
                                                    })
                                                    .when(rule.mode == TriggerMode::Hotkey, |actions| {
                                                        let edit_hotkey_id = id.clone();
                                                        actions.child(div().id(format!("input-edit-hotkey-{id}")).px_3().py_2().rounded_md().bg(panel).child("配置快捷键")
                                                            .on_click(cx.listener(move |this, _, window, cx| { this.begin_input_rule_field_edit(&edit_hotkey_id, InputRuleField::Hotkey); window.focus(&this.annotation_text_focus, cx); cx.notify(); })))
                                                    })
                                                    .child({
                                                        let edit_id = id.clone();
                                                        div().id(format!("input-edit-name-{id}")).px_3().py_2().rounded_md().bg(panel).child("编辑名称")
                                                            .on_click(cx.listener(move |this, _, window, cx| { this.begin_input_rule_field_edit(&edit_id, InputRuleField::Name); window.focus(&this.annotation_text_focus, cx); cx.notify(); }))
                                                    })
                                                    .child({
                                                        let edit_id = id.clone();
                                                        div().id(format!("input-edit-replacement-{id}")).px_3().py_2().rounded_md().bg(panel).child("编辑展开内容")
                                                            .on_click(cx.listener(move |this, _, window, cx| { this.begin_input_rule_field_edit(&edit_id, InputRuleField::Replacement); window.focus(&this.annotation_text_focus, cx); cx.notify(); }))
                                                    })
                                                    .child({
                                                        let edit_id = id.clone();
                                                        div().id(format!("input-edit-apps-{id}")).px_3().py_2().rounded_md().bg(panel).child("编辑适用应用")
                                                            .on_click(cx.listener(move |this, _, window, cx| { this.begin_input_rule_field_edit(&edit_id, InputRuleField::Applications); window.focus(&this.annotation_text_focus, cx); cx.notify(); }))
                                                    })
                                                    .child({
                                                        let edit_id = id.clone();
                                                        div().id(format!("input-edit-excluded-{id}")).px_3().py_2().rounded_md().bg(panel).child("编辑排除应用")
                                                            .on_click(cx.listener(move |this, _, window, cx| { this.begin_input_rule_field_edit(&edit_id, InputRuleField::ExcludedApplications); window.focus(&this.annotation_text_focus, cx); cx.notify(); }))
                                                    })
                                                )
                                                .child(div().flex().gap_2()
                                                    .child(div().id(format!("input-toggle-{id}")).px_3().py_2().rounded_md().bg(panel).child(if rule.enabled { "停用" } else { "启用" })
                                                        .on_click(cx.listener(move |this, _, _, cx| { this.toggle_input_rule(&toggle_id); cx.notify(); })))
                                                    .child(div().id(format!("input-delete-{id}")).px_3().py_2().rounded_md().bg(panel).child("删除")
                                                        .on_click(cx.listener(move |this, _, _, cx| { this.delete_input_rule(&delete_id); cx.notify(); })))
                                                    .child(div().id(format!("input-cycle-end-{id}")).px_3().py_2().rounded_md().bg(panel).child("切换结束条件")
                                                        .on_click(cx.listener(move |this, _, _, cx| { this.cycle_input_end(&cycle_id); cx.notify(); })))
                                                    .when(matches!(rule.mode, TriggerMode::Abbreviation | TriggerMode::Prefix), |actions| {
                                                        actions.child(div().id(format!("input-toggle-mode-{id}")).px_3().py_2().rounded_md().bg(panel).child("切换缩写/前缀")
                                                            .on_click(cx.listener(move |this, _, _, cx| { this.toggle_input_trigger_mode(&mode_id); cx.notify(); })))
                                                    })
                                                    .when(matches!(rule.mode, TriggerMode::Manual), |actions| {
                                                        let copy_id = id.clone();
                                                        actions.child(div().id(format!("input-copy-manual-{id}")).px_3().py_2().rounded_md().bg(panel).child("复制模板内容")
                                                            .on_click(cx.listener(move |this, _, _, cx| { this.copy_input_rule_replacement(&copy_id); cx.notify(); })))
                                                    })
                                                )
                                        })))
                                        .when(!self.input_json_editing && !self.input_search_active && self.input_field_editing.is_none(), |panel_content| panel_content.child(
                                            div().mt_2().text_xs().text_color(muted)
                                                .child("冲突规则会在保存时拒绝；同一触发词可用于互不重叠的应用范围。匹配优先选择更长的完整触发词。规则会自动保存到本机配置目录。高级 JSON 编辑可修改所有字段；系统级键盘监听仍在开发。")
                                        ))
                                        .when(!self.input_json_editing && !self.input_search_active && self.input_field_editing.is_none(), |panel_content| panel_content.child(
                                            div().mt_2().child(div().id("input-json-edit").px_3().py_2().rounded_md().bg(panel_border).child("编辑全部规则（JSON）")
                                                .on_click(cx.listener(|this, _, window, cx| { this.begin_input_json_edit(); window.focus(&this.annotation_text_focus, cx); cx.notify(); })))
                                        ))
                                )
                            })
                            .when(self.page == AppPage::Settings, |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .p_5()
                                        .rounded_lg()
                                        .bg(panel)
                                        .border_1()
                                        .border_color(panel_border)
                                        .gap_3()
                                        .child(format!("配置状态：{}", self.config_status))
                                        .child(format!("配置文件：{}", self.config_path))
                                        .child(format!("主题模式：{}", theme_label(self.config.theme)))
                                        .child(self.setting_button("切换主题模式".to_owned(), "setting-theme", cx, |config| {
                                            config.theme = match config.theme {
                                                ThemeMode::Dark => ThemeMode::Light,
                                                ThemeMode::Light => ThemeMode::System,
                                                ThemeMode::System => ThemeMode::Dark,
                                            };
                                        }))
                                        .child(format!("界面语言：{}", self.config.language))
                                        .child(self.setting_button("切换界面语言".to_owned(), "setting-language", cx, |config| {
                                            config.language = match config.language.as_str() {
                                                "system" => "zh-CN".to_owned(),
                                                "zh-CN" => "en-US".to_owned(),
                                                _ => "system".to_owned(),
                                            };
                                        }))
                                        .child(format!("开机启动：{}", if self.config.launch_at_login { "开启" } else { "关闭" }))
                                        .child(self.setting_button("切换开机启动".to_owned(), "setting-launch-at-login", cx, |config| {
                                            config.launch_at_login = !config.launch_at_login;
                                        }))
                                        .child(format!("最小化到托盘：{}", if self.config.minimize_to_tray { "开启" } else { "关闭" }))
                                        .child(self.setting_button("切换最小化到托盘".to_owned(), "setting-minimize-to-tray", cx, |config| {
                                            config.minimize_to_tray = !config.minimize_to_tray;
                                        }))
                                        .child(format!("系统通知：{}", if self.config.show_system_notifications { "开启" } else { "关闭" }))
                                        .child(self.setting_button("切换系统通知".to_owned(), "setting-notifications", cx, |config| {
                                            config.show_system_notifications = !config.show_system_notifications;
                                        }))
                                        .child(format!("下载限速：{}", if self.config.download_speed_limit_kib == 0 { "不限速".to_owned() } else { format!("{} KiB/s", self.config.download_speed_limit_kib) }))
                                        .child(self.setting_button("切换下载限速（不限速 / 512 / 1024 / 2048 / 4096 KiB/s）".to_owned(), "setting-download-speed-limit", cx, |config| {
                                            config.download_speed_limit_kib = match config.download_speed_limit_kib {
                                                0 => 512,
                                                512 => 1024,
                                                1024 => 2048,
                                                2048 => 4096,
                                                _ => 0,
                                            };
                                        }))
                                        .child(div().text_xs().text_color(muted).child("限速是所有并发下载任务共享的总带宽上限，运行中的任务也会同步生效。"))
                                        .child(format!("单任务连接数：{} 路", self.config.download_connections))
                                        .child(self.setting_button("切换单任务连接数（2 / 4 / 8 / 16 路）".to_owned(), "setting-download-connections", cx, |config| {
                                            config.download_connections = match config.download_connections {
                                                2 => 4,
                                                4 => 8,
                                                8 => 16,
                                                _ => 2,
                                            };
                                        }))
                                        .child(div().text_xs().text_color(muted).child("连接数决定单个下载任务的并行分块 worker 数；分块数会多于 worker，空闲 worker 自动领取后续分块。连接数越多不代表突破全局限速。"))
                                        .child(format!("同时下载任务数：{}", self.config.download_max_concurrent_tasks))
                                        .child(self.setting_button("切换同时下载任务数（1–8）".to_owned(), "setting-download-max-concurrent", cx, |config| {
                                            config.download_max_concurrent_tasks = if config.download_max_concurrent_tasks >= 8 {
                                                1
                                            } else {
                                                config.download_max_concurrent_tasks.max(1) + 1
                                            };
                                        }))
                                        .child(div().text_xs().text_color(muted).child("此设置控制队列中同时运行的任务数；每个任务内部的分段连接数由上方单独控制。"))
                                        .child(format!("系统级输入功能：{}", if self.config.input_expansion_enabled { "开启" } else { "关闭" }))
                                        .child(div().id("toggle-input-expansion").px_3().py_2().rounded_md().bg(accent)
                                            .child(if self.config.input_expansion_enabled { "关闭系统输入功能" } else { "启用系统输入功能" })
                                            .on_click(cx.listener(|this, _, _, cx| { this.toggle_input_expansion(); cx.notify(); })))
                                        .child(div().text_xs().text_color(muted).child("此功能会观察系统级文本编辑事件。默认关闭，只有你主动启用后才运行；不支持安全校验的输入控件不会触发替换。"))
                                        .child(format!("剪贴板历史开关：{}", if self.config.clipboard_history_enabled { "开启" } else { "关闭" }))
                                        .child(
                                            div()
                                                .id("toggle-clipboard-history")
                                                .px_3()
                                                .py_2()
                                                .rounded_md()
                                                .bg(accent)
                                                .child(if self.config.clipboard_history_enabled { "关闭剪贴板监听" } else { "启用剪贴板监听" })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.config.clipboard_history_enabled = !this.config.clipboard_history_enabled;
                                                    this.persist_config();
                                                    if this.config.clipboard_history_enabled {
                                                        this.start_clipboard_watch();
                                                    } else {
                                                        this.stop_clipboard_watch();
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(format!("监听状态：{}", self.watch_status))
                                        .child(format!("富文本历史：{}", if self.config.clipboard_capture_rich_text_enabled { "已允许" } else { "关闭" }))
                                        .child(div().id("toggle-clipboard-rich-text").px_3().py_2().rounded_md().bg(panel_border)
                                            .child(if self.config.clipboard_capture_rich_text_enabled { "关闭富文本采集" } else { "允许富文本采集" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.config.clipboard_capture_rich_text_enabled = !this.config.clipboard_capture_rich_text_enabled;
                                                this.persist_config();
                                                this.restart_clipboard_watch();
                                                cx.notify();
                                            })))
                                        .child(format!("图片历史：{}", if self.config.clipboard_capture_images_enabled { "已允许" } else { "关闭" }))
                                        .child(div().id("toggle-clipboard-images").px_3().py_2().rounded_md().bg(panel_border)
                                            .child(if self.config.clipboard_capture_images_enabled { "关闭图片采集" } else { "允许图片采集" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.config.clipboard_capture_images_enabled = !this.config.clipboard_capture_images_enabled;
                                                this.persist_config();
                                                this.restart_clipboard_watch();
                                                cx.notify();
                                            })))
                                        .child(format!("文件列表历史：{}", if self.config.clipboard_capture_files_enabled { "已允许" } else { "关闭" }))
                                        .child(div().id("toggle-clipboard-files").px_3().py_2().rounded_md().bg(panel_border)
                                            .child(if self.config.clipboard_capture_files_enabled { "关闭文件采集" } else { "允许文件采集" })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.config.clipboard_capture_files_enabled = !this.config.clipboard_capture_files_enabled;
                                                this.persist_config();
                                                this.restart_clipboard_watch();
                                                cx.notify();
                                            })))
                                        .child(div().text_xs().text_color(muted)
                                            .child("图片、富文本和文件列表默认不记录；开启后只保存对应剪贴板内容的本地副本或路径，不上传网络。关闭某类权限后会立即重启监听以应用新策略。"))
                                        .child(format!("手动模板允许读取剪贴板变量：{}", if self.config.clipboard_template_variable_enabled { "已允许" } else { "未允许" }))
                                        .child(self.setting_button("切换手动模板剪贴板变量权限".to_owned(), "setting-template-clipboard-variable", cx, |config| {
                                            config.clipboard_template_variable_enabled = !config.clipboard_template_variable_enabled;
                                        }))
                                        .child(div().text_xs().text_color(muted)
                                            .child("关闭时不会读取剪贴板；开启后仅在你主动复制手动模板时读取一次当前文本，不会写入历史或后台持续监听。"))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child("启用后按文本、富文本、图片和文件列表各自的权限开关记录内容；关闭监听后不会继续采集。设置会立即保存。"),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child("主题和语言目前保存为偏好值；开机启动、托盘及系统通知的操作系统集成尚未接入。"),
                                        ),
                                )
                            })
                            .when(!self.page.is_implemented(), |content| {
                                content.child(
                                    div()
                                        .mt_4()
                                        .p_5()
                                        .rounded_lg()
                                        .bg(panel)
                                        .border_1()
                                        .border_color(panel_border)
                                        .gap_2()
                                        .child("尚未接入")
                                        .child(
                                            div()
                                                .text_color(secondary)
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
        Ok(Some(store)) => match store.list(500) {
            Ok(entries) => (entries, "已读取本机保存的记录。".to_owned()),
            Err(error) => (Vec::new(), format!("读取历史记录失败：{error}")),
        },
        Ok(None) => (Vec::new(), "尚无历史数据库；启用监听后将自动创建。".to_owned()),
        Err(error) => (Vec::new(), format!("无法读取历史数据库：{error}")),
    };

    let clipboard_database_path = ClipboardStore::platform_database_path().ok();
    let download_manager = DownloadManager::platform_database_path().and_then(DownloadManager::open).ok();
    let (download_records, download_status) = match &download_manager {
        Some(manager) => match manager.list(500) {
            Ok(records) => (records, "下载队列已加载".to_owned()),
            Err(error) => (Vec::new(), format!("下载队列读取失败：{error}")),
        },
        None => (Vec::new(), "下载数据库不可用".to_owned()),
    };

    let input_rule_store = RuleStore::platform_default().ok();
    let (input_rules, input_status) = match &input_rule_store {
        Some(store) => match store.load() {
            Ok(rules) => { let count = rules.rules.len(); (rules, format!("已加载 {count} 条规则 · {}", store.path().display())) },
            Err(error) => (RuleSet::default(), format!("规则读取失败：{error}")),
        },
        None => (RuleSet::default(), "规则配置目录不可用".to_owned()),
    };

    application().run(move |cx: &mut App| {
        let config = config.clone();
        let config_path = config_path.clone();
        let config_status = config_status.clone();
        let clipboard_entries = clipboard_entries.clone();
        let clipboard_status = clipboard_status.clone();
        let clipboard_database_path = clipboard_database_path.clone();
        let download_manager = download_manager.clone();
        let download_records = download_records.clone();
        let download_status = download_status.clone();
        let input_rules = input_rules.clone();
        let input_status = input_status.clone();
        let input_rule_store = input_rule_store.clone();
        let config_store = ConfigStore::platform_default().ok();
        cx.open_window(WindowOptions::default(), move |_, cx| {
            cx.new(|cx| {
                let mut config = config;
                let runtime = Arc::new(CoreRuntime::new());
                let events = runtime.events();
                let mut input_adapter = SystemInputAdapter::new(input_rules.clone());
                let input_adapter_status = if config.input_expansion_enabled {
                    match input_adapter.start() {
                        Ok(()) => {
                            input_adapter.set_enabled(true);
                            format!("系统输入功能已启用：{}", input_adapter.status())
                        }
                        Err(error) => {
                            config.input_expansion_enabled = false;
                            if let Some(store) = config_store.as_ref() { let _ = store.save(&config); }
                            format!("系统输入功能未能启动：{error}")
                        }
                    }
                } else {
                    "系统级输入监听已关闭".to_owned()
                };
                let input_adapter = if config.input_expansion_enabled { Some(input_adapter) } else { None };
                let ocr_options = OcrOptions {
                    rotation: match config.ocr_rotation.as_str() {
                        "clockwise90" => OcrRotation::Clockwise90,
                        "halfturn" => OcrRotation::HalfTurn,
                        "counterclockwise90" => OcrRotation::CounterClockwise90,
                        _ => OcrRotation::None,
                    },
                    preprocess: OcrPreprocessOptions {
                        grayscale: config.ocr_grayscale,
                        contrast: config.ocr_contrast,
                        upscale: config.ocr_upscale,
                        max_dimension: config.ocr_max_dimension,
                        binarize_threshold: config.ocr_binarize_threshold,
                    },
                };
                let mut view = RootView {
                    page: AppPage::Overview,
                    input_rules,
                    input_rule_store,
                    input_status,
                    input_adapter,
                    input_adapter_status,
                    input_json_editing: false,
                    input_json_previous_text_state: None,
                    input_search_active: false,
                    input_search_previous_text_state: None,
                    input_field_editing: None,
                    input_field_previous_text_state: None,
                    config,
                    config_path: config_path.clone(),
                    config_status,
                    clipboard_entries,
                    clipboard_groups: ClipboardStore::open_existing_platform().ok().flatten()
                        .and_then(|store| store.list_groups().ok()).unwrap_or_default(),
                    clipboard_selected_ids: Vec::new(),
                    clipboard_group_filter: None,
                    clipboard_favorites_only: false,
                    clipboard_status,
                    clipboard_search_active: false,
                    clipboard_search_previous_text_state: None,
                    clipboard_group_rename: None,
                    clipboard_group_rename_previous_text_state: None,
                    clipboard_database_path,
                    download_manager,
                    download_records,
                    download_status,
                    download_tasks: Vec::new(),
                    download_pending: VecDeque::new(),
                    download_delete_pending: HashSet::new(),
                    config_store,
                    runtime,
                    overlay_open_task: None,
                    main_window_handle: None,
                    watch_task: None,
                    watch_task_id: None,
                    action_tasks: Vec::new(),
                    watch_status: "监听已关闭".to_owned(),
                    capture_status: "尚未截图".to_owned(),
                    long_capture_active: false,
                    long_capture_capturing: false,
                    long_capture_stitching: false,
                    long_capture_generation: 0,
                    long_capture_frames: Vec::new(),
                    long_capture_status: "尚未开始长截图".to_owned(),
                    latest_capture_path: None,
                    annotation_editor: Arc::new(Mutex::new(None)),
                    annotation_status: "选择一张截图后即可打开标注编辑器".to_owned(),
                    annotation_dimensions: None,
                    annotation_preview_path: None,
                    annotation_canvas_bounds: Rc::new(RefCell::new(None)),
                    annotation_preview_generation: Arc::new(AtomicU64::new(0)),
                    annotation_preview_running: Arc::new(AtomicBool::new(false)),
                    annotation_text_input: Arc::new(Mutex::new(AnnotationTextInputState::default())),
                    annotation_text_focus: cx.focus_handle(),
                    annotation_text_input_bounds: Rc::new(RefCell::new(None)),
                    annotation_text_layout: Rc::new(RefCell::new(None)),
                    annotation_text_armed: false,
                    annotation_text_move_armed: false,
                    annotation_selected_text: None,
                    annotation_text_position: None,
                    annotation_text_font_size: 24,
                    annotation_text_max_width: 480,
                    annotation_text_bold: false,
                    annotation_text_italic: false,
                    annotation_text_font_family: TextFontFamily::SansSerif,
                    annotation_text_letter_spacing: 0,
                    annotation_text_alignment: TextAlignment::Left,
                    capturable_windows: Vec::new(),
                    window_status: "尚未刷新窗口列表".to_owned(),
                    capturable_monitors: Vec::new(),
                    monitor_status: "尚未刷新显示器列表".to_owned(),
                    region_x: 0,
                    region_y: 0,
                    region_width: 640,
                    region_height: 360,
                    ocr_model_directory: PathBuf::from(&config_path).parent().unwrap_or_else(|| std::path::Path::new(".")).join("models").join("ocr").join(PP_OCR_V6_SMALL_MODEL_ID).join(PP_OCR_V6_SMALL_MODEL_VERSION),
                    ocr_options,
                    ocr_model_available: false,
                    ocr_status: "尚未开始识别；需要先安装模型文件。".to_owned(),
                    ocr_progress: 0.0,
                    ocr_document: None,
                    ocr_selected_region: None,
                     ocr_selected_regions: HashSet::new(),
                    ocr_task: None,
                    ocr_task_id: None,
                    ocr_region_target: None,
                     ocr_region_append: false,
                     ocr_selection_bounds: Rc::new(RefCell::new(None)),
                     ocr_selection_armed: false,
                     ocr_selection_start: None,
                     ocr_selection_current: None,
                     ocr_selection_rect: None,
                    ocr_model_install_task: None,
                    ocr_model_install_task_id: None,
                };
                let thumbnail_task = view.runtime.spawn("clipboard-thumbnail-prewarm", move |context| {
                    match ClipboardStore::open_existing_platform() {
                        Ok(Some(store)) => match store.generate_image_thumbnails(500) {
                            Ok(count) => context.report_progress(1.0, format!("clipboard-thumbnails-ready:{count}")),
                            Err(error) => context.report_progress(1.0, format!("clipboard-thumbnails-error:{error}")),
                        },
                        Ok(None) => context.report_progress(1.0, "clipboard-thumbnails-ready:0"),
                        Err(error) => context.report_progress(1.0, format!("clipboard-thumbnails-error:{error}")),
                    }
                });
                view.action_tasks.push(thumbnail_task);
                if view.config.clipboard_history_enabled {
                    view.start_clipboard_watch();
                }
                view.refresh_windows();
                view.refresh_monitors();

                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await;

                        let pending: Vec<_> = events.try_iter().collect();
                        if pending.is_empty() {
                            continue;
                        }

                        let mut refresh_history = false;
                        let mut refresh_downloads = false;
                        if this.update(cx, |view: &mut RootView, cx: &mut Context<RootView>| {
                            for event in pending {
                                match event {
                                    CoreEvent::TaskStarted { name, .. } if name == "clipboard-watch" => {
                                        view.watch_status = "监听中".to_owned();
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message == "clipboard-captured" => {
                                        view.watch_status = "监听中 · 已捕获新内容".to_owned();
                                        refresh_history = true;
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("clipboard-thumbnails-ready:") => {
                                        refresh_history = true;
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("clipboard-thumbnails-error:") => {
                                        view.clipboard_status = format!("图片缩略图生成失败：{}", message.trim_start_matches("clipboard-thumbnails-error:"));
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("clipboard-error:") => {
                                        view.watch_status = format!("监听启动失败：{}", message.trim_start_matches("clipboard-error:"));
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("monitor-list-success:") => {
                                        let json = message.trim_start_matches("monitor-list-success:");
                                        match serde_json::from_str::<Vec<MonitorInfo>>(json) {
                                            Ok(monitors) => {
                                                view.monitor_status = format!("已发现 {} 台显示器", monitors.len());
                                                view.capturable_monitors = monitors;
                                            }
                                            Err(error) => view.monitor_status = format!("解析显示器列表失败：{error}"),
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("monitor-list-error:") => {
                                        view.monitor_status = format!("显示器枚举失败：{}", message.trim_start_matches("monitor-list-error:"));
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("window-list-success:") => {
                                        let json = message.trim_start_matches("window-list-success:");
                                        match serde_json::from_str::<Vec<WindowInfo>>(json) {
                                            Ok(windows) => {
                                                view.window_status = format!("已发现 {} 个可捕获窗口", windows.len());
                                                view.capturable_windows = windows;
                                            }
                                            Err(error) => view.window_status = format!("解析窗口列表失败：{error}"),
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("window-list-error:") => {
                                        view.window_status = format!("窗口枚举失败：{}", message.trim_start_matches("window-list-error:"));
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("selection-capture-success:") => {
                                        if let Some(handle) = view.main_window_handle.take() {
                                            let _ = handle.update(cx, |_, window, _| window.activate_window());
                                        }
                                        let details = message.trim_start_matches("selection-capture-success:");
                                        if let Some((path, _)) = details.split_once(" · ") {
                                            view.reset_annotation_for_new_capture();
                                            view.reset_ocr_for_new_capture();
                                            view.latest_capture_path = Some(PathBuf::from(path).into());
                                        }
                                        view.capture_status = format!("截图已保存：{details}");
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("selection-capture-error:") => {
                                        if let Some(handle) = view.main_window_handle.take() {
                                            let _ = handle.update(cx, |_, window, _| window.activate_window());
                                        }
                                        view.capture_status = format!("截图失败：{}", message.trim_start_matches("selection-capture-error:"));
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("long-capture-frame-success:") => {
                                        let payload = message.trim_start_matches("long-capture-frame-success:");
                                        match serde_json::from_str::<serde_json::Value>(payload) {
                                            Ok(value) => {
                                                let generation = value.get("generation").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
                                                if generation == view.long_capture_generation && view.long_capture_active {
                                                    if let Some(handle) = view.main_window_handle.take() {
                                                        let _ = handle.update(cx, |_, window, _| window.activate_window());
                                                    }
                                                    view.long_capture_capturing = false;
                                                 if let Some(path) = value.get("path").and_then(|v| v.as_str()) {
                                                        view.long_capture_frames.push(PathBuf::from(path));
                                                        let width = value.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
                                                        let height = value.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
                                                        view.long_capture_status = format!("已采集 {} 帧 · 最近一帧 {}×{}；滚动页面后继续采集", view.long_capture_frames.len(), width, height);
                                                    } else {
                                                        view.long_capture_status = "长截图帧数据缺少文件路径".to_owned();
                                                    }
                                                } else if let Some(path) = value.get("path").and_then(|v| v.as_str()) {
                                                    let stale = PathBuf::from(path);
                                                    let _ = view.runtime.spawn("long-capture-stale-frame-cleanup", move |_| { let _ = std::fs::remove_file(stale); });
                                                }
                                            }
                                            Err(error) => {
                                                view.long_capture_capturing = false;
                                                view.long_capture_status = format!("解析长截图帧失败：{error}");
                                            },
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("long-capture-frame-error:") => {
                                        let payload = message.trim_start_matches("long-capture-frame-error:");
                                        if let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) {
                                            let generation = value.get("generation").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
                                            if generation == view.long_capture_generation {
                                                if let Some(handle) = view.main_window_handle.take() {
                                                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                                                }
                                                let error = value.get("error").and_then(|v| v.as_str()).unwrap_or("未知错误");
                                                view.long_capture_capturing = false;
                                                view.long_capture_status = format!("采集长截图帧失败：{error}");
                                                if view.long_capture_frames.is_empty() { view.long_capture_active = false; }
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("long-capture-finish-success:") => {
                                        let payload = message.trim_start_matches("long-capture-finish-success:");
                                        match serde_json::from_str::<serde_json::Value>(payload) {
                                            Ok(value) => {
                                                let generation = value.get("generation").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
                                                if generation == view.long_capture_generation {
                                                    if let Some(path) = value.get("path").and_then(|v| v.as_str()) {
                                                        let width = value.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
                                                        let height = value.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
                                                        view.reset_annotation_for_new_capture();
                                                        view.reset_ocr_for_new_capture();
                                                        view.latest_capture_path = Some(PathBuf::from(path).into());
                                                        view.long_capture_frames.clear();
                                                        view.long_capture_active = false;
                                                        view.long_capture_capturing = false;
                                                        view.long_capture_stitching = false;
                                                        view.long_capture_status = format!("长截图完成：{width}×{height}");
                                                        view.capture_status = format!("长截图已保存：{path}");
                                                    } else {
                                                        view.long_capture_stitching = false;
                                                        view.long_capture_status = "拼接结果缺少文件路径".to_owned();
                                                    }
                                                } else if let Some(path) = value.get("path").and_then(|v| v.as_str()) {
                                                    let stale = PathBuf::from(path);
                                                    let _ = view.runtime.spawn("long-capture-stale-output-cleanup", move |_| { let _ = std::fs::remove_file(stale); });
                                                }
                                            }
                                            Err(error) => {
                                                view.long_capture_stitching = false;
                                                view.long_capture_status = format!("解析拼接结果失败：{error}");
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("long-capture-finish-error:") => {
                                        let payload = message.trim_start_matches("long-capture-finish-error:");
                                        if let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) {
                                            let generation = value.get("generation").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
                                            if generation == view.long_capture_generation {
                                                view.long_capture_stitching = false;
                                                let error = value.get("error").and_then(|v| v.as_str()).unwrap_or("未知错误");
                                                view.long_capture_status = format!("长截图拼接失败，原始帧已保留，可调整滚动位置后重试或取消：{error}");
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("capture-success:") => {
                                        let details = message.trim_start_matches("capture-success:");
                                        if let Some((path, _)) = details.split_once(" · ") {
                                            view.reset_annotation_for_new_capture();
                                            view.reset_ocr_for_new_capture();
                                            view.latest_capture_path = Some(PathBuf::from(path).into());
                                        }
                                        view.capture_status = format!("截图已保存：{details}");
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("capture-error:") => {
                                        view.capture_status = format!("截图失败：{}", message.trim_start_matches("capture-error:"));
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("annotation-open-success:") => {
                                        let payload = message.trim_start_matches("annotation-open-success:");
                                        if let Some((generation, dimensions)) = payload.split_once(':') {
                                            if generation.parse::<u64>().ok() == Some(view.annotation_preview_generation.load(Ordering::Acquire)) {
                                                if let Some((width, height)) = dimensions.split_once('×') {
                                                    view.annotation_dimensions = width.parse().ok().zip(height.parse().ok());
                                                }
                                                view.annotation_status = format!("截图已载入：{dimensions}");
                                                view.render_annotation_preview();
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("annotation-preview-success:") => {
                                        let payload = message.trim_start_matches("annotation-preview-success:");
                                        if let Some((generation, path)) = payload.split_once(':') {
                                            let path: Arc<std::path::Path> = PathBuf::from(path).into();
                                            if generation.parse::<u64>().ok() == Some(view.annotation_preview_generation.load(Ordering::Acquire)) {
                                                if let Some(previous) = view.annotation_preview_path.replace(path) {
                                                    let _ = view.runtime.spawn("annotation-preview-cleanup", move |_| {
                                                        let _ = std::fs::remove_file(previous.as_ref());
                                                    });
                                                }
                                            } else {
                                                let _ = view.runtime.spawn("annotation-preview-cleanup", move |_| {
                                                    let _ = std::fs::remove_file(path.as_ref());
                                                });
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("annotation-preview-error:") => {
                                        let payload = message.trim_start_matches("annotation-preview-error:");
                                        if let Some((generation, error)) = payload.split_once(':') {
                                            if generation.parse::<u64>().ok() == Some(view.annotation_preview_generation.load(Ordering::Acquire)) {
                                                view.annotation_status = format!("预览刷新失败：{error}");
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("annotation-open-error:") => {
                                        let payload = message.trim_start_matches("annotation-open-error:");
                                        if let Some((generation, error)) = payload.split_once(':') {
                                            if generation.parse::<u64>().ok() == Some(view.annotation_preview_generation.load(Ordering::Acquire)) {
                                                view.annotation_status = format!("打开标注编辑器失败：{error}");
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("annotation-save-success:") => {
                                        let payload = message.trim_start_matches("annotation-save-success:");
                                        if let Some((generation, details)) = payload.split_once(':') {
                                            if generation.parse::<u64>().ok() == Some(view.annotation_preview_generation.load(Ordering::Acquire)) {
                                                if let Some((path, _)) = details.split_once(" · ") {
                                                    view.reset_ocr_for_new_capture();
                                                    view.latest_capture_path = Some(PathBuf::from(path).into());
                                                }
                                                view.annotation_status = format!("标注图片已导出：{details}");
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("annotation-save-error:") => {
                                        let payload = message.trim_start_matches("annotation-save-error:");
                                        if let Some((generation, error)) = payload.split_once(':') {
                                            if generation.parse::<u64>().ok() == Some(view.annotation_preview_generation.load(Ordering::Acquire)) {
                                                view.annotation_status = format!("导出标注图片失败：{error}");
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { id, fraction, message } if view.ocr_task_id == Some(id) => {
                                        view.ocr_progress = fraction;
                                        if let Some(payload) = message.strip_prefix("ocr-result:") {
                                            match serde_json::from_str::<OcrDocument>(payload) {
                                                Ok(mut document) => {
                                                    if let Some(target) = view.ocr_region_target.take() {
                                                        if let Some(existing) = view.ocr_document.as_mut() {
                                                            if target < existing.regions.len() {
                                                                let replacement_count = document.regions.len();
                                                                let replacement_regions = std::mem::take(&mut document.regions);
                                                                existing.regions.splice(target..=target, replacement_regions);
                                                                for (order, region) in existing.regions.iter_mut().enumerate() {
                                                                    region.order = order;
                                                                }
                                                                view.ocr_selected_region = (replacement_count > 0).then_some(target);
                                                                view.ocr_selected_regions.clear();
                                                                view.ocr_status = format!("第 {} 个区域已重新识别，替换为 {} 条文本", target + 1,
                                                                    replacement_count);
                                                            } else {
                                                                view.ocr_status = "原文本区域已变化，未应用重新识别结果".to_owned();
                                                            }
                                                        }
                                                    } else if view.ocr_region_append {
                                                        view.ocr_region_append = false;
                                                        if let Some(existing) = view.ocr_document.as_mut() {
                                                            let added = document.regions.len();
                                                            match existing.append_document(document) {
                                                                Ok(start) => {
                                                                    view.ocr_selected_region = (added > 0).then_some(start);
                                                                    view.ocr_status = format!("选区识别完成，追加了 {added} 条文本。");
                                                                }
                                                                Err(error) => view.ocr_status = format!("无法追加选区识别结果：{error}"),
                                                            }
                                                        } else {
                                                            view.ocr_document = Some(document);
                                                            view.ocr_status = "选区识别完成".to_owned();
                                                        }
                                                    } else {
                                                        view.ocr_document = Some(document);
                                                        view.ocr_status = "识别完成".to_owned();
                                                    }
                                                    view.ocr_progress = 1.0;
                                                }
                                                Err(error) => view.ocr_status = format!("解析识别结果失败：{error}"),
                                            }
                                        } else if let Some(error) = message.strip_prefix("ocr-error:") {
                                            view.ocr_region_append = false;
                                            view.ocr_status = format!("识别失败：{error}");
                                        } else {
                                            view.ocr_status = message;
                                        }
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("ocr-copy-") => {
                                        view.ocr_status = message.trim_start_matches("ocr-copy-").to_owned();
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("ocr-export-") => {
                                        view.ocr_status = message.trim_start_matches("ocr-export-").to_owned();
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("input-rules-export:") => {
                                        view.input_status = message.trim_start_matches("input-rules-export:").to_owned();
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("input-rules-export-error:") => {
                                        view.input_status = format!("规则导出失败：{}", message.trim_start_matches("input-rules-export-error:"));
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("input-manual-snippet-copy:") => {
                                        view.input_status = message.trim_start_matches("input-manual-snippet-copy:").to_owned();
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("input-manual-snippet-copy-error:") => {
                                        view.input_status = format!("模板复制失败：{}", message.trim_start_matches("input-manual-snippet-copy-error:"));
                                    }
                                    CoreEvent::TaskProgress { id, message, .. }
                                        if view.ocr_model_install_task_id == Some(id)
                                            && message.starts_with("ocr-model-install-progress:") =>
                                    {
                                        let mut parts = message.trim_start_matches("ocr-model-install-progress:").splitn(2, ':');
                                        if let (Some(percent), Some(file_name)) = (parts.next(), parts.next()) {
                                            if let Ok(percent) = percent.parse::<u8>() {
                                                view.ocr_progress = (percent.min(100) as f32) / 100.0;
                                                view.ocr_status = format!("正在下载并校验 {file_name}（{}%）", percent.min(100));
                                            }
                                        }
                                    }
                                    CoreEvent::TaskProgress { id, message, .. }
                                        if view.ocr_model_install_task_id == Some(id)
                                            && message == "ocr-model-install-success" =>
                                    {
                                        view.ocr_model_available = true;
                                        view.ocr_progress = 1.0;
                                        view.ocr_status = "模型安装完成，文件完整性检查通过。".to_owned();
                                    }
                                    CoreEvent::TaskProgress { id, message, .. }
                                        if view.ocr_model_install_task_id == Some(id)
                                            && message.starts_with("ocr-model-install-error:") =>
                                    {
                                        view.ocr_model_available = false;
                                        view.ocr_status = format!("模型安装失败：{}", message.trim_start_matches("ocr-model-install-error:"));
                                    }
                                    CoreEvent::TaskFinished { id } if view.ocr_model_install_task_id == Some(id) => {
                                        view.ocr_model_install_task = None;
                                        view.ocr_model_install_task_id = None;
                                    }
                                    CoreEvent::TaskCancelled { id } if view.ocr_model_install_task_id == Some(id) => {
                                        view.ocr_model_install_task = None;
                                        view.ocr_model_install_task_id = None;
                                        view.ocr_status = "模型安装已取消，未安装不完整模型。".to_owned();
                                    }
                                    CoreEvent::TaskFailed { id, message } if view.ocr_model_install_task_id == Some(id) => {
                                        view.ocr_model_install_task = None;
                                        view.ocr_model_install_task_id = None;
                                        view.ocr_status = format!("模型安装后台任务异常：{message}");
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("download:") => {
                                        let fields: Vec<_> = message.trim_start_matches("download:").split(':').collect();
                                        if fields.len() >= 5 {
                                            let id = fields[0];
                                            let bytes = fields[1].parse::<u64>().unwrap_or(0);
                                            let total = fields[2].parse::<u64>().ok();
                                            let speed = fields[3].parse::<u64>().unwrap_or(0);
                                            let eta = fields[4].parse::<u64>().ok();
                                            let format_size = |value: u64| {
                                                if value >= 1024 * 1024 * 1024 {
                                                    format!("{:.2} GiB", value as f64 / (1024.0 * 1024.0 * 1024.0))
                                                } else if value >= 1024 * 1024 {
                                                    format!("{:.1} MiB", value as f64 / (1024.0 * 1024.0))
                                                } else if value >= 1024 {
                                                    format!("{:.1} KiB", value as f64 / 1024.0)
                                                } else {
                                                    format!("{value} B")
                                                }
                                            };
                                            let rate = format!("{}/s", format_size(speed));
                                            let eta_text = eta.map(|seconds| {
                                                if seconds >= 3600 { format!("{}h {:02}m", seconds / 3600, (seconds % 3600) / 60) }
                                                else if seconds >= 60 { format!("{}m {:02}s", seconds / 60, seconds % 60) }
                                                else { format!("{seconds}s") }
                                            }).unwrap_or_else(|| "未知".to_owned());
                                            let transferred = total.map(|total| format!("{} / {}", format_size(bytes), format_size(total)))
                                                .unwrap_or_else(|| format_size(bytes));
                                            view.download_status = format!("下载任务 #{id}：{transferred} · {rate} · 剩余 {eta_text}");
                                        } else {
                                            view.download_status = format!("下载进行中：{}", message.trim_start_matches("download:"));
                                        }
                                        refresh_downloads = true;
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("download-paused:") => {
                                        view.download_status = format!("下载已暂停：{}", message.trim_start_matches("download-paused:"));
                                        refresh_downloads = true;
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("download-complete:") => {
                                        let body = message.trim_start_matches("download-complete:").to_owned();
                                        view.download_status = body.clone();
                                        if view.config.show_system_notifications {
                                            show_system_notification("下载完成".to_owned(), body);
                                        }
                                        refresh_downloads = true;
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("download-error:") => {
                                        let body = message.trim_start_matches("download-error:").to_owned();
                                        view.download_status = format!("下载失败：{body}");
                                        if view.config.show_system_notifications {
                                            show_system_notification("下载失败".to_owned(), body);
                                        }
                                        refresh_downloads = true;
                                    }
                                    CoreEvent::TaskProgress { message, .. } if message.starts_with("clipboard-action:") => {
                                        let status = message.trim_start_matches("clipboard-action:");
                                        if let Some(message) = status.strip_prefix("success:") {
                                            view.clipboard_status = message.to_owned();
                                            if message.starts_with("已合并 ") { view.clipboard_selected_ids.clear(); }
                                            refresh_history = true;
                                        } else if let Some(error) = status.strip_prefix("error:") {
                                            view.clipboard_status = format!("操作失败：{error}");
                                        }
                                    }
                                    CoreEvent::TaskFinished { id } if view.ocr_task_id == Some(id) => {
                                        view.ocr_task = None;
                                        view.ocr_task_id = None;
                                        view.ocr_region_target = None;
                                    }
                                    CoreEvent::TaskCancelled { id } if view.download_tasks.iter().any(|(_, task)| task.id() == id) => {
                                        let deleting = view.download_tasks.iter().find(|(_, task)| task.id() == id)
                                            .is_some_and(|(download_id, _)| view.download_delete_pending.contains(download_id));
                                        if !deleting { view.download_status = "下载已暂停，可继续任务".to_owned(); }
                                        view.finish_download_task(id);
                                        refresh_downloads = true;
                                    }
                                    CoreEvent::TaskFinished { id } if view.download_tasks.iter().any(|(_, task)| task.id() == id) => {
                                        view.finish_download_task(id);
                                        refresh_downloads = true;
                                    }
                                    CoreEvent::TaskFailed { id, message } if view.download_tasks.iter().any(|(_, task)| task.id() == id) => {
                                        view.download_status = format!("下载后台任务异常：{message}");
                                        view.finish_download_task(id);
                                        refresh_downloads = true;
                                    }
                                    CoreEvent::TaskCancelled { id } if view.ocr_task_id == Some(id) => {
                                        view.ocr_region_append = false;
                                        view.ocr_status = "识别任务已取消".to_owned();
                                        view.ocr_task = None;
                                        view.ocr_task_id = None;
                                        view.ocr_region_target = None;
                                    }
                                    CoreEvent::TaskFailed { id, message } if view.ocr_task_id == Some(id) => {
                                        view.ocr_status = format!("OCR 后台任务异常：{message}");
                                        view.ocr_task = None;
                                        view.ocr_task_id = None;
                                        view.ocr_region_target = None;
                                    }
                                    CoreEvent::TaskCancelled { id } if view.watch_task_id == Some(id) => {
                                        view.watch_status = "监听已关闭".to_owned();
                                        view.watch_task = None;
                                        view.watch_task_id = None;
                                    }
                                    CoreEvent::TaskFinished { id } if view.watch_task_id == Some(id) => {
                                        if !view.watch_status.starts_with("监听启动失败：") {
                                            view.watch_status = "监听已停止".to_owned();
                                        }
                                        view.watch_task = None;
                                        view.watch_task_id = None;
                                    }
                                    CoreEvent::TaskFailed { id, message } if view.watch_task_id == Some(id) => {
                                        view.watch_status = format!("监听任务失败：{message}");
                                        view.watch_task = None;
                                        view.watch_task_id = None;
                                    }
                                    _ => {}
                                }
                            }
                            view.action_tasks.retain(|task| !task.is_finished());
                            cx.notify();
                        }).is_err() {
                            break;
                        }

                        if refresh_downloads {
                            let manager = this.update(cx, |view: &mut RootView, _| view.download_manager.clone()).ok().flatten();
                            if let Some(manager) = manager {
                                let records = cx.background_executor().spawn(async move { manager.list(500).unwrap_or_default() }).await;
                                if this.update(cx, |view: &mut RootView, cx: &mut Context<RootView>| {
                                    view.download_records = records;
                                    cx.notify();
                                }).is_err() { break; }
                            }
                        }

                        if refresh_history {
                            let (entries, groups) = cx.background_executor().spawn(async move {
                                match ClipboardStore::open_existing_platform() {
                                    Ok(Some(store)) => {
                                        let _ = store.generate_image_thumbnails(500);
                                        (store.list(500).unwrap_or_default(), store.list_groups().unwrap_or_default())
                                    }
                                    _ => (Vec::new(), Vec::new()),
                                }
                            }).await;
                            if this.update(cx, |view: &mut RootView, cx: &mut Context<RootView>| {
                                view.clipboard_entries = entries;
                                view.clipboard_groups = groups;
                                view.clipboard_selected_ids.retain(|id| view.clipboard_entries.iter().any(|entry| entry.id == *id));
                                cx.notify();
                            }).is_err() {
                                break;
                            }
                        }
                    }
                }).detach();

                view
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod clipboard_file_icon_tests {
    use super::*;

    #[test]
    fn file_history_icons_cover_common_file_categories() {
        assert_eq!(clipboard_file_icon("photo.JPEG"), "🖼");
        assert_eq!(clipboard_file_icon("movie.mp4"), "🎬");
        assert_eq!(clipboard_file_icon("track.flac"), "🎵");
        assert_eq!(clipboard_file_icon("report.pdf"), "📕");
        assert_eq!(clipboard_file_icon("archive.tar.gz"), "🗜");
        assert_eq!(clipboard_file_icon("main.rs"), "💻");
        assert_eq!(clipboard_file_icon("unknown.custom"), "📄");
        assert_eq!(clipboard_file_icon("README"), "📄");
    }
}

#[cfg(test)]
mod annotation_text_input_tests {
    use super::*;

    #[test]
    fn utf16_ranges_and_boundaries_preserve_surrogate_pairs() {
        let text = "A😀中";
        assert_eq!(utf16_len(text), 4);
        assert_eq!(utf16_offset_to_byte(text, 0), 0);
        assert_eq!(utf16_offset_to_byte(text, 1), 1);
        assert_eq!(utf16_offset_to_byte(text, 2), 5);
        assert_eq!(utf16_offset_to_byte(text, 3), 5);
        assert_eq!(utf16_offset_to_byte(text, 4), text.len());
        assert_eq!(previous_utf16_boundary(text, 3), 1);
        assert_eq!(next_utf16_boundary(text, 1), 3);
        assert_eq!(utf16_range_to_bytes(text, 1..3), 1..5);
    }

    #[test]
    fn text_selection_moves_and_extends_in_both_directions() {
        let mut state = AnnotationTextInputState {
            text: "abc".to_owned(),
            selection: 1..1,
            ..Default::default()
        };
        move_text_selection(&mut state, Some(true), true);
        assert_eq!(state.selection, 1..2);
        assert!(!state.selection_reversed);
        move_text_selection(&mut state, Some(false), true);
        assert_eq!(state.selection, 1..1);
        move_text_selection(&mut state, Some(false), true);
        assert_eq!(state.selection, 0..1);
        assert!(state.selection_reversed);
        move_text_selection(&mut state, Some(true), false);
        assert_eq!(state.selection, 1..1);
        assert!(!state.selection_reversed);
    }

    #[test]
    fn backspace_and_delete_remove_unicode_scalars_or_selection() {
        let mut state = AnnotationTextInputState {
            text: "A😀中".to_owned(),
            selection: 3..3,
            ..Default::default()
        };
        delete_text_selection(&mut state, true);
        assert_eq!(state.text, "A中");
        assert_eq!(state.selection, 1..1);
        delete_text_selection(&mut state, false);
        assert_eq!(state.text, "A");
        state.selection = 0..1;
        delete_text_selection(&mut state, false);
        assert!(state.text.is_empty());
    }

    #[test]
    fn clearing_text_resets_selection_and_ime_marked_range() {
        let mut state = AnnotationTextInputState {
            text: "输入中的文字".to_owned(),
            selection: 2..4,
            selection_reversed: true,
            marked_range: Some(2..4),
            selection_anchor: Some(2),
            is_selecting: true,
        };
        clear_text_input(&mut state);
        assert!(state.text.is_empty());
        assert_eq!(state.selection, 0..0);
        assert!(!state.selection_reversed);
        assert!(state.marked_range.is_none());
        assert!(state.selection_anchor.is_none());
        assert!(!state.is_selecting);
    }

    #[test]
    fn text_replacement_collapses_selection_after_inserted_text() {
        let mut state = AnnotationTextInputState {
            text: "A中B".to_owned(),
            selection: 1..2,
            selection_reversed: true,
            ..Default::default()
        };
        replace_utf16_range(&mut state, 1..2, "😀");
        assert_eq!(state.text, "A😀B");
        assert_eq!(state.selection, 3..3);
        assert!(!state.selection_reversed);
    }
}



#[cfg(test)]
mod ocr_selection_tests {
    use super::*;

    #[test]
    fn selection_rectangle_normalizes_reverse_drag_and_includes_endpoints() {
        assert_eq!(
            selection_image_rect((90, 70), (10, 20)),
            ImageRect { x: 10, y: 20, width: 81, height: 51 }
        );
        assert_eq!(
            selection_image_rect((5, 5), (5, 5)),
            ImageRect { x: 5, y: 5, width: 1, height: 1 }
        );
    }

    #[test]
    fn ocr_image_picker_accepts_png_and_jpeg_extensions_case_insensitively() {
        use std::path::Path;
        for path in ["sample.png", "sample.PNG", "sample.jpg", "sample.JPEG"] {
            assert!(is_supported_ocr_image_path(Path::new(path)));
        }
        for path in ["sample.webp", "sample.gif", "sample", "sample.png.exe"] {
            assert!(!is_supported_ocr_image_path(Path::new(path)));
        }
    }
}
