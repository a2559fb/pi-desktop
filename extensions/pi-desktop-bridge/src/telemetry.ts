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

const DEFAULT_TPS_MODEL_KEY = "__default__";
const TPS_MAX_PLAUSIBLE = 10_000;
const TPS_MIN_FAST_DECODE_MS = 120;
const TPS_MIN_CLEAN_DECODE_MS = 200;
const TPS_MIN_SINGLE_CHUNK_CLEAN_MS = 500;
const TPS_MIN_USAGE_STREAM_MS = 150;
const TPS_MIN_FALLBACK_MS = 150;
const TPS_MIN_HIGH_CONF_TOKENS = 16;
const TPS_LIVE_WINDOW_MS = 4_000;
const TPS_LIVE_MIN_SPAN_MS = 400;
const TPS_LIVE_MIN_DELTA_TOKENS = 8;
const TPS_LIVE_EMA_ALPHA = 0.3;
const TPS_THINKING_SPAN_MIN_MS = 150;
const TPS_MAX_USAGE_SAMPLES = 64;
const TPS_MAX_MODELS = 32;

interface UsageSample {
  timeMs: number;
  output: number;
}

interface TpsModelState {
  ema: number;
  sampleCount: number;
  highConfidence: boolean;
  lastUpdatedMs: number;
}

function finitePositive(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) && v > 0 ? v : undefined;
}

function finiteNonNegative(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : undefined;
}

function physicalModelKey(provider: unknown, model: unknown): string | undefined {
  if (typeof provider !== "string" || typeof model !== "string") return undefined;
  const p = provider.trim();
  const m = model.trim();
  if (!p || !m || p === "pi-harness") return undefined;
  return `${p}/${m}`;
}

export class TelemetryTracker {
  orchestration?: (ctx: ExtensionContext) => TelemetrySnapshot["orchestration"];
  adaptive?: (ctx: ExtensionContext) => TelemetrySnapshot["adaptive"];
  quotas: TelemetrySnapshot["quotas"] = [];
  private turnStartMs = 0;
  private streamStartMs = 0;
  private streamOutputTokens = 0;
  private tps: number | undefined;
  private tpsByModel = new Map<string, TpsModelState>();
  private activeModelKey: string | undefined;
  private streamModelKey: string | undefined;
  private firstContentMs = 0;
  private lastContentMs = 0;
  private contentDeltaCount = 0;
  private firstThinkingStartMs = 0;
  private lastThinkingMs = 0;
  private sawThinkingDelta = false;
  private sawAnyContentEvent = false;
  private usageSamples: UsageSample[] = [];
  private liveTps: number | undefined;
  private lastTurnDurationMs: number | undefined;
  private cacheHit: number | undefined;
  private route: string | undefined;
  private lastEmitMs = 0;
  private totalToolCalls = 0;
  private cachedCwd = "";
  private cachedBranch: string | undefined;
  private cachedBranchTime = 0;

  private resetStreamMetrics(): void {
    this.streamStartMs = 0;
    this.streamModelKey = undefined;
    this.firstContentMs = 0;
    this.lastContentMs = 0;
    this.contentDeltaCount = 0;
    this.firstThinkingStartMs = 0;
    this.lastThinkingMs = 0;
    this.sawThinkingDelta = false;
    this.sawAnyContentEvent = false;
    this.streamOutputTokens = 0;
    this.usageSamples = [];
    this.liveTps = undefined;
  }

  private pickLiveAnchor(now: number): UsageSample | undefined {
    let newestEligible: UsageSample | undefined;
    for (let i = 0; i < this.usageSamples.length - 1; i++) {
      const sample = this.usageSamples[i];
      const age = Math.max(0, now - sample.timeMs);
      if (age >= TPS_LIVE_MIN_SPAN_MS && age <= TPS_LIVE_WINDOW_MS) {
        return sample;
      }
      if (age >= TPS_LIVE_MIN_SPAN_MS) {
        newestEligible = sample;
      }
    }
    return newestEligible;
  }

  private restoreModelTps(modelKey: string): void {
    const existing = this.tpsByModel.get(modelKey);
    if (existing) {
      this.activeModelKey = modelKey;
      this.tps = existing.ema;
      return;
    }
    if (typeof this.liveTps === "number" && Number.isFinite(this.liveTps) && this.liveTps > 0) {
      this.setTpsModelState(modelKey, {
        ema: this.liveTps,
        sampleCount: 1,
        highConfidence: false,
        lastUpdatedMs: Date.now(),
      });
      this.activeModelKey = modelKey;
      this.tps = this.liveTps;
      return;
    }
    this.tps = this.activeModelKey ? this.tpsByModel.get(this.activeModelKey)?.ema : undefined;
  }

