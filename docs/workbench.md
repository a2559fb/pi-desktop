# 工作台与可选 Pi 扩展

## 需求与设计取舍

| 需求 | 设计 | 验收边界 |
| --- | --- | --- |
| 不离开对话处理项目事务 | 工作台复用当前会话的工作目录、信任状态与 RPC 弹窗 | 切换会话不携带上个会话的输入、结果和授权；控制进程不运行工作台 |
| 试验另一条实现路线 | 对话树是唯一的分支来源，文件检查点、笔记和任务跟随祖先链 | 切换对话不等于授权修改磁盘；不创建影子 Git 仓库，不重写对话记录 |
| 支持不同成本和能力的模型 | 固定角色用 Orchestrator 虚拟模型按 plan → executor → review 路由；自主选型由主模型选择；subagent 独立于模式提供 | 默认不发额外请求；不保存第二份模型目录或凭据；subagent 与辅助模型不能自行使用工具 |
| 保持 Pi 的最小核心 | 扩展使用公开事件、工具、命令和用户配置；桌面只编排交互 | 不修改 Pi 核心，不要求安装第三方扩展，关闭模块不注册相应的工具 |

`adaptive-pi` 的小样本实验中，减少强模型用量并不必然减少团队总用量，短超时下的多步委派也可能在交付前耗尽预算。因此自主模式只提供资源查询和单次咨询，不自动分派任务、派生可写子进程或声称节省费用。比较两种模式时需要固定任务、主模型、可用模型和验证条件，分别记录任务通过率、主模型与全队用量、耗时和失败次数。分支记忆采用检索与写入分离的方式，避免默认让模型归纳并持久化未经确认的结论。

## 入口与配置

- **全局设置 → 工作台 / 对话辅助 / 工具与上下文 / 扩展**：[能力设置](../ui/components/harness_settings.slint)把增强能力融入正常设置分类，每项仍可独立关闭；常规页提供一键关闭全部增强能力，不删除已保存的模型、提示词、技能或审批规则。默认全部关闭。开启至少一项工作台功能后，对话标题旁才显示扳手；工作台顶栏只显示启用的页面。文件历史从会话树进入，订阅额度在用量统计中查看。
- **项目设置**：只覆盖已启用角色的模型和思考强度、附加提示词、技能及模板路径、排除的技能。模型选择器选继承或清空文本字段可恢复全局值。[配置](../extensions/pi-desktop-bridge/src/harness/config.ts)保存在 Pi 用户目录的 `pi-harness.json`，`projects` 按有效工作目录索引，多文件夹项目使用聚合工作区路径。仓库中的 `.pi` 不能替代用户的能力开关或审批策略。
- **运行时**：控制进程用 `config-get`、`config-set` 读写配置。校验合并、原子替换后，[桌面端](../src/ui_bridge/harness.rs)在受影响的会话空闲时重载并重新握手。配置损坏时组合入口阻止工具调用，不自动重置审批规则；修复文件后重载。
- **独立使用**：普通 Pi 可从仓库根目录运行 `pi -e ./extensions/pi-desktop-bridge/src/harness/index.ts`。也可用 `-e` 单独加载具备默认入口的模块，保留相邻依赖，不与组合入口重复加载。直接加载记忆、历史即显式启用，其他入口读取对应配置。目录由 `PI_CODING_AGENT_DIR` 指定，默认 `~/.pi/agent`。PTY 与额度展示属于桌面端。
- [工作台请求](../src/ui_bridge/workbench.rs)经 `get_commands` 确认扩展命令存在，再通过 `desktop:workbench` 发送 `{action, input, chinese}`。返回 `{text, rows?, actions?}`，行结构为 `{label, detail?, action, value, depth?}`。操作必须在扩展侧校验，不能把可见行当作授权。关闭面板丢弃迟到的展示结果，不撤销已确认的操作。

