use std::{
    collections::HashMap,
    ffi::{c_void, OsString},
    os::windows::ffi::OsStringExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, OnceLock, RwLock, Weak,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    adapter::{AdapterCapabilities, AdapterDescriptor, AdapterLifecycle, InputPlatformAdapter, PermissionState},
    resolve_replacements_for_context, InputContext, InputEvent, InputSession, RuleSet,
};
use uiautomation::{
    events::{UIEventHandler, UIEventType},
    patterns::{
        UITextEditPattern, UITextPattern, UIValuePattern,
    },
    types::{ControlType, TextPatternRangeEndpoint, TextUnit, TreeScope},
    UIAutomation, UIElement,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
    System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::Accessibility::{
        SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK,
    },
    UI::WindowsAndMessaging::{CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowLongPtrW, PeekMessageW, RegisterClassW, SetWindowLongPtrW, TranslateMessage, UnregisterClassW, CREATESTRUCTW, MSG, PM_NOREMOVE, PM_REMOVE, WNDCLASSW, WM_HOTKEY},
    UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, MOD_NOREPEAT},
};

const DEVICE_NOTIFY_CALLBACK: u32 = 0x0000_0002;
const PBT_APMSUSPEND: u32 = 0x0004;
const PBT_APMRESUMESUSPEND: u32 = 0x0007;
const PBT_APMRESUMEAUTOMATIC: u32 = 0x0012;
const PBT_APMRESUMECRITICAL: u32 = 0x0006;
const WM_NCCREATE: u32 = 0x0081;
const WM_NCDESTROY: u32 = 0x0082;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WTS_SESSION_LOGON: usize = 0x0005;
const WTS_SESSION_LOGOFF: usize = 0x0006;
const WTS_SESSION_LOCK: usize = 0x0007;
const WTS_SESSION_UNLOCK: usize = 0x0008;
const WTS_CONSOLE_CONNECT: usize = 0x0001;
const WTS_CONSOLE_DISCONNECT: usize = 0x0002;
const WTS_REMOTE_CONNECT: usize = 0x0003;
const WTS_REMOTE_DISCONNECT: usize = 0x0004;
const WTS_SESSION_REMOTE_CONTROL: usize = 0x0009;
const WTS_SESSION_DESKTOP_READY: usize = 0x000F;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;
const GWLP_USERDATA: i32 = -21;

type DeviceNotifyCallback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> u32;

#[repr(C)]
struct DeviceNotifySubscribeParameters {
    callback: Option<DeviceNotifyCallback>,
    context: *mut c_void,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterSuspendResumeNotification(recipient: *mut c_void, flags: u32) -> *mut c_void;
    fn UnregisterSuspendResumeNotification(handle: *mut c_void) -> i32;
}

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSRegisterSessionNotification(window: HWND, flags: u32) -> i32;
    fn WTSUnRegisterSessionNotification(window: HWND) -> i32;
}

struct SessionWindow {
    hwnd: HWND,
    instance: HINSTANCE,
    class_name: Vec<u16>,
}

unsafe extern "system" fn on_session_window_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
    } else if message == WM_WTSSESSION_CHANGE {
        let context = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if context != 0 {
            let state = unsafe { &*(context as *const SharedState) };
            match wparam {
                WTS_SESSION_LOGON
                | WTS_SESSION_LOGOFF
                | WTS_SESSION_LOCK
                | WTS_SESSION_UNLOCK
                | WTS_CONSOLE_CONNECT
                | WTS_CONSOLE_DISCONNECT
                | WTS_REMOTE_CONNECT
                | WTS_REMOTE_DISCONNECT
                | WTS_SESSION_REMOTE_CONTROL
                | WTS_SESSION_DESKTOP_READY => state.reset(),
                _ => {}
            }
        }
    } else if message == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
    }

    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn create_session_notification_window(state: &Arc<SharedState>) -> Result<SessionWindow, String> {
    let class_name: Vec<u16> = "NewTools3000InputSessionWindow\0".encode_utf16().collect();
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    if instance.is_null() {
        return Err(format!("获取 Windows 模块句柄失败：{}", unsafe { GetLastError() }));
    }

    let class = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(on_session_window_message),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(format!("注册 Windows 会话通知窗口失败：{}", unsafe { GetLastError() }));
    }

    // HWND_MESSAGE is the documented -3 pseudo-parent for message-only windows.
    let message_parent = (-3isize) as HWND;
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            message_parent,
            std::ptr::null_mut(),
            instance,
            Arc::as_ptr(state) as *mut c_void,
        )
    };
    if hwnd.is_null() {
        unsafe { UnregisterClassW(class_name.as_ptr(), instance); }
        return Err(format!("创建 Windows 会话通知窗口失败：{}", unsafe { GetLastError() }));
    }

    if unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } == 0 {
        let error = unsafe { GetLastError() };
        unsafe {
            DestroyWindow(hwnd);
            UnregisterClassW(class_name.as_ptr(), instance);
        }
        return Err(format!("注册 WTS 会话锁定/解锁通知失败：{error}"));
    }

    Ok(SessionWindow { hwnd, instance, class_name })
}

