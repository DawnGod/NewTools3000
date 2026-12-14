# NewTools3000 Architecture

## 1. Product boundary

NewTools3000 is a clean implementation of the Tools3000 product, not a UI-only port. The original repository remains the behavioral and feature reference. This repository owns all new code and may evolve its internal architecture independently.

## 2. Target architecture

```text
egui Presentation
  ├── Main shell / navigation / settings
  ├── Search / clipboard / QuickLook views
  └── Capture / OCR / window manager views
          │ typed commands + events
          ▼
Rust Application Core
  ├── Module registry and lifecycle
  ├── Configuration and migrations
  ├── Task scheduler / cancellation / progress
  ├── Event bus and diagnostics
  ├── Persistence and cache policy
  └── CLI and automation interfaces
          │ traits / narrow FFI
          ▼
Platform and Feature Engines
  ├── Rust-first Windows API implementations
  ├── Rust libraries for parsing, indexing and storage
  └── Optional C++ compatibility adapters
```

## 3. Language boundary

Rust is the default for new code. Prefer the `windows` crate and safe Rust wrappers for Win32, COM and Direct2D/DirectComposition where the bindings are mature enough.

C++ may remain for performance-sensitive or highly mature subsystems where rewriting would introduce disproportionate risk (for example complex capture/rendering pipelines). Any retained C++ component must:
- expose a versioned, opaque-handle C ABI;
- own its resources on the same side that creates them;
- use explicit buffer lengths and UTF-8 at the boundary;
- translate all exceptions into error codes;
- never pass STL, Qt/COM smart pointers, C++ exceptions or compiler-specific types across FFI;
- have lifecycle, threading and cancellation contracts documented.

Do not retain C++ merely because the original implementation used it.

## 4. Module migration order

### Foundation
- application lifecycle, structured logging and crash reporting;
- typed module registry and dependency graph;
- configuration schema, migrations and atomic persistence;
- task runtime with progress, cancellation and bounded concurrency;
- diagnostics and benchmark harness.

### Daily workflow
- file/app/command/bookmark search;
- clipboard history and persistence;
- QuickLook preview;
- text expander.

### Windows integration
- tray and global shortcuts;
- keyboard remapper and mouse gestures;
- file locksmith;
- window manager and workspaces.

### Media and capture
- screenshot capture, markup and pinning;
- screen recording and studio;
- OCR and in-place translation.

This order is a dependency-aware proposal, not a claim that these features are already implemented.

## 5. UI rules

- UI is a presentation layer; no filesystem scans, OCR, encoding, or process enumeration on the egui frame thread.
- All long-running operations use background tasks with cancellation and progress events.
- Show empty, loading, error, permission-denied and unsupported states explicitly.
- Do not display fake search hits, fake OCR output or success toasts for unimplemented operations.
- Preserve keyboard accessibility, high-DPI behavior, reduced-motion preferences and localization.
- Avoid an unmodified egui demo aesthetic: use a consistent spacing scale, typography, icon set, navigation hierarchy, component states and restrained color system.

## 6. Current implementation

The current baseline contains the eframe application shell, dark visual tokens, module navigation, versioned configuration storage, a cancellable background task runtime, a Rust fuzzy filesystem search crate, and an opt-in text clipboard history crate backed by SQLite. Search runs off the UI thread and opens selected results with the operating system's default handler. Clipboard capture is disabled by default, stores text only, retains up to 500 unpinned items, and supports pin/delete/clear. Other original feature engines are not wired yet.
