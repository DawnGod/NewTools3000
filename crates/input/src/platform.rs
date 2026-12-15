//! Operating-system input adapters. Global observation is opt-in and disabled by default.

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "windows")]
pub use windows::SystemInputAdapter;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
pub use linux::SystemInputAdapter;

#[cfg(target_os = "macos")]
pub use macos::SystemInputAdapter;

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
mod unsupported {
    use crate::{RuleSet, adapter::{AdapterDescriptor, AdapterCapabilities, AdapterLifecycle, InputPlatformAdapter, PermissionState}};

    /// Explicit unsupported-platform adapter. It never installs hooks or observes input.
    #[derive(Default)]
    pub struct SystemInputAdapter;

    impl SystemInputAdapter {
        pub fn new(_rules: RuleSet) -> Self { Self }
        pub fn descriptor(&self) -> AdapterDescriptor {
            AdapterDescriptor { platform: std::env::consts::OS.to_owned(), capabilities: AdapterCapabilities::default(), permission: PermissionState::Unknown, lifecycle: AdapterLifecycle::Unavailable }
        }
        pub fn start(&mut self) -> Result<(), String> {
            Err("当前系统尚未实现安全的原生输入适配器；输入规则和手动模板仍可使用。".to_owned())
        }
        pub fn stop(&mut self) {}
        pub fn set_enabled(&self, _enabled: bool) {}
        pub fn update_rules(&self, _rules: RuleSet) {}
        pub fn is_running(&self) -> bool { false }
        pub fn status(&self) -> &'static str { "当前平台暂不支持系统级自动展开" }
        pub fn hotkey_status(&self) -> String { "当前平台暂不支持系统级快捷键".to_owned() }
    }

    impl InputPlatformAdapter for SystemInputAdapter {
        type Error = String;
        fn descriptor(&self) -> AdapterDescriptor { SystemInputAdapter::descriptor(self) }
        fn start(&mut self) -> Result<(), Self::Error> { SystemInputAdapter::start(self) }
        fn stop(&mut self) { SystemInputAdapter::stop(self) }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
pub use unsupported::SystemInputAdapter;
