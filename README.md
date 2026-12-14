# NewTools3000

Tools3000 的独立 Rust + egui 重构版本。此仓库与原版 `DawnGod/Tools3000` 分离，所有新实现都在本仓库进行。

> 当前状态：**基础桌面 UI 框架**。目前不是完整功能替代品；模块页面会明确显示引擎接入状态，不会用静态演示数据伪装真实能力。

## 技术方向

- **Rust**：应用入口、模块系统、配置、任务调度、事件总线、搜索与数据层。
- **egui / eframe**：主窗口、导航、设置中心和功能页面。
- **Windows API（优先 Rust bindings）**：窗口管理、全局输入、剪贴板、系统集成。
- **C++（按需保留）**：仅在现有成熟实现难以安全、经济地迁移时，通过窄小的 C ABI 边界复用；不把 C++ 对象或异常跨越 FFI。
- **CLI**：后续与 GUI 共用 Rust Core。

## 开发

需要 Rust stable（Edition 2024 支持）：

```powershell
cargo run -p newtools3000
cargo check --workspace
cargo test --workspace
cargo build --release -p newtools3000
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
