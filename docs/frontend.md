# 界面架构、渲染后端与 Slint 约定

本文记录 `pi-desktop` 的 Slint 编译配置、渲染后端选择、字体补丁协作、窗口与路由结构、对话排版及浮层弹窗规范。
模块分工与硬红线见 [AGENTS.md](../AGENTS.md)。以下 UI 路径均相对 [ui/](../ui/)。

## 1. 编译、渲染后端与离屏预览

- [build.rs](../build.rs) 以 Fluent 风格与 Slint 1.19 语法编译 [app.slint](../ui/app.slint)。
- [Cargo.toml](../Cargo.toml) 默认启用 `skia` 特性（`default = ["skia"]`），同时保留软件渲染器用于离屏预览。
- 在 Linux 且未设置 `SLINT_BACKEND` 时，[main.rs](../src/main.rs) 在创建窗口前显式选择 `skia-opengl`：保留 Skia 亚像素文本渲染与 Wayland 分数缩放清晰度，同时避免默认 `wgpu`/Vulkan 表面在退出时的驱动销毁卡顿。如需切换对比，可通过 `SLINT_BACKEND` 覆盖（例如 `winit-skia-vulkan`、`winit-skia-software`）。
- 离屏预览通过 `--render-preview <输出目录>` 使用 `MinimalSoftwareWindow` 渲染主要页面、弹出层、模态弹窗、Tooltip、对齐检查与长单行折行回归帧，产物写入临时目录（建议 `/tmp/pi-desktop-preview/`）。
- 离线构建 Release 时，若 `skia-bindings` 缺少目标目录缓存，可通过 `SKIA_BINARIES_URL="file://<预编译包路径>"` 复用本地已缓存压缩包。

界面使用 Slint `@tr` 与[简体中文翻译目录](../translations/zh_CN/LC_MESSAGES/pi-coding-agent-desktop.po)，由 [build.rs](../build.rs) 打包。配置选项只翻译显示标签，不改变保存值、命令名或扩展返回内容。

## 2. 字体与本地补丁协作

- Skia 渲染器统一通过 `shared-parley` 与系统 `fontique` 字体集合排版和绘制文本，字体选择方式与软件渲染器一致；界面未指定 `font-family` 时使用空字体族，由系统 `system-ui` 优先、`sans-serif` 回退解析为本机默认字体，不依赖随包字体。
- [theme.slint](../ui/theme.slint) 定义 `Theme.font-mono: "monospace"`，避免因硬编码未安装的具名等宽字体导致回退到无衬线字体。
- [patches/i-slint-core](../patches/README.md) 在 `sharedparley/shaping.rs` 与 `graphics.rs` 中将 `"monospace"` / `"sans-serif"` / `"serif"` 映射为对应 `GenericFamily`，并在 `draw.rs` 中合并连续 `Style::Code` `GlyphRun`，确保代码块、工具调用输入输出与行内代码均以系统原生等宽字体清晰呈现且 CJK 正常回退。

## 3. 窗口、路由与视觉体系

- 主窗口启用 `no-frame: true` 与 `resize-border-width: 6px`，使用中性单色 Antigravity 风格 `Theme` 令牌（`system` / `light` / `dark`），并同步 `Palette.color-scheme` 以保证内置控件在深色模式下配色一致。Linux 下跟随系统模式由 Rust 侧读取 XDG Desktop Portal、GNOME `gsettings` 或 KDE 配置并轮询变化，写入 `system-dark` 属性。
- 窗口最大化状态直接读取 Slint 窗口根元素的 `maximized` 属性并据此切换边框内缩与标题栏还原图标；最大化按钮通过 `Window::set_maximized` 切换真实窗口状态，使窗口管理器边缘吸附、快捷键等外部方式触发的最大化与还原同样同步到自绘标题栏。
- [app.slint](../ui/app.slint) 额外导出 `AppTray`（`SystemTrayIcon`），提供显示窗口、新建对话与退出菜单项；关闭主窗口仅隐藏窗口并保持后台与托盘运行，退出经托盘菜单执行。`main.rs` 使用不因窗口隐藏而退出的 `run_event_loop_until_quit` 并在退出后等待后台会话池清理完成。
- [titlebar.slint](../ui/components/titlebar.slint) 左侧与侧边栏无缝衔接，展示单色 Pi 图标、侧栏折叠按钮与搜索切换按钮；中部展示项目切换胶囊/面包屑与标题；右侧统一放置会话树、工作台与最小化、最大化/还原、关闭按钮。
- `active-page` 四页路由：`0` 对话页（默认）、`1` 统计页（`AnalyticsView`）、`2` 全局设置页（`SettingsView`）、`3` 独立项目设置页（`ProjectSettingsView`，由侧栏项目项齿轮按钮进入）。
- 标题栏面包屑仅显示首行，项目名和会话名分别限制字符数和像素宽度，截断不影响实际名称或工作目录。
- 标题栏与输入框顶部信息条内的定高芯片与文本均通过 `VerticalLayout { alignment: center; }` 垂直居中对齐。

