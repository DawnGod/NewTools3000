//! macOS Accessibility + native global-hotkey adapter.
//!
//! The hotkey manager is created and owned on the calling (UI/event-loop)
//! thread, as required by the macOS global-hotkey backend. Accessibility work
//! runs on a worker. This adapter supports explicit template insertion only;
//! automatic abbreviation expansion remains disabled until a reliable native
//! IME marked-text/composition signal is available.

use std::{
    cell::RefCell,
    collections::HashSet,
    marker::PhantomData,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, RwLock,
    },
    thread::{self, JoinHandle, ThreadId},
    time::Duration,
};

use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers},
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
};
use xa11y::{App, AppExt, Element, Role};

use crate::{
    adapter::{
        AdapterCapabilities, AdapterDescriptor, AdapterLifecycle, InputPlatformAdapter,
        PermissionState,
    },
    parse_hotkey, RuleSet, TriggerMode,
};

const MAX_TREE_NODES: usize = 10_000;
const MAX_TREE_DEPTH: usize = 24;

thread_local! {
    /// macOS requires this manager to be created and used on the main event-loop thread.
    static HOTKEY_MANAGER: RefCell<Option<(GlobalHotKeyManager, Vec<HotKey>)>> =
        const { RefCell::new(None) };
}

struct SharedState {
    enabled: AtomicBool,
    rules: RwLock<RuleSet>,
    hotkey_status: RwLock<String>,
}

impl SharedState {
    fn new(rules: RuleSet) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            rules: RwLock::new(rules),
            hotkey_status: RwLock::new("尚未注册快捷键".to_owned()),
        }
    }
}

/// macOS adapter. Requires the application's Accessibility permission.
/// Global hotkeys are registered on the caller's UI thread; focused-control
/// inspection and text insertion run on a worker thread.
pub struct SystemInputAdapter {
    state: Arc<SharedState>,
    stop_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
    running: bool,
    owner_thread: Option<ThreadId>,
    status: String,
    _main_thread_only: PhantomData<Rc<()>>,
}

