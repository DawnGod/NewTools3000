pub mod adapter;
pub mod platform;

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    Abbreviation,
    Prefix,
    Hotkey,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerEnd {
    SpaceOrEnter,
    SpaceEnterOrPunctuation,
    Tab,
    Immediate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRule {
    pub id: String,
    pub name: String,
    pub trigger: String,
    pub replacement: String,
    pub mode: TriggerMode,
    pub end: TriggerEnd,
    pub enabled: bool,
    /// Empty means all applications; otherwise entries are executable/app identifiers.
    #[serde(default)]
    pub applications: Vec<String>,
    /// Applications in this list are excluded even when applications is empty.
    #[serde(default)]
    pub excluded_applications: Vec<String>,
    /// Optional global shortcut in canonical form, e.g. "Ctrl+Shift+M".
    /// Missing values keep legacy hotkey rules inert until configured.
    #[serde(default)]
    pub hotkey: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: u8,
    pub key: String,
}

/// Parse a deliberately small, layout-independent global shortcut grammar.
/// Supported modifiers: Ctrl, Alt, Shift, Win/Meta/Cmd. Keys: A-Z, 0-9, F1-F24, Space, Tab, Enter, Escape.
pub fn parse_hotkey(value: &str) -> Option<ParsedHotkey> {
    const CTRL: u8 = 1;
    const ALT: u8 = 2;
    const SHIFT: u8 = 4;
    const WIN: u8 = 8;
    if value.len() > 64 {
        return None;
    }
    let parts: Vec<&str> = value.split('+').map(str::trim).collect();
    if parts.len() < 2 || parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    let mut modifiers = 0u8;
    let mut key: Option<String> = None;
    for part in parts {
        let upper = part.to_ascii_uppercase();
        let bit = match upper.as_str() {
            "CTRL" | "CONTROL" => Some(CTRL),
            "ALT" => Some(ALT),
            "SHIFT" => Some(SHIFT),
            "WIN" | "META" | "CMD" | "COMMAND" => Some(WIN),
            _ => None,
        };
        if let Some(bit) = bit {
            if modifiers & bit != 0 { return None; }
            modifiers |= bit;
            continue;
        }
        if key.is_some() { return None; }
        let valid = upper.len() == 1
            && upper.as_bytes()[0].is_ascii_alphanumeric()
            || matches!(upper.as_str(), "SPACE" | "TAB" | "ENTER" | "ESCAPE")
            || upper.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=24).contains(&n));
        if !valid { return None; }
        key = Some(upper);
    }
    let key = key?;
    (modifiers != 0).then_some(ParsedHotkey { modifiers, key })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleError {
    EmptyId,
    EmptyName,
    EmptyTrigger,
    EmptyReplacement,
    DuplicateId(String),
    ConflictingTrigger { first: String, second: String, trigger: String },
    ConflictingHotkey { first: String, second: String, hotkey: String },
    PrefixMustBeNonEmpty(String),
    HotkeyMustHaveNoTextTrigger(String),
    ManualMustHaveNoTextTrigger(String),
    TooManyRules(usize),
    FieldTooLong { field: &'static str, max: usize },
    InvalidControlCharacter { field: &'static str },
    InvalidHotkeyFormat(String),
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyId => write!(f, "规则 ID 不能为空"),
            Self::EmptyName => write!(f, "规则名称不能为空"),
            Self::EmptyTrigger => write!(f, "触发内容不能为空"),
            Self::EmptyReplacement => write!(f, "展开内容不能为空"),
            Self::DuplicateId(id) => write!(f, "规则 ID 重复：{id}"),
            Self::ConflictingTrigger { first, second, trigger } =>
                write!(f, "触发内容“{trigger}”与规则“{first}”和“{second}”冲突"),
            Self::ConflictingHotkey { first, second, hotkey } =>
                write!(f, "快捷键“{hotkey}”与规则“{first}”和“{second}”冲突"),
            Self::PrefixMustBeNonEmpty(id) => write!(f, "前缀触发规则 {id} 必须配置前缀"),
            Self::HotkeyMustHaveNoTextTrigger(id) => write!(f, "快捷键规则 {id} 不应配置文本触发词"),
            Self::ManualMustHaveNoTextTrigger(id) => write!(f, "手动规则 {id} 不应配置文本触发词"),
            Self::TooManyRules(count) => write!(f, "规则数量 {count} 超出上限 1000"),
            Self::FieldTooLong { field, max } => write!(f, "{field} 超出长度上限 {max}"),
            Self::InvalidControlCharacter { field } => write!(f, "{field} 包含不允许的控制字符"),
            Self::InvalidHotkeyFormat(value) => write!(f, "快捷键格式无效：{value}（示例：Ctrl+Shift+M）"),
        }
    }
}
impl std::error::Error for RuleError {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpansionMatch {
    pub rule_id: String,
    pub replacement: String,
    /// Number of UTF-8 bytes to remove from the end of the input buffer.
    pub consumed_bytes: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuleSet {
    pub rules: Vec<TextRule>,
}

impl RuleSet {
    pub fn validate(&self) -> Result<(), RuleError> {
        if self.rules.len() > 1000 {
            return Err(RuleError::TooManyRules(self.rules.len()));
        }
        let mut ids = HashSet::new();
        for rule in &self.rules {
            if rule.id.trim().is_empty() { return Err(RuleError::EmptyId); }
            if rule.name.trim().is_empty() { return Err(RuleError::EmptyName); }
            for (field, value, max) in [
                ("规则 ID", rule.id.as_str(), 128usize),
                ("规则名称", rule.name.as_str(), 256usize),
                ("触发内容", rule.trigger.as_str(), 256usize),
                ("展开内容", rule.replacement.as_str(), 65_536usize),
            ] {
                if value.len() > max { return Err(RuleError::FieldTooLong { field, max }); }
                if value.chars().any(|ch| ch == '\0' || (ch.is_control() && ch != '\n' && ch != '\r' && ch != '\t')) {
                    return Err(RuleError::InvalidControlCharacter { field });
                }
            }
            if rule.applications.len() > 128 || rule.excluded_applications.len() > 128 {
                return Err(RuleError::FieldTooLong { field: "应用范围列表", max: 128 });
            }
            for (field, entries) in [
                ("适用应用", &rule.applications),
                ("排除应用", &rule.excluded_applications),
            ] {
                for entry in entries {
                    if entry.trim().is_empty() {
                        return Err(RuleError::EmptyName);
                    }
                    if entry.len() > 256 {
                        return Err(RuleError::FieldTooLong { field, max: 256 });
                    }
                    if entry.chars().any(|ch| ch == '\0' || ch.is_control()) {
                        return Err(RuleError::InvalidControlCharacter { field });
                    }
                }
            }
            if !ids.insert(rule.id.as_str()) { return Err(RuleError::DuplicateId(rule.id.clone())); }
            match rule.mode {
                TriggerMode::Abbreviation => {
                    if rule.trigger.trim().is_empty() { return Err(RuleError::EmptyTrigger); }
                }
                TriggerMode::Prefix => {
                    if rule.trigger.trim().is_empty() { return Err(RuleError::PrefixMustBeNonEmpty(rule.id.clone())); }
                }
                TriggerMode::Hotkey => {
                    if !rule.trigger.trim().is_empty() { return Err(RuleError::HotkeyMustHaveNoTextTrigger(rule.id.clone())); }
                }
                TriggerMode::Manual => {
                    if !rule.trigger.trim().is_empty() { return Err(RuleError::ManualMustHaveNoTextTrigger(rule.id.clone())); }
                }
            }
            if rule.replacement.is_empty() { return Err(RuleError::EmptyReplacement); }
            if let Some(hotkey) = rule.hotkey.as_deref() {
                if parse_hotkey(hotkey).is_none() {
                    return Err(RuleError::InvalidHotkeyFormat(hotkey.to_owned()));
                }
            }
        }

        for (index, first) in self.rules.iter().enumerate() {
            if !first.enabled { continue; }
            if first.mode == TriggerMode::Hotkey {
                if let Some(first_hotkey) = first.hotkey.as_deref().and_then(parse_hotkey) {
                    for second in self.rules.iter().skip(index + 1) {
                        if !second.enabled || second.mode != TriggerMode::Hotkey || !scopes_overlap(first, second) { continue; }
                        if second.hotkey.as_deref().and_then(parse_hotkey).as_ref() == Some(&first_hotkey) {
                            return Err(RuleError::ConflictingHotkey {
                                first: first.name.clone(), second: second.name.clone(),
                                hotkey: first.hotkey.clone().unwrap_or_default(),
                            });
                        }
                    }
                }
            }
            if !matches!(first.mode, TriggerMode::Abbreviation | TriggerMode::Prefix) { continue; }
            for second in self.rules.iter().skip(index + 1) {
                if !second.enabled || !matches!(second.mode, TriggerMode::Abbreviation | TriggerMode::Prefix) { continue; }
                // Text triggers share one input stream: identical strings conflict even
                // when one was configured as an abbreviation and the other as a prefix.
                if scopes_overlap(first, second) && first.trigger == second.trigger {
                    return Err(RuleError::ConflictingTrigger {
                        first: first.name.clone(), second: second.name.clone(), trigger: first.trigger.clone()
                    });
                }
            }
        }
        Ok(())
    }