[右侧工作台](../ui/components/workbench.slint)仅在对话页显示，宽度为 `360px`，展开/收起通过宽度与透明度动画过渡，并在 `--render-preview` 中使用减少动效直接渲染终态以便离屏核验。工作台采用圆角悬浮卡片样式，与窗口右侧、底部及标题栏保留间距，使用抬升背景、细边框与阴影；内部不再绘制贴合窗口边缘的左边线。顶栏图标切换已启用的页面，不在面板内编辑开关；刷新不闪空列表，切换页面或会话才重置面板，返回结果须匹配当前会话键与请求序号。文件管理使用稳定的单选/展开树、双击系统打开与右键操作；Git 使用同一面板内的仓库/差异/提交详情返回导航（同一视图只显示一个返回图标）和常驻提交框、暂存/未暂存分组、悬停操作与时间线，更改列表与时间线各自滚动、时间线保留固定最小高度，时间线标题整行可折叠、提交行整行可点击，分支与远端/标签引用分别以紧凑标签绘制并放在提交左侧，提交详情与差异使用单一代码块容器，放弃（discard）操作保留二次确认；终端提供常驻背景的多实例标签，支持标签内关闭、新建按钮同排及当前/其他区分，不再提供刷新。[扩展设置](../ui/components/harness_settings.slint)融入工作台、对话辅助、工具与上下文分类，复用 `ToggleSwitch`、`FlatSelect` 和模型/思考强度选择器。文件检查点属于会话树；扩展广播并入输入框上方状态栏右端；状态栏右端点击只展开查看可见状态，展开/收起按钮图标随状态切换；设置页把左侧状态栏、右侧状态项与上下文窗口分成三处独立配置，右侧状态项与广播用下拉框配置直接显示/展开显示/完全隐藏。旁路提问复用 `MessageList`/`Composer` 并适当隐藏无关工具，支持思考折叠、Markdown、编辑重发，不提供清空按钮。工作台标题栏使用独立的稳定属性驱动功能按钮，内容刷新时不重建刷新等按钮。上下文窗口弹层按 provider 分组展示全部已采集的额度窗口（如 5 小时/每周与余额），每行含右侧剩余比例圆环与重置时间，不展示按时间窗的费用或 Token 汇总。ask 工具使用输入框上方浮窗并始终提供自由文本输入，todo 使用对话底部输入框上方的可折叠列表，以复选框和 `Todo (N)` 标题展示，仅支持用户折叠/展开；权限审批仍为居中弹窗。会话树默认滚动到底部并按层级缩进展示，默认只列出用户消息、模型输出和操作/检查点/记忆/压缩标记等必要信息，隐藏模型切换等内部元数据条目；模型思考与工具调用合并为消息下方的一行过程摘要并默认收起，展开后查看思考内容、工具参数与输出（仅思考或工具调用、没有正文的模型消息保留过程行）。压缩记录只显示标记与 Token，不展示完整摘要。打开工作台时从消息列及输入框浮层的可用宽度中扣除工作台，窗口宽度不足 `1260px` 时临时收起左栏，不改写用户偏好。扩展弹窗将长正文和选项分区滚动，回复以会话键及请求 ID 定位队首，避免跨会话误确认。操作协议与模块边界见[工作台与可选扩展](workbench.md)。