impl SystemInputAdapter {
    pub fn new(rules: RuleSet) -> Self {
        Self {
            state: Arc::new(SharedState::new(rules)),
            stop_tx: None,
            worker: None,
            running: false,
            owner_thread: None,
            status: "macOS 输入增强尚未启动".to_owned(),
            _main_thread_only: PhantomData,
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        if self.running {
            return Ok(());
        }

        // App::list performs a real Accessibility API access and surfaces
        // permission errors before we claim the adapter is available.
        App::list().map_err(|error| {
            format!(
                "无法访问 macOS 辅助功能 API：{error}。请在“系统设置 → 隐私与安全性 → 辅助功能”中允许本应用。"
            )
        })?;

        let manager = GlobalHotKeyManager::new().map_err(|error| {
            format!(
                "无法在当前线程初始化 macOS 全局快捷键：{error}。请从 GPUI 主事件循环启动输入增强。"
            )
        })?;
        let owner_thread = thread::current().id();
        HOTKEY_MANAGER.with(|slot| {
            *slot.borrow_mut() = Some((manager, Vec::new()));
        });

        let state = self.state.clone();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let events = GlobalHotKeyEvent::receiver().clone();
        let worker = match thread::Builder::new()
            .name("newtools-macos-input".to_owned())
            .spawn(move || run_listener(state, stop_rx, events, ready_tx))
        {
            Ok(worker) => worker,
            Err(error) => {
                HOTKEY_MANAGER.with(|slot| {
                    slot.borrow_mut().take();
                });
                let message = format!("无法启动 macOS 输入监听线程：{error}");
                self.status = message.clone();
                return Err(message);
            }
        };

        match ready_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok(())) => {
                self.stop_tx = Some(stop_tx);
                self.worker = Some(worker);
                self.owner_thread = Some(owner_thread);
                self.running = true;
                self.status =
                    "macOS 辅助功能已连接；全局快捷键可用，自动缩写展开因 IME 组合态接口缺失而关闭"
                        .to_owned();
                Ok(())
            }
            Ok(Err(error)) => {
                let _ = worker.join();
                HOTKEY_MANAGER.with(|slot| {
                    slot.borrow_mut().take();
                });
                self.status = error.clone();
                Err(error)
            }
            Err(error) => {
                let _ = stop_tx.send(());
                let _ = worker.join();
                HOTKEY_MANAGER.with(|slot| {
                    slot.borrow_mut().take();
                });
                let message = format!("macOS 输入监听初始化超时：{error}");
                self.status = message.clone();
                Err(message)
            }
        }
    }

    pub fn stop(&mut self) {
        self.state.enabled.store(false, Ordering::SeqCst);
        self.sync_hotkeys();
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }

        if self.owner_thread == Some(thread::current().id()) {
            HOTKEY_MANAGER.with(|slot| {
                slot.borrow_mut().take();
            });
        } else if self.owner_thread.is_some() {
            self.status = "macOS 快捷键管理器需要在创建它的主事件循环线程释放".to_owned();
        }

        self.owner_thread = None;
        self.running = false;
        self.status = "macOS 输入增强已关闭".to_owned();
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.state
            .enabled
            .store(enabled && self.running, Ordering::SeqCst);
        self.sync_hotkeys();
    }

    pub fn update_rules(&self, rules: RuleSet) {
        if let Ok(mut current) = self.state.rules.write() {
            *current = rules;
        }
        self.sync_hotkeys();
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn hotkey_status(&self) -> String {
        self.state
            .hotkey_status
            .read()
            .map(|status| status.clone())
            .unwrap_or_else(|_| "无法读取快捷键状态".to_owned())
    }

    fn sync_hotkeys(&self) {
        if self.owner_thread != Some(thread::current().id()) {
            if let Ok(mut status) = self.state.hotkey_status.write() {
                *status = "macOS 全局快捷键必须由创建适配器的 GPUI 主线程管理".to_owned();
            }
            return;
        }

        let enabled = self.state.enabled.load(Ordering::SeqCst);
        let rules = self.state.rules.read().map(|rules| rules.clone());
        let Ok(rules) = rules else {
            return;
        };

        HOTKEY_MANAGER.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some((manager, registered)) = slot.as_mut() else {
                return;
            };

            if !registered.is_empty() {
                let _ = manager.unregister_all(registered);
                registered.clear();
            }

            if enabled {
                let mut seen = HashSet::new();
                let mut failures = Vec::new();
                for rule in rules
                    .rules
                    .iter()
                    .filter(|rule| rule.enabled && rule.mode == TriggerMode::Hotkey)
                {
                    let Some(parsed) = rule.hotkey.as_deref().and_then(parse_hotkey) else {
                        continue;
                    };
                    let identity = format!("{}:{}", parsed.modifiers, parsed.key);
                    if !seen.insert(identity.clone()) {
                        continue;
                    }
                    let Some(hotkey) = to_native_hotkey(&parsed.key, parsed.modifiers) else {
                        failures.push(format!("{identity} 不受 macOS 快捷键后端支持"));
                        continue;
                    };
                    match manager.register(hotkey) {
                        Ok(()) => registered.push(hotkey),
                        Err(error) => failures.push(format!("{identity} 注册失败：{error}")),
                    }
                }

                if let Ok(mut status) = self.state.hotkey_status.write() {
                    *status = if failures.is_empty() {
                        if registered.is_empty() {
                            "没有启用的快捷键规则".to_owned()
                        } else {
                            format!("已注册 {} 个 macOS 全局快捷键", registered.len())
                        }
                    } else {
                        failures.join("；")
                    };
                }
            } else if let Ok(mut status) = self.state.hotkey_status.write() {
                *status = "快捷键已停用".to_owned();
            }
        });
    }
}

impl InputPlatformAdapter for SystemInputAdapter {
    type Error = String;

