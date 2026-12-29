import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { sendTelemetry } from "./protocol.ts";
import { detectGitBranch } from "./git.ts";

export interface TelemetrySnapshot {
  cwd: string;
  gitBranch?: string;
  tps?: number;
  lastTurnDurationMs?: number;
  cacheHit?: number;
  route?: string;
  orchestration?: import("./harness/model-routing.ts").Dispatch;
  quotas: import("./harness/quota.ts").QuotaWindow[];
  activeTools: string[];
  allTools: Array<{ name: string; description: string }>;
  contextUsage?: {
    tokens: number | null;
    contextWindow: number;
    percent: number | null;
  };
  systemPromptTokens?: number;
  totalToolCalls: number;
  provider?: string;
  model?: string;
  thinkingLevel?: string;
  modelsSignature?: string;
  adaptive?: import("./harness/adaptive/types.ts").AdaptiveTelemetrySnapshot;
}

function computeModelsSignature(ctx: ExtensionContext): string {
  try {
    const avail =
      typeof ctx.modelRegistry?.getAvailable === "function"
        ? ctx.modelRegistry.getAvailable()
        : [];
    const keys = avail
      .map((m) => `${m.provider}/${m.id}`)
      .sort();
    let hash = 2166136261 >>> 0;
    const joined = keys.join("\n");
    for (let i = 0; i < joined.length; i++) {
      hash ^= joined.charCodeAt(i);
      hash = Math.imul(hash, 16777619) >>> 0;
    }
    return `${keys.length}:${hash.toString(16)}`;
  } catch {
    return "0:0";
  }
}

export class TelemetryTracker {
  orchestration?: (ctx: ExtensionContext) => TelemetrySnapshot["orchestration"];
  adaptive?: (ctx: ExtensionContext) => TelemetrySnapshot["adaptive"];
  quotas: TelemetrySnapshot["quotas"] = [];
  private turnStartMs = 0;
  private streamStartMs = 0;
  private streamOutputTokens = 0;
  private tps: number | undefined;
  private lastTurnDurationMs: number | undefined;
  private cacheHit: number | undefined;
  private route: string | undefined;
  private lastEmitMs = 0;
  private totalToolCalls = 0;
  private cachedCwd = "";
  private cachedBranch: string | undefined;
  private cachedBranchTime = 0;

  mergeQuotas(rows: TelemetrySnapshot["quotas"], mode: "merge" | "http" | "remote" | "provider" | "api" = "merge", scopeProvider?: string, scopeOrigin?: string): void {
    const fresh = new Set(rows.map(q => `${q.provider}\0${q.source}\0${q.origin ?? ""}\0${q.window}`));
    const providers = new Set(rows.map(q => q.provider));
    if (scopeProvider) providers.add(scopeProvider);
    const replaced = (q: TelemetrySnapshot["quotas"][number]) =>
      mode === "provider"
        ? scopeProvider
          ? q.provider === scopeProvider && q.origin === (scopeOrigin ?? "event")
          : true
        : mode === "http" ? providers.has(q.provider) && q.source === "HTTP"
        : mode === "remote" ? providers.has(q.provider) && (q.source === "Key" || q.source === "Account") && (!scopeOrigin || q.origin === scopeOrigin)
        : mode === "api" ? providers.has(q.provider) && q.source === "API" && (!scopeOrigin || q.origin === scopeOrigin)
        : fresh.has(`${q.provider}\0${q.source}\0${q.origin ?? ""}\0${q.window}`);
    this.quotas = this.quotas.filter(q => !replaced(q)).concat(rows);
  }

  private getBranch(cwd: string): string | undefined {
    const now = Date.now();
    if (cwd === this.cachedCwd && now - this.cachedBranchTime < 3000) {
      return this.cachedBranch;
    }
    this.cachedCwd = cwd;
    this.cachedBranch = detectGitBranch(cwd);
    this.cachedBranchTime = now;
    return this.cachedBranch;
  }

  onSessionStart(ctx: ExtensionContext): void {
    this.turnStartMs = 0;
    this.streamStartMs = 0;
    this.streamOutputTokens = 0;
    this.tps = undefined;
    this.lastTurnDurationMs = undefined;
    this.route = undefined;
    this.totalToolCalls = 0;
    this.cacheHit = undefined;

    // Reconstruct last cache hit & tool call count from current branch
    try {
      const branch = ctx.sessionManager.getBranch();
      for (let i = 0; i < branch.length; i++) {
        const entry = branch[i] as unknown as Record<string, unknown>;
        if (entry?.type !== "message") continue;
        const msg = entry.message as Record<string, unknown> | undefined;
        if (msg?.role !== "assistant") continue;
        if (Array.isArray(msg.content)) {
          for (const block of msg.content) {
            if (block && typeof block === "object" && (block as Record<string, unknown>).type === "toolCall") {
              this.totalToolCalls += 1;
            }
          }
        }
        const usage = msg.usage as Record<string, unknown> | undefined;
        if (usage) {
          const input = typeof usage.input === "number" ? usage.input : 0;
          const cacheRead = typeof usage.cacheRead === "number" ? usage.cacheRead : 0;
          const cacheWrite = typeof usage.cacheWrite === "number" ? usage.cacheWrite : 0;
          const denom = input + cacheRead + cacheWrite;
          if (denom > 0) this.cacheHit = (cacheRead / denom) * 100;
        }
        if (ctx.model && (ctx.model as { api?: string }).api === "pi-virtual") {
          const physProvider = typeof msg.provider === "string" ? msg.provider : undefined;
          const physModel = typeof msg.model === "string" ? msg.model : undefined;
          if (physProvider && physModel && msg.stopReason !== "error") {
            this.route = `${physProvider}/${physModel}`;
          }
        }
      }
    } catch {
      // Ignore
    }
  }