fn destroy_session_notification_window(window: SessionWindow) {
    unsafe {
        WTSUnRegisterSessionNotification(window.hwnd);
        DestroyWindow(window.hwnd);
        UnregisterClassW(window.class_name.as_ptr(), window.instance);
    }
}

unsafe extern "system" fn on_suspend_resume(context: *mut c_void, event_type: u32, _setting: *mut c_void) -> u32 {
    if context.is_null() {
        return 0;
    }
    let state = unsafe { &*(context.cast::<SharedState>()) };
    match event_type {
        PBT_APMSUSPEND | PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMECRITICAL => state.reset(),
        _ => {}
    }
    0
}

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_DESKTOPSWITCH: u32 = 0x0020;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;

#[derive(Clone)]
struct Snapshot {
    text: String,
    caret_utf16: usize,
}

static WIN_EVENT_STATE: OnceLock<Mutex<Option<Weak<SharedState>>>> = OnceLock::new();

unsafe extern "system" fn on_system_win_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _window: HWND,
    _object_id: i32,
    _child_id: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if let Some(slot) = WIN_EVENT_STATE.get() {
        if let Ok(state) = slot.lock() {
            if let Some(state) = state.as_ref().and_then(Weak::upgrade) {
                state.reset();
            }
        }
    }
}

struct SharedState {
    enabled: AtomicBool,
    replacing: AtomicBool,
    rules: RwLock<RuleSet>,
    session: Mutex<InputSession>,
    snapshots: Mutex<HashMap<String, Snapshot>>,
    hotkey_status: RwLock<String>,
}

impl SharedState {
    fn new(rules: RuleSet) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            replacing: AtomicBool::new(false),
            rules: RwLock::new(rules),
            session: Mutex::new(InputSession::new()),
            snapshots: Mutex::new(HashMap::new()),
            hotkey_status: RwLock::new("尚未注册快捷键".to_owned()),
        }
    }

    fn reset(&self) {
        if let Ok(mut session) = self.session.lock() {
            session.reset();
        }
        if let Ok(mut snapshots) = self.snapshots.lock() {
            snapshots.clear();
        }
    }
}

/// Windows UI Automation adapter.
///
/// It only processes TextEdit_TextChanged events from controls that expose all
/// required UIA patterns. Composition text is ignored until the active
/// composition range becomes empty. Password controls and controls without a
/// writable ValuePattern, TextPattern2 caret, or TextEditPattern fail closed.
pub struct SystemInputAdapter {
    state: Arc<SharedState>,
    stop_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
    running: bool,
    status: String,
}

impl SystemInputAdapter {
    pub fn new(rules: RuleSet) -> Self {
        Self {
            state: Arc::new(SharedState::new(rules)),
            stop_tx: None,
            worker: None,
            running: false,
            status: "系统级输入监听已关闭".to_owned(),
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        if self.running {
            return Ok(());
        }
        let state = self.state.clone();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("newtools-windows-input".to_owned())
            .spawn(move || run_listener(state, stop_rx, ready_tx))
            .map_err(|error| format!("无法启动输入监听线程：{error}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok(())) => {
                self.stop_tx = Some(stop_tx);
                self.worker = Some(worker);
                self.running = true;
                self.status = "Windows UI Automation 输入监听已启动；仅处理支持完整文本模式的控件".to_owned();
                Ok(())
            }
            Ok(Err(error)) => {
                let _ = worker.join();
                self.status = error.clone();
                Err(error)
            }
            Err(error) => {
                let _ = stop_tx.send(());
                let _ = worker.join();
                let message = format!("Windows 输入监听初始化超时：{error}");
                self.status = message.clone();
                Err(message)
            }
        }
    }

    pub fn stop(&mut self) {
        self.state.enabled.store(false, Ordering::SeqCst);
        self.state.reset();
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.running = false;
        self.status = "系统级输入监听已关闭".to_owned();
    }

    /// User consent is required on every new process run; the persisted preference
    /// controls whether the app asks to start, but this runtime gate starts closed.
    pub fn set_enabled(&self, enabled: bool) {
        self.state.enabled.store(enabled && self.running, Ordering::SeqCst);
        self.state.reset();
    }

    pub fn update_rules(&self, rules: RuleSet) {
        if let Ok(mut current) = self.state.rules.write() {
            *current = rules;
        }
        self.state.reset();
    }

    pub fn is_running(&self) -> bool { self.running }
    pub fn status(&self) -> &str { &self.status }
    pub fn hotkey_status(&self) -> String {
        self.state.hotkey_status.read().map(|status| status.clone()).unwrap_or_else(|_| "无法读取快捷键状态".to_owned())
    }
}

impl InputPlatformAdapter for SystemInputAdapter {
    type Error = String;

