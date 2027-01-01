# 架构、桥接协议与数据约定

本文记录 `pi-desktop` 的进程拓扑、伴生桥接协议、配置作用域、动态模型同步、独立对话生命周期与环境变量约定。
模块分工与硬红线见 [AGENTS.md](../AGENTS.md)，错误与安全边界见 [errors.md](errors.md)。

## 1. 进程拓扑与会话池

[SessionPool](../src/session_pool.rs) 维护两类真实 `pi --mode rpc` 子进程：

- **控制进程（`__control__`）**：以 `--no-session` 启动，负责会话列表索引、用量统计聚合、全局/项目配置读写、会话删除与项目信任更新，并在无可用空闲会话 worker 时回退提供模型目录查询。
- **会话进程（Session Worker）**：按需启动并按会话键（`ephemeral:<uuid>` 或规范化 `.jsonl` 路径）保活，使切换项目与对话时后台流式输出不中断。超过 `maxIdleWorkers` 时按 LRU 策略淘汰空闲且无待处理扩展弹窗的进程。
- **键重映射与退出**：新建草稿收到首条回复并落盘后，`rekey_worker` 将 `ephemeral:` 键原子迁移至实际 `.jsonl` 会话路径。退出时 `shutdown_all()` 并发关闭所有会话 worker 与控制进程；[RpcWorker::shutdown](../src/rpc_client.rs) 关闭 stdin 后最多等待 `300ms`，超时则强制终止。

会话从 `agent_start` 到 `agent_settled` 保持运行；单条消息结束、工具调用间隙、重试和中止请求回执均不代表整轮结束。首次运行结束后再按真实会话路径更新进程与视图的键。断线时清理该进程的流式状态和弹窗，不自动重放发送结果不明的请求。

## 2. 伴生桥接扩展（`pi-desktop-bridge`）

[index.ts](../extensions/pi-desktop-bridge/src/index.ts) 在未设置 `PI_DESKTOP_BRIDGE=1` 时立即返回，确保不影响用户日常 CLI 使用。激活后通过 `setStatus` 状态键承载内部结构化通道（见 [protocol.ts](../extensions/pi-desktop-bridge/src/protocol.ts)）：

- `__pi_desktop__.resp`：`/desktop:<cmd> <reqId> [json]` 请求的响应封包（`{ reqId, ok, data | error }`）。
- `__pi_desktop__.telemetry`：实时遥测快照（分支、吞吐、缓存命中率、活跃工具、系统提示词估算、上下文占用与 `modelsSignature`）。
- `__pi_desktop__.event`：实时桥接事件通道（例如旁路提问流式 `side_event` 思考、工具调用、正文与结束事件）。

内部命令在前端补全菜单中经 `filter_user_commands` 隐藏（过滤 `desktop:` 前缀）。当前注册的桥接命令：

| 命令 | 职责 |
| --- | --- |
| `desktop:ping` | 健康检查与初始遥测快照 |
| `desktop:sessions` | 扫描并汇总全部项目与独立对话会话及分支 |
| `desktop:delete-session` | 删除指定会话文件（优先系统回收站） |
| `desktop:navigate-tree` | 会话树跳转与摘要导航 |
| `desktop:analytics` | 按时间范围与可选工作区聚合本地会话用量 |
| `desktop:config-get` | 读取全局、项目、模型、MCP、桌面配置与项目信任状态 |
| `desktop:config-set` | 原子合并写入目标配置并保留未知字段 |
| `desktop:reload` | 重载当前会话运行时，遥测由新运行时另行推送 |
| `desktop:workbench` | 会话进程执行[工作台操作](workbench.md)与文件检查点回退，不传输终端输入输出 |
| `desktop:set-tools` | 更新当前会话活跃工具集合 |
| `desktop:set-trust` | 更新指定目录的项目信任决策 |
| `desktop:models-catalog` | 汇总注册表模型、自定义配置、启用状态与脱敏凭据状态 |
| `desktop:models-mutate` | 执行 Provider/Model 增删改、元数据覆盖与启用切换 |
| `desktop:quota-refresh` | 通过当前运行时 `modelRegistry` 主动查询内置与自定义服务商额度并聚合返回 |

RPC 传输层（[rpc_client.rs](../src/rpc_client.rs)）严格以 LF（`\n`）分割 JSONL 帧，保留文本中的 `U+2028`/`U+2029` 字符，防止破坏合法 JSON。

