# Input Expansion Architecture

## Scope

The input enhancement module provides local text expansion and template insertion. It is not a general-purpose keyboard remapper, mouse macro engine, or scripting/automation platform.

## Processing pipeline

1. A platform adapter observes text that the operating system has already committed to the focused text field.
2. IME composition updates are ignored; only composition commit is forwarded.
3. The adapter sends platform-neutral `InputEvent` values to `InputSession`.
4. `InputSession` maintains a bounded per-focus text buffer and asks `RuleSet` for an exact suffix match.
5. The adapter-facing event API requires a verified `InputContext` containing both application identity and a stable focused-control identity. Unknown focus, missing control identity, unsupported controls, and secure fields clear the session and refuse expansion. Each committed-text event rechecks both identities, so a missed native focus notification cannot carry a partial trigger into another control.
6. A `TextReplacement` is returned to the adapter with the application and control identities captured at match time. The adapter compares those identities with the live focus immediately before editing, resolves the action against the complete committed-text event using `replacement_range_utf16_units`, and applies the resulting UTF-16 range. The helper rejects underflow and ranges that split a UTF-8 character. A single committed-text event can contain several triggers; resolve the whole batch with `resolve_replacements_for_context` and apply ranges in descending start-position order (right to left), so replacing later text cannot shift the coordinates of earlier ranges. If native replacement fails or the focus changes before application, the adapter must dispatch `ReplacementFailed` so the session drops its buffered suffix rather than continuing with text that no longer matches the actual field.
7. Focus changes, disabled state, IME composition start, and native suspend/resume notifications clear the buffer so partial triggers cannot leak between fields.

The core does not install hooks, inspect windows, or write into other applications. Platform adapters own those operations and must be independently opt-in. The app persists the user's Windows input-expansion preference, but every runtime adapter instance starts disabled until the application explicitly opens the listener.

Before forwarding committed text, an adapter must provide an `InputContext` confirming that the focused control is supported and is not a secure field. Unknown focus, secure fields, and unsupported controls fail closed and clear the pending buffer. Adapters must never infer safety merely from a process name.

## Trigger semantics

- Abbreviation: match the configured suffix when the user enters its configured terminator.
- Prefix: same matching mechanics, but the configured trigger is expected to include the user's chosen prefix (for example `;;addr`). No prefix character is reserved globally.
- Hotkey: configured as a modifier chord plus one key; on Windows it is registered with the native global hotkey API and inserts the selected rule's template at the focused caret. Manual: selected from the searchable template picker and copied after explicit template action.
- Longer exact triggers win. Duplicate enabled text triggers or normalized hotkey chords in overlapping application scopes are rejected.
- Triggers must begin at the start of the current input buffer or after whitespace/punctuation. This prevents accidental expansion inside a larger word.
- The terminator is preserved; the adapter replaces only the trigger text before the cursor.

## Safety and privacy requirements for platform adapters

- Global observation is off by default and must require explicit user opt-in. The shared adapter conformance gate enforces this default-off state and clears the pending suffix whenever consent changes or the adapter stops.
- Never record or persist raw keystroke streams. Keep only the short in-memory suffix buffer needed for matching.
- Clear buffers on focus/control change, application change, lock/suspend, disabled state, and IME composition start. The core independently checks application/control identity on each committed-text event as a fallback when native focus notifications are missed.
- Do not expand in password/secure-entry controls, elevated/system prompts, terminals, remote desktop sessions, games, or applications explicitly excluded by the user.
- If the focused application or control type cannot be identified reliably, do not expand rules that depend on an exclusion list and prefer to disable the adapter.
- Do not synthesize arbitrary key sequences or execute scripts. The adapter should perform only a narrowly scoped text replacement.
- Permission failures and unsupported environments must produce a clear status; never silently fall back to broad keylogging.

## Platform considerations

- Windows: the native adapter uses UI Automation `TextEdit_TextChanged` events and `GetActiveComposition` to defer processing while an IME composition range is active. It requires a focused element exposing `TextEditPattern`, `TextPattern2` caret ranges, and writable `ValuePattern`; it checks `IsPassword`, foreground focus identity, process image name, and runtime control ID before matching. Replacement updates the control through `ValuePattern.SetValue` and restores the caret through a text range. Global hotkeys use `RegisterHotKey`/`UnregisterHotKey`; configured templates are inserted through the focused element's UIA value/text patterns, with secure/unsupported controls rejected. Supported chords are Ctrl/Alt/Shift/Win plus one alphanumeric, F1-F24, Space, Tab, Enter, or Escape key. Registration conflicts are surfaced in the input settings. Controls that do not expose every required pattern are skipped. This is intentionally a narrow compatibility subset, not universal Windows input support.
- macOS: the adapter uses the Accessibility API (`xa11y`/AXUIElement) to resolve the foreground app and focused editable control. The native global-hotkey manager is created on the GPUI event-loop thread, while focused-control inspection and template insertion run on a worker. The user must grant Accessibility permission in System Settings. Automatic abbreviation expansion remains disabled because the public accessibility event model does not expose a reliable IME marked-text/composition range.
- Linux/X11: the adapter uses AT-SPI2 to identify the foreground app and focused editable, non-password text field, and uses native X11 global-hotkey registration to insert templates at a collapsed caret. Unsupported controls and selected text are rejected. Automatic abbreviation expansion remains disabled because AT-SPI text-change events do not provide a portable IME composition signal.
- Linux/Wayland: global shortcuts use the XDG Desktop Portal `org.freedesktop.portal.GlobalShortcuts` interface. Shortcut registration is scoped to a portal session, preferred chords are offered to the compositor, the portal's accepted subset is retained, and `Activated` signals dispatch only the corresponding template. Rule changes close and recreate the session because a session can only bind once. The adapter never installs compositor-level hooks or bypasses portal policy.