    fn descriptor(&self) -> AdapterDescriptor {
        AdapterDescriptor {
            platform: "windows".to_owned(),
            capabilities: AdapterCapabilities {
                committed_text: true,
                focus_identity: true,
                secure_field_detection: true,
                native_text_replacement: true,
                ime_commit_awareness: true,
                global_hotkeys: true,
            },
            permission: PermissionState::NotRequired,
            lifecycle: if self.running { AdapterLifecycle::Running } else { AdapterLifecycle::Stopped },
        }
    }

    fn start(&mut self) -> Result<(), Self::Error> {
        SystemInputAdapter::start(self)
    }

    fn stop(&mut self) {
        SystemInputAdapter::stop(self);
    }
}

impl Drop for SystemInputAdapter {
    fn drop(&mut self) { self.stop(); }
}

fn run_listener(
    state: Arc<SharedState>,
    stop_rx: Receiver<()>,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
) {
    let automation = match UIAutomation::new() {
        Ok(value) => value,
        Err(error) => {
            let _ = ready_tx.send(Err(format!("初始化 Windows UI Automation 失败：{error}")));
            return;
        }
    };
    let root = match automation.get_root_element() {
        Ok(value) => value,
        Err(error) => {
            let _ = ready_tx.send(Err(format!("无法访问 Windows 桌面自动化树：{error}")));
            return;
        }
    };

    let global_state = WIN_EVENT_STATE.get_or_init(|| Mutex::new(None));
    if let Ok(mut slot) = global_state.lock() {
        *slot = Some(Arc::downgrade(&state));
    }
    let foreground_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            std::ptr::null_mut(),
            Some(on_system_win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    let desktop_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_DESKTOPSWITCH,
            EVENT_SYSTEM_DESKTOPSWITCH,
            std::ptr::null_mut(),
            Some(on_system_win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if foreground_hook.is_null() || desktop_hook.is_null() {
        if !foreground_hook.is_null() { unsafe { UnhookWinEvent(foreground_hook); } }
        if !desktop_hook.is_null() { unsafe { UnhookWinEvent(desktop_hook); } }
        if let Ok(mut slot) = global_state.lock() { *slot = None; }
        let _ = ready_tx.send(Err("注册 Windows 前台/桌面切换事件失败".to_owned()));
        return;
    }

    let callback_state = state.clone();
    let callback: Box<uiautomation::events::CustomEventHandlerFn> =
        Box::new(move |sender, event_type| {
            if event_type != UIEventType::TextEdit_TextChanged
                || !callback_state.enabled.load(Ordering::SeqCst)
                || callback_state.replacing.load(Ordering::SeqCst)
            {
                return Ok(());
            }
            process_text_edit_event(sender, &callback_state);
            Ok(())
        });
    let handler = UIEventHandler::from(callback);

    if let Err(error) = automation.add_automation_event_handler(
        UIEventType::TextEdit_TextChanged,
        &root,
        TreeScope::Subtree,
        None,
        &handler,
    ) {
        unsafe {
            UnhookWinEvent(foreground_hook);
            UnhookWinEvent(desktop_hook);
        }
        if let Ok(mut slot) = global_state.lock() {
            *slot = None;
        }
        let _ = ready_tx.send(Err(format!("注册 IME/文本提交事件失败：{error}")));
        return;
    }

    // Register a native suspend/resume callback. Keep an Arc alive for the
    // complete registration lifetime because Windows invokes this callback
    // from an operating-system notification path.
    let power_context = Arc::into_raw(state.clone()) as *mut c_void;
    let mut power_parameters = DeviceNotifySubscribeParameters {
        callback: Some(on_suspend_resume),
        context: power_context,
    };
    let power_handle = unsafe {
        RegisterSuspendResumeNotification(
            (&mut power_parameters as *mut DeviceNotifySubscribeParameters).cast(),
            DEVICE_NOTIFY_CALLBACK,
        )
    };
    if power_handle.is_null() {
        unsafe { drop(Arc::from_raw(power_context.cast::<SharedState>())); }
    }

    let mut message: MSG = unsafe { std::mem::zeroed() };
    // Ensure this thread owns a message queue before creating a message-only
    // window and registering for WTS lock/unlock notifications.
    unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE); }
    let session_window = match create_session_notification_window(&state) {
        Ok(window) => window,
        Err(error) => {
            let _ = automation.remove_automation_event_handler(
                UIEventType::TextEdit_TextChanged,
                &root,
                &handler,
            );
            if !power_handle.is_null() {
                unsafe {
                    UnregisterSuspendResumeNotification(power_handle);
                    drop(Arc::from_raw(power_context.cast::<SharedState>()));
                }
            }
            unsafe {
                UnhookWinEvent(foreground_hook);
                UnhookWinEvent(desktop_hook);
            }
            if let Ok(mut slot) = global_state.lock() {
                *slot = None;
            }
            let _ = ready_tx.send(Err(error));
            return;
        }
    };
    let _ = ready_tx.send(Ok(()));
    // Force creation of this worker thread's message queue before registering thread-scoped hotkeys.
    unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE); }
    let mut registered_hotkeys: HashMap<i32, String> = HashMap::new();
    let mut last_hotkey_sync = Instant::now() - Duration::from_secs(1);
    loop {
        if last_hotkey_sync.elapsed() >= Duration::from_millis(500) {
            sync_registered_hotkeys(&state, &mut registered_hotkeys);
            last_hotkey_sync = Instant::now();
        }
        while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if message.message == WM_HOTKEY {
                let hotkey_id = message.wParam as i32;
                if let Some(chord) = registered_hotkeys.get(&hotkey_id) {
                    process_hotkey_chord(&automation, &state, chord);
                }
            } else {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
        match stop_rx.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(15)),
        }
    }
    for id in registered_hotkeys.keys() {
        unsafe { UnregisterHotKey(std::ptr::null_mut(), *id); }
    }
    destroy_session_notification_window(session_window);
    if !power_handle.is_null() {
        unsafe {
            UnregisterSuspendResumeNotification(power_handle);
            drop(Arc::from_raw(power_context.cast::<SharedState>()));
        }
    }
    state.enabled.store(false, Ordering::SeqCst);
    let _ = automation.remove_automation_event_handler(
        UIEventType::TextEdit_TextChanged,
        &root,
        &handler,
    );
    unsafe {
        UnhookWinEvent(foreground_hook);
        UnhookWinEvent(desktop_hook);
    }
    if let Ok(mut slot) = global_state.lock() {
        *slot = None;
    }
}