## 3. 桌面端拦截的内置斜杠命令

[命令路由](../src/ui_bridge/commands.rs) 在清空草稿、标记首条消息之前区分桌面动作、Pi 资源命令和普通输入：

- `/new`、`/settings`、`/model [模型]`、`/thinking [级别]` 使用桌面端对应操作；带参数切换模型或思考级别后在输出卡片中显示结果。
- `/name [标题]`、`/session`、`/copy` 分别用于查看或修改会话名称、查看统计、复制最近回复。
- `/compact [指令]`、`/export [路径]` 分别调用压缩和 HTML 导出接口；指定 `.jsonl` 时直接将当前会话文件复制到目标路径。
- `/tree` 打开会话树；`/fork` 使用 `get_fork_messages` 提供分叉选项。`fork` 与 `clone` 都会替换进程中的活动会话。成功后重新握手并迁移 worker 的路由，保留原会话历史；`fork` 返回的原文进入新草稿，不自动发送。取消时不迁移。
- `/reload` 调用 `desktop:reload` 并重新握手。扩展在 `session_shutdown` 时撤销延迟回调，不在重载后访问旧上下文。
- 扩展命令、提示词模板及技能以 `get_commands` 为准，通过 `prompt` 交由 Pi 处理。流式期间通过 `streamingBehavior` 保留排队方式。模板与技能展开后可能触发模型调用。
- 输入 `/` 时补全菜单一次性列出全部桌面内置指令与 Pi 发现的扩展命令、模板和技能，列表具有显式内容高度、默认隐藏且悬停右侧时显示的滚动条、滚轮滚动及上下键选中项自动定位，不再截断条目。
- 命令执行结果与错误统一写入输入框上方的可关闭输出卡片（高度随短文本收紧、长文本最高 `180px` 并可滚动，支持复制），扩展命令期间由 `notify` 返回的文本也显示在该卡片，不作为系统通知发送。
- 不依赖 Pi RPC 的终端指令均在当前对话上方弹出居中命令对话框：`/login`、`/logout`、`/llama` 列出 Provider 并可进入配置器或调用 Pi 公开的 `pi auth logout` CLI（不直接读写凭据文件）；`/scoped-models` 切换 `enabledModels`；`/resume` 从会话列表打开历史会话；`/trust` 直接切换当前项目信任决策；`/mcp` 在可滚动 JSON 编辑器中保存项目或全局 `mcp.json`。`/import` 通过文件选择器调用 `switch_session` 并迁移 worker 键；`/share` 导出 HTML 并尝试通过 `gh gist create` 生成链接；`/bug` 生成不含凭据和对话正文的本地诊断报告；`/hotkeys` 与 `/changelog` 在输出卡片中展示内容；`/quit` 退出桌面端。
- 未识别的指令保留草稿并在卡片中提示，不回退为模型输入。以多级绝对路径开头的普通消息仍按文本处理。

## 4. 持久化与配置作用域

[config.ts](../extensions/pi-desktop-bridge/src/config.ts) 统一通过原子写入与递归合并保留未知键：

| 配置目标 | 路径 | 职责 |
| --- | --- | --- |
| `globalSettings` | `~/.pi/agent/settings.json` | 默认模型、思考强度、工具、重试、压缩、扩展与 `enabledModels` / `modelThinkingLevels` |
| `models` | `~/.pi/agent/models.json` | 自定义 Provider/Model 与内置模型覆盖（`modelOverrides`） |
| `globalMcp` | `~/.pi/agent/mcp.json` | 全局 MCP 服务器定义 |
| `desktop` | `~/.pi/agent/pi-desktop.json` | 主题、字号缩放、空闲进程上限、固定项目、自定义 `pi` 路径与 `statusBar` |
| `harness` / `projectHarness` | `~/.pi/agent/pi-harness.json` | 全局扩展能力、审批与模型分工；项目覆盖角色、思考强度、提示词、技能与权限预设（询问、允许、拒绝规则及附加目录与全局相加） |
| 项目历史与记忆 | `<PI_CODING_AGENT_DIR>/pi-adaptive/projects/<storageKey>/memory.sqlite` | 外部项目数据库：记忆、修订与来源边界、文件检查点提交及内容寻址 diff 对象；不写入业务仓库，路径落在工作区或为符号链接时回退安全模式 |
| 项目历史索引 | `<PI_CODING_AGENT_DIR>/pi-adaptive/projects/<storageKey>/history-index.sqlite` | 可重建的只读派生索引：按来源索引当前知识/观测、记忆修订 diff、文件检查点 diff、Git/文档与 Pi 会话链，原子重建并保留来源均衡 |
| `projectSettings` | `<cwd>/.pi/settings.json` | 项目级模型、交互、压缩、重试、传输与扩展覆盖 |
| `projectMcp` | `<cwd>/.pi/mcp.json` | 项目级 MCP 服务器定义 |

