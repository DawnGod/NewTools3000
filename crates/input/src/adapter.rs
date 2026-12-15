//! Platform adapter conformance primitives.
//!
//! This module deliberately does not install OS hooks. Concrete adapters must
//! prove every required capability before enabling expansion and must route
//! committed text through this gate.

use crate::{InputContext, InputEvent, InputSession, RuleSet, TextReplacement};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdapterCapabilities {
    /// Receives text only after the platform/IME commits it.
    pub committed_text: bool,
    /// Can positively identify the focused application/control.
    pub focus_identity: bool,
    /// Can reliably detect password/secure-entry controls.
    pub secure_field_detection: bool,
    /// Can replace a native text range without synthesizing raw keystrokes.
    pub native_text_replacement: bool,
    /// Distinguishes IME composition from committed text.
    pub ime_commit_awareness: bool,
    /// Can register native system-wide shortcut chords for explicit template insertion.
    pub global_hotkeys: bool,
}

impl AdapterCapabilities {
    pub fn safe_for_expansion(self) -> bool {
        self.committed_text
            && self.focus_identity
            && self.secure_field_detection
            && self.native_text_replacement
            && self.ime_commit_awareness
    }

    pub fn safe_for_hotkey_insertion(self) -> bool {
        self.global_hotkeys
            && self.focus_identity
            && self.secure_field_detection
            && self.native_text_replacement
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionState {
    Unknown,
    Granted,
    Denied,
    NotRequired,
}

impl PermissionState {
    fn allows_operation(self) -> bool {
        matches!(self, Self::Granted | Self::NotRequired)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterLifecycle {
    Unavailable,
    Stopped,
    Running,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterDescriptor {
    pub platform: String,
    pub capabilities: AdapterCapabilities,
    pub permission: PermissionState,
    pub lifecycle: AdapterLifecycle,
}

impl AdapterDescriptor {
    pub fn can_expand(&self) -> bool {
        self.lifecycle == AdapterLifecycle::Running
            && self.permission.allows_operation()
            && self.capabilities.safe_for_expansion()
    }

    pub fn can_insert_hotkeys(&self) -> bool {
        self.lifecycle == AdapterLifecycle::Running
            && self.permission.allows_operation()
            && self.capabilities.safe_for_hotkey_insertion()
    }
}

/// A concrete OS adapter implements lifecycle and capability reporting.
/// It must not report a capability unless it has a reliable native check.
pub trait InputPlatformAdapter {
    type Error;

    fn descriptor(&self) -> AdapterDescriptor;
    fn start(&mut self) -> Result<(), Self::Error>;
    fn stop(&mut self);
}

/// Shared gate used by platform adapters and deterministic conformance tests.
/// It never accepts unverified text when the adapter is stopped, lacks
/// capabilities, or has not received the required OS permission.
#[derive(Clone, Debug)]
pub struct AdapterConformance {
    descriptor: AdapterDescriptor,
    session: InputSession,
    opted_in: bool,
}

impl AdapterConformance {
    pub fn new(descriptor: AdapterDescriptor) -> Self {
        Self {
            descriptor,
            session: InputSession::new(),
            opted_in: false,
        }
    }

    pub fn descriptor(&self) -> &AdapterDescriptor {
        &self.descriptor
    }

    /// Global input observation is opt-in and disabled for every new adapter instance.
    pub fn set_opted_in(&mut self, opted_in: bool) {
        self.opted_in = opted_in;
        self.session.reset();
    }

    pub fn is_opted_in(&self) -> bool {
        self.opted_in
    }

    pub fn update_descriptor(&mut self, descriptor: AdapterDescriptor) {
        if !descriptor.can_expand() {
            self.set_opted_in(false);
        }
        self.descriptor = descriptor;
    }

    pub fn dispatch(
        &mut self,
        event: InputEvent,
        rules: &RuleSet,
        context: &InputContext,
    ) -> Vec<TextReplacement> {
        if !self.opted_in || !self.descriptor.can_expand() {
            self.session.reset();
            return Vec::new();
        }
        self.session.handle_event_with_context(event, rules, context)
    }

    pub fn stop(&mut self) {
        self.descriptor.lifecycle = AdapterLifecycle::Stopped;
        self.set_opted_in(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TextRule, TriggerEnd, TriggerMode};

    fn safe_descriptor() -> AdapterDescriptor {
        AdapterDescriptor {
            platform: "mock".into(),
            capabilities: AdapterCapabilities {
                committed_text: true,
                focus_identity: true,
                secure_field_detection: true,
                native_text_replacement: true,
                ime_commit_awareness: true,
                global_hotkeys: true,
            },
            permission: PermissionState::Granted,
            lifecycle: AdapterLifecycle::Running,
        }
    }

    fn rules() -> RuleSet {
        RuleSet {
            rules: vec![TextRule {
                id: "mail".into(),
                name: "Email".into(),
                trigger: "myemail".into(),
                replacement: "person@example.test".into(),
                mode: TriggerMode::Abbreviation,
                end: TriggerEnd::SpaceOrEnter,
                enabled: true,
                applications: vec![],
                excluded_applications: vec![],
                hotkey: None,
            }],
        }
    }

    #[test]
    fn explicit_hotkey_insertion_does_not_require_ime_commit_detection() {
        let mut descriptor = safe_descriptor();
        descriptor.capabilities.committed_text = false;
        descriptor.capabilities.ime_commit_awareness = false;

        assert!(!descriptor.can_expand());
        assert!(descriptor.can_insert_hotkeys());

        descriptor.capabilities.secure_field_detection = false;
        assert!(!descriptor.can_insert_hotkeys());

        descriptor.capabilities.secure_field_detection = true;
        descriptor.lifecycle = AdapterLifecycle::Stopped;
        assert!(!descriptor.can_insert_hotkeys());
    }

    #[test]
    fn incomplete_capabilities_fail_closed() {
        let mut descriptor = safe_descriptor();
        descriptor.capabilities.secure_field_detection = false;
        assert!(!descriptor.can_expand());
        let mut gate = AdapterConformance::new(descriptor);
        let context = InputContext {
            application_id: Some("editor".into()),
            control_id: Some("editor-main".into()),
            is_secure: false,
            is_supported: true,
        };
        assert!(gate.dispatch(
            InputEvent::CommittedText("myemail ".into()),
            &rules(),
            &context,
        ).is_empty());
    }

    #[test]
    fn adapter_observation_is_disabled_until_explicit_opt_in() {
        let mut gate = AdapterConformance::new(safe_descriptor());
        let context = InputContext {
            application_id: Some("editor".into()),
            control_id: Some("editor-main".into()),
            is_secure: false,
            is_supported: true,
        };
        assert!(!gate.is_opted_in());
        assert!(gate.dispatch(
            InputEvent::CommittedText("myemail ".into()),
            &rules(),
            &context,
        ).is_empty());

        gate.set_opted_in(true);
        assert!(gate.is_opted_in());
        assert_eq!(gate.dispatch(
            InputEvent::CommittedText("myemail ".into()),
            &rules(),
            &context,
        ).len(), 1);

        gate.stop();
        assert!(!gate.is_opted_in());
    }

    #[test]
    fn missing_control_identity_is_rejected_even_when_app_is_known() {
        let mut gate = AdapterConformance::new(safe_descriptor());
        gate.set_opted_in(true);
        let context = InputContext {
            application_id: Some("editor".into()),
            control_id: None,
            is_secure: false,
            is_supported: true,
        };
        assert!(gate.dispatch(
            InputEvent::CommittedText("myemail ".into()),
            &rules(),
            &context,
        ).is_empty());
    }

    #[test]
    fn dispatch_requires_running_state_and_verified_context() {
        let mut gate = AdapterConformance::new(safe_descriptor());
        gate.set_opted_in(true);
        let context = InputContext {
            application_id: Some("editor".into()),
            control_id: Some("editor-main".into()),
            is_secure: false,
            is_supported: true,
        };
        assert_eq!(gate.dispatch(
            InputEvent::CommittedText("myemail ".into()),
            &rules(),
            &context,
        ).len(), 1);

        gate.stop();
        assert!(gate.dispatch(
            InputEvent::CommittedText("myemail ".into()),
            &rules(),
            &context,
        ).is_empty());
    }

    #[test]
    fn losing_permission_resets_partial_trigger() {
        let mut gate = AdapterConformance::new(safe_descriptor());
        gate.set_opted_in(true);
        let context = InputContext {
            application_id: Some("editor".into()),
            control_id: Some("editor-main".into()),
            is_secure: false,
            is_supported: true,
        };
        gate.dispatch(
            InputEvent::CommittedText("myem".into()),
            &rules(),
            &context,
        );
        let mut descriptor = safe_descriptor();
        descriptor.permission = PermissionState::Denied;
        gate.update_descriptor(descriptor);
        assert!(!gate.is_opted_in(), "permission loss must revoke the adapter opt-in");
        let mut restored = safe_descriptor();
        restored.lifecycle = AdapterLifecycle::Running;
        gate.update_descriptor(restored);
        assert!(gate.dispatch(
            InputEvent::CommittedText("ail ".into()),
            &rules(),
            &context,
        ).is_empty());
    }
}
