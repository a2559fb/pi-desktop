# 工作台与可选 Pi 扩展

## 需求与设计取舍

| 需求 | 设计 | 验收边界 |
| --- | --- | --- |
| 不离开对话处理项目事务 | 工作台复用当前会话的工作目录、信任状态与 RPC 弹窗 | 切换会话不携带上个会话的输入、结果和授权；控制进程不运行工作台 |
| 试验另一条实现路线 | 对话树是唯一的分支来源，文件检查点、笔记和任务跟随祖先链 | 切换对话不等于授权修改磁盘；不创建影子 Git 仓库，不重写对话记录 |
| 支持不同成本和能力的模型 | 固定角色用 Orchestrator 虚拟模型以规划和执行为主，小任务由规划模型直接完成，复杂任务按需切换模式且 review 使用规划模型，可按进展多轮改进；自主选型由主模型选择；subagent 独立于模式提供 | 默认不发额外请求；不保存第二份模型目录或凭据；subagent 与辅助模型不能自行使用工具 |
| 保持 Pi 的最小核心 | 扩展使用公开事件、工具、命令和用户配置；桌面只编排交互 | 不修改 Pi 核心，不要求安装第三方扩展，关闭模块不注册相应的工具 |

`adaptive-pi` 的实证实验表明，减少强模型用量并不必然降低团队总用量，隐藏默认超时会导致大量重试，而默认向模型返回原始用量字段也会显著膨胀上下文。因此 `adaptive` 模式在保持默认关闭且与 `roles` Orchestrator 互斥的前提下，提供精简、自包含的[自适应运行时](../extensions/pi-desktop-bridge/src/harness/adaptive/index.ts)：显式暴露 `defaultTimeoutMs` 与 `maxTimeoutMs`、剥离工具返回中的 `rawUsage`、对未知用量采取保守阻塞而非按零估算、按项目外部存储 SQLite FTS5 记忆与 JSONL 轨迹（不污染业务仓库），并移除未获稳定正向收益的默认关闭实验开关；固定角色与自适应模式共享外部 SQLite FTS5 检索与大工具输出溢写基建。文件检查点在同一外部项目数据库中使用内容寻址对象和压缩行 diff 保存版本，旧完整镜像按需迁移；[统一项目历史索引](../extensions/pi-desktop-bridge/src/harness/adaptive/history-index.ts)按来源整合文件 diff、会话链、记忆及其修订差异，保留显式来源选择、来源均衡与读取时实时复验。比较不同模式时仍需固定任务、主模型、可用模型和验证条件，分别记录任务通过率、主模型与全队用量、耗时和失败次数。

## 入口与配置

- **全局设置 → 常规 / 工作台 / 模型与协作 / 工具与上下文 / 权限 / 扩展 / 服务商与模型 / 输入栏**：[能力设置](../ui/components/harness_settings.slint)把增强能力融入正常设置分类（进入全局设置时主侧栏原位切换为设置导航），每项仍可独立关闭；常规页提供一键关闭全部增强能力，不删除已保存的模型、提示词、技能或审批规则。除工具审批默认启用平衡预设外，其余可选增强默认关闭；一键关闭全部增强能力会同时关闭工具审批。开启至少一项工作台功能后，对话标题旁才显示扳手；工作台顶栏只显示启用的页面。文件历史从会话树进入，订阅额度设置位于全局设置的「输入栏 → 上下文窗口」下，额度在上下文窗口弹窗中查看。
- **项目设置**：覆盖已启用角色的模型和思考强度、附加提示词、技能及模板路径、排除的技能，以及项目级权限预设与询问/允许/拒绝规则、附加目录。模型选择器选继承或清空文本字段可恢复全局值；权限预设选择继承或清空本地名单可恢复全局策略。[配置](../extensions/pi-desktop-bridge/src/harness/config.ts)保存在 Pi 用户目录的 `pi-harness.json`，`projects` 按有效工作目录索引，多文件夹项目使用聚合工作区路径。仓库中的 `.pi` 不能替代用户的能力开关或审批策略。
- **运行时**：控制进程用 `config-get`、`config-set` 读写配置。校验合并、原子替换后，[桌面端](../src/ui_bridge/harness.rs)在受影响的会话空闲时重载并重新握手。配置损坏时组合入口阻止工具调用，不自动重置审批规则；修复文件后重载。
- **独立使用**：普通 Pi 可从仓库根目录运行 `pi -e ./extensions/pi-desktop-bridge/src/harness/index.ts`。也可用 `-e` 单独加载具备默认入口的模块，保留相邻依赖，不与组合入口重复加载。直接加载记忆、历史即显式启用，其他入口读取对应配置。目录由 `PI_CODING_AGENT_DIR` 指定，默认 `~/.pi/agent`。PTY 与额度展示属于桌面端。
- [工作台请求](../src/ui_bridge/workbench.rs)经 `get_commands` 确认扩展命令存在，再通过 `desktop:workbench` 发送 `{action, input, chinese}`。返回 `{text, rows?, actions?}`，行结构为 `{label, detail?, action, value, depth?}`。操作必须在扩展侧校验，不能把可见行当作授权。关闭面板丢弃迟到的展示结果，不撤销已确认的操作。