项目信任状态由 `ProjectTrustStore` 管理。桌面端不读写 `footer.json`，状态条完全由内置遥测与 Pi RPC 统计驱动。

## 5. 独立对话与项目工作流

- 未选择项目时新建的对话保存在 `~/.pi/agent/pi-desktop-conversations/` 下，侧栏将其归入独立的 `Conversations` 区域，与 `Projects` 区分。
- 新建草稿在发送首条消息前不出现在侧栏列表中；未发送的编辑中草稿与附件会保留，切换会话后再次新建同范围对话可恢复，只有完全空白的放弃草稿才清理对应会话与进程。在折叠项目新建或发送新会话时项目自动展开。
- 发送首条消息前，用户可经标题栏或输入框顶部胶囊在独立对话与已有项目间切换，或手动选择文件夹新增项目。打开项目目录时支持一次选择多个文件夹，首个目录作为项目主文件夹，其余目录并入同一项目；多文件夹项目自动创建聚合工作区 `~/.pi/agent/pi-desktop-workspaces/<name>-<hash>/`，以符号链接（Windows 使用目录联接）暴露全部文件夹，供 Pi 作为单一工作目录使用。
- 目录选择（[platform.rs](../src/platform.rs)）返回三态 `FolderPickResult`（`Selected` / `Cancelled` / `Unavailable`）：用户取消时不重复拉起对话框，也不回退弹窗；仅当系统文件选择器不可用时回退文本输入弹窗（支持按行输入多个路径）。

- `pi-desktop.json` 的 `projects` 按目录保存项目主文件夹、附加文件夹、置顶、归档、隐藏与手动折叠选择。项目文件夹的增删在项目设置页统一管理，侧栏只展示项目本身，不再把附加文件夹列为子项目或子会话入口。
- 多文件夹项目通过聚合工作区运行新会话：工作区根目录链接项目的全部文件夹（名称冲突时自动追加序号），`.pi` 指向主文件夹的 `.pi` 配置；工作区根目录不链接 `.git`，而是生成 `AGENTS.md` 说明各链接对应的真实文件夹并提示在对应文件夹内运行仓库命令，避免 Git 索引误把工作区根当作工作树。工作区内的文件夹链接可直接进入真实仓库执行 Git 操作；应用侧通过读取主文件夹的 `.git/HEAD` 补充分支显示。单文件夹项目直接使用真实目录，多文件夹项目移除至仅剩主文件夹时也会立即切回真实目录；残留的聚合目录仅保留为旧会话的运行时 `workspace -> 项目根` 别名用于分组解析，不再作为有效工作目录，也不写回 `pi-desktop.json`。新的会话、worker、项目设置读写、项目信任与 MCP 配置都使用聚合工作区路径，模型在同一工作目录中即可访问全部文件夹。删除项目仅在配置中隐藏项目分组，不移动或删除磁盘文件与会话记录，重新打开该目录可恢复显示。归档不移动或删除文件，侧栏归档按钮可显示并恢复归档项目。
- 切换会话时消息区显示“加载中”占位层；尚未加载历史的会话先在后台完成 worker 握手与消息拉取，提交后待布局稳定并滚动到底部再展示新内容；请求序号与加载序号校验丢弃过期切换结果。
- 任务在 `agent_settled` 结束或会话进程中断时，通过平台通知接口发送系统通知（Linux `notify-send`、macOS `osascript`、Windows PowerShell 气泡）。关闭主窗口仅隐藏窗口，后台会话继续运行，经系统托盘图标恢复窗口或退出。
- 单实例机制在用户运行时目录/缓存目录持有 `instance.lock`，主实例监听本地回环激活端口并将端口写入 `instance.port`；再次启动时若锁已被占用则向现有实例发送激活请求并退出，现有托盘实例恢复并显示窗口。文件锁不可用的极端情况下仍允许继续启动。
- 外部会话同步在后台每 3 秒刷新会话索引，并每 800 毫秒比较已加载会话文件的 `(size, mtime)` 签名；文件变化需连续两次采样一致后触发刷新。本地流式运行、压缩或切换会话期间跳过并记录签名。检测到外部 Pi 进程写入时，优先调用现有 worker 的 `switch_session` 并重新握手以同步 worker 与界面状态；非活跃且无 worker 的缓存会话标记为需要重新加载，活动会话无 worker 时重新拉起 worker 读取当前会话文件。
- 未设置折叠偏好时，最近活动早于两周的未置顶项目自动折叠；搜索临时展开匹配项。`workspaceSort` 支持最近活动、提问、回复、名称和会话数量。提问与回复分别取用户、助手的消息时间；[会话时间索引](../extensions/pi-desktop-bridge/src/session-times.ts) 按 LF 从文件尾读取，按文件状态缓存。