| 模块 | 开关与接口 |
| --- | --- |
| [项目](../extensions/pi-desktop-bridge/src/harness/workspace.ts) | `workspace.files`、`workspace.git`、`workspace.terminal`；文件管理单击选中、双击系统打开及右键重命名/复制/剪切/粘贴/删除；Git 支持提交、单文件或全部暂存/取消暂存/放弃更改；工作台 `files`、`git`、`terminal`；独立入口 `/workspace` |
| [工具](../extensions/pi-desktop-bridge/src/harness/tools.ts) | `tools.ask`、`tools.todo`；模型通过 `ask` 请求选择或文本，`todo` 管理分支任务，用户通过 `/todos` 查看 |
| [历史](../extensions/pi-desktop-bridge/src/harness/history.ts) | `history`；原生会话树切换节点与分叉，`history:revert` 回退当前分支文件，命令 `/file-history list`、`/file-history revert [检查点 ID]` |
| [记忆](../extensions/pi-desktop-bridge/src/harness/memory.ts) | `memory.enabled`、`memory.autoRecall`；`memory:list/search/save/capture/revise/forget`、`/branch-memory`、只读工具 `branch_search` |
| [订阅额度](../extensions/pi-desktop-bridge/src/harness/quota.ts) | `quota`；仅由桌面会话进程采集，随内置遥测更新 |
| [模型](../extensions/pi-desktop-bridge/src/harness/models.ts) | `models.mode`、`models.roles`（`plan`、`executor`、`review`、`explorer`、`side`、`title`）、`models.efforts`、`models.maxCalls`、`models.side`、`models.title`；固定角色注册 Pi 原生虚拟模型 `pi-harness/orchestrator`，在模型选择器顶部常驻展示，使用设置中配置的角色方案；所有模式始终提供无工具 `subagent` 工具（`consult/create/send/list/close`）；`/team`、`/side`、工作台 `side` |
| [权限](../extensions/pi-desktop-bridge/src/harness/permissions.ts) | `permissions.enabled`、`permissions.default`、`permissions.rules`；`/permissions` 查看，`/permissions reset` 清除临时授权 |
| [定制](../extensions/pi-desktop-bridge/src/harness/customize.ts) | `customize.enabled`；`/customize` 查看策略。`skillPaths`、`promptPaths` 只加载绝对路径；`disabledSkills` 按名过滤技能并拦截显式调用；`prompt` 追加指南；`compaction` 支持 `native`、`manual` 和 `confirm`，手动压缩始终可用 |

## 工作目录与权限

仅在 Pi 信任当前项目时提供文件、Git 和终端操作。聚合工作区的文件与 Git 操作先选择已登记的真实项目目录，所有项目文件夹使用同一套文件树布局；终端以会话目录为起点。文件树按需展开，单击选中并保留展开与选中状态，双击文件由 Rust 再次验证工作区路径后交给系统默认应用打开；右键菜单支持新建、重命名、复制、剪切、粘贴和确认删除，所有目标路径重新校验且不覆盖外部改动。排除受保护名称、链接与特殊文件；树中最多展示 300 个文件及目录，文本预览上限 32 KiB。选中文件进入内置预览后隐藏新建文件/文件夹入口；Git 顶部负责仓库列表与单文件差异的返回导航，正文显示提交框、暂存更改与更改分组，支持单文件/全部暂存、取消暂存、放弃更改（含未跟踪文件）与确认提交；各分组最多 150 项，差异按行着色，不切换 Git 分支、不移动 HEAD。

[交互终端](../src/ui_bridge/terminal.rs)在通过信任检查后为会话启动本机 PTY。每个会话可保留多个终端实例，标签常驻背景并区分当前/其他，可直接在标签上关闭，新建按钮与标签同一行，删除后至少保留一个实例；默认 Shell 使用紧凑 `%` 提示符，不提供独立刷新。键盘、调整大小和输出直接在 Rust 与终端间传递，不经过 Pi，输出按当前会话与实例双重过滤，避免切换时串屏。切页或收起工作台不会终止 Shell；通过关闭终端能力、删除会话或退出应用结束全部进程。支持滚轮回看、`Ctrl+Shift+C` 复制屏幕、`Ctrl+Shift+V` 粘贴及 `Ctrl+C` 中断。命令按当前用户权限运行，不受模型工具审批约束。

工具审批在 Pi 的 `tool_call` 边界执行。精确工具名规则优先于默认规则，取值为 `allow`、`ask`、`deny`。受保护路径不能通过允许规则放行。审批以工作目录、工具名及完整参数摘要区分操作；单次允许不缓存，会话允许在树切换或运行时更换后失效。无交互界面或取消时拒绝待审批操作。`ask` 的用户回答不能充当授权。此机制不是操作系统沙箱，也不代管其他扩展的直接 I/O。