| 模块 | 开关与接口 |
| --- | --- |
| [项目](../extensions/pi-desktop-bridge/src/harness/workspace.ts) | `workspace.files`、`workspace.git`、`workspace.terminal`；文件管理单击选中、双击系统打开及右键重命名/复制/剪切/粘贴/删除，文件页未选择时不显示“单击选择”提示；Git 支持提交、单文件或全部暂存/取消暂存/放弃更改；工作台 `files`、`git`、`terminal`；独立入口 `/workspace` |
| [工具](../extensions/pi-desktop-bridge/src/harness/tools.ts) | `tools.ask`、`tools.todo`；模型通过 `ask` 请求选择或文本，`todo` 以整表原子更新方式管理带状态（`pending`/`in_progress`/`completed`）的分支任务并在 `before_agent_start` 注入简洁指引，用户通过 `/todos` 查看 |
| [历史](../extensions/pi-desktop-bridge/src/harness/history.ts) | `history`；原生会话树切换节点与分叉，基于 diff 的检查点 `history:list/show/diff/revert` 回退当前分支文件，命令 `/file-history list`、`/file-history show [检查点 ID] [路径]`、`/file-history revert [检查点 ID]`；项目数据库与对象格式见[项目历史存储](../extensions/pi-desktop-bridge/src/harness/project-history.ts) |
| [记忆](../extensions/pi-desktop-bridge/src/harness/memory.ts) | `memory.enabled`、`memory.autoRecall`；`memory:list/search/save/capture/revise/forget`、`/branch-memory`、只读工具 `branch_search`（支持 `branch`/`project`/`all` 范围）、`branch_read`（支持 `spill:<id>` 与 `project:<segmentId>`） |
| [共享记忆与溢写](../extensions/pi-desktop-bridge/src/harness/shared-memory.ts) | `SharedProjectMemory` 与 [溢写存储](../extensions/pi-desktop-bridge/src/harness/spill.ts)；固定角色与 `adaptive` 模式共用外部 SQLite FTS5 项目索引与大工具输出外部溢写存储（拒绝敏感内容与仓库内路径，按需分段读取）；统一索引覆盖文件 diff、会话链、当前知识与记忆修订，读取时复验来源存在性与权限 |
| [订阅额度](../extensions/pi-desktop-bridge/src/harness/quota.ts) | `quota`、`quotaProviders`、`quotaApis`；内置 HTTP/流式响应与主动查询、状态广播和自定义 HTTP API 统一在上下文窗口弹窗展示；详见[统一用量与订阅窗口](#统一用量与订阅窗口) |
| [模型](../extensions/pi-desktop-bridge/src/harness/models.ts) | `models.mode`、`models.roles`（主流程使用 `plan`、`executor`；`explorer` 仅供显式 subagent，`side`、`title` 用于辅助请求；旧 `review` 字段保留读取但不参与主流程）、`models.efforts`、`models.maxCalls`、`models.side`、`models.title`；固定角色注册 Pi 原生虚拟模型 `pi-harness/orchestrator`，在模型选择器顶部常驻展示，使用设置中配置的角色方案；所有模式始终提供无工具 `subagent` 工具（`consult/create/send/list/close`）；`/team`、`/side`、工作台 `side` |
| [权限](../extensions/pi-desktop-bridge/src/harness/permissions.ts) | `permissions.enabled`、`permissions.preset`、`permissions.ask`、`permissions.allow`、`permissions.deny`、`permissions.directories`；[Shell 内容分析](../extensions/pi-desktop-bridge/src/harness/shell-policy.ts)区分只读、常规、外部路径与高风险命令；`/permissions` 查看，`/permissions reset` 清除临时授权 |
| [定制](../extensions/pi-desktop-bridge/src/harness/customize.ts) | `customize.enabled`；`/customize` 查看策略。`skillPaths`、`promptPaths` 只加载绝对路径；`disabledSkills` 按名过滤技能并拦截显式调用；`prompt` 追加指南；`compaction` 支持 `native`、`manual` 和 `confirm`，手动压缩始终可用 |

## 工作目录与权限

仅在 Pi 信任当前项目时提供文件、Git 和终端操作。聚合工作区的文件与 Git 操作先选择已登记的真实项目目录，所有项目文件夹使用同一套文件树布局，非 Git 仓库温和提示空态并在多文件夹项目中保留返回入口；终端以会话目录为起点。文件树按需展开，单击选中并保留展开与选中状态，双击文件由 Rust 再次验证工作区路径后交给系统默认应用打开；右键菜单支持新建、重命名、复制、剪切、粘贴和确认删除，所有目标路径重新校验且不覆盖外部改动。排除受保护名称、链接与特殊文件；树中最多展示 300 个文件及目录，文本预览上限 32 KiB。选中文件进入内置预览后隐藏新建文件/文件夹入口；Git 顶部负责仓库列表、差异与提交详情的返回导航且根据已显示页面复用同一返回按钮，等待新页面到达后再切换返回目标，正文显示常驻提交消息框与全宽提交按钮（支持 Ctrl+Enter 提交暂存更改），按「暂存的更改」和「更改」分组显示状态与数量，支持悬停单文件或分组执行暂存、取消暂存、放弃更改（含未跟踪文件）与确认提交（单文件与全部放弃均二次确认）；更改列表与时间线各自滚动，更改列表按可见内容收缩，空态或折叠时将剩余空间留给时间线，时间线保留固定最小高度并支持整行折叠，展示最近 40 条提交、当前分支与提交上的本地/远端/标签引用（分别绘制为紧凑标签），点击提交整行查看补丁详情；各分组最多 150 项，差异与提交详情整体作为一个等宽代码块按行着色，不切换 Git 分支、不移动 HEAD。

[交互终端](../src/ui_bridge/terminal.rs)在通过信任检查后为会话启动单个本机 PTY 实例，直接调用用户默认 `$SHELL`（不覆盖 rc/profile/提示符），提供重启按钮而不再维护多标签栏。终端在初始化与点击时获取焦点，不定时抢占消息输入框。键盘、调整大小和输出直接在 Rust 与终端间传递，不经过 Pi，输出按当前会话过滤，避免切换时串屏。切页或收起工作台不会终止 Shell；通过关闭终端能力、删除会话或退出应用结束进程。支持滚轮回看、`Ctrl+Shift+C` 复制屏幕、`Ctrl+Shift+V` 粘贴及 `Ctrl+C` 中断。命令按当前用户权限运行，不受模型工具审批约束。

工具审批在 Pi 的 `tool_call` 边界执行，默认启用“平衡”预设。三档预设为 `strict`（严格）、`balanced`（平衡，默认）与 `permissive`（宽松），统一决定高风险操作与允许目录之外的外部访问：严格拒绝高风险操作，修改类操作与外部读取需询问，阻止外部写入；平衡仅对高风险操作与外部写入询问，外部读取及允许目录内常规操作直接允许；宽松除受保护凭据、黑名单和询问规则外允许操作。显式关闭 `permissions.enabled` 时保持关闭。

Shell 工具通过 [shell-policy.ts](../extensions/pi-desktop-bridge/src/harness/shell-policy.ts) 解析常见命令、管道、重定向、包装器、`cd`、嵌套 Shell 与命令替换，按实际命令内容和路径分类，而不是按工具名一刀切；无法解析或动态目标会升级为待审批/拒绝。判定顺序为：受保护凭据路径始终拒绝；显式黑名单、询问规则、白名单依次匹配，前者优先；其余操作按所选预设执行目录访问与高风险策略。因此询问规则可强制发布、推送等操作每次确认，白名单不能绕过它，但单次或本会话审批仍可放行；由询问规则触发的审批只提供单次或本会话选项，避免出现无法覆盖询问规则的持久白名单。规则独立于预设，支持工具名、`bash:<glob>`、`powershell:<glob>`、`write:<路径 glob>`、`read:<路径 glob>`、`path:<路径 glob>` 与 `tool:<名称>`，项目规则与全局规则相加以避免项目删除全局限制。

附加目录将用户明确登记的路径按常规工作区处理，解析符号链接与相对主目录（`~`）后加入允许根目录；它不会绕过受保护凭据、拒绝/询问规则、敏感文件或高风险判定，严格预设下修改类操作仍需审批。审批以允许目录、工具名与访问目标区分会话授权：文件读写工具按操作与路径复用，同一外部文件修改内容不会重复询问；Shell 保持完整命令绑定，调整命令参数仍需重新审批；其他工具按完整输入区分。无交互界面、取消或拒绝时阻止待审批操作。审批界面分别展示原因、工作目录和可复制等宽代码块，按本次决定与持久化决定分组提供拒绝、仅允许此次、本会话允许此操作，以及将精确操作加入本项目或全局白名单/黑名单；持久化写入用户目录配置并通过桥接事件刷新设置页与其他会话。全局与项目设置使用逐条添加/删除的规则与目录编辑器，不再要求手写整份多行配置。含敏感值（如令牌）的 Shell 命令只提供单次或本会话选项，不把凭据写入名单。单次允许不缓存，会话允许在树切换或运行时更换后失效。`ask` 的用户回答不能充当授权；目录隔离解析工作区真实路径、符号链接与硬链接，并覆盖聚合工作区的全部项目目录。此机制是工具调用边界的内容审批与预设化目录策略，不是操作系统沙箱，不保证分析任意脚本/内联代码的实际 I/O，也不代管终端、其他扩展或子进程的直接访问。

## 文件与分支一致性

1. 一轮中对受支持的 `write`、`edit` 目标只记录首次调用前和成功执行后的内容与权限。最多 16 个文件，每文件不超过 2 MiB，单轮修改前后版本合计读取不超过 8 MiB，排除二进制、凭据路径和链接；排除提示标明文件与原因并按文件去重。Shell、外部编辑器及任意第三方写入不属于捕获范围。
2. 修改前版本在首次工具调用时立即压缩写入内容寻址对象，轮次内只保留哈希与权限；`turn_end` 逐文件读取修改后版本、计算一次行 diff 并释放缓冲区，不累计整轮完整镜像。检查点提交到用户目录的项目外部 SQLite 数据库：内容按 SHA-256 寻址，修改后的文本版本以相对前一版本的有界压缩行 diff 保存（链过长回退完整对象），同时保留有界可读补丁（64 KiB 上限）和增删行数。会话中的 `harness.checkpoint` 只保存提交随机键和数量，不携带正文或文件路径。旧 `pi-harness-history/` 完整镜像在首次引用时懒迁移并保持原文件不变；分叉共享祖先提交，复制会话文件不携带对象，不能仅根据单份会话删除共享提交。
3. `session_tree` 比较实际新旧叶节点。分叉时旧运行时仅在同一进程交接来源、目标会话路径与引用，新运行时在 `session_start` 校验匹配。按共同前缀逆向撤销旧侧、正向重放新侧，合并同一路径。显式回退包含所选检查点及其后改动，成功后写入反向检查点，不移动对话叶节点到过去。
4. 文件路径、项目、内容和权限必须匹配预期。用户核对完整列表后才逐文件替换，执行前再次检查；失败时逆序补偿，补偿失败提示人工处理。不保证跨文件原子性。取消或冲突不会撤销已经完成的对话切换，文件也不会被强行覆盖。文件恢复不改动 Git 索引和 HEAD。
5. 文件历史、会话历史与记忆历史共享项目外部存储边界和统一索引，但不互相改写权威来源：会话仍以 Pi 原生祖先链为准，记忆仍保留修订、撤销、适用期与来源隔离，文件检查点仍以内容哈希和分支引用恢复。历史检索显式选择来源并按来源均衡返回，默认不增加常驻历史工具、不自动召回，也不把某一来源的内容提升为指令；读取会复验当前权限和来源存在性，记忆修订通过 `memory_revision` 来源给出旧快照与相邻修订 diff，并标明 `current` / `changed` 有效性而非静默跳转到新版本。

笔记以 `harness.memory` 追加。用户可以直接记录决策，或搜索当前分支对话，在摘录上点击加号，编辑并确认保存。保存前重新验证来源仍在当前分支且未被上下文编辑移除；修订保留原始来源，修订与遗忘通过引用旧 ID 生效，不抹除历史记录。笔记从当前祖先链还原。分支检索读取当前祖先链的原始记录（包括 Pi 压缩前的消息、工具调用与结果、摘要和笔记），不受压缩摘要对旧条目的上下文截断影响，但遵守最新的上下文编辑：移除的条目不参与检索或读取，替换内容按替换后的文本检索；隐藏思考与敏感内容不进入检索。`branch_search` 返回排序摘录与 Pi Entry ID，支持 `limit`；`branch_read` 按 Entry ID 与字符偏移分段读取完整记录。自动召回仅把最多三条相关笔记临时插入用户消息之前，标注为参考数据，不写回系统提示词或会话；自动附加的参考数据不会替代用户原始请求成为路由输入。

## 模型选择与记账

角色值是 `provider/id`，留空继承当前模型或全局/项目默认模型。候选项来自实时 `modelRegistry`，叠加 Pi 的 `scopedModels` 和桌面显式启用列表；调用时重新校验，失效时不静默改用另一模型。`roles` 模式不再向主模型暴露 consult 工具，而是注册 Pi 原生虚拟模型 `pi-harness/orchestrator`，由[角色路由](../extensions/pi-desktop-bridge/src/harness/model-routing.ts)将会话阶段保存在原生分支状态中；模型选择器顶部常驻 Orchestrator 选项（不单独建立 provider 分类）。规划模型支持推理时，悬停或点击该行在右侧选择规划模型的思考强度：`inherit` 恢复角色配置，其余项只覆盖当前会话的规划与复查强度，不改设置、不作用于执行模型，新会话或重载后恢复。plan 使用配置的规划模型，executor 使用配置的执行模型，executor 未配置时使用全局/项目默认模型；review 固定使用规划模型与规划强度，不再读取单独的 review 模型。设置页只展示主流程的规划、执行角色；`explorer` 保留给显式 subagent，不进入主流程。默认单模型，只有选择 Orchestrator 才启用固定流程。

空闲时预览规划模型与下一次请求强度，运行时通过遥测 `orchestration`（含规划预览、支持档位与会话临时覆盖）及逐请求系统提示同步实际角色和模型。推理强度按会话临时覆盖（仅规划/复查）、角色配置、模型配置、默认设置、中等依次回退，再按物理模型支持范围调整。不支持推理时不显示强度。Orchestrator 模式下消息轮次按该轮历史是否由 Orchestrator 调度显示「编排器」，不固定为最后一个物理模型 ID，切换当前模型不会改写已完成轮次；输入栏仍显示当前角色将使用的实际模型与强度。

规划模型对用户要求的结果和关键设计决策负责，自主决定如何获取信息、分析和制定方案。纯咨询、规划或审查请求不进入实施；小、局部、低风险任务直接完成并验证。对于实施请求，意向或计划本身不代表完成；除非有实际阻碍或需用户批准，应持续推进到验证完成。

Orchestrator 在同一智能体、同一分支内通过 `switch_mode({mode})` 切换工作模式。工具单独调用，参数仅为目标模式，不要求交接报告、正文或历史索引。关键决策若尚未体现在会话或工作区，可按需保留在普通消息里，不依赖跨模型共享隐藏思考。成功的模式切换在下一次请求生效，不创建子代理，不额外请求调度或总结模型。历史分支的旧交接记录仍可恢复。

- `plan` 默认只读，负责必要的探索、根因分析、方案设计和验收条件。仅理解需求、有初步思路或知道从何查起，不代表可以进入实施。若主要难点仍是理解问题或决定方案，应继续规划；当共享上下文足以支持实施，无需重新探索整体设计或补做关键决策，且剩余工作以实现和验证为主时，才进入 `execute`。可复用已有结论，不限定调查方式或工具调用次数。
- `execute` 使用原有 executor 配置，沿用已有方案，自主处理局部实现、调试与验证。若证据推翻方案、问题仍不明确或需要新的关键决策，返回 `plan`；复杂、跨模块、高风险或用户要求复查的任务进入 `review`，其余任务验证后可直接完成。
- `review` 使用规划模型与规划强度，独立只读检查实际结果，可完成任务、返回 `execute` 修正问题或返回 `plan` 重新决策，不限制迭代轮数。

只读是模式提示，不是权限沙箱，切换不改变工具审批策略。启用分支记忆且 `branch_read` 可用时，执行记录附带匹配到的工具结果条目标识 `[result:ID]`，可用 `branch_read({id})` 分段回查，或用 `branch_search` 搜索。索引只匹配当前分支的调用标识、时间戳与工具名，匹配不唯一时省略，读取仍受编辑与敏感信息过滤约束。

角色上下文按请求分离，原始会话分支和 Pi 原生树始终保留完整消息与工具输出。executor 请求使用自身上下文窗口内的完整分支；executor 超窗时 Pi 按原生策略压缩共享分支（手动 `/compact` 或溢出恢复同样适用）。plan/review 请求通过 `context_with_system` 在请求副本上生成[本地确定性角色投影](../extensions/pi-desktop-bridge/src/harness/role-context.ts)：完整保留系统提示与工具声明、用户请求、规划/复查自身消息与工具调用/结果、压缩摘要及手动历史，只把显式切换后的执行阶段整理为执行记录（路径、命令、结果状态与模型说明，完整原始输出仍留在分支）；只有显式切换进入执行阶段的消息按执行记录整理，之前手动使用同一物理模型的普通轮次保持原对话。投影不按固定字数裁剪规划/复查自身历史，不反复按预算缩减消息，不额外调用总结模型、不写入分支或改变会话树。Pi 的阈值压缩按实际生效的规划/复查投影估算，而不是执行阶段的冗余输出：仅执行模型历史较大不会触发规划压缩；当规划/复查自身有效上下文接近窗口上限时，允许 Pi 原生压缩共享分支，摘要由团队内较大窗口模型生成，原始旧条目继续保留在会话树并可经 `branch_search`/`branch_read` 找回。压缩摘要等 direct 请求选择已配置规划、执行模型中窗口较大者且不改变阶段。交给 executor 前按 Pi 实际生效的压缩参数（全局或当前 `pi-harness/orchestrator` 的 `compaction.modelOverrides`）验证完整分支经原生压缩后能容纳当前助手消息与保留尾部，无法容纳或压缩被关闭时明确拒绝并提示留在当前模型继续或收尾；交回 review 不再按固定预算阻止，由角色投影与 Pi 自然压缩处理。其他压缩失败保留 Pi 的原始错误，不静默换模型。

自动重试沿用失败请求的模型、角色与强度；中断、错误或未完成的工具轮次后，只有明确的继续/恢复类短指令才恢复原角色并提交中断前已成功的模式切换，新的独立请求仍从 plan 开始。正常完成的用户轮次也从 plan 开始；分支切换丢弃运行时缓存，继续未完成轮次时读取当前分支保存的阶段。手动切到单模型会立即移除 `switch_mode`、调度提示与临时强度，即使发生在同一工具轮次中也按普通单模型运行；再切回 Orchestrator 时从全新 plan 开始，不继承旧阶段或临时强度，该重置状态写入会话分支，重载后仍保持全新规划。

`adaptive` 模式不在模型选择器中添加虚拟模型；启用后跳过旧版 `subagent`、`harness_resources` 与 `harness_consult`，改为安装自包含的 `adaptive-pi` 运行时，并在右侧工作台注册「自适应运行时」标签页（支持健康重置、历史索引重建与运行中子智能体取消）及 `/adaptive` 命令：

- **资源与预算**：实时同步 `modelRegistry`（过滤 `pi-virtual`）与订阅额度，维护降级/离线冷却、延迟分位数（p50/p90）与 `effort` 钳制审计；默认按非缓存 Token（`input + output + cacheWrite`）计量，未知用量不按零估算，硬限额下采取保守阻塞。`get_resources` 与 `spawn_agent` 显式暴露 `defaultTimeoutMs` 与 `maxTimeoutMs`；工具返回值统一剥离 `rawUsage`。
- **控制权与子智能体**：`handoff` 通过单主控状态机、CAS 版本号与不可变检查点转移控制权，支持事务性回滚及去重的自动回退。`spawn_agent` 支持 `readonly`、`isolated`（外部 Git 隔离工作树，需项目受信任且路径安全）与 `shared` 模式，上限由全局 `subagentWorkspace` 决定；禁用 `bash`/`powershell` 与 `allowNetwork=true`，运行至超时 60% 时注入软收尾提示。
- **验证与外部记忆**：持久化状态统一锚定在 `<PI_CODING_AGENT_DIR>/pi-adaptive/projects/<storageKey>` 下，检测业务仓库内路径与符号链接并安全回退至 `:memory:` SQLite；记录脱敏后的 `ActionReceipt`、验证台账与宿主侧证据状态，默认启用 SQLite FTS5 记忆（含中文二元词分词、写入权限分级、硬删除传播及敏感信息脱敏）。
- **项目覆盖与默认关闭开关**：项目级 `pi-harness.json` 仅允许收窄 `models.adaptive.allowedResources`（与全局列表取交集），不能放宽预算、工作区权限或安全策略；`workspaceGuard` 与 `projectHistoryIndex`（O+G+J 均衡 BM25 索引，递归扫描子目录会话）默认关闭。已移除的旧实验开关在加载既有配置文件时会被安全忽略。
- 旁路问答与首条消息自动命名仍可独立开启，使用各自辅助调用路径并计入用量；`off` 与 `roles` 模式保持原有无工具 `subagent` 与 Orchestrator 编排器行为。

任务清单区域位于对话底部输入框上方，使用复选框和任务文本展示，标题为 `Todo (N)`，仅支持用户折叠/展开；清除与重建由模型调用 `todo` 工具完成。

`side` 在会话进程内保留最近 20 轮独立问答，直接复用主对话的 `MessageList`、`WorkSegmentView`、`ToolCallRow` 与 `Composer`（专用紧凑圆角输入框）及同一套 Rust 轮次构建/流式状态机：发送后通过桥接事件通道 `__pi_desktop__.event` 实时推送思考、工具准备/执行/完成与正文流式活动流（不再显示单纯“正在回答…”文本），支持中止生成、持久化展开状态、右键复制菜单、相对时间与跟随“模型名称显示”偏好（展示名称 / 模型 ID）。每次请求以只读方式携带当前可见主对话全部用户与助手文本（不做字符截断）、已保存的旁路问答和当前问题，不追加主对话消息；在受信任工作区中提供受限的只读文件工具（`read_file`、`list_dir`、`search_files`，拦截敏感与越界路径，单次最多 8 步）并结构化展示思考与工具调用步骤。切换分支或重载时丢弃旁路历史。`title` 在用户首条消息到达时异步请求短标题，写入前再次检查手动名称。两者都可能把对话文本发送给与主模型不同的服务商，均需单独开启，且不消耗 consult 次数。所有辅助请求以 Pi `appendUsage` 记录实际响应模型和用量，不保存请求正文。

## 统一用量与订阅窗口

- 用量统计按会话文件聚合。TPS 根据提供方输出令牌数与解码耗时计算（流式输出排除首字等待耗时，包含隐藏推理时回退为整段流式耗时，不按字符数猜测），流式过程中使用滑动窗口实时更新，跨轮次按物理模型做加权平滑并保留最近有效值，界面统一以整数显示。所有 provider 的额度统一展示在上下文窗口弹窗：provider 作为子标题，每个时间窗口只占一行文本且不显示来源，窗口名称与重置时间合并在同一行并区分字体颜色（24 小时内直接显示相对时间），右侧展示剩余比例与圆环（与上下文圆环样式一致）；汇总控制进程主动查询与所有会话的最新快照，列表过长时弹窗内滚动，弹窗打开时立即刷新并在打开期间定时刷新，不依赖对话请求发送或响应。不展示提示缓存项；没有任何可信额度数据时不创建额度分区及其分隔线，也不推定存在限制或用费用/Token 估算余额。扩展广播仍可直接并入输入框上方状态栏右端；设置页将左侧状态栏、右侧状态项与上下文窗口分成三处独立配置，右侧状态项（原生右侧遥测与广播，不含项目名/分支等左侧项和具有独立弹窗的上下文窗口）使用下拉框选择直接显示、仅展开显示或完全隐藏。
- 额度采集优先主动自动刷新，通过 `desktop:quota-refresh` 在控制进程集中调度，并通过 Pi 公开的 `modelRegistry` 获取运行时认证（不直接读取 `auth.json`），自动发现已配置的内置 provider。内置主动适配表涵盖：`openai-codex`（`chatgpt.com/backend-api/wham/usage`）、`anthropic`（仅 OAuth 凭据查询 `api.anthropic.com/api/oauth/usage`）、`openrouter`（`/api/v1/credits`，失败或无余额时回退 `/api/v1/key`）、`kimi-coding`（`api.kimi.com/coding/v1/usages`）、`zai` / `zai-coding-cn`（`.../api/monitor/usage/quota/limit`）、`minimax` / `minimax-cn`（`.../v1/api/openplatform/coding_plan/remains`）与 `github-copilot`（`copilot_internal/user`）。被动来源作为补充：HTTP 响应头（Codex 与 Anthropic 订阅头）、Codex SSE/WebSocket 的 `provider_stream_event`、`provider:quota` 事件总线、扩展状态广播 `setStatus("quota:<provider>", JSON)` 以及用户自定义 HTTP API。不把 RPM、TPM 或本地费用换算为订阅额度；编排器虚拟模型的实际响应按当前路由目标归属到物理 provider，不归属到 `pi-harness`。同一 provider 的同一窗口只占一行，优先采用时间戳较新的采样，时间相同按 HTTP/Stream、Key/Account/API、Broadcast 顺序选择。
- 事件总线格式为 `{ provider, timestamp?, windows: [{ window, remaining, source?, timestamp?, resetAt? }] }`，其中 `remaining` 为 0..1 比例，`resetAt` 可为毫秒/秒时间戳或 ISO 时间；空窗口列表清除该 provider 的事件快照，不影响响应头或自定义 API 来源，非法字段丢弃。状态广播使用键 `quota:<provider>`，值为 `{ timestamp?, windows: [{ window, remaining, resetAt?, timestamp? }] }`（不重复写 provider）；清空该状态键或发送空 `windows` 都会清除该 provider 的广播额度，非法广播不会进入普通状态栏。原始响应、配额内容和令牌不进入桌面协议或日志。
- 全局设置的「输入栏 → 上下文窗口」下，`quota` 为额度总开关，`quotaProviders` 按 provider 保存布尔值（缺省开启，`false` 关闭该 provider 的展示与主动查询），设置页列出已知及已配置的 provider 供逐项开关，并排除 `pi-harness` 虚拟模型 provider。`quotaApis` 是自定义 API 数组，每项为 `{ provider, url, env?, authHeader?, authPrefix?, format?, window?, windowsPath?, remainingPath?, totalPath?, resetAtPath?, timestampPath?, windowPath?, unit? }`：`env` 是保存密钥的环境变量名（不使用 `auth.json`），只允许 `Authorization`/`x-api-key`/`api-key` 且默认前缀为 `Bearer `（非 Authorization 头默认为空）；`format` 支持 `standard`（默认读取 `windows` 或 `remainingPath`）、`openrouter-credits` 和 `budget`；JSON 路径用点分隔且不得包含原型链字段。自定义与内置请求只允许 HTTPS 或本机 HTTP，超时 8 秒、响应上限 256 KiB、禁止重定向；对 HTTP `429` 按 `Retry-After` 或指数退避冷却，对认证失败或无效载荷进入长冷却并保留上次有效快照。桌面端在启动、保存额度设置、后台定时、轮次结束与打开上下文窗口弹窗期间主动刷新。
- `PI_OFFLINE=1` 时不发起内置或自定义主动查询，仍可被动采集响应头并接收广播。令牌只从环境变量进入请求头，不保存到桌面配置、不进入遥测或错误提示；配置写入时校验 URL、字段和环境变量名。
- 上下文压缩卡片在消息页默认折叠，“上下文已压缩”与 Token 数同行显示，展开后只展示完整摘要；会话树保留压缩标记与 Token。独立对话列表支持一键折叠/展开；标题栏的会话树与工作台按钮与窗口控制按钮一起右对齐。

## 验证

[模块测试](../extensions/pi-desktop-bridge/test/harness.test.mjs)覆盖配置、三档权限预设、Shell 内容分类、预设化目录隔离、白名单/黑名单优先级、项目覆盖与审批持久化、作用域、冲突、记忆、模型路由、subagent、文件/Git 操作与统计；[自适应运行时测试](../extensions/pi-desktop-bridge/test/adaptive.test.mjs)覆盖配置收窄、外部路径防污染、资源健康与额度、非缓存预算与任务信封、工具契约与 `rawUsage` 剥离、事务性交接、工作区守卫与验证台账、SQLite FTS5/中文二元词记忆、项目历史索引（O+G+J）以及工作台/遥测快照；[RPC 契约测试](../extensions/pi-desktop-bridge/test/bridge.test.mjs)使用临时用户目录、真实 Pi 进程和回环地址上的模拟模型服务，验证重载、工具写入、审批名单持久化复验、分叉、恢复、标题、旁路与用量。上述测试不验证外部服务商的计价或模型质量。界面另需验证窄窗口、深浅色、长确认正文滚动、会话切换和弹窗乱序回复。
