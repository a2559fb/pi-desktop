# Pi Desktop

基于 Rust 与 Slint 构建的跨平台原生桌面端 Pi Desktop，通过内置桥接扩展与 `pi --mode rpc` 通信并保持对 Pi 插件生态的完整兼容。

## 构建与运行

需要预先安装 Rust 工具链、Node.js 与 `pi` CLI。

```sh
# 构建 Debug 版
cargo build

# 构建 Release 版
cargo build --release

# 启动桌面端
./target/release/pi-coding-agent-desktop

# 离屏导出 UI 预览帧（PPM）
./target/release/pi-coding-agent-desktop --render-preview /tmp/pi-desktop-preview
```

离线环境若已缓存预编译 Skia 压缩包，可通过 `SKIA_BINARIES_URL="file://<缓存包绝对路径>"` 执行 `cargo build --release --offline`。

## 打包与发布

推送正式版本标签或发布 GitHub Release 时，[release.yml](.github/workflows/release.yml) 会自动构建并上传 Linux（deb / rpm / Arch `pkg.tar.zst`）、Windows（Inno Setup 6 安装包）与 macOS（Universal DMG）产物。包名统一使用 `pi-coding-agent-desktop`，详见 [打包与发布文档](docs/packaging.md)。

应用图标源文件为 [assets/icons/app-icon.svg](assets/icons/app-icon.svg)，可通过 `packaging/icons/build-icons.sh` 重新生成各尺寸 PNG、ICO 与 ICNS。

## 测试

```sh
# 伴生桥接扩展单元测试与真实 pi RPC 集成测试
node --test extensions/pi-desktop-bridge/test/*.test.mjs

# Rust 单元测试、Slint 编译与会话池集成测试
cargo test --offline
```

## 文档

- [开发指南（AGENTS.md）](AGENTS.md)
- [更新日志（CHANGELOG.md）](CHANGELOG.md)
- [架构、桥接协议与数据约定](docs/architecture.md)
- [工作台与可选 Pi 扩展](docs/workbench.md)
- [界面架构、渲染后端与 Slint 约定](docs/frontend.md)
- [错误处理、日志与安全边界](docs/errors.md)
- [仓库文档规范](docs/documentation.md)

## 路线图

1. 基础对话与多会话工作流
2. 设置体系、动态模型目录与扩展生态完善
3. 跨平台打包与分发（GitHub Release 自动构建）

## 鸣谢

1. [pi](https://github.com/badlogic/pi-mono)：核心编码代理 CLI 与 RPC 协议
2. [Slint](https://slint.dev/)：原生跨平台 GUI 框架与 Skia 渲染器
3. [Tokio](https://tokio.rs/)：异步运行时与子进程管理
4. [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark)：Markdown 解析
5. [Serde](https://serde.rs/) / `serde_json`：数据序列化与 JSON 解析
6. [arboard](https://github.com/1Password/arboard)：跨平台剪贴板
7. [chrono](https://github.com/chronotope/chrono)：时间处理
8. [tracing](https://github.com/tokio-rs/tracing)：结构化日志