## 文件与分支一致性

1. 一轮中对受支持的 `write`、`edit` 目标只记录首次调用前和成功执行后的内容与权限。最多 16 个文件，每文件不超过 512 KiB，排除二进制、凭据路径和链接。Shell、外部编辑器及任意第三方写入不属于捕获范围。
2. `turn_end` 把前后镜像写到用户目录的 `pi-harness-history/`，会话中的 `harness.checkpoint` 只保存随机键和数量。镜像含源文件正文，编码不是加密。分叉共享祖先引用；复制会话文件不携带镜像，不能仅根据单份会话删除共享镜像。
3. `session_tree` 比较实际新旧叶节点。分叉时旧运行时仅在同一进程交接来源、目标会话路径与引用，新运行时在 `session_start` 校验匹配。按共同前缀逆向撤销旧侧、正向重放新侧，合并同一路径。显式回退包含所选检查点及其后改动，成功后写入反向检查点，不移动对话叶节点到过去。
4. 文件路径、项目、内容和权限必须匹配预期。用户核对完整列表后才逐文件替换，执行前再次检查；失败时逆序补偿，补偿失败提示人工处理。不保证跨文件原子性。取消或冲突不会撤销已经完成的对话切换，文件也不会被强行覆盖。文件恢复不改动 Git 索引和 HEAD。

笔记以 `harness.memory` 追加。用户可以直接记录决策，或搜索当前分支对话，在摘录上点击加号，编辑并确认保存。保存前重新验证来源在当前投影中仍可见；修订保留原始来源，修订与遗忘通过引用旧 ID 生效，不抹除历史记录。笔记从当前祖先链还原，消息检索与旁路上下文使用 Pi 的投影，遵守上下文编辑和压缩，排除工具输出与思考块。检索返回带来源的摘录；自动召回仅把最多三条相关笔记临时插入用户消息之前，标注为参考数据，不写回系统提示词或会话。

## 模型选择与记账

角色值是 `provider/id`，留空继承当前模型或全局/项目默认模型。候选项来自实时 `modelRegistry`，叠加 Pi 的 `scopedModels` 和桌面显式启用列表；调用时重新校验，失效时不静默改用另一模型。`roles` 模式不再向主模型暴露 consult 工具，而是注册 Pi 原生虚拟模型 `pi-harness/orchestrator`，由[角色路由](../extensions/pi-desktop-bridge/src/harness/model-routing.ts)将会话阶段保存在原生分支状态中；模型选择器顶部常驻 Orchestrator 选项（不单独建立 provider 分类），不提供会话内临时模型覆盖；plan、executor、review 全部使用设置中配置的角色模型，executor 未配置时使用全局/项目默认模型，review 未配置时回退到 plan。默认单模型，只有选择 Orchestrator 才启用固定流程。

空闲时预览下一次用户输入的规划模型，运行时通过遥测 `orchestration` 与逐请求系统提示同步实际角色和模型。推理强度按角色、模型、默认设置、中等依次回退，再按物理模型支持范围调整。不支持推理时不显示强度。

仅调度对话启用 `harness_handoff`。规划可直接回答问题、将纯审查任务交给审查，或在写入前交给执行。规划提前成功编辑时也会切到执行。执行完成检查后提交证据与下一步，普通命令成功不触发审查。审查可退回一次修复再复查，纯审查不能退回。交接遵守工具审批，不改变文件权限；阶段提示不是沙箱。重试沿用失败请求，压缩等直接请求不改变阶段。

实验性 `adaptive` 模式模型选择器没有特殊选项，所有可用模型都拥有 `harness_resources`、`harness_consult` 与 `subagent`；一次运行的 consult 次数仍由 `maxCalls` 限制，失败也计次。`subagent` 在全部模式与状态独立提供，不消耗该计数，不设置默认 Token 或时间限制，角色配置只影响候选优先级；内置旁路与标题辅助请求并发最多两个，旁路超时 120 秒，标题超时 20 秒；subagent 不受该并发与时限约束。

任务清单区域位于对话底部输入框上方，使用复选框和任务文本展示，标题为 `Todo (N)`，仅支持用户折叠/展开；清除与重建由模型调用 `todo` 工具完成。