## 4. 对话流排版与渐进加载

- **轮次结构**：[ui_bridge.rs](../src/ui_bridge.rs) 将一轮对话整合为交替的 `work`（相邻正文输出之间的思考与连续工具调用）、`message`（正文 Markdown）与 `error` 段，仅在整轮末尾展示一次操作栏与统计（模型、相对时间），不展示每条消息的 Token 数。
- **会话切换加载占位**：切换会话时在消息区覆盖不透明“加载中”占位层，待 worker 握手、历史消息加载、布局稳定并滚动到底部后再一次性展示新会话；加载序列校验阻止过期异步结果覆盖当前视图。
- **活动流与运行状态**：运行中的会话不再自动展开 `work` 段，也不额外显示浮动提示条或独立活动流卡片；活动流直接作为最新一个 `work` 块的内部内容，该块头部在运行中显示“处理中…”，结束后显示“用时 …”。折叠时在透明定高视口内滚动显示最新若干条（思考摘要/思考文本前缀/思考中提示、正在准备工具调用、正在调用/执行工具；准备类提示使用常规中性色），展开时显示完整版本（详细思考与工具条目；无详细条目时展示完整活动列表）。当模型开始流式输出正文时，前一段活动流立即进入结束状态并折叠为“用时 …”单行，流式正文显示在其下方；该轮流式输出结束后，新的活动流再出现在正文下方。展开 `work` 段后，思考摘要与各工具调用按与活动流一致的独立行分别显示（相对正文缩进 `16px`）：思考行可单独展开紧凑 Markdown 详情，各工具行使用独立 `ToolCallRow` 展开参数与输出；同一步的思考与工具不再合并到同一行，也不再共用展开控件。正文始终位于主列。思考内容按“思考总结 → 思考文本前若干字符（忽略换行并继续拼接下一行）→ 思考中占位”回退。摘要解析行内 Markdown 后再单行省略，展开时复用紧凑 Markdown 渲染（与摘要一致的 12px 字号）。
- **增量刷新与滚动跟随**：运行中仅当用户位于消息列表底部且未处于手动滚动冷却期时才随更新自动滚动，向上拖动后保持用户视口不动，并通过底部按钮回到底部；用户发送新消息或展开任一活动流/工作块时强制定位到消息末尾。刷新对话、侧边栏与操作栏模型时仅对结构字段做行替换，正文块、思考/工具条目与活动流等嵌套模型全部原地按行更新并复用旧模型指针，不触碰外层轮次/段落/项目组件；所有 `TouchArea` 按压状态同步到全局 `Interaction.pointer-down`，指针按下期间延后刷新，避免悬停、右键菜单与点击操作被打断。
- **滚动与折行约束**：[common.slint](../ui/components/common.slint) 导出统一的 `ScrollView` 封装，内部关闭 Slint 内置滚动条，并在右侧边缘 8px 悬停区或拖动滚动条滑块时按需显示悬浮滚动条，默认完全隐藏；滚轮与触控板滚动仍由内部 `Flickable` 统一处理。
- [message_list.slint](../ui/components/message_list.slint) 的 `ScrollView` 必须同时显式绑定：
  - `content-width: scroll.visible-width;`
  - `content-height: Math.max(scroll.visible-height, msg-col.preferred-height);`
  并用显式定位与裁剪的容器将 `msg-col` 宽度锁定为与下方 `Composer` 一致。`CodeCard`、`ToolCallRow` 展开区、`MarkdownBlockView`、`WorkSegmentView` 及消息文本统一设置 `min-width: 0px`，避免超长无空格 JSON 或路径撑宽列宽引发右移，同时确保垂直滚动始终生效。
- **尾窗口渐进加载**：[state.rs](../src/state.rs) 定义 `INITIAL_VISIBLE_TURNS` 与 `LOAD_OLDER_BATCH_TURNS`。打开或切换会话时仅解析并渲染末尾可见轮次，通过 `16ms` 定时器在布局稳定后滚动到底部；接近顶部滚动或点击 `Load earlier messages` 按钮时向上加载更早批次，并通过 `content-height` 增量补偿保持视口不跳动。