  onTurnStart(): void {
    this.turnStartMs = Date.now();
    this.streamStartMs = 0;
    this.streamOutputTokens = 0;
  }

  onMessageStart(role: string | undefined): void {
    if (role === "assistant") {
      this.streamStartMs = Date.now();
      this.tps = undefined;
      this.streamOutputTokens = 0;
    }
  }

  onMessageUpdate(usage: Record<string, unknown> | undefined): void {
    if (!usage) return;
    const output = typeof usage.output === "number" ? usage.output : 0;
    if (output > 0 && this.streamStartMs > 0) {
      this.streamOutputTokens = output;
      const elapsedSec = (Date.now() - this.streamStartMs) / 1000;
      if (elapsedSec > 0.25) {
        this.tps = output / elapsedSec;
      }
    }
  }

  onMessageEnd(msg: Record<string, unknown> | undefined, ctx: ExtensionContext): void {
    if (!msg || msg.role !== "assistant") return;
    if (Array.isArray(msg.content)) {
      for (const block of msg.content) {
        if (block && typeof block === "object" && (block as Record<string, unknown>).type === "toolCall") {
          this.totalToolCalls += 1;
        }
      }
    }
    const usage = msg.usage as Record<string, unknown> | undefined;
    if (usage) {
      const input = typeof usage.input === "number" ? usage.input : 0;
      const output = typeof usage.output === "number" ? usage.output : this.streamOutputTokens;
      const cacheRead = typeof usage.cacheRead === "number" ? usage.cacheRead : 0;
      const cacheWrite = typeof usage.cacheWrite === "number" ? usage.cacheWrite : 0;
      const denom = input + cacheRead + cacheWrite;
      if (denom > 0) this.cacheHit = (cacheRead / denom) * 100;
      if (output > 0 && this.streamStartMs > 0) {
        const elapsedSec = (Date.now() - this.streamStartMs) / 1000;
        if (elapsedSec > 0.05) {
          this.tps = output / elapsedSec;
        }
      }
    }
    const activeModel = ctx.model as { api?: string; provider?: string; id?: string } | undefined;
    if (activeModel?.api === "pi-virtual") {
      const physProvider = typeof msg.provider === "string" ? msg.provider : undefined;
      const physModel = typeof msg.model === "string" ? msg.model : undefined;
      if (physProvider && physModel && msg.stopReason !== "error") {
        this.route = `${physProvider}/${physModel}`;
      }
    } else {
      this.route = undefined;
    }
  }

  onTurnEnd(): void {
    if (this.turnStartMs > 0) {
      this.lastTurnDurationMs = Date.now() - this.turnStartMs;
      this.turnStartMs = 0;
    }
  }

  onModelSelect(): void {
    this.route = undefined;
  }

  snapshot(pi: ExtensionAPI, ctx: ExtensionContext): TelemetrySnapshot {
    const cwd = ctx.cwd || process.cwd();
    const rawCtxUsage = ctx.getContextUsage?.();
    const activeTools = typeof pi.getActiveTools === "function" ? pi.getActiveTools() : [];
    const rawAllTools = typeof pi.getAllTools === "function" ? pi.getAllTools() : [];
    const allTools = rawAllTools.map((t) => ({
      name: t.name,
      description: typeof t.description === "string" ? t.description.slice(0, 120) : "",
    }));

    let systemPromptTokens: number | undefined;
    try {
      const sp = typeof ctx.getSystemPrompt === "function" ? ctx.getSystemPrompt() : "";
      const toolsChars = rawAllTools.reduce(
        (acc, t) => acc + (t.name?.length || 0) + (t.description?.length || 0) + 40,
        0,
      );
      if (sp.length > 0 || toolsChars > 0) {
        systemPromptTokens = Math.round((sp.length + toolsChars) / 4);
      }
    } catch {
      // Ignore
    }

    return {
      cwd,
      gitBranch: this.getBranch(cwd),
      tps: typeof this.tps === "number" && Number.isFinite(this.tps) ? Number(this.tps.toFixed(1)) : undefined,
      lastTurnDurationMs: this.lastTurnDurationMs,
      cacheHit: typeof this.cacheHit === "number" && Number.isFinite(this.cacheHit) ? Number(this.cacheHit.toFixed(1)) : undefined,
      route: this.route,
      orchestration: this.orchestration?.(ctx),
      quotas: this.quotas,
      activeTools,
      allTools,
      contextUsage: rawCtxUsage
        ? {
            tokens: rawCtxUsage.tokens,
            contextWindow: rawCtxUsage.contextWindow,
            percent: rawCtxUsage.percent,
          }
        : undefined,
      systemPromptTokens,
      totalToolCalls: this.totalToolCalls,
      provider: ctx.model?.provider,
      model: ctx.model?.id,
      thinkingLevel: ctx.thinkingLevel,
      modelsSignature: computeModelsSignature(ctx),
      adaptive: this.adaptive?.(ctx),
    };
  }

  emit(pi: ExtensionAPI, ctx: ExtensionContext, force = false): void {
    if (!ctx.hasUI || ctx.mode !== "rpc") return;
    const now = Date.now();
    if (!force && now - this.lastEmitMs < 200) return;
    this.lastEmitMs = now;
    sendTelemetry(ctx, this.snapshot(pi, ctx));
  }
}