  private setTpsModelState(modelKey: string, state: TpsModelState): void {
    if (!this.tpsByModel.has(modelKey) && this.tpsByModel.size >= TPS_MAX_MODELS) {
      let oldestKey: string | undefined;
      let oldestTime = Infinity;
      for (const [k, v] of this.tpsByModel) {
        if (v.lastUpdatedMs < oldestTime) {
          oldestTime = v.lastUpdatedMs;
          oldestKey = k;
        }
      }
      if (oldestKey !== undefined) {
        this.tpsByModel.delete(oldestKey);
      }
    }
    this.tpsByModel.set(modelKey, state);
  }

  private recordFinalTpsSample(
    modelKey: string,
    output: number,
    reasoning: number,
    endMs: number,
  ): void {
    const decodeElapsedMs = this.firstContentMs > 0 ? Math.max(0, endMs - this.firstContentMs) : 0;
    const streamElapsedMs = this.streamStartMs > 0 ? Math.max(0, endMs - this.streamStartMs) : 0;
    const turnElapsedMs = this.turnStartMs > 0 ? Math.max(0, endMs - this.turnStartMs) : 0;
    const thinkingSpanMs =
      this.firstThinkingStartMs > 0 && this.lastThinkingMs >= this.firstThinkingStartMs
        ? this.lastThinkingMs - this.firstThinkingStartMs
        : 0;
    const hasHiddenReasoning =
      reasoning > 0 && !this.sawThinkingDelta && thinkingSpanMs < TPS_THINKING_SPAN_MIN_MS;

    let elapsedMs = 0;
    let isCleanDecode = false;

    if (
      !hasHiddenReasoning &&
      this.firstContentMs > 0 &&
      ((decodeElapsedMs >= TPS_MIN_FAST_DECODE_MS && this.contentDeltaCount >= 3) ||
        (decodeElapsedMs >= TPS_MIN_CLEAN_DECODE_MS && this.contentDeltaCount >= 2) ||
        decodeElapsedMs >= TPS_MIN_SINGLE_CHUNK_CLEAN_MS ||
        (this.usageSamples.length >= 2 && decodeElapsedMs >= TPS_MIN_USAGE_STREAM_MS))
    ) {
      elapsedMs = decodeElapsedMs;
      isCleanDecode = true;
    } else if (hasHiddenReasoning) {
      if (streamElapsedMs >= TPS_MIN_CLEAN_DECODE_MS) {
        elapsedMs = streamElapsedMs;
        isCleanDecode = output >= 50 && streamElapsedMs >= 1000;
      } else if (turnElapsedMs >= TPS_MIN_FALLBACK_MS) {
        elapsedMs = turnElapsedMs;
        isCleanDecode = false;
      }
    } else if (streamElapsedMs >= TPS_MIN_FALLBACK_MS) {
      elapsedMs = streamElapsedMs;
      isCleanDecode = false;
    } else if (turnElapsedMs >= TPS_MIN_FALLBACK_MS) {
      elapsedMs = turnElapsedMs;
      isCleanDecode = false;
    }

    if (elapsedMs <= 0) {
      this.restoreModelTps(modelKey);
      return;
    }
    const rawTps = output / (elapsedMs / 1000);
    if (!Number.isFinite(rawTps) || rawTps <= 0 || rawTps > TPS_MAX_PLAUSIBLE) {
      this.restoreModelTps(modelKey);
      return;
    }

    const sampleHighConf = isCleanDecode && output >= TPS_MIN_HIGH_CONF_TOKENS;
    this.activeModelKey = modelKey;
    const existing = this.tpsByModel.get(modelKey);
    if (!existing) {
      this.setTpsModelState(modelKey, {
        ema: rawTps,
        sampleCount: 1,
        highConfidence: sampleHighConf,
        lastUpdatedMs: endMs,
      });
      this.tps = rawTps;
      return;
    }
    if (existing.highConfidence && !isCleanDecode) {
      this.tps = existing.ema;
      return;
    }

    let alpha: number;
    if (!existing.highConfidence && sampleHighConf) {
      alpha = 0.8;
    } else {
      const sizeFactor = Math.min(1, output / 250) * 0.5 + Math.min(1, elapsedMs / 3000) * 0.5;
      alpha = 0.15 + 0.4 * sizeFactor;
      if (output < TPS_MIN_HIGH_CONF_TOKENS) {
        alpha = Math.min(alpha, 0.12);
      }
      if (
        (output < 100 || elapsedMs < 1500) &&
        (rawTps / existing.ema > 2.5 || rawTps / existing.ema < 0.4)
      ) {
        alpha *= 0.5;
      }
    }

    existing.ema = existing.ema * (1 - alpha) + rawTps * alpha;
    existing.sampleCount += 1;
    existing.highConfidence ||= sampleHighConf;
    existing.lastUpdatedMs = endMs;
    this.tps = existing.ema;
  }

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

