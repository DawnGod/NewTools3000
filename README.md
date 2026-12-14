# NewTools3000

Tools3000 的独立 Rust + egui 重构版本。此仓库与原版 `DawnGod/Tools3000` 分离，所有新实现都在本仓库进行。

> 当前状态：基础桌面 UI、共享 Rust Core、配置存储、后台任务运行时、文件搜索与 QuickLook 首批能力已进入代码库，其他模块仍在迁移中。

## 技术方向

- **Rust**：应用入口、模块系统、配置、任务调度、事件总线、搜索与数据层。
- **egui / eframe**：主窗口、导航、设置中心和功能页面。
- **Windows API（优先 Rust bindings）**：窗口管理、全局输入、剪贴板、系统集成。
- **C++（按需保留）**：仅在现有成熟实现难以安全、经济地迁移时，通过窄小的 C ABI 边界复用；不把 C++ 对象或异常跨越 FFI。
- **CLI**：后续与 GUI 共用 Rust Core。

## Workspace

| Crate | Responsibility |
|---|---|
| `newtools3000` | egui desktop application and presentation |
| `newtools-core` | configuration persistence, task runtime, cancellation and events |
| `newtools-search` | cancellable fuzzy filesystem search |
| `newtools-clipboard` | opt-in local text clipboard history |
| `newtools-quicklook` | bounded, read-only file previews |
| `newtools-cli` | local CLI and read-only stdio MCP server |

## 当前可用功能

- egui 桌面主窗口、模块导航和功能状态入口。
- 配置文件加载、默认配置恢复与 schema version。
- 后台任务线程、进度事件、取消令牌和 panic 隔离。
- 用户主目录内的模糊文件/文件夹搜索；搜索在后台运行，可取消。
- 本地文本剪贴板历史（默认关闭，用户主动启用后才记录）。
- QuickLook：常见位图图片预览（限制尺寸与像素预算）、UTF-8 文本限量只读预览、ZIP 中央目录浏览（不解压）。
- Office 内容预览：DOCX 正文、XLSX 工作表单元格、PPTX 幻灯片文本；限制单个 XML 2 MiB、总解压读取 8 MiB、文本 256 KiB，不执行宏、不写入磁盘。
- 文件可通过原生文件选择器、拖放或路径输入打开；搜索结果可通过系统默认程序打开。
- 独立 CLI：支持用户目录文件搜索、受限只读预览，以及 stdio MCP 服务（仅开放搜索和预览工具）。MCP 路径限定在当前用户主目录，并拒绝常见密钥/凭据目录和文件。

PDF、媒体、旧版二进制 Office 与 OpenDocument 格式目前只识别类型，尚未接入内容解码器。其他功能入口目前仅展示状态，不会伪装成已完成的系统能力。

## 功能迁移路线图

完整的原版 28 项能力对照、当前实现状态、Rust/C++ 技术边界与分阶段计划见 [docs/ROADMAP.md](docs/ROADMAP.md)。

## 开发

需要 Rust stable（Edition 2024 支持）：

```powershell
cargo fmt --all
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p newtools3000
cargo build --release -p newtools3000 -p newtools-cli
```

## 功能迁移原则

1. 以原版 Tools3000 v1.6.x 的实际功能与行为为基准，不以旧 UI 的实现方式为约束。
2. 先建立共享 Rust Core 和稳定模块契约，再逐个迁移功能。
3. 系统级功能必须使用真实 Windows API，并覆盖权限、会话隔离、热键冲突、DPI、多显示器和异常退出。
4. UI 不直接执行耗时 I/O；搜索、OCR、索引、媒体处理均通过后台任务与可取消消息通道。
5. 每个模块都有明确的实现状态、测试与性能基线；未实现功能不得显示为可用。

## 参考项目

- 原版：<https://github.com/DawnGod/Tools3000>
- 本项目：<https://github.com/DawnGod/NewTools3000>
