# pi-desktop 开发指南

本文件适用于 `pi-desktop` 仓库，是项目架构、开发、界面、测试与文档规范的统一入口。
依赖版本查 [Cargo.toml](Cargo.toml)，用户可见变更记录查 [CHANGELOG.md](CHANGELOG.md)；不在本文和 `docs/` 中维护版本号、文件计数或源码行号。
保留工作区已有改动，避免顺手重排无关代码。

### 开发文档索引

| 文档 | 内容 |
| --- | --- |
| [architecture.md](docs/architecture.md) | 进程拓扑、桥接协议、配置作用域、动态模型同步、独立对话与环境变量 |
| [workbench.md](docs/workbench.md) | 工作台与可选扩展、文件历史、记忆、审批与模型调用边界 |
| [frontend.md](docs/frontend.md) | Skia 渲染后端、字体补丁、无边框窗口、对话排版、渐进加载与浮层规范 |
| [design-system.md](docs/design-system.md) | 统一视觉令牌、复用组件原语、浮窗与通知边界及自动化卫生检查 |
| [errors.md](docs/errors.md) | 错误分层与传播、非阻塞提示、异步失效保护、日志与敏感信息安全边界 |
| [documentation.md](docs/documentation.md) | 仓库文档分类、边界、格式约定与维护检查清单 |
| [packaging.md](docs/packaging.md) | 发布触发条件、跨平台安装包、应用图标与包名约定 |
| [patches/README.md](patches/README.md) | `i-slint-core` 最小本地补丁说明 |

## 模块分工

`pi-desktop` 采用 Rust 2024、Tokio、Slint 与 TypeScript 伴生扩展分层实现。核心库（`src/lib.rs`）不依赖 Slint 类型，所有 Slint 模型构建与窗口状态同步集中于 [ui_bridge.rs](src/ui_bridge.rs)。

| 模块 | 负责 | 修改入口 |
| --- | --- | --- |
| [src/lib.rs](src/lib.rs) | 协议类型、RPC 客户端、会话池、状态机、状态条、Markdown 切片与平台能力 | `protocol.rs`、`rpc_client.rs`、`session_pool.rs`、`state.rs`、`status_bar.rs`、`markdown.rs`、`platform.rs` |
| [src/main.rs](src/main.rs) | 渲染后端选择、窗口初始化、关闭退出编排及 `--render-preview` 离屏导出 | `main.rs` |
| [src/ui_bridge.rs](src/ui_bridge.rs) | Tokio 后台事件循环、命令分发、事件合并刷新与 Slint 模型转换 | `ui_bridge.rs` |
| [ui/](ui/) | Slint 页面、公共控件、浮层、弹窗、主题令牌与共享数据结构 | [app.slint](ui/app.slint)、[theme.slint](ui/theme.slint)、[types.slint](ui/types.slint)、`components/` |
| [extensions/pi-desktop-bridge/](extensions/pi-desktop-bridge/) | 伴生 Pi 扩展包，提供 `/desktop:*` 桥接命令、配置原子读写、统计与遥测 | `src/index.ts` 及对应模块 |
| [patches/i-slint-core/](patches/i-slint-core/) | 修复行内代码胶囊拆分与通用字体族映射的本地补丁 | 见 [patches/README.md](patches/README.md) |
| [tests/](tests/) 与 `extensions/pi-desktop-bridge/test/` | Rust 集成测试与桥接扩展单元/真实 RPC 契约测试 | `core_tests.rs`、`bridge.test.mjs`、`harness.test.mjs` |

## 运行时与消息