fn sync_registered_hotkeys(state: &Arc<SharedState>, registered: &mut HashMap<i32, String>) {
    let mut desired: HashMap<i32, (String, u32, u32)> = HashMap::new();
    if state.enabled.load(Ordering::SeqCst) {
        if let Ok(rules) = state.rules.read() {
            let mut next_id = 0x4000i32;
            let mut seen_chords = HashMap::new();
            for rule in rules.rules.iter().filter(|rule| rule.enabled && rule.mode == crate::TriggerMode::Hotkey) {
                let Some(chord) = rule.hotkey.as_deref().and_then(crate::parse_hotkey) else { continue; };
                let Some(vk) = virtual_key_code(&chord.key) else { continue; };
                let mut modifiers = MOD_NOREPEAT;
                if chord.modifiers & 1 != 0 { modifiers |= MOD_CONTROL; }
                if chord.modifiers & 2 != 0 { modifiers |= MOD_ALT; }
                if chord.modifiers & 4 != 0 { modifiers |= MOD_SHIFT; }
                if chord.modifiers & 8 != 0 { modifiers |= MOD_WIN; }
                let identity = format!("{}:{}", chord.modifiers, chord.key);
                if seen_chords.insert(identity.clone(), ()).is_some() { continue; }
                desired.insert(next_id, (identity, modifiers, vk));
                next_id += 1;
            }
        }
    }
    let unchanged = desired.len() == registered.len()
        && desired.iter().all(|(id, (chord, _, _))| {
            registered.get(id).is_some_and(|current| current == chord)
        });
    if unchanged { return; }

    for id in registered.keys() {
        unsafe { UnregisterHotKey(std::ptr::null_mut(), *id); }
    }
    registered.clear();
    let mut errors = Vec::new();
    for (id, (chord, modifiers, vk)) in desired {
        if unsafe { RegisterHotKey(std::ptr::null_mut(), id, modifiers, vk) } == 0 {
            errors.push(format!("{chord} 注册失败，可能被系统或其他程序占用"));
        }
        // Track attempted bindings too, so one unavailable chord does not force
        // every other registered shortcut to be torn down and recreated each tick.
        registered.insert(id, chord);
    }
    if let Ok(mut status) = state.hotkey_status.write() {
        *status = if errors.is_empty() {
            if registered.is_empty() { "没有启用的快捷键规则".to_owned() }
            else { format!("已注册 {} 个全局快捷键组合", registered.len()) }
        } else {
            errors.join("；")
        };
    }
}

