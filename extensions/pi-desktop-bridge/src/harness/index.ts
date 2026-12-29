import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { clampThinkingLevel } from "@earendil-works/pi-ai/models";
import type { TelemetryTracker } from "../telemetry.ts";
import { readHarness, type HarnessOptions } from "./config.ts";
import { installTools } from "./tools.ts";
import { installCustomize } from "./customize.ts";
import { installHistory } from "./history.ts";
import { branchRecords, findRecords, installMemory } from "./memory.ts";
import { installModels } from "./models.ts";
import { installPermissions } from "./permissions.ts";
import { installQuota } from "./quota.ts";
import workspace, { explorer, gitPanel, type Panel, type Translator } from "./workspace.ts";

export function installHarness(pi: ExtensionAPI, tracker?: TelemetryTracker) {
  let config: HarnessOptions;
  try { config = readHarness(); } catch {
    pi.on("tool_call", () => ({ block: true, reason: "Repair pi-harness.json and reload" }));
    pi.on("session_start", (_, ctx) => ctx.ui.notify("Invalid pi-harness.json. Tools blocked until repaired and reloaded.", "error"));
    return async (): Promise<Panel> => { throw new Error("Repair pi-harness.json and reload"); };
  }
  installPermissions(pi, config.permissions);
  const todo = installTools(pi, config.tools);
  installCustomize(pi, config.customize);
  const memory = config.memory.enabled ? installMemory(pi, config.memory.autoRecall) : undefined;
  const history = config.history ? installHistory(pi) : undefined;
  const models = installModels(pi, config.models, { tracker, clampThinkingLevel });
  const refreshQuota = config.quota && tracker ? installQuota(pi, (ctx, rows, mode, provider, origin) => {
    tracker.mergeQuotas(rows, mode, provider, origin);
    tracker.emit(pi, ctx, true);
  }, {
    config,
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
      if (op === "clear") await models(ctx, "clear", "");
      else if (input.trim()) await models(ctx, "side", input);
      const turns = JSON.parse(await models(ctx, "transcript", "")) as {question:string; answer:string; thinking?:string; model?:string}[];
      return {
        text: turns.length ? "" : t("Ask about the visible conversation. This side thread stays separate from the main dialogue until you switch branches or reload.", "围绕当前可见对话提问。旁路问答与主对话分离，切换分支或重载后移除。"),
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
      return {
        text: items.length ? "" : op === "search" ? t("No matches on this branch", "当前分支没有匹配结果") : t("Save decisions here, or search the conversation and turn an excerpt into a note.", "在这里记录分支决策，或搜索对话，将摘录保存为记忆。"),
        rows: items.map(r => ({
          label:r.kind === "note" ? records.find(n => n.id === r.id)!.text : r.text,
          detail:r.kind === "note" ? `${t("From", "来源")} · ${r.source}` : `${r.kind} · ${r.id}`,
          value:r.id, action:r.kind === "note" ? "note" : "source",
        })),
      };
    }
    if (history && action === "history:revert" && input) return {text: await history(ctx, "revert", input)};
    throw new Error(t("Unavailable. Check global settings and project trust.", "功能不可用，请检查全局设置与项目信任。"));
  };
}
export default function harness(pi: ExtensionAPI) { installHarness(pi); }