    pub fn match_text(
        &self,
        input: &str,
        terminator: Option<char>,
        application: Option<&str>,
    ) -> Option<ExpansionMatch> {
        let mut candidates: Vec<&TextRule> = self.rules.iter().filter(|rule| {
            rule.enabled
                && matches!(rule.mode, TriggerMode::Abbreviation | TriggerMode::Prefix)
                && application_allowed(rule, application)
                && end_matches(&rule.end, terminator)
                && input.ends_with(&rule.trigger)
        }).collect();

        // Prefer the longest exact suffix; stable ordering makes equal-length matches deterministic.
        candidates.sort_by(|a, b| b.trigger.len().cmp(&a.trigger.len()).then_with(|| a.id.cmp(&b.id)));
        let rule = candidates.into_iter().find(|rule| {
            let prefix_len = input.len().saturating_sub(rule.trigger.len());
            prefix_len == 0 || input[..prefix_len].chars().next_back().is_some_and(is_word_boundary)
        })?;
        Some(ExpansionMatch {
            rule_id: rule.id.clone(),
            replacement: rule.replacement.clone(),
            consumed_bytes: rule.trigger.len(),
        })
    }

    pub fn get(&self, id: &str) -> Option<&TextRule> {
        self.rules.iter().find(|rule| rule.id == id)
    }

    /// Search enabled manual templates by name or replacement content.
    /// Matching is case-insensitive for Unicode lowercase expansions.
    pub fn manual_templates_matching<'a>(&'a self, query: &str) -> Vec<&'a TextRule> {
        let query = query.trim().to_lowercase();
        self.rules.iter().filter(|rule| {
            rule.enabled
                && rule.mode == TriggerMode::Manual
                && (query.is_empty()
                    || rule.name.to_lowercase().contains(&query)
                    || rule.replacement.to_lowercase().contains(&query))
        }).collect()
    }

    pub fn upsert(&mut self, rule: TextRule) -> Result<(), RuleError> {
        let mut candidate = self.clone();
        if let Some(index) = candidate.rules.iter().position(|existing| existing.id == rule.id) {
            candidate.rules[index] = rule;
        } else {
            candidate.rules.push(rule);
        }
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let previous = self.rules.len();
        self.rules.retain(|rule| rule.id != id);
        previous != self.rules.len()
    }
}

fn scopes_overlap(a: &TextRule, b: &TextRule) -> bool {
    let a_includes_all = a.applications.is_empty();
    let b_includes_all = b.applications.is_empty();
    if a_includes_all && b_includes_all { return true; }
    if a_includes_all {
        return b.applications.iter().any(|app| {
            !contains_application(&a.excluded_applications, app)
                && !contains_application(&b.excluded_applications, app)
        });
    }
    if b_includes_all {
        return a.applications.iter().any(|app| {
            !contains_application(&b.excluded_applications, app)
                && !contains_application(&a.excluded_applications, app)
        });
    }
    a.applications.iter().any(|app| {
        contains_application(&b.applications, app)
            && !contains_application(&a.excluded_applications, app)
            && !contains_application(&b.excluded_applications, app)
    })
}

fn contains_application(applications: &[String], target: &str) -> bool {
    applications.iter().any(|item| item.eq_ignore_ascii_case(target))
}

fn application_allowed(rule: &TextRule, application: Option<&str>) -> bool {
    let Some(application) = application else {
        // Without foreground-app identity, do not activate rules that rely on
        // exclusions: doing so could expand text inside a protected application.
        return rule.applications.is_empty() && rule.excluded_applications.is_empty();
    };
    if rule.excluded_applications.iter().any(|item| item.eq_ignore_ascii_case(application)) {
        return false;
    }
    rule.applications.is_empty()
        || rule.applications.iter().any(|item| item.eq_ignore_ascii_case(application))
}

fn end_matches(end: &TriggerEnd, terminator: Option<char>) -> bool {
    match end {
        TriggerEnd::Immediate => true,
        TriggerEnd::SpaceOrEnter => matches!(terminator, Some(' ' | '\n' | '\r')),
        TriggerEnd::SpaceEnterOrPunctuation => terminator.is_some_and(is_word_boundary),
        TriggerEnd::Tab => terminator == Some('\t'),
    }
}