1. [main.rs](src/main.rs) 在 Linux 且未设置 `SLINT_BACKEND` 时优先选择 `skia-opengl` 渲染器，创建 `MainWindow`，绑定最小化/最大化/关闭回调并启动后台控制器。
2. [ui_bridge.rs](src/ui_bridge.rs) 在独立线程创建 Tokio 多线程运行时，Slint 回调通过无界 MPSC 通道发送 `UiCommand`；`run_event_loop` 用 `tokio::select!` 复路监听 `PoolEvent`、`UiCommand` 与定期刷新（合并更新对话/状态条/侧栏）。
3. 所有 UI 属性与模型更新通过 `slint::invoke_from_event_loop` 持有 `Weak<MainWindow>` 回到 UI 线程；异步结果到达前校验目标会话与视图是否仍有效。
4. 关闭主窗口默认仅隐藏窗口，应用通过系统托盘在后台继续运行会话进程；经托盘菜单退出时发送 `UiCommand::Shutdown` 中断后台循环并退出事件循环，由 `SessionPool::shutdown_all()` 并行终止全部子进程。任务完成或会话中断时由平台层发送系统通知。
5. 耗时 I/O、子进程启动、目录枚举和统计扫描不得阻塞 Slint UI 线程。

## 架构与数据硬规范

完整细则见 [架构、桥接协议与数据约定](docs/architecture.md) 与 [错误处理、日志与安全边界](docs/errors.md)。

- **不修改 Pi 核心**：每个会话以真实 `pi --mode rpc` 子进程运行，禁止传递 `--no-extensions`，保持对用户扩展、包、技能与 MCP 服务的完整兼容。
- **桥接扩展自包含与休眠保护**：`pi-desktop-bridge` 仅在 `PI_DESKTOP_BRIDGE=1` 时激活；不依赖任何第三方扩展，不读写 `footer.json`，不硬编码第三方扩展名称；额度模块仅保留明确列出的内置 provider 适配表。
- **敏感信息零暴露**：严禁读取、序列化、记录或展示 `auth.json` 凭据；模型目录返回的字面量 API Key 必须脱敏；配置文件写入使用原子合并并保留未知键。
- **严格 LF JSONL 帧格式**：RPC stdin/stdout 仅以 `\n` 分隔记录，不得按 `U+2028`、`U+2029` 或其他 Unicode 分隔符断行。
- **动态模型实时一致**：以 `modelRegistry` 作为可用模型实时来源，配合 `modelsSignature` 摘要变化检测、打开选择器时的 stale-while-revalidate 刷新及优先活跃会话 worker 查询目录。
- **独立对话与项目隔离**：独立对话存放在 `~/.pi/agent/pi-desktop-conversations/`，与 Projects 分组区分；新建草稿在发送首条消息后再进入侧栏列表。

## 界面与渲染硬规范

完整细则见 [界面架构、渲染后端与 Slint 约定](docs/frontend.md)。

- **渲染后端**：默认启用 Skia（`default = ["skia"]`），Linux 未显式指定 `SLINT_BACKEND` 时优先 `skia-opengl` 以避免 Vulkan/`wgpu` 退出卡顿；保留软件渲染器以支持 `--render-preview`。
- **中性无边框设计**：统一复用 [theme.slint](ui/theme.slint) 中的 `Theme` 令牌；`TitleBar` 右侧仅保留最小化、最大化/还原、关闭三个窗口管理按钮；仅图标或紧凑按钮通过 `TooltipHub` 与顶层 `TooltipOverlay` 提供悬浮提示。
- **滚动与折行约束**：`MessageList` 的 `ScrollView` 必须同时显式绑定 `content-width` 与 `content-height`，文本与代码块容器统一声明 `min-width: 0px` 与裁剪边界，防止长无空格文本导致整体右移或禁用垂直滚动。
- **渐进加载与回底**：对话打开时按尾窗口切片仅解析最新轮次并在布局稳定后滚动到底部，接近顶部滚动或点击顶部按钮时按批向上加载并补偿视口位置。
- **设置自动保存与弹窗**：开关、下拉项与 `FlatInput::committed` 静默自动保存（仅失败时弹出错误提示）；添加/配置模型使用居中可滚动的 `ModelConfigModal`；原始 JSON（`mcp.json`）及多字段创建表单保留显式保存按钮。对话内部消息与交互（`/` 命令输出卡片、扩展提问与权限审批、`todo`）使用卡片或输入框上方停靠区域；对话卡片绑定会话，切换对话时立即关闭，不保留旧卡片。全局操作（删除会话或项目、创建/切换项目输入、重命名会话、命令交互配置等）统一使用全窗口遮罩的居中模态弹窗，不随当前页面改变承载方式。`todo` 默认展开，所有任务完成后默认折叠；用户手动展开或折叠后在本次任务中保持，新任务或切换会话后恢复默认。
- **交互稳定性**：含右侧操作图标的侧栏行由单个父 `TouchArea` 包裹整行以避免悬停闪烁；可折叠标题与时间线提交行整行可点击，行内图标垂直居中、徽标文字通过布局容器居中，标签按类型分别绘制并保持紧凑；多行输入空态占位必须可点击聚焦（参考 `Composer` 与 `FlatTextArea`）；面板避免装饰性横线分隔，差异使用单一连续代码块；异步刷新/返回导航保留旧视图直到完整数据返回并一次替换，禁止先清空模型再逐项填充，返回按钮与操作互不重复；卡片与模态弹窗绑定 `height: body.preferred-height` 与 `alignment: start` 以避免异常拉伸空白；自定义无边框窗口的最大化状态直接绑定窗口真实 `maximized` 属性，以兼容窗口管理器边缘吸附或快捷键触发的最大化。

