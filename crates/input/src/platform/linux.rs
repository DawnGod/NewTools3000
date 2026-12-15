//! Linux X11 input adapter.
//!
//! This adapter intentionally implements only native global-hotkey template
//! insertion. It does not claim committed-text/IME awareness: AT-SPI text
//! change notifications do not expose a portable composition range, so
//! abbreviation expansion remains disabled rather than risking IME corruption.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, RwLock,
    },
    thread::{self, JoinHandle},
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
    parse_hotkey, RuleSet, TextRule, TriggerMode,
};

const MAX_TREE_NODES: usize = 10_000;
const MAX_TREE_DEPTH: usize = 24;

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

/// Linux adapter backed by AT-SPI2 for focused-control inspection and X11
/// global hotkeys for explicit template insertion.
///
/// Wayland global hotkeys are not attempted: compositor policy owns that
/// capability. Text abbreviation expansion is also withheld because AT-SPI
/// does not provide a reliable cross-desktop IME composition signal.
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
            status: "Linux 输入增强尚未启动".to_owned(),
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        if self.running {
            return Ok(());
        }
        if std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|value| value.eq_ignore_ascii_case("wayland"))
        {
            let message =
                "当前为 Wayland 会话；全局快捷键需要 compositor/portal 集成，当前版本不会绕过桌面安全限制。"
                    .to_owned();
            self.status = message.clone();
            return Err(message);
        }

        App::list().map_err(|error| {
            format!(
                "无法连接 Linux AT-SPI2 辅助功能总线：{error}。请确认桌面会话已启动 AT-SPI2 服务。"
            )
        })?;

        let state = self.state.clone();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("newtools-linux-input".to_owned())
            .spawn(move || run_listener(state, stop_rx, ready_tx))
            .map_err(|error| format!("无法启动 Linux 输入监听线程：{error}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok(())) => {
                self.stop_tx = Some(stop_tx);
                self.worker = Some(worker);
                self.running = true;
                self.status =
                    "Linux X11 全局快捷键已启动；自动缩写展开因 IME 组合态接口缺失而关闭"
                        .to_owned();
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
                let message = format!("Linux 输入监听初始化超时：{error}");
                self.status = message.clone();
                Err(message)
            }
        }
    }

    pub fn stop(&mut self) {
        self.state.enabled.store(false, Ordering::SeqCst);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.running = false;
        self.status = "Linux 输入增强已关闭".to_owned();
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.state
            .enabled
            .store(enabled && self.running, Ordering::SeqCst);
    }

    pub fn update_rules(&self, rules: RuleSet) {
        if let Ok(mut current) = self.state.rules.write() {
            *current = rules;
        }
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
}

impl InputPlatformAdapter for SystemInputAdapter {
    type Error = String;

    fn descriptor(&self) -> AdapterDescriptor {
        AdapterDescriptor {
            platform: "linux-x11".to_owned(),
            capabilities: AdapterCapabilities {
                committed_text: false,
                focus_identity: true,
                secure_field_detection: true,
                native_text_replacement: true,
                ime_commit_awareness: false,
                global_hotkeys: true,
            },
            permission: PermissionState::NotRequired,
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
    ready_tx: mpsc::SyncSender<Result<(), String>>,
) {
    let manager = match GlobalHotKeyManager::new() {
        Ok(manager) => manager,
        Err(error) => {
            let _ = ready_tx.send(Err(format!(
                "初始化 X11 全局快捷键失败：{error}。请确认当前桌面提供可用的 X11 会话。"
            )));
            return;
        }
    };

    let _ = ready_tx.send(Ok(()));
    let events = GlobalHotKeyEvent::receiver();
    let mut registered: HashMap<u32, (HotKey, String)> = HashMap::new();
    let mut last_sync = std::time::Instant::now() - Duration::from_secs(1);

    loop {
        if last_sync.elapsed() >= Duration::from_millis(400) {
            sync_hotkeys(&manager, &state, &mut registered);
            last_sync = std::time::Instant::now();
        }

        while let Ok(event) = events.try_recv() {
            if event.state != HotKeyState::Pressed
                || !state.enabled.load(Ordering::SeqCst)
            {
                continue;
            }
            if let Some((_, chord)) = registered.get(&event.id) {
                insert_for_hotkey(&state, chord);
            }
        }

        match stop_rx.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(12)),
        }
    }

    for (_, (hotkey, _)) in registered {
        let _ = manager.unregister(hotkey);
    }
    state.enabled.store(false, Ordering::SeqCst);
}

fn sync_hotkeys(
    manager: &GlobalHotKeyManager,
    state: &Arc<SharedState>,
    registered: &mut HashMap<u32, (HotKey, String)>,
) {
    let mut desired = HashMap::<String, HotKey>::new();
    if state.enabled.load(Ordering::SeqCst) {
        if let Ok(rules) = state.rules.read() {
            for rule in rules
                .rules
                .iter()
                .filter(|rule| rule.enabled && rule.mode == TriggerMode::Hotkey)
            {
                let Some(parsed) = rule.hotkey.as_deref().and_then(parse_hotkey) else {
                    continue;
                };
                let Some(hotkey) = to_native_hotkey(&parsed.key, parsed.modifiers) else {
                    continue;
                };
                desired.entry(chord_identity(&parsed.key, parsed.modifiers)).or_insert(hotkey);
            }
        }
    }

    let unchanged = desired.len() == registered.len()
        && desired.iter().all(|(chord, hotkey)| {
            registered
                .get(&hotkey.id())
                .is_some_and(|(_, current)| current == chord)
        });
    if unchanged {
        return;
    }

    for (_, (hotkey, _)) in registered.drain() {
        let _ = manager.unregister(hotkey);
    }

    let mut failures = Vec::new();
    for (chord, hotkey) in desired {
        match manager.register(hotkey) {
            Ok(()) => {}
            Err(error) => failures.push(format!("{chord} 注册失败：{error}")),
        }
        // Remember failed attempts too; otherwise an occupied shortcut would
        // be retried and reported every synchronization tick.
        registered.insert(hotkey.id(), (hotkey, chord));
    }

    if let Ok(mut status) = state.hotkey_status.write() {
        *status = if failures.is_empty() {
            if registered.is_empty() {
                "没有启用的快捷键规则".to_owned()
            } else {
                format!("已注册 {} 个 X11 全局快捷键", registered.len())
            }
        } else {
            failures.join("；")
        };
    }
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
        native_modifiers |= Modifiers::SUPER;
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

fn chord_identity(key: &str, modifiers: u8) -> String {
    format!("{modifiers}:{key}")
}

fn insert_for_hotkey(state: &Arc<SharedState>, chord: &str) {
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
        if chord_identity(&parsed.key, parsed.modifiers) != chord {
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
    if current_element.handle != element.handle {
        return;
    }

    // Only insert into a positively identified, editable, non-password text
    // control with a collapsed caret and no selection. No key simulation.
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
            && element.pid == app.pid
            && element.stable_id.as_deref().is_some_and(|id| !id.is_empty())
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