fn is_word_boundary(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_ascii_punctuation()
        || matches!(ch,
            '，' | '。' | '！' | '？' | '；' | '：' | '、' | '（' | '）' |
            '【' | '】' | '《' | '》' | '「' | '」' | '『' | '』' |
            '…' | '—' | '～' | '·' | '／' | '＼' | '｜'
        )
}

/// Convert a UTF-8 suffix byte count to the UTF-16 code-unit count expected
/// by common native text APIs. Returns None for invalid or split-character ranges.
pub fn utf8_suffix_bytes_to_utf16_units(text_before_cursor: &str, suffix_bytes: usize) -> Option<usize> {
    let start = text_before_cursor.len().checked_sub(suffix_bytes)?;
    if !text_before_cursor.is_char_boundary(start) {
        return None;
    }
    Some(text_before_cursor[start..].encode_utf16().count())
}


/// Resolve a replacement action into a UTF-16 range within the complete committed
/// text event. Offsets are measured from the event's final cursor, while the
/// deletion length is measured immediately before the matched trigger's end.
/// This lets native adapters handle batched IME commits without guessing offsets.
pub fn replacement_range_utf16_units(
    committed_text: &str,
    cursor_offset_from_end_bytes: usize,
    delete_before_cursor_bytes: usize,
) -> Option<std::ops::Range<usize>> {
    let end_byte = committed_text.len().checked_sub(cursor_offset_from_end_bytes)?;
    let start_byte = end_byte.checked_sub(delete_before_cursor_bytes)?;
    if !committed_text.is_char_boundary(start_byte) || !committed_text.is_char_boundary(end_byte) {
        return None;
    }
    let start = committed_text[..start_byte].encode_utf16().count();
    let end = committed_text[..end_byte].encode_utf16().count();
    Some(start..end)
}


/// Validate and resolve all actions from one committed-text event.
/// Returns None if focus identity is missing/mismatched, the control is unsafe,
/// any byte range is invalid, or two replacement ranges overlap. Results are
/// ordered right-to-left for safe in-place application by native adapters.
pub fn resolve_replacements_for_context(
    committed_text: &str,
    replacements: &[TextReplacement],
    context: &InputContext,
) -> Option<Vec<ResolvedTextReplacement>> {
    if !context.is_supported || context.is_secure {
        return None;
    }
    let application_id = context.application_id.as_deref().filter(|value| !value.trim().is_empty())?;
    let control_id = context.control_id.as_deref().filter(|value| !value.trim().is_empty())?;
    let mut resolved = Vec::with_capacity(replacements.len());
    for replacement in replacements {
        if replacement.application_id.as_deref() != Some(application_id)
            || replacement.control_id.as_deref() != Some(control_id)
        {
            return None;
        }
        let range_utf16 = replacement_range_utf16_units(
            committed_text,
            replacement.cursor_offset_from_end_bytes,
            replacement.delete_before_cursor_bytes,
        )?;
        resolved.push(ResolvedTextReplacement {
            rule_id: replacement.rule_id.clone(),
            range_utf16,
            insert_text: replacement.insert_text.clone(),
        });
    }
    resolved.sort_by_key(|replacement| std::cmp::Reverse(replacement.range_utf16.start));
    if resolved.windows(2).any(|pair| pair[0].range_utf16.start < pair[1].range_utf16.end) {
        return None;
    }
    Some(resolved)
}


/// Explicit values supplied by the caller when rendering a manual template.
/// The input core never reads the system clock or clipboard on its own.
#[derive(Clone, Copy, Debug, Default)]
pub struct TemplateContext<'a> {
    pub date: Option<&'a str>,
    pub time: Option<&'a str>,
    pub clipboard: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateRenderError {
    OutputTooLong { max_bytes: usize },
}

impl std::fmt::Display for TemplateRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutputTooLong { max_bytes } => write!(f, "模板展开结果超过 {max_bytes} 字节上限"),
        }
    }
}
impl std::error::Error for TemplateRenderError {}

/// Render only the documented placeholders. Missing values remain literal so
/// callers never silently lose template content. Clipboard access is opt-in:
/// pass a snapshot explicitly or leave it as None.
pub fn render_template(
    template: &str,
    context: TemplateContext<'_>,
) -> Result<String, TemplateRenderError> {
    const MAX_OUTPUT_BYTES: usize = 65_536;
    let mut output = String::with_capacity(template.len().min(MAX_OUTPUT_BYTES));
    let mut remaining = template;
    while !remaining.is_empty() {
        let next = ["{date}", "{time}", "{clipboard}"]
            .iter()
            .filter_map(|token| remaining.find(token).map(|index| (index, *token)))
            .min_by_key(|(index, _)| *index);
        let Some((index, token)) = next else {
            output.push_str(remaining);
            break;
        };
        output.push_str(&remaining[..index]);
        let value = match token {
            "{date}" => context.date,
            "{time}" => context.time,
            "{clipboard}" => context.clipboard,
            _ => None,
        };
        if let Some(value) = value {
            output.push_str(value);
        } else {
            output.push_str(token);
        }
        remaining = &remaining[index + token.len()..];
        if output.len() > MAX_OUTPUT_BYTES {
            return Err(TemplateRenderError::OutputTooLong { max_bytes: MAX_OUTPUT_BYTES });
        }
    }
    if output.len() > MAX_OUTPUT_BYTES {
        return Err(TemplateRenderError::OutputTooLong { max_bytes: MAX_OUTPUT_BYTES });
    }
    Ok(output)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextReplacement {
    pub rule_id: String,
    /// Focus identity captured when the trigger was matched. The native adapter
    /// must compare this with the live focus again immediately before editing.
    pub application_id: Option<String>,
    pub control_id: Option<String>,
    /// UTF-8 bytes between the end of this trigger and the final cursor position
    /// in the committed-text event. Batch adapters use this to locate earlier matches.
    pub cursor_offset_from_end_bytes: usize,
    /// UTF-8 bytes immediately before the cursor to replace. The platform adapter
    /// must translate this to its native text-range unit (often UTF-16 code units).
    pub delete_before_cursor_bytes: usize,
    pub insert_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    CommittedText(String),
    Backspace,
    FocusChanged,
    CompositionStarted,
    /// Clear all pending text when the OS session locks.
    SystemLocked,
    /// Clear all pending text before suspend and after resume.
    SystemSuspended,
    /// Clear buffered text if the native replacement operation fails.
    ReplacementFailed,
    SetEnabled(bool),
}

/// Verified properties of the currently focused native text control.
/// Adapters must fail closed when they cannot determine these properties.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputContext {
    /// Stable executable/application identity supplied by the native adapter.
    pub application_id: Option<String>,
    /// Stable identity for the focused control, not a window title or text value.
    pub control_id: Option<String>,
    pub is_secure: bool,
    pub is_supported: bool,
}

#[derive(Clone, Debug, Default)]
pub struct InputSession {
    buffer: String,
    enabled: bool,
    last_focus: Option<(String, String)>,
}

