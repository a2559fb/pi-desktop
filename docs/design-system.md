# 设计系统与组件规范

本文定义 `pi-desktop` 的统一视觉令牌、复用原语、交互承载边界与自动化校验规则。
令牌唯一定义源为 [ui/theme.slint](../ui/theme.slint)，公共控件位于 [ui/components/common.slint](../ui/components/common.slint)，渲染后端与布局约束见 [界面架构与渲染约定](frontend.md)。

## 1. 令牌体系

所有界面组件统一引用 `Theme` 全局单例令牌，避免在业务组件中散落硬编码字号、间距、圆角、阴影颜色或中性边框色。

### 颜色与表面层级

- 背景层级：`bg-canvas`、`bg-surface`、`bg-surface-hover`、`bg-surface-active`、`bg-surface-elevated`、`bg-input`、`bg-sidebar`、`bg-header`、`bg-terminal`。
- 文本层级：`text-primary`、`text-secondary`、`text-muted`、`text-on-accent`、`text-tooltip`、`fg-terminal`。
- 边框与分割：`border-subtle`、`border-strong`、`border-width`、`border-divider`、`border-tooltip`。
- 语义色：`accent` / `accent-soft` / `accent-hover`、`success` / `success-soft`、`warning` / `warning-soft`、`error` / `error-soft`、`danger-solid` / `danger-fg`。
- 控件辅助：`toggle-knob-off`、`bg-tooltip`。

### 间距、字号、尺寸与圆角

- 间距：`space-2xs`、`space-xs`、`space-sm`、`space-md`、`space-lg`、`space-xl`、`space-2xl`、`space-3xl`。
- 字号（均乘以 `font-scale`）：`text-2xs`、`text-xs`、`text-sm`、`text-base`、`text-md`、`text-lg`、`text-xl`、`text-kpi`。
- 字重：`weight-regular`、`weight-medium`、`weight-semibold`、`weight-bold`。
- 图标尺寸：`icon-xs`、`icon-sm`、`icon-md`、`icon-lg`。
- 控件高度：`control-xs`、`control-sm`、`control-md`、`control-lg`。
- 列表行高：`row-sm`、`row-md`、`row-lg`。
- 圆角：`radius-xs`、`radius-sm`、`radius-md`、`radius-lg`、`radius-xl`、`radius-pill`。
- 阴影模糊与颜色：`shadow-sm-blur`、`shadow-md-blur`、`shadow-lg-blur`、`shadow-color-sm`、`shadow-color-md`、`shadow-color-lg`。

## 2. 复用原语

| 组件 | 用途 | 关键约束 |
| --- | --- | --- |
| `SectionCard` | 设置与表单分区卡片 | `height: body.preferred-height`，内边距与圆角取自 `Theme` |
| `SettingRow` | 左文案右控件的标准设置行 | 固定行高对齐、描述文字可省略 |
| `DockCard` | 对话页输入框上方停靠浮窗外壳 | 仅用于对话页停靠式交互（`ask`、命令选择、确认、输入） |
| `EmptyStateHint` | 空白态单行提示 | 有内容后隐藏，不保留占位空白 |
| `SurfaceDivider` | 轻量分割线 | 仅用于确有必要的语义分组，使用 `Theme.border-divider` |
| `ActionButton` / `IconButton` | 标准操作与图标按钮 | 默认高度取 `Theme.control-md` / `Theme.control-sm`，图标按钮挂 `TooltipHub` |
| `FlatInput` / `FlatSelect` / `FlatTextArea` | 单行输入、下拉选择、多行文本域 | 默认高度 `Theme.control-md`；多行空态占位可点击聚焦 |
| `ToggleSwitch` / `TagBadge` | 布尔开关与紧凑标签 | 颜色、圆角与字号统一来自 `Theme` |

## 3. 浮窗与通知边界

- 应用不维护内置 Toast 堆栈。
- 常规成功操作保持静默，不弹出重复提示。
- 对话页的扩展提问、命令列表、文本输入与确认弹窗统一渲染在输入框上方的停靠区（`ComposerExtensionDock`、`ComposerCommandDock`、`ComposerInputDock`、`ComposerConfirmDock`），非对话页回退为居中模态框。
- 设置页与项目设置页的保存或校验错误通过顶部可关闭的 `settings-error` 内联横幅展示，保存成功后自动清除。
- 后台任务异常、启动失败、会话中断、扩展 `notify` 与跨页面异步错误通过系统原生通知通道发送。

## 4. 自动化卫生检查

集成测试自动扫描 `ui/` 下除 `ui/theme.slint` 外的全部 `.slint` 文件，确保：

- 不出现内联 `drop-shadow-color: #...` 十六进制字面量。
- 不重复书写已收敛到 `Theme` 的中性外壳与危险按钮十六进制色值。
