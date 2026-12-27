# 本地 Crate 补丁

## `i-slint-core`

在 `shared-parley` 文本渲染路径上保留最小本地补丁，解决行内代码胶囊拆分与通用等宽字体族映射问题：

1. **`textlayout/sharedparley/draw.rs`（`draw_inline_code_backgrounds`）**：将同一行内属于同一 `Style::Code` 范围且连续的 `GlyphRun` 合并为单个圆角胶囊背景，避免数字与字母因字体切换各自绘制独立边框；同时优化浅色与深色主题下的胶囊填充与描边对比度。
2. **`textlayout/sharedparley/shaping.rs`（`Style::Code`）**：在 `Monospace` 之后追加 `SansSerif` 回退并调整 `INLINE_CODE_FONT_SCALE`，保证 ASCII 与数字使用清晰等宽字体，行内代码中的中文字符可正常回退渲染。
3. **`textlayout/sharedparley/shaping.rs` 与 `graphics.rs`（字体族解析）**：将 `"monospace"`、`"sans-serif"`、`"serif"`（忽略 ASCII 大小写）在排版与字体查询路径中都映射为对应的 `GenericFamily::*`，使 `Theme.font-mono: "monospace"` 在未安装特定具名字体时也能正确解析为系统原生等宽字体；界面空字体族继续使用系统 `system-ui` / `sans-serif` 默认字体。

升级 Slint 依赖时需同步核对并保留上述三处改动。