`side` 在会话进程内保留最近 20 轮独立问答，直接复用主对话的 `MessageList` 与 `Composer`：用户气泡、Markdown、思考过程折叠、复制和编辑重发保持一致，输入框使用主输入组件并隐藏无关工具栏，不提供清空按钮。每次请求以只读方式携带当前可见主对话全部用户与助手文本（不做字符截断）、已保存的旁路问答和当前问题，不追加主对话消息，也不获得工具或工作区访问；辅助调用本身也不设置默认 Token 或时间限制。切换分支或重载时丢弃旁路历史。`title` 在首次有效问答结束后请求短标题，写入前再次检查手动名称。两者都可能把对话文本发送给与主模型不同的服务商，均需单独开启，且不消耗 consult 次数。所有辅助请求以 Pi `appendUsage` 记录实际响应模型和用量，不保存请求正文。

## 统一用量与订阅窗口

- 用量统计按会话文件聚合。TPS 根据提供方输出令牌数和流式耗时计算，缺少数据不按字符数猜测。上下文窗口弹层展示当前 provider 能确定的额度窗口（例如 5 小时/每周额度的剩余比例与重置时间）；没有可信额度数据时不显示额度行，也不推定存在限制或用费用/Token 估算余额。扩展广播直接并入输入框上方状态栏右端，不再单独占用一行；设置页将左侧状态栏、右侧状态项与上下文窗口分成三处独立配置。右侧状态项（原生右侧遥测与广播，不含项目名/分支等左侧项和具有独立弹窗的上下文窗口）使用下拉框选择直接显示、仅展开显示或完全隐藏；点击状态栏右端只展开查看当前可见项，不承担配置入口。
- 开启订阅额度后，统计页展示当前会话服务商报告的窗口、剩余百分比、来源和采样时间，不随历史日期范围变化。解析 Codex 的 `x-codex-*-used-percent` 和 Anthropic 的 `anthropic-ratelimit-unified-*-utilization`，不把 RPM、TPM 或本地费用换算为订阅额度。无有效数据时不推测余额。普通响应窗口按服务商、来源和窗口更新，缺少响应头不视为额度消失；无法确认物理模型的虚拟路由响应不归属到当前服务商。
- 桌面不为特定 provider 硬编码额度端点或读取凭据。桥接扩展统一消费两类来源：Pi 内置 provider 适配器在 `after_provider_response` 暴露的额度响应头（Codex 的 used-percent/window-minutes/reset-at 与 Anthropic unified 的 utilization/reset），以及其他扩展通过 Pi 公共事件总线 `pi.events` 发布的 `provider:quota` 标准化快照。事件格式为 `{ provider, timestamp?, windows: [{ window, remaining, source?, timestamp?, resetAt? }] }`，其中 `remaining` 为 0..1 比例，`source` 可区分 Key、Account 或 Provider，`resetAt` 可为毫秒/秒时间戳或 ISO 时间；空窗口列表清除该 provider 的旧快照，非法字段会被丢弃。provider 扩展必须使用自己的授权获取额度，不向桌面或桥接传递密钥。
- `PI_OFFLINE=1` 时响应头仍可被动采集，但扩展不应发起主动额度查询。桌面只显示当前活动 provider 的额度窗口，不跨 provider 或来源补算；额度响应头与 `provider:quota` 快照更新各自来源并保留独立采样时间，原始响应和令牌不进入桌面协议。
- 已压缩上下文只显示压缩标记与 Token 统计，不展开完整压缩摘要；独立对话列表支持一键折叠/展开；标题栏的会话树与工作台按钮与窗口控制按钮一起右对齐。

## 验证

[模块测试](../extensions/pi-desktop-bridge/test/harness.test.mjs)覆盖配置、权限、作用域、冲突、记忆、模型路由、subagent、文件/Git 操作与统计；[RPC 契约测试](../extensions/pi-desktop-bridge/test/bridge.test.mjs)使用临时用户目录、真实 Pi 进程和回环地址上的模拟模型服务，验证重载、工具写入、分叉、恢复、标题、旁路与用量。该测试不验证外部服务商的计价或模型质量。界面另需验证窄窗口、深浅色、长确认正文滚动、会话切换和弹窗乱序回复。