## 6. 动态模型目录与扩展白名单同步

部分扩展会在加载时先注册静态全量模型，随后异步更新 `modelRegistry`（例如应用账号白名单）。为保持实时一致且不针对特定扩展硬编码，采用以下机制：

1. **实时来源分层**：Pi `modelRegistry` 的可用模型集合作为动态来源，`settings.json` 的 `enabledModels` 作为用户侧叠加过滤层。
2. **`modelsSignature` 摘要检测**：桥接层（[telemetry.ts](../extensions/pi-desktop-bridge/src/telemetry.ts)）与前端（[ui_bridge.rs](../src/ui_bridge.rs)）使用相同算法计算排序后 `provider/id` 列表的 FNV-1a 摘要（`<count>:<hex>`）；`handshake`、重载及每次模型更新时预置签名，`session_start` 后延迟触发一次非阻塞复检发射。签名变化即在后台拉取最新 `get_available_models`（若位于设置页则同步刷新目录）。
3. **打开选择器即时复验**：`OpenModelPicker` 与 `OpenSettingsModelPicker` 采用 stale-while-revalidate，先使用缓存立即弹出，同时后台刷新并就地更新打开中的列表。
4. **优先活跃会话查询目录**：`SessionPool::fetch_models_catalog_for` 优先向活跃且空闲的会话 worker 请求 `desktop:models-catalog`，仅在不可用时回退 `__control__`。

## 7. 遥测、统计缓存与状态条

- [TelemetryTracker](../extensions/pi-desktop-bridge/src/telemetry.ts) 追踪流式吞吐（tok/s）、缓存命中率、工具总数、Git 分支、系统提示词估算与上下文占用，按节流周期推送至前端。
- 用量统计页在后台按 `(range, cwd)` 缓存聚合结果（`24h` / `Today` / `7D` / `30D` / `All` / `Custom` 自定义时间区间），切换范围时立即展示加载态或命中缓存，避免阻塞 UI。输入栏右端状态由 `statusBar.itemModes` 统一管理内置状态与扩展广播的三态可见性（`bar` / `expanded` / `hidden`），配置入口位于设置页。
- [status_bar.rs](../src/status_bar.rs) 根据 `StatusBarConfig` 将遥测与 RPC 统计组织为输入框顶部信息条左右芯片组与上下文弹出面板数据；各开关与样式变更即时持久化至 `pi-desktop.json`。

## 8. 环境变量

| 变量 | 用途 |
| --- | --- |
| `PI_BIN` | 覆盖默认 `pi` 可执行文件路径 |
| `PI_DESKTOP_LANGUAGE` | 指定界面语言，`zh_CN` 为简体中文，`en` 为英文；未指定时依次使用 `LC_ALL`、`LC_MESSAGES`、`LANG`，中文环境使用简体中文，其余使用英文 |
| `PI_DESKTOP_BRIDGE` | 设为 `1` 时激活 `pi-desktop-bridge` 扩展 |
| `PI_DESKTOP_CONTROL` | 桌面控制进程设为 `1`，跳过工作台和可选模块注册 |
| `PI_DESKTOP_BRIDGE_PATH` | 显式指定桥接扩展入口文件 `index.ts` 路径 |
| `PI_CODING_AGENT_DIR` | Pi 配置目录（测试隔离必设） |
| `PI_CODING_AGENT_SESSION_DIR` | 覆盖默认会话目录扫描路径 |
| `SLINT_BACKEND` | 覆盖 Slint 渲染后端（如 `winit-skia-vulkan`、`winit-skia-software`） |
| `XDG_CURRENT_DESKTOP` | Linux 下识别桌面环境以优先选择 `kdialog` 或 `zenity` |