fn virtual_key_code(key: &str) -> Option<u32> {
    match key {
        "SPACE" => Some(0x20),
        "TAB" => Some(0x09),
        "ENTER" => Some(0x0D),
        "ESCAPE" => Some(0x1B),
        _ if key.len() == 1 => {
            let byte = key.as_bytes()[0];
            byte.is_ascii_alphanumeric().then_some(byte as u32)
        }
        _ => key.strip_prefix('F')
            .and_then(|number| number.parse::<u32>().ok())
            .filter(|number| (1..=24).contains(number))
            .map(|number| 0x70 + number - 1),
    }
}

fn process_hotkey_chord(automation: &UIAutomation, state: &Arc<SharedState>, chord_identity: &str) {
    if !state.enabled.load(Ordering::SeqCst) || state.replacing.swap(true, Ordering::SeqCst) {
        return;
    }
    let result = (|| -> Option<()> {
        if is_remote_session() { return None; }
        let element = automation.get_focused_element().ok()?;
        if !element.has_keyboard_focus().ok()? || element.is_password().unwrap_or(true)
            || element.get_control_type().ok()? != ControlType::Edit
        { return None; }
        let pid = element.get_process_id().ok()?;
        let application_id = process_application_id(pid)?;
        if is_blocked_application(&application_id) { return None; }
        let rules = state.rules.read().ok()?;
        let rule = rules.rules.iter().find(|rule| {
            if !rule.enabled || rule.mode != crate::TriggerMode::Hotkey
                || rule.hotkey.as_deref().and_then(crate::parse_hotkey).is_none()
                || (!rule.applications.is_empty() && !rule.applications.iter().any(|app| app.eq_ignore_ascii_case(&application_id)))
                || rule.excluded_applications.iter().any(|app| app.eq_ignore_ascii_case(&application_id))
            {
                return false;
            }
            rule.hotkey.as_deref().and_then(crate::parse_hotkey)
                .is_some_and(|parsed| format!("{}:{}", parsed.modifiers, parsed.key) == chord_identity)
        })?;
        let replacement = rule.replacement.clone();
        drop(rules);
        let composition = element.get_pattern::<UITextEditPattern>().ok()?;
        if composition.get_active_composition()
            .and_then(|range| range.get_text(4096))
            .map(|text| !text.is_empty())
            .unwrap_or(true)
        {
            return None;
        }
        let text = element.get_pattern::<UITextPattern>().ok()?;
        let value = element.get_pattern::<UIValuePattern>().ok()?;
        if value.is_readonly().unwrap_or(true) { return None; }
        let (active, caret) = text.get_caret_range().ok()?;
        if !active { return None; }
        let selections = text.get_selection().ok()?;
        if selections.iter().any(|range| range.get_text(-1).map(|text| !text.is_empty()).unwrap_or(true)) {
            return None;
        }
        let document_range = text.get_document_range().ok()?;
        let document = document_range.get_text(65_537).ok()?;
        if document.len() > 65_536 || value.get_value().ok()? != document { return None; }
        let prefix = document_range.clone();
        prefix.move_endpoint_by_range(TextPatternRangeEndpoint::End, &caret, TextPatternRangeEndpoint::Start).ok()?;
        let cursor_utf16 = prefix.get_text(-1).ok()?.encode_utf16().count();
        let (updated, new_caret_utf16) = insert_text_at_utf16(&document, cursor_utf16, &replacement)?;
        if !automation.compare_elements(&element, &automation.get_focused_element().ok()?).ok()? {
            return None;
        }
        value.set_value(&updated).ok()?;
        if !restore_caret(&text, &updated, new_caret_utf16) {
            return None;
        }
        if let Ok(mut snapshots) = state.snapshots.lock() { snapshots.clear(); }
        if let Ok(mut session) = state.session.lock() { session.reset(); }
        Some(())
    })();
    if result.is_none() { state.reset(); }
    state.replacing.store(false, Ordering::SeqCst);
}

