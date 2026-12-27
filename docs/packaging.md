# 打包与发布

本文记录 `pi-coding-agent-desktop` 的发布触发方式、三端安装包结构、图标生成与包名约定。
模块分工见 [AGENTS.md](../AGENTS.md)，运行环境见 [architecture.md](architecture.md)。

## 1. 发布触发

[release.yml](../.github/workflows/release.yml) 在推送 `v主版本.次版本.修订号` 标签或手动发布 GitHub Release 时触发，不响应普通分支推送或拉取请求。标签须与 Cargo 包版本一致。工作流并行构建 Linux、Windows 与 macOS 产物，核对安装包并生成 `SHA256SUMS`。标签推送触发时，工作流使用附注标签中的说明创建 Release 并上传产物；手动发布触发时，仅向已有 Release 上传产物。

所有打包脚本均从 [Cargo.toml](../Cargo.toml) 的 `[package] version` 读取版本号，不依赖命令行参数或 Release 标签传入版本。

## 2. 包名与标识

为避免与已有 `pi-desktop` 同类项目冲突，所有发行包统一使用以下名称与标识：

| 项目 | 取值 |
| --- | --- |
| Cargo 包名与可执行文件名 | `pi-coding-agent-desktop` |
| 显示名称 | `Pi Desktop` |
| Linux 包名 / desktop 文件名 | `pi-coding-agent-desktop` |
| Windows 卸载注册键 | `PiCodingAgentDesktop` |
| macOS Bundle Identifier | `io.github.a2559fb.pi-coding-agent-desktop` |
| 应用图标源文件 | [assets/icons/app-icon.svg](../assets/icons/app-icon.svg) |

Rust 库目标名仍为 `pi_desktop`，以保持源码与集成测试中的 crate 引用不变。运行应用需要系统中已安装并可执行 Pi CLI（`pi`）。

## 3. 产物与包结构

- **Linux**（`ubuntu-22.04` 构建，x86_64，使用 nFPM）：
  - `.deb`、`.rpm`、`.pkg.tar.zst`（Arch），共用 [nfpm.yaml](../packaging/linux/nfpm.yaml) 配置
  - 二进制安装至 `/usr/bin/pi-coding-agent-desktop`
  - 桥接扩展安装至 `/usr/share/pi-coding-agent-desktop/extensions/pi-desktop-bridge/`
  - desktop 入口安装至 `/usr/share/applications/pi-coding-agent-desktop.desktop`
  - 图标安装至 `/usr/share/icons/hicolor/<size>x<size>/apps/` 与 `scalable/apps/`
- **Windows**（x64，使用 Inno Setup 6）：按用户安装到 `%LOCALAPPDATA%\Programs\Pi Desktop`，包含可执行文件、桥接扩展、快捷方式、卸载程序与 Windows 资源图标。
- **macOS**（Universal，使用 `lipo` 与 `hdiutil`）：`aarch64-apple-darwin` 与 `x86_64-apple-darwin` 在打包脚本内通过 `lipo` 合并为一个二进制，封装为 `Pi Desktop.app` 并用 `hdiutil` 制作 DMG（含 Applications 链接）。未配置 Developer ID 时使用 ad-hoc 签名。

各平台安装包内的桥接扩展位置均被 [platform.rs](../src/platform.rs) 的可执行文件相邻目录、`Resources`、`/usr/share/<app>` 等候选路径覆盖。

## 4. 图标与脚本

- [assets/icons/app-icon.svg](../assets/icons/app-icon.svg) 为带背景的应用图标源文件，仅用于窗口图标、托盘图标和安装包/桌面图标，不替换界面内部其它单色图标。
- 运行 `packaging/icons/build-icons.sh` 生成 `assets/icons/app/` 下 16–1024 像素 PNG、Windows `.ico` 与 macOS `.icns`。
- `packaging/linux/package.sh [binary] [out-dir]`：调用 nFPM 生成 deb/rpm/Arch 包，可用 `PACKAGE_FORMATS` 选择格式。
- `packaging/macos/package.sh [arm64-binary] [x86_64-binary] [out-dir]`：使用 `lipo` 合并 Universal 二进制并生成 `.app` 与 DMG。
- `packaging/windows/package.ps1 [-Binary <path>] [-OutDir <dir>]` 与 `packaging/windows/installer.iss`：调用 Inno Setup 6 的 `ISCC.exe` 生成 Windows 安装包。