输入框按排版高度增高，达到上限后内部垂直滚动并跟随光标。Enter 发送，Shift+Enter 换行并续写编号、项目符号或任务清单，空列表项结束列表；斜杠命令候选展示完整的桌面内置指令与 Pi 资源命令，弹窗带标题与快捷键提示，列表显式声明 `content-height` 并带默认隐藏、靠近时显示的悬浮滚动条与滚轮支持，上下键移动选中项时自动调整 `content-y` 保持可见，Tab 补全、Esc 关闭。续写逻辑使用 UTF-8 字节偏移，见 [composer.rs](../src/composer.rs)。输入框右下角仅保留一个圆形按钮：运行中且输入框为空时显示停止按钮并中止当前轮次，输入框有内容时显示发送按钮（运行中发送引导指令）。

桌面端处理的命令返回文本与错误显示在输入框上方的独立可关闭输出卡片中，高度随短文本收紧、长文本封顶并可滚动，带复制按钮；扩展命令期间通知文本也进入卡片，不作为 Toast 或系统通知发送。命令交互（Provider 管理、模型范围、会话恢复、项目信任、MCP 配置）使用统一的居中弹窗，带标题、副标题、可滚动列表或等宽 JSON 编辑器以及明确的底部操作区。

## 5. 控件、浮层与弹窗规范