fn process_text_edit_event(sender: &UIElement, state: &Arc<SharedState>) {
    // Every uncertain UIA property is treated as unsafe.
    if is_remote_session()
        || !sender.has_keyboard_focus().unwrap_or(false)
        || sender.is_password().unwrap_or(true)
        || sender.get_control_type().ok() != Some(ControlType::Edit)
    {
        state.reset();
        return;
    }

    let automation = match UIAutomation::new() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    let focused = match automation.get_focused_element() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    if !automation.compare_elements(sender, &focused).unwrap_or(false) {
        state.reset();
        return;
    }

    let text_edit = match sender.get_pattern::<UITextEditPattern>() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    // Do not observe intermediate IME composition updates.
    if text_edit.get_active_composition()
        .and_then(|range| range.get_text(4096))
        .map(|text| !text.is_empty())
        .unwrap_or(true)
    {
        if let Ok(mut session) = state.session.lock() { session.reset(); }
        return;
    }

    let text = match sender.get_pattern::<UITextPattern>() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    let value = match sender.get_pattern::<UIValuePattern>() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    if value.is_readonly().unwrap_or(true) {
        state.reset();
        return;
    }

    let (caret_active, caret_range) = match text.get_caret_range() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    if !caret_active {
        state.reset();
        return;
    }
    let selection = match text.get_selection() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    if selection.iter().any(|range| range.get_text(-1).map(|text| !text.is_empty()).unwrap_or(true)) {
        state.reset();
        return;
    }
    let document_range = match text.get_document_range() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    let document = match document_range.get_text(65_537) {
        Ok(value) if value.len() <= 65_536 => value,
        _ => { state.reset(); return; }
    };
    if value.get_value().map(|value| value != document).unwrap_or(true) {
        state.reset();
        return;
    }
    let prefix_range = document_range.clone();
    if prefix_range.move_endpoint_by_range(
        TextPatternRangeEndpoint::End,
        &caret_range,
        TextPatternRangeEndpoint::Start,
    ).is_err() {
        state.reset();
        return;
    }
    let prefix = match prefix_range.get_text(-1) {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    let caret_utf16 = prefix.encode_utf16().count();

    let pid = match sender.get_process_id() {
        Ok(value) => value,
        Err(_) => { state.reset(); return; }
    };
    let Some(application_id) = process_application_id(pid) else {
        state.reset();
        return;
    };
    if is_blocked_application(&application_id) {
        state.reset();
        return;
    }
    let runtime_id = match sender.get_runtime_id() {
        Ok(value) if !value.is_empty() => value,
        _ => { state.reset(); return; }
    };
    let automation_id = sender.get_automation_id().unwrap_or_default();
    let control_id = format!("{pid}:{}:{automation_id}", runtime_id.iter().map(i32::to_string).collect::<Vec<_>>().join("."));
    let context = InputContext {
        application_id: Some(application_id),
        control_id: Some(control_id.clone()),
        is_secure: false,
        is_supported: true,
    };

    let previous = {
        let Ok(mut snapshots) = state.snapshots.lock() else { return; };
        let previous = snapshots.get(&control_id).cloned();
        snapshots.insert(control_id.clone(), Snapshot { text: document.clone(), caret_utf16 });
        previous
    };
    let Some(previous) = previous else { return; };
    let Some(inserted) = inserted_text_at_caret(
        &previous.text,
        previous.caret_utf16,
        &document,
        caret_utf16,
    ) else {
        if let Ok(mut session) = state.session.lock() {
            session.handle_event_with_context(InputEvent::FocusChanged, &RuleSet::default(), &context);
        }
        return;
    };

    let rules = match state.rules.read() {
        Ok(rules) => rules.clone(),
        Err(_) => return,
    };
    let replacements = {
        let Ok(mut session) = state.session.lock() else { return; };
        session.committed_text_with_context(&inserted, &rules, &context)
    };
    if replacements.is_empty() { return; }
    let Some(resolved) = resolve_replacements_for_context(&inserted, &replacements, &context) else {
        if let Ok(mut session) = state.session.lock() {
            session.handle_event_with_context(InputEvent::ReplacementFailed, &rules, &context);
        }
        return;
    };

    let event_start_utf16 = previous.caret_utf16;
    let mut updated_document = document.clone();
    let mut caret_adjustment: isize = 0;
    for replacement in &resolved {
        let absolute_start = event_start_utf16.checked_add(replacement.range_utf16.start);
        let absolute_end = event_start_utf16.checked_add(replacement.range_utf16.end);
        let (Some(absolute_start), Some(absolute_end)) = (absolute_start, absolute_end) else {
            reset_after_replacement_failure(state, &control_id, &rules, &context);
            return;
        };
        let Some(start_byte) = utf16_offset_to_byte(&updated_document, absolute_start) else {
            reset_after_replacement_failure(state, &control_id, &rules, &context);
            return;
        };
        let Some(end_byte) = utf16_offset_to_byte(&updated_document, absolute_end) else {
            reset_after_replacement_failure(state, &control_id, &rules, &context);
            return;
        };
        if start_byte > end_byte {
            reset_after_replacement_failure(state, &control_id, &rules, &context);
            return;
        }
        updated_document.replace_range(start_byte..end_byte, &replacement.insert_text);
        caret_adjustment += replacement.insert_text.encode_utf16().count() as isize
            - replacement.range_utf16.len() as isize;
    }

    if updated_document.len() > 65_536 {
        reset_after_replacement_failure(state, &control_id, &rules, &context);
        return;
    }
    let focused_now = automation.get_focused_element();
    let focus_matches = focused_now
        .map(|focused| automation.compare_elements(sender, &focused).unwrap_or(false))
        .unwrap_or(false);
    if !sender.has_keyboard_focus().unwrap_or(false) || !focus_matches {
        reset_after_replacement_failure(state, &control_id, &rules, &context);
        return;
    }
    let new_caret_utf16 = (caret_utf16 as isize + caret_adjustment).max(0) as usize;
    state.replacing.store(true, Ordering::SeqCst);
    let write_result = value.set_value(&updated_document).is_ok()
        && restore_caret(&text, &updated_document, new_caret_utf16);
    state.replacing.store(false, Ordering::SeqCst);
    if !write_result {
        reset_after_replacement_failure(state, &control_id, &rules, &context);
        return;
    }
    let Some(caret_byte) = utf16_offset_to_byte(&updated_document, new_caret_utf16) else {
        reset_after_replacement_failure(state, &control_id, &rules, &context);
        return;
    };
    if let Ok(mut snapshots) = state.snapshots.lock() {
        snapshots.insert(control_id, Snapshot {
            text: updated_document.clone(),
            caret_utf16: updated_document[..caret_byte].encode_utf16().count(),
        });
    }
}

fn reset_after_replacement_failure(
    state: &SharedState,
    control_id: &str,
    rules: &RuleSet,
    context: &InputContext,
) {
    if let Ok(mut session) = state.session.lock() {
        session.handle_event_with_context(InputEvent::ReplacementFailed, rules, context);
    }
    if let Ok(mut snapshots) = state.snapshots.lock() {
        snapshots.remove(control_id);
    }
}

fn restore_caret(
    text_pattern: &UITextPattern,
    updated_document: &str,
    caret_utf16: usize,
) -> bool {
    let Some(caret_byte) = utf16_offset_to_byte(updated_document, caret_utf16) else {
        return false;
    };
    let character_offset = updated_document[..caret_byte].chars().count() as i32;
    let total_characters = updated_document.chars().count() as i32;
    let remaining = total_characters.saturating_sub(character_offset);
    let Ok(caret) = text_pattern.get_document_range() else { return false; };
    if caret.move_endpoint_by_unit(TextPatternRangeEndpoint::End, TextUnit::Character, -remaining).is_err() {
        return false;
    }
    let collapsed = caret.clone();
    if caret.move_endpoint_by_range(
        TextPatternRangeEndpoint::Start,
        &collapsed,
        TextPatternRangeEndpoint::End,
    ).is_err() {
        return false;
    }
    caret.select().is_ok()
}

fn is_blocked_application(application_id: &str) -> bool {
    matches!(
        application_id,
        "cmd.exe"
            | "conhost.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "windowsterminal.exe"
            | "wt.exe"
            | "mstsc.exe"
            | "quickassist.exe"
            | "vmconnect.exe"
            | "openconsole.exe"
            | "bash.exe"
            | "wsl.exe"
            | "mintty.exe"
            | "putty.exe"
            | "ubuntu.exe"
            | "debian.exe"
            | "powershell_ise.exe"
    )
}

fn is_remote_session() -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
        windows_sys::Win32::UI::WindowsAndMessaging::SM_REMOTESESSION,
    ) != 0 }
}

