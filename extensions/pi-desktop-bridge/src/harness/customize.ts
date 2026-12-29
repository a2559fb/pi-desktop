import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { isAbsolute } from "node:path";
import { envTranslator, readHarness } from "./config.ts";

export interface CustomOptions {
  enabled: boolean;
  prompt: string;
  skillPaths: string[];
  promptPaths: string[];
  disabledSkills: string[];
  compaction: "native" | "manual" | "confirm";
}

export function installCustomize(pi: ExtensionAPI, options: CustomOptions) {
  if (!options.enabled) return;
  const disabled = new Set(options.disabledSkills);
  pi.on("resources_discover", () => ({
    skillPaths: options.skillPaths.filter(isAbsolute),
    promptPaths: options.promptPaths.filter(isAbsolute),
  }));
  pi.on("before_agent_start", event => {
    const opts = event.systemPromptOptions;
    if (opts.skills) opts.skills = opts.skills.filter(skill => !disabled.has(skill.name));
    if (options.prompt.trim()) (opts.promptGuidelines ??= []).push(options.prompt.trim());
  });
  pi.on("input", (event, ctx) => {
    const name = event.text.trimStart().match(/^\/skill:(\S+)/)?.[1];
    if (name && disabled.has(name)) {
      if (ctx.hasUI) ctx.ui.notify(envTranslator()(`Disabled skill: ${name}`, `已禁用技能：${name}`), "warning");
      return { action: "handled" as const };
    }
  });
  pi.on("session_before_compact", async (event, ctx) => {
    if (event.reason === "manual" || options.compaction === "native") return;
    const t = envTranslator();
    const reason = event.reason === "threshold"
      ? t("threshold", "达到阈值")
      : event.reason === "overflow"
        ? t("overflow", "上下文溢出")
        : event.reason;
    if (options.compaction === "confirm" && ctx.hasUI && await ctx.ui.confirm(
      t("Compact context?", "压缩上下文？"),
      t(`Pi requested ${reason} compaction.`, `Pi 请求执行上下文压缩（原因：${reason}）。`),
      { signal: event.signal },
    )) return;
    return { cancel: true };
  });
  pi.registerCommand("customize", {
    description: "Show resource and compaction policy",
    handler: async (_, ctx) => {
      const t = envTranslator();
      ctx.ui.notify(t(
        `Compaction: ${options.compaction} · Disabled skills: ${[...disabled].join(", ") || "—"}`,
        `压缩策略：${options.compaction} · 已禁用技能：${[...disabled].join("、") || "—"}`,
      ));
    },
  });
}
export default function customize(pi: ExtensionAPI) { installCustomize(pi, readHarness().customize); }