  onSessionStart(ctx: ExtensionContext, options?: { preserveTps?: boolean }): void {
    this.turnStartMs = 0;
    this.resetStreamMetrics();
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

    const activeModel = ctx?.model as { api?: string; provider?: string; id?: string } | undefined;
    const nextKey =
      activeModel?.api === "pi-virtual"
        ? this.route
        : physicalModelKey(activeModel?.provider, activeModel?.id);
    if (nextKey) {
      this.activeModelKey = nextKey;
      this.tps = this.tpsByModel.get(nextKey)?.ema;
    } else if (!options?.preserveTps) {
      this.tps = undefined;
    }
  }

  onTurnStart(): void {
    this.turnStartMs = Date.now();
    this.resetStreamMetrics();
  }

  onMessageStart(role: string | undefined, msg?: Record<string, unknown>): void {
    if (role !== "assistant") return;
    const now = Date.now();
    this.resetStreamMetrics();
    this.streamStartMs = now;

    const key = physicalModelKey(msg?.provider, msg?.model);
    if (key) {
      const prevKey = this.activeModelKey;
      this.streamModelKey = key;
      this.activeModelKey = key;
      if (this.tpsByModel.has(key)) {
        this.tps = this.tpsByModel.get(key)!.ema;
      } else if (prevKey && prevKey !== key) {
        this.tps = undefined;
      }
    }

    const usage = msg?.usage as Record<string, unknown> | undefined;
    const initialOut = finitePositive(usage?.output);
    if (initialOut !== undefined) {
      this.streamOutputTokens = initialOut;
      this.usageSamples.push({ timeMs: now, output: initialOut });
    }
  }