impl InputSession {
    pub fn new() -> Self {
        Self { buffer: String::new(), enabled: true, last_focus: None }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.reset();
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
        self.last_focus = None;
    }

    pub fn backspace(&mut self) {
        if let Some((start, _)) = self.buffer.grapheme_indices(true).next_back() {
            self.buffer.truncate(start);
        }
    }

    pub fn composition_started(&mut self) {
        // Do not match provisional IME composition text.
        self.buffer.clear();
    }

    pub fn focus_changed(&mut self) {
        // Never carry a partial trigger across fields or applications.
        self.reset();
    }

    pub fn buffered_text(&self) -> &str {
        &self.buffer
    }

    #[cfg(test)]
    fn handle_event(
        &mut self,
        event: InputEvent,
        rules: &RuleSet,
        application: Option<&str>,
    ) -> Vec<TextReplacement> {
        match event {
            InputEvent::CommittedText(text) => self.committed_text(&text, rules, application),
            InputEvent::Backspace => { self.backspace(); Vec::new() }
            InputEvent::FocusChanged => { self.focus_changed(); Vec::new() }
            InputEvent::CompositionStarted => { self.composition_started(); Vec::new() }
            InputEvent::SystemLocked | InputEvent::SystemSuspended | InputEvent::ReplacementFailed => { self.reset(); Vec::new() }
            InputEvent::SetEnabled(enabled) => { self.set_enabled(enabled); Vec::new() }
        }
    }

    /// Adapter-facing event entry point. Committed text requires a verified focus context.
    pub fn handle_event_with_context(
        &mut self,
        event: InputEvent,
        rules: &RuleSet,
        context: &InputContext,
    ) -> Vec<TextReplacement> {
        match event {
            InputEvent::CommittedText(text) => self.committed_text_with_context(&text, rules, context),
            InputEvent::Backspace => { self.backspace(); Vec::new() }
            InputEvent::FocusChanged => { self.focus_changed(); Vec::new() }
            InputEvent::CompositionStarted => { self.composition_started(); Vec::new() }
            InputEvent::SystemLocked | InputEvent::SystemSuspended | InputEvent::ReplacementFailed => { self.reset(); Vec::new() }
            InputEvent::SetEnabled(enabled) => { self.set_enabled(enabled); Vec::new() }
        }
    }

    /// Process committed text only when the platform adapter has positively
    /// identified a supported, non-secure text control. Unknown or secure focus
    /// always clears the buffer and produces no replacement.
    pub fn committed_text_with_context(
        &mut self,
        text: &str,
        rules: &RuleSet,
        context: &InputContext,
    ) -> Vec<TextReplacement> {
        let (Some(application_id), Some(control_id)) = (
            context.application_id.as_deref().filter(|value| !value.trim().is_empty()),
            context.control_id.as_deref().filter(|value| !value.trim().is_empty()),
        ) else {
            self.reset();
            return Vec::new();
        };
        if !context.is_supported || context.is_secure {
            self.reset();
            return Vec::new();
        }
        let focus = (application_id.to_ascii_lowercase(), control_id.to_owned());
        if self.last_focus.as_ref() != Some(&focus) {
            // Some native APIs miss focus notifications during fast control changes.
            // Identity is checked on every committed-text event as a second barrier.
            self.buffer.clear();
            self.last_focus = Some(focus);
        }
        let mut replacements = self.committed_text(text, rules, Some(application_id));
        for replacement in &mut replacements {
            replacement.application_id = Some(application_id.to_owned());
            replacement.control_id = Some(control_id.to_owned());
        }
        replacements
    }

    /// Process text that has already been committed by the platform text-input
    /// system. IME adapters must call this only after composition commit.
    fn committed_text(
        &mut self,
        text: &str,
        rules: &RuleSet,
        application: Option<&str>,
    ) -> Vec<TextReplacement> {
        const MAX_BUFFER_BYTES: usize = 4096;
        let mut replacements = Vec::new();
        if !self.enabled { return replacements; }

        for (char_index, ch) in text.char_indices() {
            let remaining_after_character = text.len() - char_index - ch.len_utf8();
            if is_word_boundary(ch) {
                if let Some(found) = rules.match_text(&self.buffer, Some(ch), application) {
                    let keep = self.buffer.len().saturating_sub(found.consumed_bytes);
                    self.buffer.truncate(keep);
                    replacements.push(TextReplacement {
                        rule_id: found.rule_id,
                        application_id: application.map(str::to_owned),
                        control_id: None,
                        cursor_offset_from_end_bytes: ch.len_utf8() + remaining_after_character,
                        delete_before_cursor_bytes: found.consumed_bytes,
                        insert_text: found.replacement,
                    });
                }
                self.buffer.push(ch);
            } else {
                self.buffer.push(ch);
                if let Some(found) = rules.match_text(&self.buffer, None, application) {
                    let keep = self.buffer.len().saturating_sub(found.consumed_bytes);
                    self.buffer.truncate(keep);
                    replacements.push(TextReplacement {
                        rule_id: found.rule_id,
                        application_id: application.map(str::to_owned),
                        control_id: None,
                        cursor_offset_from_end_bytes: remaining_after_character,
                        delete_before_cursor_bytes: found.consumed_bytes,
                        insert_text: found.replacement,
                    });
                }
            }

            while self.buffer.len() > MAX_BUFFER_BYTES {
                if let Some((index, _)) = self.buffer.char_indices().nth(1) {
                    self.buffer.drain(..index);
                } else {
                    self.buffer.clear();
                }
            }
        }
        replacements
    }
}

/// A native replacement with its range resolved against one committed-text event.
/// Apply batches in descending range.start order so edits cannot shift ranges
/// that have not yet been applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTextReplacement {
    pub rule_id: String,
    pub range_utf16: std::ops::Range<usize>,
    pub insert_text: String,
}

const MAX_RULE_FILE_BYTES: u64 = 8 * 1024 * 1024;

