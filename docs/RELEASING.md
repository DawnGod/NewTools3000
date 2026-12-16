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

## 重要说明

- Windows 发布包包含经过 SHA-256 校验的 MNN DLL；其他平台使用各自目标平台的 OCR 运行时依赖。
- macOS 产物目前是未签名、未公证的应用包。首次运行可能受到 Gatekeeper 提示；正式公开分发前应配置 Developer ID 签名和公证。
- Linux 包是可执行文件归档，不是 DEB/RPM；目标系统仍需安装 GPUI/图形栈所需的系统共享库。
- 本工作流使用 GitHub Actions macOS 15 ARM64 与 macOS 15 Intel runner，构建 x86_64 Windows、x86_64 Linux、macOS arm64 与 x86_64；不代表已完成各发行版/桌面环境的实机兼容性验收。
