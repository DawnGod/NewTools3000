#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Search,
    Clipboard,
    Capture,
    Ocr,
    WindowManager,
    Input,
    TextExpander,
    FileLocksmith,
    QuickLook,
    Settings,
}

#[derive(Debug, Clone, Copy)]
pub struct ModuleInfo {
    pub page: Page,
    pub icon: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub status: ModuleStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleStatus {
    Available,
    Partial,
    EnginePending,
    NeedsWindowsBackend,
}

pub const MODULES: &[ModuleInfo] = &[
    ModuleInfo { page: Page::Search, icon: "⌕", title: "极速搜索", subtitle: "文件与文件夹模糊搜索", status: ModuleStatus::Available },
    ModuleInfo { page: Page::Clipboard, icon: "▤", title: "剪贴板历史", subtitle: "本地文本历史、固定与快速复制", status: ModuleStatus::Partial },
    ModuleInfo { page: Page::Capture, icon: "▣", title: "截图与录屏", subtitle: "区域捕获、标注、录制与工作室", status: ModuleStatus::NeedsWindowsBackend },
    ModuleInfo { page: Page::Ocr, icon: "文", title: "OCR 与翻译", subtitle: "离线识别、文本提取与原位翻译", status: ModuleStatus::EnginePending },
    ModuleInfo { page: Page::WindowManager, icon: "▦", title: "窗口管理", subtitle: "分区布局、工作区与窗口切换", status: ModuleStatus::NeedsWindowsBackend },
    ModuleInfo { page: Page::Input, icon: "⌨", title: "输入增强", subtitle: "键盘映射、鼠标手势与快捷键", status: ModuleStatus::NeedsWindowsBackend },
    ModuleInfo { page: Page::TextExpander, icon: "↗", title: "文本扩展", subtitle: "短语、动态宏与输入增强", status: ModuleStatus::NeedsWindowsBackend },
    ModuleInfo { page: Page::FileLocksmith, icon: "⌑", title: "文件解锁", subtitle: "定位占用文件的进程", status: ModuleStatus::NeedsWindowsBackend },
    ModuleInfo { page: Page::QuickLook, icon: "◫", title: "快速预览", subtitle: "文档、图片、媒体与压缩包", status: ModuleStatus::EnginePending },
];

pub fn module_for(page: Page) -> Option<&'static ModuleInfo> {
    MODULES.iter().find(|module| module.page == page)
}