fn process_application_id(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() { return None; }
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let success = unsafe {
        QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length)
    };
    unsafe { CloseHandle(process); }
    if success == 0 || length == 0 { return None; }
    let path = OsString::from_wide(&buffer[..length as usize]);
    Path::new(&path).file_name()?.to_str().map(str::to_ascii_lowercase)
}

fn insert_text_at_utf16(text: &str, offset: usize, insertion: &str) -> Option<(String, usize)> {
    let byte = utf16_offset_to_byte(text, offset)?;
    let mut updated = text.to_owned();
    updated.insert_str(byte, insertion);
    Some((updated, offset + insertion.encode_utf16().count()))
}

fn utf16_offset_to_byte(text: &str, offset: usize) -> Option<usize> {
    if offset == 0 { return Some(0); }
    let mut units = 0usize;
    for (byte, character) in text.char_indices() {
        if units == offset { return Some(byte); }
        units += character.len_utf16();
        if units > offset { return None; }
    }
    (units == offset).then_some(text.len())
}

fn inserted_text_at_caret(
    old_text: &str,
    old_caret_utf16: usize,
    new_text: &str,
    new_caret_utf16: usize,
) -> Option<String> {
    let old_caret = utf16_offset_to_byte(old_text, old_caret_utf16)?;
    let new_caret = utf16_offset_to_byte(new_text, new_caret_utf16)?;
    let old_prefix = &old_text[..old_caret];
    let old_suffix = &old_text[old_caret..];
    let new_prefix = &new_text[..new_caret];
    let new_suffix = &new_text[new_caret..];
    if !new_prefix.starts_with(old_prefix) || old_suffix != new_suffix {
        return None;
    }
    let inserted = &new_prefix[old_prefix.len()..];
    (!inserted.is_empty()).then(|| inserted.to_owned())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_insert_detection_requires_pure_insertion_at_old_caret() {
        assert_eq!(
            inserted_text_at_caret("hello", 5, "hello world", 11).as_deref(),
            Some(" world")
        );
        assert_eq!(
            inserted_text_at_caret("abXYcd", 2, "abZZXYcd", 4).as_deref(),
            Some("ZZ")
        );
        assert!(inserted_text_at_caret("hello", 5, "hell", 4).is_none());
        assert!(inserted_text_at_caret("hello", 5, "hello!", 6).is_some());
        assert!(inserted_text_at_caret("😀", 1, "😀x", 3).is_none());
    }
}