  onMessageUpdate(
    usage: Record<string, unknown> | undefined,
    assistantEvent?: Record<string, unknown>,
    msg?: Record<string, unknown>,
  ): void {
    const now = Date.now();
    if (this.streamStartMs === 0) {
      this.streamStartMs = now;
    }
    if (!this.streamModelKey) {
      const key = physicalModelKey(msg?.provider, msg?.model);
      if (key) {
        this.streamModelKey = key;
        if (!this.activeModelKey) {
          this.activeModelKey = key;
        }
      }
    }

    const evType = typeof assistantEvent?.type === "string" ? assistantEvent.type : undefined;
    if (evType === "thinking_start" || evType === "text_start" || evType === "toolcall_start") {
      this.sawAnyContentEvent = true;
      if (this.firstContentMs === 0) {
        this.firstContentMs = now;
      }
      if (evType === "thinking_start" && this.firstThinkingStartMs === 0) {
        this.firstThinkingStartMs = now;
      }
    } else if (
      evType === "thinking_delta" ||
      evType === "text_delta" ||
      evType === "toolcall_delta"
    ) {
      this.sawAnyContentEvent = true;
      const nonEmpty = typeof assistantEvent?.delta !== "string" || assistantEvent.delta.length > 0;
      if (nonEmpty) {
        if (this.firstContentMs === 0) {
          this.firstContentMs = now;
        }
        this.contentDeltaCount += 1;
        this.lastContentMs = now;
        if (evType === "thinking_delta") {
          this.sawThinkingDelta = true;
          this.lastThinkingMs = now;
        }
      }
    } else if (evType === "thinking_end" || evType === "text_end" || evType === "toolcall_end") {
      this.sawAnyContentEvent = true;
      this.lastContentMs = now;
      if (evType === "thinking_end") {
        this.lastThinkingMs = now;
      }
    }

    const output = finitePositive(usage?.output);
    if (output === undefined || output <= this.streamOutputTokens) {
      return;
    }

    this.streamOutputTokens = output;
    this.usageSamples.push({ timeMs: now, output });
    while (
      this.usageSamples.length > 2 &&
      now - this.usageSamples[0].timeMs > 2 * TPS_LIVE_WINDOW_MS
    ) {
      this.usageSamples.shift();
    }
    if (this.usageSamples.length > TPS_MAX_USAGE_SAMPLES) {
      this.usageSamples.splice(0, this.usageSamples.length - TPS_MAX_USAGE_SAMPLES);
    }

    let windowTps: number | undefined;
    if (this.usageSamples.length >= 2) {
      const anchor = this.pickLiveAnchor(now);
      if (anchor) {
        const deltaTokens = output - anchor.output;
        const deltaMs = Math.max(0, now - anchor.timeMs);
        if (deltaTokens >= TPS_LIVE_MIN_DELTA_TOKENS && deltaMs >= TPS_LIVE_MIN_SPAN_MS) {
          windowTps = deltaTokens / (deltaMs / 1000);
        }
      }
    } else if (!this.sawAnyContentEvent) {
      const elapsedMs = Math.max(0, now - this.streamStartMs);
      if (output >= TPS_LIVE_MIN_DELTA_TOKENS && elapsedMs >= TPS_LIVE_MIN_SPAN_MS) {
        windowTps = output / (elapsedMs / 1000);
      }
    }

    if (
      typeof windowTps === "number" &&
      Number.isFinite(windowTps) &&
      windowTps > 0 &&
      windowTps <= TPS_MAX_PLAUSIBLE
    ) {
      const targetKey =
        this.streamModelKey ?? this.activeModelKey ?? DEFAULT_TPS_MODEL_KEY;
      const existingEma = this.tpsByModel.get(targetKey)?.ema;
      if (this.liveTps === undefined) {
        this.liveTps =
          typeof existingEma === "number" && Number.isFinite(existingEma) && existingEma > 0
            ? existingEma * (1 - TPS_LIVE_EMA_ALPHA) + windowTps * TPS_LIVE_EMA_ALPHA
            : windowTps;
      } else {
        this.liveTps = this.liveTps * (1 - TPS_LIVE_EMA_ALPHA) + windowTps * TPS_LIVE_EMA_ALPHA;
      }
      this.tps = this.liveTps;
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
    const activeModel = ctx?.model as { api?: string; provider?: string; id?: string } | undefined;
    const modelKey =
      physicalModelKey(msg.provider, msg.model) ??
      (activeModel?.api !== "pi-virtual"
        ? physicalModelKey(activeModel?.provider, activeModel?.id)
        : undefined) ??
      this.streamModelKey ??
      this.activeModelKey ??
      DEFAULT_TPS_MODEL_KEY;

    const usage = msg.usage as Record<string, unknown> | undefined;
    const endMs = Date.now();
    if (usage) {
      const input = typeof usage.input === "number" ? usage.input : 0;
      const output =
        finitePositive(usage.output) ?? (this.streamOutputTokens > 0 ? this.streamOutputTokens : 0);
      const cacheRead = typeof usage.cacheRead === "number" ? usage.cacheRead : 0;
      const cacheWrite = typeof usage.cacheWrite === "number" ? usage.cacheWrite : 0;
      const denom = input + cacheRead + cacheWrite;
      if (denom > 0) this.cacheHit = (cacheRead / denom) * 100;
      if (output > 0 && msg.stopReason !== "error") {
        const reasoning = finiteNonNegative(usage.reasoning) ?? 0;
        this.recordFinalTpsSample(modelKey, output, reasoning, endMs);
      } else {
        this.restoreModelTps(modelKey);
      }
    } else {
      this.restoreModelTps(modelKey);
    }

    if (activeModel?.api === "pi-virtual") {
      const physProvider = typeof msg.provider === "string" ? msg.provider : undefined;
      const physModel = typeof msg.model === "string" ? msg.model : undefined;
      if (physProvider && physModel && msg.stopReason !== "error") {
        this.route = `${physProvider}/${physModel}`;
      }
    } else {
      this.route = undefined;
    }

    this.resetStreamMetrics();
  }

  onTurnEnd(): void {
    if (this.turnStartMs > 0) {
      this.lastTurnDurationMs = Math.max(0, Date.now() - this.turnStartMs);
      this.turnStartMs = 0;
    }
    this.resetStreamMetrics();
  }

  onModelSelect(ctx?: ExtensionContext): void {
    this.route = undefined;
    const activeModel = ctx?.model as { api?: string; provider?: string; id?: string } | undefined;
    if (activeModel && activeModel.api !== "pi-virtual") {
      const nextKey = physicalModelKey(activeModel.provider, activeModel.id);
      if (nextKey && nextKey !== this.activeModelKey) {
        this.activeModelKey = nextKey;
        this.tps = this.tpsByModel.get(nextKey)?.ema;
      }
    }
  }

  snapshot(pi: ExtensionAPI, ctx: ExtensionContext): TelemetrySnapshot {
    const cwd = ctx.cwd || process.cwd();
    const rawCtxUsage = ctx.getContextUsage?.();
    const activeTools = typeof pi.getActiveTools === "function" ? pi.getActiveTools() : [];
    const rawAllTools = typeof pi.getAllTools === "function" ? pi.getAllTools() : [];
    const allTools = rawAllTools.map((t) => ({
      name: t.name,
      description: typeof t.description === "string" ? t.description : "",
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
      tps:
        typeof this.tps === "number" && Number.isFinite(this.tps) && this.tps > 0
          ? Math.max(1, Math.round(this.tps))
          : undefined,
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