## Current implementation boundary

Implemented:
- Validated rules and conflict detection.
- Platform-specific rule configuration path, atomic JSON persistence, import/export validation.
- Platform-neutral committed-text event/session state machine.
- IME composition, focus reset, grapheme-aware backspace, Unicode/CJK punctuation and boundary-aware matching.
- Replacement actions bound to the verified application/control identity snapshot, with both trigger length and distance from the final cursor for batched IME commits, plus checked helpers that resolve event-relative UTF-8 offsets into UTF-16 ranges and validate focus-bound, non-overlapping batches ordered right-to-left for safe in-place editing; failed native replacement has an explicit `ReplacementFailed` event that clears the session, preventing stale matcher state from being reused after a rejected or interrupted edit.
- Verified focus-context gate in the core; secure/unknown/unsupported contexts and missing application/control identities fail closed. Application and control identities are compared on every committed-text event, and lock/suspend events clear the pending suffix buffer.
- Adapter conformance layer: explicit capability, permission, lifecycle, and user opt-in reporting; each new adapter instance starts opted out, and dispatch is blocked until explicit opt-in.
- Windows UI Automation adapter: listens for text-edit change events, ignores non-empty active IME composition ranges, checks current focus against the event sender, rejects password/readonly/unsupported controls, resolves application identity from the process image and control identity from UIA runtime IDs, performs value-pattern replacement and restores the caret with a text range. It retains only per-control text snapshots needed to identify insertions; it does not persist or log typed text. Foreground/desktop-switch hooks, explicit WTS session logon/logoff/lock/unlock and console/remote connect/disconnect notifications, and native suspend/resume callbacks reset all pending input state.
- Windows global hotkeys: validated chord parser, duplicate-scope conflict detection, native registration/unregistration, template insertion at the current caret, and live registration-conflict status.
- macOS global hotkeys and template insertion: native hotkeys are owned by the GPUI event-loop thread; Accessibility is used to locate the focused editable control, reject password/selected-text targets, and insert at the caret.
- Linux/X11 global hotkeys and template insertion: native X11 hotkeys plus AT-SPI2 focused-control lookup and caret insertion.
- Linux/Wayland global hotkeys and template insertion: XDG Global Shortcuts Portal sessions, compositor-approved shortcut bindings, activation-signal dispatch, and session recreation when rules change.
- App settings integration: system-level expansion is disabled by default, can be enabled/disabled explicitly, and the selected preference is persisted. The listener is stopped when the app adapter is dropped.
- GPUI basic rule actions, advanced validated JSON editor, and file-picker-based JSON import/export. Import files are size-limited and validated before replacing active rules; exports use a temporary file before final placement.
- Basic manual snippet workflow: create a manual rule example and copy its replacement text through the background task runtime.
- Core search API for enabled manual templates by case-insensitive name or replacement-content query.
- GPUI searchable manual-template picker: editable search field filters enabled templates by name/content and offers direct copy; closing restores the previously active screenshot-annotation text-input state.
- GPUI per-field rule editor: edits name, trigger, replacement, allowed applications, and excluded applications separately. Candidate rules are fully validated and persisted before replacing in-memory state; failed validation or persistence leaves the original rules intact.
- Manual template renderer supports explicit `{date}`, `{time}`, and `{clipboard}` values. The core never reads the system clock or clipboard itself; callers opt in by supplying snapshots. Missing values remain literal, unknown placeholders are untouched, and rendered output is capped at 64 KiB.

Not yet implemented:
- macOS/Linux automatic abbreviation expansion: the current cross-platform accessibility APIs do not provide a reliable, portable IME composition/commit boundary. This capability is reported as unavailable, so the adapters only provide explicit hotkey template insertion.
- Linux/Wayland portal recovery after the desktop portal service itself exits; registration failures are reported and retried, but a portal service disconnect currently ends the listener and requires restarting the adapter.
- Windows UIA compatibility is intentionally limited to controls exposing TextEditPattern, TextPattern2 caret ranges, and writable ValuePattern. Unsupported controls fail closed.
- Manual template copy supplies local date/time snapshots. The app also offers a separate, default-off clipboard-variable permission; when enabled, it reads one clipboard snapshot only after the user explicitly copies a template, without background monitoring or history writes.
