# NewTools3000

Tools3000 的独立 Rust + GPUI 重构版本。本仓库与原版 `DawnGod/Tools3000` 分离，所有新实现都在本仓库进行。

> 当前状态：GPUI 桌面应用迁移已启动；共享 Rust Core、配置存储、后台任务运行时、截图标注、OCR 基础流程、输入规则管理、多类型剪贴板历史（文本/富文本/图片/文件）、HTTP/HTTPS 下载引擎，以及本地 CLI/MCP 已在代码库中。截图、OCR、剪贴板和下载管理已接入主要 GPUI 工作流；跨平台实机验收与集中 CI 仍待进行。QuickLook 已从产品范围中移除。

## 技术方向

- **Rust**：应用入口、模块系统、配置、任务调度、事件总线和功能数据层。
- **GPUI**：桌面窗口、导航、设置中心和功能页面。GPUI 固定到上游 Zed 仓库的明确 Git revision，避免跟随不稳定的主分支漂移。
- **Windows API（优先 Rust bindings）**：截图、全局输入、剪贴板和系统集成。
- **C++（按需保留）**：仅在成熟实现确实有价值时，通过窄小 C ABI 边界复用。
- **下载管理**：独立 HTTP/HTTPS 下载引擎已实现任务持久化、断点续传、取消恢复与安全落盘；不引入 FluxDown 桌面客户端。

## Workspace

| Crate | Responsibility |
|---|---|
| `newtools3000` | GPUI desktop application and presentation |
| `newtools-core` | configuration persistence, task runtime, cancellation and events |
| `newtools-search` | current cancellable fuzzy filesystem search; no planned expansion |
| `newtools-clipboard` | opt-in local multi-format clipboard history, groups and merge |
| `newtools-download` | persistent HTTP/HTTPS downloads with resumable partial files |
| `newtools-cli` | local CLI and read-only stdio MCP server |

## 当前已有功能

- GPUI 应用入口与第一阶段主窗口/导航布局（迁移进行中）。
- 配置文件加载、默认配置恢复与 schema version。
- 后台任务线程、进度事件、取消令牌和 panic 隔离。
- 用户主目录内的模糊文件/文件夹搜索；后台执行，可取消。
- 本地多类型剪贴板历史（默认关闭）：文本、富文本、图片与文件路径列表；支持独立采集权限、搜索、固定、收藏、分组创建/重命名/删除、记录分配、原格式复制和文本合并。
- 独立 CLI：文件搜索与 stdio MCP 服务；MCP 目前只开放只读的 `search_files` 工具。

## 已明确不纳入范围

- QuickLook、文件预览和文件管理。
- 应用/书签/命令启动器及后续搜索增强。
- 窗口管理与桌面管理。
- 系统监控、进程管理、服务管理、启动项管理。
- 配置备份、配置同步和插件系统。

现有文件名搜索保留为当前代码能力，但不继续扩展成搜索与启动器产品线。

## 暂定开发方向

- 截图、标注、滚动长截图。
- OCR、文本提取与翻译（已支持最近截图及导入 PNG/JPEG 图片进行离线识别；翻译仍待实现）。
- 剪贴板历史的图片缩略图、文件图标及分组编辑 UI。
- 文本扩展器（系统级平台适配仍待完成）。
- 下载管理：补齐 GPUI 任务界面、并发调度、限速和多连接分段下载。

## 功能路线图

当前范围、明确排除项、待确认方向与技术边界见 [docs/ROADMAP.md](docs/ROADMAP.md)。

## 开发

需要最新 stable Rust（GPUI 跟随最新 stable 工具链）：

```powershell
cargo fmt --all
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p newtools3000
cargo run -p newtools-cli -- search <query>
cargo run -p newtools-cli -- download add <url> <directory>
cargo run -p newtools-cli -- download list
cargo run -p newtools-cli -- download show <id>
cargo run -p newtools-cli -- download run <id> [2|4|8|16]
cargo run -p newtools-cli -- download remove <id> [--keep-partial]
cargo build --release -p newtools3000 -p newtools-cli
```

GPUI 处于 pre-1.0 活跃开发阶段，可能存在破坏性 API 变化；本仓库使用固定 Git revision 管理依赖升级。

## 参考项目

- 原版：<https://github.com/DawnGod/Tools3000>
- GPUI：<https://github.com/zed-industries/zed/tree/main/crates/gpui>
- FluxDown：<https://github.com/zerx-lab/FluxDown>
- 本项目：<https://github.com/DawnGod/NewTools3000>