    fn descriptor(&self) -> AdapterDescriptor {
        AdapterDescriptor {
            platform: "macos".to_owned(),
            capabilities: AdapterCapabilities {
                committed_text: false,
                focus_identity: true,
                secure_field_detection: true,
                native_text_replacement: true,
                ime_commit_awareness: false,
                global_hotkeys: true,
            },
            permission: if self.running {
                PermissionState::Granted
            } else {
                PermissionState::Unknown
            },
            lifecycle: if self.running {
                AdapterLifecycle::Running
            } else {
                AdapterLifecycle::Stopped
            },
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
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_listener(
    state: Arc<SharedState>,
    stop_rx: Receiver<()>,
    events: global_hotkey::GlobalHotKeyEventReceiver,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
) {
    let _ = ready_tx.send(Ok(()));
    loop {
        while let Ok(event) = events.try_recv() {
            if event.state == HotKeyState::Pressed
                && state.enabled.load(Ordering::SeqCst)
            {
                insert_for_hotkey(&state, event.id);
            }
        }

        match stop_rx.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(12)),
        }
    }
    state.enabled.store(false, Ordering::SeqCst);
}

fn to_native_hotkey(key: &str, modifiers: u8) -> Option<HotKey> {
    let mut native_modifiers = Modifiers::empty();
    if modifiers & 1 != 0 {
        native_modifiers |= Modifiers::CONTROL;
    }
    if modifiers & 2 != 0 {
        native_modifiers |= Modifiers::ALT;
    }
    if modifiers & 4 != 0 {
        native_modifiers |= Modifiers::SHIFT;
    }
    if modifiers & 8 != 0 {
        native_modifiers |= Modifiers::META;
    }

    let code_name = match key {
        "SPACE" => "Space".to_owned(),
        "TAB" => "Tab".to_owned(),
        "ENTER" => "Enter".to_owned(),
        "ESCAPE" => "Escape".to_owned(),
        _ if key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic() => {
            format!("Key{key}")
        }
        _ if key.len() == 1 && key.as_bytes()[0].is_ascii_digit() => {
            format!("Digit{key}")
        }
        _ => key.to_owned(),
    };
    let code = code_name.parse::<Code>().ok()?;
    Some(HotKey::new(Some(native_modifiers), code))
}

fn insert_for_hotkey(state: &Arc<SharedState>, hotkey_id: u32) {
    let rules = match state.rules.read() {
        Ok(rules) => rules.clone(),
        Err(_) => return,
    };
    let Ok(app) = App::foreground(Duration::ZERO) else {
        return;
    };
    let application_id = app.name.clone();
    if is_blocked_application(&application_id) {
        return;
    }
    let Some(element) = focused_editable_element(&app) else {
        return;
    };

    let Some(rule) = rules.rules.iter().find(|rule| {
        if !rule.enabled || rule.mode != TriggerMode::Hotkey {
            return false;
        }
        let Some(parsed) = rule.hotkey.as_deref().and_then(parse_hotkey) else {
            return false;
        };
        let Some(hotkey) = to_native_hotkey(&parsed.key, parsed.modifiers) else {
            return false;
        };
        if hotkey.id() != hotkey_id {
            return false;
        }
        let allowed = rule.applications.is_empty()
            || rule
                .applications
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&application_id));
        allowed
            && !rule
                .excluded_applications
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&application_id))
    }) else {
        return;
    };

    // Re-resolve foreground and focused control immediately before insertion.
    // This closes the race where focus moves after the first accessibility read.
    let Ok(current_app) = App::foreground(Duration::ZERO) else {
        return;
    };
    if current_app.pid != app.pid || current_app.name != application_id {
        return;
    }
    let Some(current_element) = focused_editable_element(&current_app) else {
        return;
    };
    if !current_element.same_as(&element).is_ok_and(|same| same) {
        return;
    }

    // Never replace a selection or write into a password/non-editable control.
    let text = current_element.text();
    if text.caret().ok().flatten().is_none()
        || !text.selections().is_ok_and(|ranges| ranges.is_empty())
    {
        return;
    }
    if current_element.type_text(&rule.replacement).is_ok() {
        if let Ok(mut status) = state.hotkey_status.write() {
            *status = format!("已插入模板：{}", rule.name);
        }
    }
}

fn focused_editable_element(app: &App) -> Option<Element> {
    let app_pid = app.pid?;
    let mut stack = Vec::new();
    let roots = app.children().ok()?;
    stack.extend(roots.into_iter().map(|element| (element, 0usize)));
    let mut visited = HashSet::new();

    while let Some((element, depth)) = stack.pop() {
        if visited.len() >= MAX_TREE_NODES || !visited.insert(element.handle) {
            break;
        }
        if element.states.focused
            && element.states.editable
            && !element.states.password
            && element.states.enabled
            && matches!(element.role, Role::TextField | Role::TextArea)
            && element.pid == Some(app_pid)
            && element.handle != 0
        {
            return Some(element);
        }
        if depth < MAX_TREE_DEPTH {
            if let Ok(children) = element.children() {
                stack.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
    }
    None
}

fn is_blocked_application(application: &str) -> bool {
    let name = application.to_ascii_lowercase();
    [
        "terminal", "iterm", "warp", "alacritty", "kitty", "wezterm", "xterm",
        "gnome-terminal", "konsole", "xfce4-terminal", "tilix", "terminator",
        "foot", "remmina", "anydesk", "teamviewer", "rustdesk", "vncviewer",
        "parsec",
    ]
    .iter()
    .any(|blocked| name == *blocked || name.starts_with(&format!("{blocked}-")))
}
