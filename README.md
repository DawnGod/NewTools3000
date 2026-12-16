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
- 独立 CLI：文件搜索与 stdio MCP 服务；MCP 提供只读的 `search_files`、`list_downloads` 与 `get_download` 工具；下载查询不返回源 URL。

## 已明确不纳入范围

- QuickLook、文件预览和文件管理。
- 应用/书签/命令启动器及后续搜索增强。
- 窗口管理与桌面管理。
- 系统监控、进程管理、服务管理、启动项管理。
- 配置备份、配置同步和插件系统。

现有文件名搜索保留为当前代码能力，但不继续扩展成搜索与启动器产品线。

## 当前功能状态

- 截图与标注：支持多显示器捕获、标注对象编辑、文字字体属性、撤销/重做和手动滚动长截图；跨平台拖拽交互仍需真实桌面验收。
- OCR：支持离线 PP-OCRv6 small、模型按需安装、导入 PNG/JPEG、原图与文本框双向定位、区域追加识别、结果编辑/排序/批量操作和 TXT/JSON 导出；支持可持久化的方向、灰度、对比度、小字放大、二值化和处理尺寸设置。图像预处理与识别均在后台运行。新增本地语料评估 API，可输出 CER/WER、整段匹配率、逐图耗时和置信度报告；不上传图片或文本。自动倾斜/透视校正尚未纳入已支持能力。真实样本准确率与设备性能仍待使用自有语料验收；翻译 provider 尚待确定。详细使用说明见 [OCR 工作流](docs/OCR_WORKFLOW.md)。
- 剪贴板：支持本地文本/HTML/图片/文件列表历史、独立采集权限、搜索、收藏、分组管理、合并、图片缩略图和文件类型图标；平台级兼容性仍需实机验收。
- 输入增强：支持规则管理、手动模板和 Windows/macOS/Linux X11/Wayland 全局快捷键插入；自动缩写展开目前只在 Windows 启用，macOS/Linux 等待可靠 IME 提交事件接口。
- 下载管理：支持持久化队列、断点续传、分段下载、共享全局限速、速度/ETA、取消/删除、完成通知和 CLI 查看/运行/删除。

## MCP 工具

stdio JSON-RPC MCP 服务目前开放只读工具：`search_files`（模糊搜索文件名）、`list_downloads`（列出本地下载任务）和 `get_download`（查询单个任务）。服务端执行 `initialize` / `notifications/initialized` 生命周期门控，校验初始化元数据和工具调用参数；只声明实际支持的 tools 能力。下载工具仅返回任务状态、文件名、目标路径、字节进度、创建时间和错误标记（不返回原始错误文本），不暴露源 URL，也不提供启动、暂停、删除等写操作。协议、隐私边界和启动方式见 [MCP 服务文档](docs/MCP_SERVER.md)。

## 功能路线图

当前范围、明确排除项、待确认方向与技术边界见 [docs/ROADMAP.md](docs/ROADMAP.md)。剪贴板真实桌面测试步骤见 [docs/CLIPBOARD_PLATFORM_QA.md](docs/CLIPBOARD_PLATFORM_QA.md)。多平台发布流程见 [docs/RELEASING.md](docs/RELEASING.md)。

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
cargo run -p newtools-cli -- ocr evaluate <model-directory> <dataset.json> [report.json]
cargo build --release -p newtools3000 -p newtools-cli
```

GPUI 处于 pre-1.0 活跃开发阶段，可能存在破坏性 API 变化；本仓库使用固定 Git revision 管理依赖升级。

## 参考项目

- 原版：<https://github.com/DawnGod/Tools3000>
- GPUI：<https://github.com/zed-industries/zed/tree/main/crates/gpui>
- FluxDown：<https://github.com/zerx-lab/FluxDown>
- 本项目：<https://github.com/DawnGod/NewTools3000>

### OCR 语料评估 CLI

可使用本地 PP-OCRv6 small 模型和自有 JSON 语料清单运行离线评估；图片与参考文本不会上传：

```sh
newtools3000-cli ocr validate <dataset.json>
newtools3000-cli ocr evaluate <model-directory> <dataset.json> [report.json] [--options options.json]
```

不指定报告路径时，完整 JSON 报告输出到标准输出；指定路径时仅创建新文件，不覆盖已有文件。评估支持从 JSON 选项文件读取旋转、灰度、对比度、放大、最大边长和二值化设置，示例见 [OCR_OPTIONS.example.json](docs/OCR_OPTIONS.example.json)。指标包括整段匹配率、CER、空白分词 WER、逐图耗时和置信度。模型目录应直接包含 `PP-OCRv6_small_det.mnn`、`PP-OCRv6_small_rec.mnn` 与 `ppocr_keys_v6_small.txt`。