- **隐藏列表项不占位**：Slint 的 `visible: false` 只隐藏绘制，仍参与布局并保留高度，不能用于收窄列表行数。侧栏项目会话的“最近 5 条 / 展开全部”或类似按条件筛选的列表必须只实例化需要显示的行（如以可见计数值作为 repeater 的模型并按索引取项，或使用 `if` 条件元素），不得渲染全部项后用 `visible` 隐藏。离屏预览须保留超过阈值的项目样例，并核对最后一条可见会话与下一行（如“展开全部”）之间的间距，确认不存在被隐藏行留下的空白。
- **防闪烁悬停行**：[sidebar.slint](../ui/components/sidebar.slint) 中包含操作按钮的项目行与会话行统一由单个父 `TouchArea` 包裹整行及子 `IconButton`，避免鼠标移入右侧按钮时触发行悬停状态反复切换。
- **整行点击与垂直居中**：可折叠标题、时间线标题和提交行必须使用覆盖整行的 `TouchArea`，不要只把小图标本身做成按钮；图标（`Image`）放进水平布局时需用 `VerticalLayout { alignment: center; }` 包裹，数量徽标等 `Rectangle` 内的文字需通过显式填充布局居中，不能假定 `Text` 自动撑满父矩形后再依赖 `horizontal-alignment`/`vertical-alignment`。时间线标签按 kind（head/local/remote/tag）分别实例化并使用紧凑尺寸，避免绑定根组件高度引起 Slint 布局循环。
- **空态占位必须可聚焦**：`Composer` 以外的多行输入复用时，占位文字绘制在滚动视图后方时不得截获点击；[common.slint](../ui/components/common.slint) 的 `FlatTextArea` 在空文本且未聚焦时提供全区域 `TouchArea` 调用 `inp.focus()`，聚焦后立即移除，确保单击提示语即可进入编辑。
- **异步导航与重绘稳定**：工作台返回仓库列表、提交详情或刷新时，不得在请求发出时清空当前 `rows`/`actions`/时间线或先切换布局；使用 `workbench-git-pending` 保持旧视图可用并等新 `git` 状态、分组与时间线完整返回后，在同一 UI 回调内一次性替换属性，仅在切换标签页/会话或关闭时清空。Rust 更新嵌套时间线模型时逐项比较哈希、标题和引用列表，复用未变化的行，避免无意义重建和闪烁；同一视图只保留一个返回图标，不再同时显示文字返回按钮。
- **克制使用分隔线**：工作台等紧凑面板不使用整宽横线作为区域分隔，优先通过间距、圆角、背景层级和卡片分组；diff 作为完整代码块渲染在单一容器中，不把每行做成独立卡片。破坏性操作（放弃单文件/全部更改）使用与刷新区分的图标并保留确认。
- **上下文菜单**：侧栏项目行、会话行、工作台文件树以及对话中的用户消息/助手消息块使用 Slint 内置 `ContextMenuArea` 提供右键菜单（项目新建对话、设置、置顶、归档、删除；会话打开、重命名、删除；文件打开/新建/重命名/复制/剪切/粘贴/删除；消息复制与分叉/会话树），由平台原生菜单或内置菜单回退渲染。
- **项目文件夹管理**：侧栏项目行不再提供单独的“添加文件夹”按钮，也不再把附加文件夹展示成带独立设置/新建入口的子项目；文件夹的添加、移除与删除项目统一收敛到项目设置页的 `Project Folders` 卡片。多文件夹项目对模型呈现为聚合工作目录，新增会话使用该工作区作为 cwd。
- **全局悬浮提示**：[theme.slint](../ui/theme.slint) 中的 `TooltipHub`（由 [app.slint](../ui/app.slint) 重新导出）配合延迟 `Timer` 驱动顶层 [TooltipOverlay](../ui/components/common.slint)。提示框本身不挂载 `TouchArea`，确保不遮挡点击、不被 `ScrollView` 裁剪。
- **动态锚定浮层**（[popovers.slint](../ui/components/popovers.slint)）：
  - `ModelEffortPopover`：底部锚定，初始打开不预选/不高亮/不自动展开子面板，悬停支持推理的模型行时在右侧动态对齐展开 `Thinking effort` 面板并保留透明桥接区；Orchestrator 虚拟模型常驻模型选择器顶部，不建立独立 provider 分类；规划模型支持推理时该行可展开右侧 `Planning effort` 级联面板，仅列出模型支持的档位并高亮当前生效档位（未设置临时覆盖时高亮角色默认档位），不再提供单独的 `Role default` 选项；点击 Orchestrator 行本身直接选择默认规划强度，点击具体档位仅覆盖当前会话的规划和复查强度，不支持推理时直接选中；底部仅保留 `Manage Models`。
  - `SettingsModelPopover`：复用对话模型选择器的搜索、刷新、`Provider -> Model` 折叠手风琴与行对齐 `Thinking effort` 级联面板，用于全局与项目设置统一配置默认模型与思考强度；模型列表遵循 `enabledModels` 开关过滤，强度列表遵循 `thinkingLevelMap` 隐藏不可用项。
  - `ContextUsagePopover`：锚定上下文环形进度按钮，展示窗口占用分段条与按 provider 分组的全部已采集额度窗口（例如 5 小时/每周额度的剩余比例、右侧圆环与重置时间）；额度汇总所有会话的最新快照，provider 子标题紧跟对应额度行，过多时额度区独立滚动；弹窗打开时立即刷新并在打开期间持续定时刷新，不依赖对话请求发送或响应；不展示提示缓存项，没有任何 provider 额度时不创建额度分区及其分隔线。
  - `StatusBarPopover`：点击输入栏右端状态展开，只读显示当前可见的内置原生状态与广播状态；配置入口位于设置页输入栏分类。
  - `ProjectPickerPopover` / `WorkspaceSortPopover`：分别用于未发送草稿的项目切换与侧栏工作区排序；项目选择器按触发位置锚定在标题栏项目名称下方或输入框上方。
- **模态弹窗与设置自动保存**：
  - [modals.slint](../ui/components/modals.slint) 中的 `ExtensionDialogModal` 与 `TextInputModal` 使用 `height: body.preferred-height` 与 `alignment: start` 防止出现空白拉伸。
  - `Providers & Models` 的添加/配置模型表单采用居中的 `ModelConfigModal`（固定头尾、中间可滚动），保存成功后自动关闭。
  - 设置页开关、下拉选项与 `FlatInput::committed`（按 Enter 或有修改失焦时触发）静默自动保存，无需重复放置 `Save & Apply` 按钮；多字段创建与原始 JSON（`mcp.json`）表单保留显式保存按钮。
