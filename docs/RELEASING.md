# 多平台发布

正式版本通过 Git tag 触发：推送符合 `v*` 的 tag 后，GitHub Actions 会为以下目标构建并发布资产：

| 平台 | 目标 | 产物 |
|---|---|---|
| Windows | x86_64 | 便携 ZIP，包含桌面程序、CLI 和 MNN 动态运行时 |
| Linux | x86_64 | TAR.GZ，包含桌面程序和 CLI |
| macOS 15 | Apple Silicon（arm64） | ZIP，包含 .app 应用包和 CLI |
| macOS 15 | Intel（x86_64） | ZIP，包含 .app 应用包和 CLI |

## 发布步骤

1. 确认主分支 CI 通过，并检查版本号（当前由 workspace Cargo.toml 管理）。
2. 创建并推送版本 tag，例如 `v0.1.0`。
3. 在 Actions 的 **Multi-platform Release** 工作流中检查四个平台的构建。
4. 所有构建通过后，工作流自动创建 GitHub Release，上传平台压缩包和 `SHA256SUMS.txt`。

也可以通过 Actions 手动运行工作流来构建并下载各平台测试产物；手动运行不会创建 Release。

## 发布包检查

每个平台在上传 Artifact 前都会执行归档内容检查：

- Windows：解压 ZIP，确认桌面程序、CLI、MNN DLL 和 README 存在且非空。
- Linux：检查 TAR.GZ 内的预期文件、可执行权限，并确认两个二进制均为 x86_64 ELF。
- macOS：检查 Info.plist 格式、应用程序和 CLI 的可执行权限，并分别确认二进制包含当前 runner 对应架构；最后测试 ZIP 完整性。
- 正式 tag 发布时，所有平台 Artifact 汇总后生成 SHA-256 校验文件，再上传到 GitHub Release。

这些检查验证构建产物的结构和基本架构信息，不等同于在目标系统上启动 GUI、验证系统依赖或完成实机兼容性验收。发布工作流尚需通过手动 dispatch 或正式 tag 实际运行，才能确认四个平台的完整构建链路。

## 重要说明

- Windows 发布包包含经过 SHA-256 校验的 MNN DLL；Linux 与 macOS 使用 ocr-rs 提供的目标平台预编译静态 MNN 库。
- macOS 产物目前是未签名、未公证的应用包。首次运行可能受到 Gatekeeper 提示；正式公开分发前应配置 Developer ID 签名和公证。
- Linux 包是可执行文件归档，不是 DEB/RPM；目标系统仍需安装 GPUI/图形栈所需的系统共享库。
- 本工作流使用 GitHub Actions macOS 15 ARM64 与 macOS 15 Intel runner，构建 x86_64 Windows、x86_64 Linux、macOS arm64 与 x86_64；不代表已完成各发行版/桌面环境的实机兼容性验收。
