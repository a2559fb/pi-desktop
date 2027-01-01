import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { clampThinkingLevel } from "@earendil-works/pi-ai/models";
import type { TelemetryTracker } from "../telemetry.ts";
import { envTranslator, readHarness, type HarnessOptions } from "./config.ts";
import { installTools } from "./tools.ts";
import { installCustomize } from "./customize.ts";
import { installHistory } from "./history.ts";
import { branchRecords, findRecords, installMemory } from "./memory.ts";
import { installModels } from "./models.ts";
import { installPermissions } from "./permissions.ts";
import { installQuota } from "./quota.ts";
import { SharedProjectMemory } from "./shared-memory.ts";
import { installSpillStore, SpillStore } from "./spill.ts";
import workspace, { explorer, gitPanel, type Panel, type Translator } from "./workspace.ts";

export function installHarness(
  pi: ExtensionAPI,
  tracker?: TelemetryTracker,
  options: { backgroundPoll?: boolean } = {},
) {
  let config: HarnessOptions;
  try { config = readHarness(); } catch {
    const t = envTranslator();
    pi.on("tool_call", () => ({ block: true, reason: t("Repair pi-harness.json and reload", "请先修复 pi-harness.json 并重新加载") }));
    pi.on("session_start", (_, ctx) => ctx.ui.notify(t("Invalid pi-harness.json. Tools blocked until repaired and reloaded.", "pi-harness.json 格式无效，修复并重新加载前已阻止工具调用。"), "error"));
    return async (): Promise<Panel> => { throw new Error(t("Repair pi-harness.json and reload", "请先修复 pi-harness.json 并重新加载")); };
  }
  installPermissions(pi, config.permissions);
  const todo = installTools(pi, config.tools);
  installCustomize(pi, config.customize);
  const spillStore = config.memory.enabled || config.models.mode !== "off"
    ? new SpillStore({ workspaceCwd: process.cwd() })
    : undefined;
  const projectMemory = config.memory.enabled
    ? new SharedProjectMemory({ cwd: process.cwd() })
    : undefined;
  if (projectMemory) {
    pi.on("session_shutdown", () => projectMemory.dispose());
  }
  const memory = config.memory.enabled
    ? installMemory(pi, config.memory.autoRecall, { projectMemory, spillStore })
    : undefined;
  if (spillStore && config.memory.enabled) {
    installSpillStore(pi, spillStore, "branch_read");
  } else if (spillStore && config.models.mode === "adaptive") {
    installSpillStore(pi, spillStore, "memory_read");
  }
  const history = config.history ? installHistory(pi) : undefined;
  const models = installModels(pi, config.models, { tracker, clampThinkingLevel, spillStore });
  const refreshQuota = config.quota && tracker ? installQuota(pi, (ctx, rows, mode, provider, origin) => {
    tracker.mergeQuotas(rows, mode, provider, origin);
    tracker.emit(pi, ctx, true);
  }, {
    config,
    backgroundPoll: options.backgroundPoll,
    resolveProvider: ctx => {
      const routed = tracker.orchestration?.(ctx)?.model;
      return routed?.split("/")[0];
    },
  }) : undefined;
  const files = explorer(pi, config.workspace);
  const git = gitPanel(pi, config.workspace);
  if (!tracker && (config.workspace.files || config.workspace.git)) workspace(pi);
  return async (ctx: ExtensionCommandContext, action: string, input: string, chinese: boolean): Promise<Panel> => {
    const t: Translator = (en, zh) => chinese ? zh : en;
    const [area, op = "list"] = action.split(":");
    if (area === "files") return files(ctx, action, input, t);
    if (area === "git") return git(ctx, action, input, t);
    if (area === "todo") { await todo(ctx, op); return {text: "", rows: []}; }
    if (action === "terminal" && config.workspace.terminal && ctx.isProjectTrusted()) return {text: "", root: ctx.cwd};
    if (area === "quota" && op === "refresh") {
      if (refreshQuota) await refreshQuota(ctx, 5_000);
      return {text: "", rows: []};
    }
    if (area === "models" && op === "effort" && models) {
      await models(ctx, "effort", input);
      return {text: "", rows: []};
    }
    if (area === "adaptive" && models?.adaptiveWorkbench) {
      return models.adaptiveWorkbench(ctx, op, input, t);
    }
    if (area === "side" && models && config.models.side) {
      if (op === "abort") {
        await models(ctx, "abort", "");
        return { text: "", rows: [] };
      }
      if (op === "clear") await models(ctx, "clear", "");
      else if (input.trim()) await models(ctx, "side", input);
      const turns = JSON.parse(await models(ctx, "transcript", "")) as {question:string; answer:string; thinking?:string; model?:string}[];
      return {
        text: turns.length ? "" : t("Ask about the visible conversation. This side thread stays separate from the main dialogue until you switch branches or reload.", "围绕当前可见对话提问。旁路问答与主对话分离，切换分支或重新加载后清空。"),
        side: turns,
        rows: [],
      };
    }
    if (area === "memory" && memory) {
      if (op === "forget") {
        const note = branchRecords(ctx).find(r=>r.id===input);
        if (note && ctx.hasUI && await ctx.ui.confirm(t("Forget this note?", "遗忘这条记忆？"), note.text, {timeout:90000})) await memory(ctx, op, input);
      } else if (op === "save" || op === "revise" || op === "capture") await memory(ctx, op, input);
      const records = branchRecords(ctx, op === "search");
      const items = op === "search" ? findRecords(records, input) : records.slice(0, 40);
      const kindLabel = (kind: string) => {
        if (kind === "user") return t("User", "用户");
        if (kind === "assistant") return t("Assistant", "助手");
        if (kind === "bash") return t("Shell", "终端");
        if (kind === "compaction") return t("Compaction", "上下文压缩");
        if (kind === "branch_summary") return t("Branch summary", "分支摘要");
        if (kind === "custom") return t("Extension", "扩展");
        if (kind.startsWith("tool:")) return `${t("Tool", "工具")}: ${kind.slice(5)}`;
        return kind;
      };
      return {
        text: items.length ? "" : op === "search" ? t("No matches on this branch", "当前分支没有匹配结果。") : t("Save decisions here, or search the conversation and turn an excerpt into a note.", "在此记录分支决策，或搜索对话并将摘录保存为记忆。"),
        rows: items.map(r => ({
          label:r.kind === "note" ? records.find(n => n.id === r.id)!.text : r.text,
          detail:r.kind === "note" ? `${t("From", "来源")} · ${r.source}` : `${kindLabel(r.kind)} · ${r.id}`,
          value:r.id, action:r.kind === "note" ? "note" : "source",
        })),
      };
    }
    if (history && action.startsWith("history:")) {
      const op = action.slice("history:".length);
      if (["list", "show", "diff", "revert"].includes(op)) return { text: await history(ctx, op, input, t) };
    }
    throw new Error(t("Unavailable. Check global settings and project trust.", "功能不可用，请检查全局设置与项目信任。"));
  };
}
export default function harness(pi: ExtensionAPI) { installHarness(pi); }