## 开发、测试与补丁规范

- Rust 代码使用 `cargo fmt` 格式化；路径统一通过配置、环境变量（`PI_BIN`、`PI_DESKTOP_BRIDGE_PATH`、`PI_CODING_AGENT_DIR`）与 `Path`/`PathBuf` 获取，禁止硬编码开发机或用户绝对路径。
- 测试必须自行创建唯一临时目录并设置 `PI_CODING_AGENT_DIR` 隔离真实 `~/.pi/agent`；离屏预览产物统一输出至 `/tmp/pi-desktop-preview/`。
- `patches/i-slint-core/` 仅保留最小必要改动；变更补丁时须同步更新 [patches/README.md](patches/README.md)。

## 文档规范

完整写作与检查细则见 [仓库文档规范](docs/documentation.md)。

- `README.md` 保持最小项目概览，总篇幅不超过 80 行，不写入操作教程与开发细节。
- `CHANGELOG.md` 以 `## 未发布` 与倒序版本二级标题记录用户可见变更，仅使用扁平无序列表，禁止 `###` 及更深层级子标题。
- `AGENTS.md` 与 `docs/*.md` 分工维护、避免大段重复；开发文档只记与当前代码一致的有效信息，不维护版本号、文件计数、源码行号或历史过程；规范表述采用客观陈述。
- 全部文档统一使用简体中文，仓库内引用使用相对路径链接，不含本机绝对路径或凭据。

## 验证清单

从仓库根目录按改动范围执行对应检查：

| 改动范围 | 验证命令 |
| --- | --- |
| 文档 | 检查 `README.md` 行数 ≤ 80、`CHANGELOG.md` 无 `###` 及更深标题、相对链接全部有效、无本机绝对路径、无尾随空白 |
| 桥接扩展 | `node --test extensions/pi-desktop-bridge/test/*.test.mjs` |
| Rust 核心与 RPC | `cargo fmt --all -- --check`、`cargo test --offline` |
| Slint 界面与渲染 | `cargo check --offline`、`cargo test --offline`，并用 `--render-preview /tmp/pi-desktop-preview` 导出关键页面截图人工核对 |
| Release 构建 | `cargo build --release --offline`（离线未下载 Skia 缓存包时设置 `SKIA_BINARIES_URL="file://<缓存包绝对路径>"`） |

涉及界面交互改动时，需核对浅色/深色主题、标题栏与输入框对齐、等宽字体显示、长无空格文本折行、垂直滚动条状态、浮层锚定与弹窗高度。交付时说明实际执行的检查与结果，不把编译通过等同于人工交互验收。
