# NewTools3000 Architecture

## Product boundary

NewTools3000 is a clean Rust implementation with GPUI as its desktop presentation layer. The original repository is a behavioral reference only; this repository owns the new implementation.

The following areas are explicitly excluded and must not return as modules or navigation destinations:
- QuickLook, file management and file preview;
- search/launcher expansion (the existing basic filename search remains as-is);
- window and desktop management;
- system monitoring, process/service/startup management;
- configuration backup and synchronization;
- plugin system.

## Target architecture

```text
GPUI Desktop Application
  ├── Window shell, navigation and feature views
  ├── View state and user interaction
  └── Presentation of typed state/events
          │ commands + events
          ▼
Rust Application Core
  ├── Versioned configuration storage
  ├── Background task runtime and cancellation
  ├── Progress and lifecycle events
  └── Feature service interfaces
          │ traits / narrow FFI where justified
          ▼
Feature Engines
  ├── Existing filename search crate (scope frozen)
  ├── Opt-in local text clipboard history
  ├── Primary-screen capture engine (XCap)
  ├── OCR engine (planned: ocr-rs + MNN; model-managed, background-only)
  ├── Future input engines
  └── Future download engine integration
```

## Language and dependency boundary

Rust is the default for new code. GPUI is responsible for rendering and interaction; filesystem traversal, downloads, OCR, media processing and other long-running work must run in background tasks.

C++ may be retained only when a mature or performance-sensitive subsystem makes rewriting disproportionately risky. Any retained component must expose a narrow, versioned C ABI with explicit ownership, buffer lengths, UTF-8 strings and error codes. Never pass C++ exceptions, STL types or compiler-specific objects across FFI.

## Current implementation

- GPUI application entry point, main window and interactive page navigation.
- Settings view loads and persists theme, language, startup, tray, notification and clipboard-history preferences. Dark, light and system appearance are applied by the GPUI view; language localization and OS startup/tray/notification integration remain follow-up work.
- Rust Core configuration persistence with schema versioning and atomic file replacement.
- Background task runtime with progress events, cancellation and panic isolation.
- Basic fuzzy filename/folder search with cancellation. Its product scope is frozen.
- Local text clipboard history backed by SQLite, including deduplication, pinning, deletion, copy-back to the system clipboard and clearing unpinned entries. The GPUI page runs these operations through CoreRuntime background tasks.
- Opt-in system text clipboard monitoring. It starts only when the persisted preference is enabled, emits Core events on capture, and refreshes the GPUI history view. Recording remains disabled by default.
- Primary-monitor full-screen and coordinate-based region screenshots through XCap, saved as PNG under the user's Pictures/NewTools3000/Captures directory. Capture runs through CoreRuntime rather than blocking GPUI. Region bounds are validated against monitor dimensions, and the capture workspace displays a preview of the most recent saved screenshot. Drag-to-select overlays, window capture, annotation and scrolling capture remain unimplemented.
- Basic CLI search command and read-only stdio MCP search tool.

A feature is not considered integrated merely because its crate exists or a navigation item is visible. UI pages must clearly distinguish implemented behavior from planned work and must not expose fake operations.

## GPUI presentation rules

- GPUI views must remain responsive; blocking I/O and expensive processing belong in background tasks.
- Long-running operations expose cancellation and progress where appropriate.
- Loading, empty, error, permission-denied and unsupported states must be explicit.
- Do not show fake search hits, fake OCR results or success notifications for unimplemented operations.
- Keep view state in GPUI entities and notify the UI when state changes.
- Preserve keyboard accessibility, high-DPI behavior, reduced-motion preferences and localization as the UI matures.

## Feature direction

Planned areas are documented in [ROADMAP.md](ROADMAP.md). The download manager will evaluate FluxDown's engine/API boundary; its GPUI desktop client is not part of this project. License compatibility and platform support must be reviewed before code reuse or dependency adoption.