#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn terminal_and_remote_desktop_processes_are_excluded() {
        for name in ["cmd.exe", "powershell.exe", "pwsh.exe", "windowsterminal.exe", "mstsc.exe"] {
            assert!(is_blocked_application(name));
        }
        assert!(!is_blocked_application("notepad.exe"));
    }

    #[test]
    fn hotkey_insertion_preserves_unicode_and_rejects_surrogate_splits() {
        assert_eq!(insert_text_at_utf16("A😀B", 3, "X"), Some(("A😀XB".to_owned(), 4)));
        assert_eq!(insert_text_at_utf16("A😀B", 2, "X"), None);
        assert_eq!(insert_text_at_utf16("A😀B", 99, "X"), None);
    }

    #[test]
    fn function_key_mapping_covers_all_supported_function_keys() {
        assert_eq!(virtual_key_code("F1"), Some(0x70));
        assert_eq!(virtual_key_code("F12"), Some(0x7B));
        assert_eq!(virtual_key_code("F13"), Some(0x7C));
        assert_eq!(virtual_key_code("F24"), Some(0x87));
        assert_eq!(virtual_key_code("F25"), None);
    }

    #[test]
    fn utf16_offsets_reject_surrogate_splits() {
        assert_eq!(utf16_offset_to_byte("A😀B", 1), Some(1));
        assert_eq!(utf16_offset_to_byte("A😀B", 2), None);
        assert_eq!(utf16_offset_to_byte("A😀B", 3), Some(5));
    }
}