fn read_bounded_rule_file(path: &std::path::Path) -> anyhow::Result<String> {
    use std::io::Read;

    let file = std::fs::File::open(path)
        .map_err(|error| anyhow::anyhow!("读取规则文件 {} 失败：{error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_RULE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| anyhow::anyhow!("读取规则文件 {} 失败：{error}", path.display()))?;
    if bytes.len() as u64 > MAX_RULE_FILE_BYTES {
        anyhow::bail!("规则文件超过 8 MiB 安全上限");
    }
    String::from_utf8(bytes)
        .map_err(|error| anyhow::anyhow!("规则文件 {} 不是有效 UTF-8：{error}", path.display()))
}

#[derive(Clone, Debug)]
pub struct RuleStore {
    path: std::path::PathBuf,
}

impl RuleStore {
    pub fn platform_default() -> anyhow::Result<Self> {
        let root = if cfg!(target_os = "windows") {
            std::env::var_os("APPDATA").map(std::path::PathBuf::from)
                .ok_or_else(|| anyhow::anyhow!("APPDATA is not available"))?
                .join("NewTools3000")
        } else if cfg!(target_os = "macos") {
            std::env::var_os("HOME").map(std::path::PathBuf::from)
                .ok_or_else(|| anyhow::anyhow!("HOME is not available"))?
                .join("Library").join("Application Support").join("NewTools3000")
        } else {
            std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))
                .ok_or_else(|| anyhow::anyhow!("No user configuration directory is available"))?
                .join("newtools3000")
        };
        Ok(Self::new(root.join("input-rules.json")))
    }

    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn export_json(&self, rules: &RuleSet) -> anyhow::Result<String> {
        rules.validate().map_err(|error| anyhow::anyhow!("拒绝导出无效规则：{error}"))?;
        Ok(serde_json::to_string_pretty(rules)?)
    }

    pub fn import_json(&self, contents: &str) -> anyhow::Result<RuleSet> {
        let rules: RuleSet = serde_json::from_str(contents)
            .map_err(|error| anyhow::anyhow!("导入文件格式无效：{error}"))?;
        rules.validate().map_err(|error| anyhow::anyhow!("导入规则校验失败：{error}"))?;
        Ok(rules)
    }

    pub fn import_file(&self, path: &std::path::Path) -> anyhow::Result<RuleSet> {
        let contents = read_bounded_rule_file(path)?;
        self.import_json(&contents)
    }

    pub fn export_file(&self, rules: &RuleSet, path: &std::path::Path) -> anyhow::Result<()> {
        let json = self.export_json(rules)?;
        let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut temporary, json.as_bytes())?;
        temporary.persist(path)
            .map_err(|error| anyhow::anyhow!("写入导出文件 {} 失败：{}", path.display(), error.error))?;
        Ok(())
    }

    pub fn load(&self) -> anyhow::Result<RuleSet> {
        if !self.path.exists() {
            return Ok(RuleSet::default());
        }
        let contents = read_bounded_rule_file(&self.path)?;
        let rules: RuleSet = serde_json::from_str(&contents)
            .map_err(|error| anyhow::anyhow!("规则文件格式无效：{error}"))?;
        rules.validate().map_err(|error| anyhow::anyhow!("规则文件校验失败：{error}"))?;
        Ok(rules)
    }

    /// Saves a fully validated snapshot through a same-directory temporary file.
    /// A failed serialization or write never truncates the previous rule file.
    pub fn save(&self, rules: &RuleSet) -> anyhow::Result<()> {
        rules.validate().map_err(|error| anyhow::anyhow!("拒绝保存无效规则：{error}"))?;
        let parent = self.path.parent().ok_or_else(|| anyhow::anyhow!("规则文件路径没有父目录"))?;
        std::fs::create_dir_all(parent)?;
        let bytes = serde_json::to_vec_pretty(rules)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut temporary, &bytes)?;
        temporary.persist(&self.path)
            .map_err(|error| anyhow::anyhow!("替换规则文件 {} 失败：{}", self.path.display(), error.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, trigger: &str, mode: TriggerMode) -> TextRule {
        TextRule {
            id: id.into(), name: id.into(), trigger: trigger.into(), replacement: format!("expanded:{id}"),
            mode, end: TriggerEnd::SpaceOrEnter, enabled: true, applications: vec![], excluded_applications: vec![], hotkey: None,
        }
    }

    #[test]
    fn duplicate_hotkeys_in_overlapping_application_scopes_are_rejected() {
        let mut first = rule("first", "", TriggerMode::Hotkey);
        first.hotkey = Some("Ctrl+Shift+M".into());
        let mut second = rule("second", "", TriggerMode::Hotkey);
        second.hotkey = Some("Shift+Control+M".into());
        let set = RuleSet { rules: vec![first, second] };
        assert!(matches!(set.validate(), Err(RuleError::ConflictingHotkey { .. })));
    }

    #[test]
    fn legacy_rule_json_without_hotkey_field_remains_readable() {
        let mut value = serde_json::to_value(RuleSet {
            rules: vec![rule("legacy", "brb", TriggerMode::Abbreviation)],
        }).unwrap();
        value["rules"][0].as_object_mut().unwrap().remove("hotkey");
        let parsed: RuleSet = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.rules[0].hotkey, None);
        assert!(parsed.validate().is_ok());
    }

    #[test]
    fn same_hotkey_is_allowed_for_disjoint_application_scopes() {
        let mut editor = rule("editor", "", TriggerMode::Hotkey);
        editor.hotkey = Some("Ctrl+Shift+M".into());
        editor.applications = vec!["editor.exe".into()];
        let mut browser = rule("browser", "", TriggerMode::Hotkey);
        browser.hotkey = Some("Shift+Control+M".into());
        browser.applications = vec!["browser.exe".into()];
        assert!(RuleSet { rules: vec![editor, browser] }.validate().is_ok());
    }

    #[test]
    fn hotkey_parser_accepts_supported_chords_and_rejects_ambiguous_input() {
        assert_eq!(parse_hotkey("Ctrl+Shift+M"), Some(ParsedHotkey { modifiers: 5, key: "M".into() }));
        assert_eq!(parse_hotkey("Cmd+Shift+M"), parse_hotkey("Meta+Shift+M"));
        assert_eq!(parse_hotkey("Command+Shift+M"), parse_hotkey("Win+Shift+M"));
        assert_eq!(parse_hotkey("Alt+F12").unwrap().key, "F12");
        assert!(parse_hotkey("M").is_none());
        assert!(parse_hotkey("Ctrl+Ctrl+M").is_none());
        assert!(parse_hotkey("Ctrl+M+N").is_none());
        assert!(parse_hotkey("Ctrl+Unknown").is_none());
        assert!(parse_hotkey("Ctrl++M").is_none());
        assert!(parse_hotkey("Ctrl+M+").is_none());
        assert!(parse_hotkey("Ctrl+Shift+M".repeat(8).as_str()).is_none());
    }

    #[test]
    fn abbreviation_requires_explicit_terminator() {
        let set = RuleSet { rules: vec![rule("email", "myemail", TriggerMode::Abbreviation)] };
        assert!(set.match_text("hello myemail", None, None).is_none());
        let found = set.match_text("hello myemail", Some(' '), None).unwrap();
        assert_eq!(found.replacement, "expanded:email");
        assert_eq!(found.consumed_bytes, 7);
    }

    #[test]
    fn prefix_is_user_configurable_not_hard_coded() {
        let set = RuleSet { rules: vec![rule("one", ";;mail", TriggerMode::Prefix)] };
        assert!(set.match_text(";;mail", Some('\n'), None).is_some());
        assert!(set.match_text("/mail", Some('\n'), None).is_none());
    }

    #[test]
    fn validation_rejects_oversized_and_control_character_fields() {
        let mut oversized = rule("a", "x", TriggerMode::Abbreviation);
        oversized.replacement = "x".repeat(65_537);
        assert!(matches!(RuleSet { rules: vec![oversized] }.validate(), Err(RuleError::FieldTooLong { .. })));

        let mut invalid = rule("b", "x", TriggerMode::Abbreviation);
        invalid.trigger = "x\u{0007}".into();
        assert!(matches!(RuleSet { rules: vec![invalid] }.validate(), Err(RuleError::InvalidControlCharacter { .. })));
    }

    #[test]
    fn duplicate_triggers_in_overlapping_scope_are_rejected() {
        let mut set = RuleSet { rules: vec![rule("a", "mail", TriggerMode::Abbreviation)] };
        let mut duplicate = rule("b", "mail", TriggerMode::Abbreviation);
        duplicate.name = "second".into();
        assert!(matches!(set.upsert(duplicate), Err(RuleError::ConflictingTrigger { .. })));
        assert_eq!(set.rules.len(), 1);
    }

    #[test]
    fn abbreviation_and_prefix_with_same_trigger_are_conflicting() {
        let set = RuleSet { rules: vec![
            rule("a", ";;mail", TriggerMode::Abbreviation),
            rule("b", ";;mail", TriggerMode::Prefix),
        ]};
        assert!(matches!(set.validate(), Err(RuleError::ConflictingTrigger { .. })));
    }

    #[test]
    fn same_trigger_is_allowed_for_disjoint_applications() {
        let mut a = rule("a", "mail", TriggerMode::Abbreviation);
        a.applications = vec!["editor.exe".into()];
        let mut b = rule("b", "mail", TriggerMode::Abbreviation);
        b.applications = vec!["terminal.exe".into()];
        let set = RuleSet { rules: vec![a, b] };
        assert!(set.validate().is_ok());
        assert!(set.match_text("mail", Some(' '), Some("editor.exe")).is_some());
        assert!(set.match_text("mail", Some(' '), Some("other.exe")).is_none());
    }

    #[test]
    fn excluded_application_blocks_global_rule() {
        let mut global = rule("a", "sig", TriggerMode::Abbreviation);
        global.excluded_applications = vec!["game.exe".into()];
        let set = RuleSet { rules: vec![global] };
        assert!(set.match_text("sig", Some(' '), Some("game.exe")).is_none());
        assert!(set.match_text("sig", Some(' '), Some("editor.exe")).is_some());
    }

    #[test]
    fn application_scope_comparison_is_case_insensitive() {
        let mut a = rule("a", "same", TriggerMode::Abbreviation);
        a.applications = vec!["Editor.EXE".into()];
        let mut b = rule("b", "same", TriggerMode::Prefix);
        b.applications = vec!["editor.exe".into()];
        let set = RuleSet { rules: vec![a, b] };
        assert!(matches!(set.validate(), Err(RuleError::ConflictingTrigger { .. })));
    }

    #[test]
    fn excluded_rules_do_not_match_without_foreground_application_identity() {
        let mut item = rule("a", "sig", TriggerMode::Abbreviation);
        item.excluded_applications = vec!["terminal.exe".into()];
        let set = RuleSet { rules: vec![item] };
        assert!(set.match_text("sig", Some(' '), None).is_none());
    }

    #[test]
    fn disabled_rules_do_not_match_or_conflict() {
        let mut a = rule("a", "x", TriggerMode::Abbreviation);
        let mut b = rule("b", "x", TriggerMode::Abbreviation);
        b.enabled = false;
        let set = RuleSet { rules: vec![a.clone(), b] };
        assert!(set.validate().is_ok());
        a.enabled = false;
        let set = RuleSet { rules: vec![a] };
        assert!(set.match_text("x", Some(' '), None).is_none());
    }



    #[test]
    fn event_api_resets_context_and_only_expands_committed_text() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        assert!(session.handle_event(InputEvent::CommittedText("myem".into()), &rules, None).is_empty());
        session.handle_event(InputEvent::FocusChanged, &rules, None);
        assert!(session.handle_event(InputEvent::CommittedText("ail ".into()), &rules, None).is_empty());
        session.handle_event(InputEvent::CommittedText("myemail".into()), &rules, None);
        assert_eq!(session.handle_event(InputEvent::CommittedText(" ".into()), &rules, None).len(), 1);
    }

    #[test]
    fn session_expands_only_at_word_boundaries() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        assert!(session.committed_text("xmyemail ", &rules, None).is_empty());
        session.focus_changed();
        let found = session.committed_text("myemail ", &rules, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].delete_before_cursor_bytes, 7);
        assert_eq!(found[0].insert_text, "expanded:mail");
        assert_eq!(session.buffered_text(), " ");
    }

    #[test]
    fn session_handles_backspace_and_ime_commit_without_provisional_matching() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        session.committed_text("myemai", &rules, None);
        session.composition_started();
        assert!(session.committed_text("myemail", &rules, None).is_empty());
        assert_eq!(session.committed_text(" ", &rules, None).len(), 1);

        session.focus_changed();
        session.committed_text("myemai", &rules, None);
        session.backspace();
        assert_eq!(session.buffered_text(), "myema");
    }

    #[test]
    fn immediate_rule_expands_when_last_character_is_committed() {
        let mut immediate = rule("tag", ";;tag", TriggerMode::Prefix);
        immediate.end = TriggerEnd::Immediate;
        let rules = RuleSet { rules: vec![immediate] };
        let mut session = InputSession::new();
        let found = session.committed_text(";;tag", &rules, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].insert_text, "expanded:tag");
    }

    #[test]
    fn unicode_punctuation_is_a_terminator() {
        let mut item = rule("mail", "myemail", TriggerMode::Abbreviation);
        item.end = TriggerEnd::SpaceEnterOrPunctuation;
        let rules = RuleSet { rules: vec![item] };
        let mut session = InputSession::new();
        assert_eq!(session.committed_text("myemail，", &rules, None).len(), 1);
    }

    #[test]
    fn disabled_session_and_focus_change_clear_partial_input() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        session.committed_text("myem", &rules, None);
        session.focus_changed();
        assert!(session.committed_text("ail ", &rules, None).is_empty());
        session.set_enabled(false);
        assert!(session.committed_text("myemail ", &rules, None).is_empty());
    }

    #[test]
    fn rule_store_round_trips_and_missing_file_is_empty() {
        let directory = tempfile::tempdir().unwrap();
        let store = RuleStore::new(directory.path().join("input-rules.json"));
        assert!(store.load().unwrap().rules.is_empty());
        let mut rules = RuleSet::default();
        rules.upsert(rule("mail", "myemail", TriggerMode::Abbreviation)).unwrap();
        store.save(&rules).unwrap();
        assert_eq!(store.load().unwrap().rules, rules.rules);

        let mut updated = rules.clone();
        updated.rules[0].replacement = "updated@example.com".into();
        store.save(&updated).unwrap();
        assert_eq!(store.load().unwrap().rules, updated.rules);
    }

    #[test]
    fn rule_store_import_export_round_trip_and_reject_invalid_input() {
        let directory = tempfile::tempdir().unwrap();
        let store = RuleStore::new(directory.path().join("rules.json"));
        let mut rules = RuleSet::default();
        rules.upsert(rule("mail", "myemail", TriggerMode::Abbreviation)).unwrap();
        let exported = store.export_json(&rules).unwrap();
        assert_eq!(store.import_json(&exported).unwrap().rules, rules.rules);
        assert!(store.import_json(r#"{"rules":[{"id":"a","name":"A","trigger":"x","replacement":"1","mode":"abbreviation","end":"space_or_enter","enabled":true,"applications":[],"excluded_applications":[]},{"id":"b","name":"B","trigger":"x","replacement":"2","mode":"abbreviation","end":"space_or_enter","enabled":true,"applications":[],"excluded_applications":[]}]}"#).is_err());
    }

    #[test]
    fn rule_store_refuses_conflicts_without_overwriting_previous_file() {
        let directory = tempfile::tempdir().unwrap();
        let store = RuleStore::new(directory.path().join("input-rules.json"));
        let mut valid = RuleSet::default();
        valid.upsert(rule("mail", "myemail", TriggerMode::Abbreviation)).unwrap();
        store.save(&valid).unwrap();
        let before = std::fs::read(store.path()).unwrap();

        let invalid = RuleSet { rules: vec![
            rule("first", "same", TriggerMode::Abbreviation),
            rule("second", "same", TriggerMode::Abbreviation),
        ]};
        assert!(store.save(&invalid).is_err());
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
    }

    #[test]
    fn application_scope_entries_are_validated() {
        let mut invalid = rule("a", "x", TriggerMode::Abbreviation);
        invalid.applications = vec!["editor.exe\nother.exe".into()];
        assert!(matches!(RuleSet { rules: vec![invalid] }.validate(), Err(RuleError::InvalidControlCharacter { .. })));

        let mut oversized = rule("b", "y", TriggerMode::Abbreviation);
        oversized.excluded_applications = vec!["x".repeat(257)];
        assert!(matches!(RuleSet { rules: vec![oversized] }.validate(), Err(RuleError::FieldTooLong { .. })));
    }

    #[test]
    fn secure_or_unknown_controls_never_expand_and_clear_pending_text() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        let supported = InputContext { application_id: Some("editor.exe".into()), control_id: Some("control-1".into()), is_secure: false, is_supported: true };
        assert!(session.committed_text_with_context("myemail", &rules, &supported).is_empty());

        let secure = InputContext { application_id: Some("editor.exe".into()), control_id: Some("control-1".into()), is_secure: true, is_supported: true };
        assert!(session.committed_text_with_context(" ", &rules, &secure).is_empty());
        assert!(session.buffered_text().is_empty());

        session.committed_text_with_context("myemail", &rules, &supported);
        let unknown = InputContext::default();
        assert!(session.committed_text_with_context(" ", &rules, &unknown).is_empty());
        assert!(session.buffered_text().is_empty());
    }

    #[test]
    fn changing_focused_control_clears_partial_trigger_even_without_focus_event() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        let first = InputContext {
            application_id: Some("editor.exe".into()),
            control_id: Some("field-a".into()),
            is_secure: false,
            is_supported: true,
        };
        let second = InputContext { control_id: Some("field-b".into()), ..first.clone() };
        session.committed_text_with_context("myem", &rules, &first);
        assert_eq!(session.buffered_text(), "myem");
        assert!(session.committed_text_with_context("ail ", &rules, &second).is_empty());
        assert_eq!(session.buffered_text(), "ail ", "the new control starts a fresh buffer without the old prefix");
    }

    #[test]
    fn system_lock_and_suspend_clear_pending_input_context() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        let context = InputContext {
            application_id: Some("editor.exe".into()),
            control_id: Some("field-a".into()),
            is_secure: false,
            is_supported: true,
        };
        session.committed_text_with_context("myem", &rules, &context);
        assert_eq!(session.buffered_text(), "myem");
        session.handle_event_with_context(InputEvent::SystemLocked, &rules, &context);
        assert!(session.buffered_text().is_empty());
        session.committed_text_with_context("myem", &rules, &context);
        session.handle_event_with_context(InputEvent::SystemSuspended, &rules, &context);
        assert!(session.buffered_text().is_empty());
    }

    #[test]
    fn batched_committed_text_reports_each_replacement_position_from_final_cursor() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let context = InputContext {
            application_id: Some("editor.exe".into()),
            control_id: Some("field-a".into()),
            is_secure: false,
            is_supported: true,
        };
        let mut session = InputSession::new();
        let replacements = session.committed_text_with_context("myemail myemail ", &rules, &context);
        assert_eq!(replacements.len(), 2);
        assert_eq!(replacements[0].cursor_offset_from_end_bytes, 9);
        assert_eq!(replacements[1].cursor_offset_from_end_bytes, 1);
        assert_eq!(replacements[0].delete_before_cursor_bytes, 7);
        assert_eq!(replacements[1].delete_before_cursor_bytes, 7);
    }

    #[test]
    fn replacement_ranges_resolve_from_batched_utf8_event_to_utf16() {
        let text = "myemail ，myemail ";
        assert_eq!(replacement_range_utf16_units(text, 12, 7), Some(0..7));
        assert_eq!(replacement_range_utf16_units(text, 1, 7), Some(9..16));
        assert_eq!(replacement_range_utf16_units("😀abc ", 1, 3), Some(2..5));
        assert_eq!(replacement_range_utf16_units("😀abc ", 2, 3), None);
        assert_eq!(replacement_range_utf16_units("abc", usize::MAX, 1), None);
    }

    #[test]
    fn replacement_batch_is_focus_bound_non_overlapping_and_right_to_left() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let context = InputContext {
            application_id: Some("editor.exe".into()),
            control_id: Some("field-a".into()),
            is_secure: false,
            is_supported: true,
        };
        let mut session = InputSession::new();
        let actions = session.committed_text_with_context("myemail myemail ", &rules, &context);
        let resolved = resolve_replacements_for_context("myemail myemail ", &actions, &context).unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].range_utf16, 8..15);
        assert_eq!(resolved[1].range_utf16, 0..7);

        let mut wrong_focus = context.clone();
        wrong_focus.control_id = Some("field-b".into());
        assert!(resolve_replacements_for_context("myemail myemail ", &actions, &wrong_focus).is_none());

        let mut secure = context.clone();
        secure.is_secure = true;
        assert!(resolve_replacements_for_context("myemail myemail ", &actions, &secure).is_none());
    }

    #[test]
    fn replacement_is_bound_to_the_verified_focus_snapshot() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let context = InputContext {
            application_id: Some("editor.exe".into()),
            control_id: Some("field-a".into()),
            is_secure: false,
            is_supported: true,
        };
        let mut session = InputSession::new();
        let replacements = session.committed_text_with_context("myemail ", &rules, &context);
        assert_eq!(replacements.len(), 1);
        assert_eq!(replacements[0].application_id.as_deref(), Some("editor.exe"));
        assert_eq!(replacements[0].control_id.as_deref(), Some("field-a"));
    }

    #[test]
    fn native_replacement_failure_clears_session_before_more_text_is_processed() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let context = InputContext {
            application_id: Some("editor.exe".into()),
            control_id: Some("field-a".into()),
            is_secure: false,
            is_supported: true,
        };
        let mut session = InputSession::new();
        assert_eq!(session.committed_text_with_context("myemail ", &rules, &context).len(), 1);
        assert_eq!(session.buffered_text(), " ");

        session.handle_event_with_context(InputEvent::ReplacementFailed, &rules, &context);
        assert!(session.buffered_text().is_empty());
        assert!(session.committed_text_with_context("ail ", &rules, &context).is_empty());
        assert_eq!(session.buffered_text(), "ail ");
    }

    #[test]
    fn backspace_removes_one_extended_grapheme_cluster() {
        let mut session = InputSession::new();
        session.committed_text("a👨‍👩‍👧‍👦b", &RuleSet::default(), None);
        session.backspace();
        assert_eq!(session.buffered_text(), "a👨‍👩‍👧‍👦");
        session.backspace();
        assert_eq!(session.buffered_text(), "a");
    }

    #[test]
    fn utf8_suffix_range_converts_to_utf16_without_splitting_characters() {
        assert_eq!(utf8_suffix_bytes_to_utf16_units("hello", 2), Some(2));
        assert_eq!(utf8_suffix_bytes_to_utf16_units("A😀", 4), Some(2));
        assert_eq!(utf8_suffix_bytes_to_utf16_units("A😀", 1), None);
        assert_eq!(utf8_suffix_bytes_to_utf16_units("A", 2), None);
    }

    #[test]
    fn adapter_event_api_requires_verified_focus_context() {
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        let mut session = InputSession::new();
        let unsupported = InputContext::default();
        assert!(session.handle_event_with_context(
            InputEvent::CommittedText("myemail ".into()), &rules, &unsupported
        ).is_empty());
        let supported = InputContext { application_id: Some("editor.exe".into()), control_id: Some("control-1".into()), is_secure: false, is_supported: true };
        assert_eq!(session.handle_event_with_context(
            InputEvent::CommittedText("myemail ".into()), &rules, &supported
        ).len(), 1);

        let missing_control = InputContext {
            control_id: None,
            ..supported
        };
        assert!(session.handle_event_with_context(
            InputEvent::CommittedText("myemail ".into()), &rules, &missing_control
        ).is_empty());
    }

    #[test]
    fn rule_store_rejects_oversized_files_on_import_and_startup_load() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("input-rules.json");
        std::fs::write(&path, vec![b' '; 8 * 1024 * 1024 + 1]).unwrap();
        let store = RuleStore::new(&path);
        assert!(store.load().unwrap_err().to_string().contains("8 MiB"));
        assert!(store.import_file(&path).unwrap_err().to_string().contains("8 MiB"));
    }

    #[test]
    fn rule_files_import_and_export_with_validation() {
        let directory = tempfile::tempdir().unwrap();
        let store = RuleStore::new(directory.path().join("config/input-rules.json"));
        let source = directory.path().join("source.json");
        let destination = directory.path().join("exports/rules.json");
        let rules = RuleSet { rules: vec![rule("mail", "myemail", TriggerMode::Abbreviation)] };
        std::fs::write(&source, store.export_json(&rules).unwrap()).unwrap();
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();

        let imported = store.import_file(&source).unwrap();
        assert_eq!(imported.rules, rules.rules);
        std::fs::write(&destination, "stale contents").unwrap();
        store.export_file(&imported, &destination).unwrap();
        assert_eq!(store.import_file(&destination).unwrap().rules, rules.rules);

        let oversized = directory.path().join("oversized.json");
        std::fs::write(&oversized, vec![b' '; 8 * 1024 * 1024 + 1]).unwrap();
        assert!(store.import_file(&oversized).is_err());

        let invalid = directory.path().join("invalid.json");
        std::fs::write(&invalid, r#"{"rules":[{"id":"x","name":"","trigger":"a","replacement":"b","mode":"abbreviation","end":"space_or_enter","enabled":true}]}"#).unwrap();
        assert!(store.import_file(&invalid).is_err());
    }

    #[test]
    fn template_renderer_expands_only_explicit_values() {
        let rendered = render_template(
            "日期：{date} 时间：{time} 剪贴板：{clipboard} 未知：{unknown}",
            TemplateContext {
                date: Some("2026-12-15"),
                time: Some("09:30"),
                clipboard: Some("copied text"),
            },
        ).unwrap();
        assert_eq!(rendered, "日期：2026-12-15 时间：09:30 剪贴板：copied text 未知：{unknown}");
    }

    #[test]
    fn template_renderer_preserves_missing_values_and_enforces_output_limit() {
        assert_eq!(
            render_template("copy {clipboard}", TemplateContext::default()).unwrap(),
            "copy {clipboard}"
        );
        let huge = "x".repeat(65_537);
        assert!(matches!(
            render_template(&huge, TemplateContext::default()),
            Err(TemplateRenderError::OutputTooLong { .. })
        ));
    }

    #[test]
    fn manual_template_search_filters_disabled_and_non_manual_rules() {
        let mut active = rule("signature", "", TriggerMode::Manual);
        active.name = "Work Signature".into();
        active.replacement = "Regards, Alice".into();
        let mut disabled = rule("old", "", TriggerMode::Manual);
        disabled.enabled = false;
        disabled.name = "Old signature".into();
        let abbreviation = rule("mail", "mail", TriggerMode::Abbreviation);
        let set = RuleSet { rules: vec![active, disabled, abbreviation] };

        let by_name = set.manual_templates_matching("WORK");
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].id, "signature");
        let by_content = set.manual_templates_matching("ALICE");
        assert_eq!(by_content.len(), 1);
        assert_eq!(by_content[0].id, "signature");
        assert!(set.manual_templates_matching("missing").is_empty());
    }

    #[test]
    fn longer_suffix_wins() {
        let set = RuleSet { rules: vec![
            rule("short", "mail", TriggerMode::Abbreviation),
            rule("long", "workmail", TriggerMode::Abbreviation),
        ]};
        let found = set.match_text("workmail", Some(' '), None).unwrap();
        assert_eq!(found.rule_id, "long");
    }
}
