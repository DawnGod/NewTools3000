//! Operating-system input adapters. Global observation is opt-in and disabled by default.

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "windows")]
pub use windows::SystemInputAdapter;

#[cfg(not(target_os = "windows"))]
mod unsupported {
    use crate::RuleSet;

    /// Explicit unsupported-platform adapter. It never installs hooks or observes input.
    #[derive(Default)]
    pub struct SystemInputAdapter;

    impl SystemInputAdapter {
        pub fn new(_rules: RuleSet) -> Self { Self }
        pub fn start(&mut self) -> Result<(), String> {
            Err("当前系统尚未实现安全的原生输入适配器；输入规则和手动模板仍可使用。".to_owned())
        }
        pub fn stop(&mut self) {}
        pub fn set_enabled(&self, _enabled: bool) {}
        pub fn update_rules(&self, _rules: RuleSet) {}
        pub fn is_running(&self) -> bool { false }
        pub fn status(&self) -> &'static str { "当前平台暂不支持系统级自动展开" }
    }
}

#[cfg(not(target_os = "windows"))]
pub use unsupported::SystemInputAdapter;
