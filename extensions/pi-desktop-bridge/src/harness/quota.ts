import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

export type QuotaWindow = {
  provider: string;
  window: string;
  remaining: number;
  source: string;
  timestamp: number;
  resetAt?: number;
  /** Internal grouping key so one source cannot clear another source's rows. */
  origin?: string;
};

export type QuotaMergeMode = "merge" | "http" | "remote" | "provider" | "api";

export type QuotaApiFormat = "standard" | "budget" | "openrouter-credits";

export type QuotaApiConfig = {
  provider: string;
  url: string;
  env?: string;
  authHeader?: "Authorization" | "x-api-key" | "api-key";
  authPrefix?: string;
  format?: QuotaApiFormat;
  window?: string;
  windowsPath?: string;
  remainingPath?: string;
  totalPath?: string;
  resetAtPath?: string;
  timestampPath?: string;
  windowPath?: string;
  unit?: "ratio" | "percent" | "amount";
};

const finite = (value: unknown) => typeof value === "number" || (typeof value === "string" && value.trim()) ? Number(value) : NaN;

function resetMs(value: unknown): number | undefined {
  if (typeof value === "number" || (typeof value === "string" && value.trim())) {
    const numeric = Number(value);
    if (Number.isFinite(numeric) && numeric > 0) return numeric > 1e12 ? Math.round(numeric) : Math.round(numeric * 1000);
  }
  if (typeof value === "string") {
    const parsed = Date.parse(value);
    if (Number.isFinite(parsed) && parsed > 0) return parsed;
  }
  return undefined;
}

function sample(provider: string, window: string, fraction: number, source: string, timestamp = Date.now(), resetAt?: number): QuotaWindow {
  const clamped = Math.min(1, Math.max(0, fraction));
  return { provider, window, remaining: Math.round(clamped * 1e6) / 1e6, source, timestamp, ...(resetAt ? { resetAt } : {}) };
}

function windowMinutesLabel(minutes: number, fallback: string): string {
  if (!(minutes > 0 && Number.isInteger(minutes))) return fallback;
  if (minutes % 1440 === 0) return `${minutes / 1440}d`;
  if (minutes % 60 === 0) return `${minutes / 60}h`;
  return `${minutes}m`;
}

// Parse only documented subscription windows exposed by Pi's built-in
// provider adapters. Never infer quotas from request/minute limits or local cost.
export function responseWindows(provider: string, headers: Record<string, string>): QuotaWindow[] {
  const result: QuotaWindow[] = [];
  headers = Object.fromEntries(Object.entries(headers).map(([key, value]) => [key.toLowerCase(), String(value)]));
  for (const [key, raw] of Object.entries(headers)) {
    const name = key.toLowerCase();
    const value = finite(raw);
    if (!Number.isFinite(value) || value < 0) continue;
    const used = name.match(/^x-codex-(primary|secondary)-used-percent$/);
    const utilization = name.match(/^anthropic-ratelimit-unified-(5h|7d)-utilization$/);
    if (used && value <= 100) {
      const minutes = finite(headers[`x-codex-${used[1]}-window-minutes`]);
      const label = windowMinutesLabel(minutes, used[1]);
      const reset = resetMs(headers[`x-codex-${used[1]}-reset-at`] ?? headers[`x-codex-${used[1]}-reset`] ?? headers[`x-codex-${used[1]}-resets-at`]);
      result.push(sample(provider, label, 1 - value / 100, "HTTP", Date.now(), reset));
    } else if (utilization && value <= 1) {
      const reset = resetMs(headers[`anthropic-ratelimit-unified-${utilization[1]}-reset`] ?? headers[`anthropic-ratelimit-unified-${utilization[1]}-reset-at`]);
      result.push(sample(provider, utilization[1], 1 - value, "HTTP", Date.now(), reset));
    }
  }
  return result;
}

type CodexWindow = {
  used_percent?: number | string;
  usedPercent?: number | string;
  window_minutes?: number | string;
  windowMinutes?: number | string;
  reset_at?: number | string;
  resets_at?: number | string;
  resetAt?: number | string;
  reset?: number | string;
};

function codexWindowRows(provider: string, limits: unknown, timestamp: number, source: string): QuotaWindow[] {
  if (!limits || typeof limits !== "object" || Array.isArray(limits)) return [];
  const rows: QuotaWindow[] = [];
  for (const key of ["primary", "secondary"] as const) {
    const item = (limits as Record<string, unknown>)[key];
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const raw = item as CodexWindow;
    const used = finite(raw.used_percent ?? raw.usedPercent);
    if (!Number.isFinite(used) || used < 0 || used > 100) continue;
    const minutes = finite(raw.window_minutes ?? raw.windowMinutes);
    const label = windowMinutesLabel(minutes, key);
    const reset = resetMs(raw.reset_at ?? raw.resets_at ?? raw.resetAt ?? raw.reset);
    rows.push(sample(provider, label, 1 - used / 100, source, timestamp, reset));
  }
  return rows;
}

// Codex SSE and WebSocket streams do not expose HTTP headers to the response
// hook. Raw provider stream events still include the backend's rate-limit
// snapshot; parse only that documented snapshot shape and never token counts.
export function codexStreamWindows(provider: string, data: unknown, timestamp = Date.now()): QuotaWindow[] {
  if (!data || typeof data !== "object" || Array.isArray(data)) return [];
  const root = data as Record<string, unknown>;
  const response = root.response && typeof root.response === "object" && !Array.isArray(root.response)
    ? root.response as Record<string, unknown>
    : undefined;
  const nested = root.data && typeof root.data === "object" && !Array.isArray(root.data)
    ? root.data as Record<string, unknown>
    : undefined;
  const candidates = [root.rate_limits, root.rateLimits, response?.rate_limits, nested?.rate_limits];
  const seen = new Set<string>();
  const rows: QuotaWindow[] = [];
  for (const limits of candidates) {
    for (const row of codexWindowRows(provider, limits, timestamp, "Stream")) {
      const key = `${row.window}\0${row.remaining}\0${row.resetAt ?? 0}`;
      if (seen.has(key)) continue;
      seen.add(key);
      rows.push(row);
    }
  }
  return rows;
}

type Budget = { budget_duration?: string; max_budget?: number; remaining_budget?: number; spend?: number; current_spend?: number };
type BudgetInfo = Budget & { budget_limits?: Budget[]; budget_limits_usage?: Record<string, Budget> };
export function budgetWindows(provider: string, doc: { info?: BudgetInfo }): QuotaWindow[] {
  const info = doc?.info;
  if (!info) return [];
  const limits = Array.isArray(info.budget_limits) && info.budget_limits.length ? info.budget_limits : [info];
  return limits.flatMap(limit => {
    const id = limit?.budget_duration;
    const max = finite(limit?.max_budget);
    if (!id || !/^\d{1,5}[mhdw]$/.test(id) || !(max > 0 && Number.isFinite(max))) return [];
    const usage = info.budget_limits_usage?.[id];
    const spent = finite(usage?.current_spend ?? usage?.spend ?? limit.current_spend ?? limit.spend);
    const remaining = Number.isFinite(spent) ? max - spent : finite(usage?.remaining_budget ?? limit.remaining_budget);
    return Number.isFinite(remaining) ? [sample(provider, id === "1d" ? "24h" : id, remaining / max, "Key")] : [];
  });
}

/**
 * Standardized provider quota event on Pi's inter-extension event bus.
 * Provider extensions publish normalized snapshots on `provider:quota`:
 * { provider, timestamp?, windows: [{ window, remaining: 0..1, source?, timestamp?, resetAt? }] }.
 * remaining is a 0..1 fraction. Empty windows clear this provider's snapshot.
 * A provider extension can also broadcast the same object without `provider`
 * through ctx.ui.setStatus(`quota:${provider}`, JSON.stringify(...)).
 */
export const PROVIDER_QUOTA_EVENT = "provider:quota";
export type ProviderQuotaEvent = {
  provider: string;
  timestamp?: number;
  windows: { window: string; remaining: number; source?: string; timestamp?: number; resetAt?: number | string }[];
};

export function parseProviderQuotaEvent(raw: unknown): { provider: string; rows: QuotaWindow[] } | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const event = raw as Partial<ProviderQuotaEvent>;
  if (typeof event.provider !== "string" || !event.provider.trim() || event.provider.length > 128) return undefined;
  if (!Array.isArray(event.windows) || event.windows.length > 64) return undefined;
  const baseTs = finite(event.timestamp);
  const timestamp = Number.isFinite(baseTs) && baseTs > 0 ? baseTs : Date.now();
  const provider = event.provider.trim();
  const rows: QuotaWindow[] = [];
  for (const item of event.windows) {
    if (!item || typeof item !== "object") continue;
    const window = typeof item.window === "string" ? item.window.trim().slice(0, 80) : "";
    const remaining = finite(item.remaining);
    if (!window || !Number.isFinite(remaining) || remaining < 0 || remaining > 1) continue;
    const source = typeof item.source === "string" && item.source.trim() ? item.source.trim().slice(0, 40) : "Provider";
    const itemTs = finite(item.timestamp);
    const reset = item.resetAt !== undefined ? resetMs(item.resetAt) : undefined;
    rows.push(sample(provider, window, remaining, source, Number.isFinite(itemTs) && itemTs > 0 ? itemTs : timestamp, reset));
  }
  return { provider, rows: rows.map(row => ({ ...row, origin: "event" })) };
}

const API_FIELDS = new Set([
  "provider", "url", "env", "authHeader", "authPrefix", "format", "window",
  "windowsPath", "remainingPath", "totalPath", "resetAtPath", "timestampPath", "windowPath", "unit",
]);
const control = (value: string) => /[\u0000-\u001f\u007f]/.test(value);
const validText = (value: unknown, max: number) => typeof value === "string" && !!value.trim() && value.length <= max && !control(value);
const validPath = (value: unknown) => typeof value === "string" && value.length <= 200 && value.split(".").length <= 16 && value.split(".").every(part => /^[A-Za-z0-9_$-]+$/.test(part) && !["__proto__", "constructor", "prototype"].includes(part));

export function validQuotaUrl(raw: unknown): raw is string {
  if (typeof raw !== "string" || raw.length > 2048 || control(raw) || raw.trim() !== raw) return false;
  if (!raw.startsWith("https://") && !raw.startsWith("http://")) return false;
  try {
    const url = new URL(raw);
    if (url.username || url.password || !url.hostname) return false;
    if (url.protocol === "https:") return true;
    return url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  } catch {
    return false;
  }
}

export function validateQuotaApis(raw: unknown): QuotaApiConfig[] {
  if (!Array.isArray(raw) || raw.length > 16) throw new Error("Invalid pi-harness.json: quotaApis");
  return raw.map(item => {
    if (!item || typeof item !== "object" || Array.isArray(item)) throw new Error("Invalid pi-harness.json: quotaApis");
    const value = item as Record<string, unknown>;
    if (Object.keys(value).some(key => !API_FIELDS.has(key))) throw new Error("Invalid pi-harness.json: quotaApis");
    if (!validText(value.provider, 128) || !validQuotaUrl(value.url)) throw new Error("Invalid pi-harness.json: quotaApis");
    if (value.env !== undefined && (typeof value.env !== "string" || !/^[A-Za-z_][A-Za-z0-9_]{0,63}$/.test(value.env))) throw new Error("Invalid pi-harness.json: quotaApis");
    const authHeader = value.authHeader === undefined ? undefined : typeof value.authHeader === "string" ? value.authHeader.toLowerCase() : "";
    if (authHeader !== undefined && !["authorization", "x-api-key", "api-key"].includes(authHeader)) throw new Error("Invalid pi-harness.json: quotaApis");
    if (value.authPrefix !== undefined && (typeof value.authPrefix !== "string" || value.authPrefix.length > 32 || control(value.authPrefix))) throw new Error("Invalid pi-harness.json: quotaApis");
    if (value.format !== undefined && !["standard", "budget", "openrouter-credits"].includes(value.format as string)) throw new Error("Invalid pi-harness.json: quotaApis");
    if (value.unit !== undefined && !["ratio", "percent", "amount"].includes(value.unit as string)) throw new Error("Invalid pi-harness.json: quotaApis");
    if (value.window !== undefined && !validText(value.window, 80)) throw new Error("Invalid pi-harness.json: quotaApis");
    for (const key of ["windowsPath", "remainingPath", "totalPath", "resetAtPath", "timestampPath", "windowPath"]) {
      if (value[key] !== undefined && !validPath(value[key])) throw new Error("Invalid pi-harness.json: quotaApis");
    }
    const result: QuotaApiConfig = {
      provider: (value.provider as string).trim(),
      url: value.url as string,
      ...(value.env !== undefined ? { env: value.env as string } : {}),
      ...(authHeader ? { authHeader: authHeader === "authorization" ? "Authorization" : authHeader as "x-api-key" | "api-key" } : {}),
      ...(value.authPrefix !== undefined ? { authPrefix: value.authPrefix as string } : {}),
      ...(value.format !== undefined ? { format: value.format as QuotaApiFormat } : {}),
      ...(value.window !== undefined ? { window: (value.window as string).trim() } : {}),
      ...(value.unit !== undefined ? { unit: value.unit as QuotaApiConfig["unit"] } : {}),
      ...Object.fromEntries(["windowsPath", "remainingPath", "totalPath", "resetAtPath", "timestampPath", "windowPath"].filter(key => value[key] !== undefined).map(key => [key, value[key]])),
    };
    if (result.format === undefined) delete result.format;
    return result;
  });
}

function atPath(doc: unknown, path: string | undefined): unknown {
  if (!path) return undefined;
  let current: unknown = doc;
  for (const part of path.split(".")) {
    if (!current || typeof current !== "object" || Array.isArray(current) || !Object.prototype.hasOwnProperty.call(current, part)) return undefined;
    current = (current as Record<string, unknown>)[part];
  }
  return current;
}

export function parseQuotaPayload(provider: string, api: QuotaApiConfig, doc: unknown, timestamp = Date.now(), source = "API"): QuotaWindow[] {
  return parseQuotaPayloadResult(provider, api, doc, timestamp, source).rows;
}

function parseQuotaPayloadResult(provider: string, api: QuotaApiConfig, doc: unknown, timestamp = Date.now(), source = "API"): { valid: boolean; rows: QuotaWindow[] } {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  if (api.format === "budget") {
    const info = atPath(doc, "info");
    if (!info || typeof info !== "object") return { valid: false, rows: [] };
    return { valid: true, rows: budgetWindows(provider, doc as { info?: BudgetInfo }).map(row => ({ ...row, source, timestamp })) };
  }
  if (api.format === "openrouter-credits") {
    const data = atPath(doc, "data") as Record<string, unknown> | undefined;
    const total = finite(data?.total_credits);
    const used = finite(data?.total_usage);
    if (!(total > 0 && Number.isFinite(total) && used >= 0 && Number.isFinite(used))) return { valid: false, rows: [] };
    return { valid: true, rows: [sample(provider, api.window || "Credits", (total - used) / total, source, timestamp)] };
  }
  const reset = resetMs(atPath(doc, api.resetAtPath));
  if (api.remainingPath) {
    const raw = finite(atPath(doc, api.remainingPath));
    if (!Number.isFinite(raw)) return { valid: false, rows: [] };
    let ratio: number;
    if (api.totalPath) {
      const total = finite(atPath(doc, api.totalPath));
      if (!(total > 0 && Number.isFinite(total))) return { valid: false, rows: [] };
      ratio = raw / total;
    } else if ((api.unit ?? "ratio") === "percent") {
      if (raw < 0 || raw > 100) return { valid: false, rows: [] };
      ratio = raw / 100;
    } else {
      if ((api.unit ?? "ratio") === "amount" || raw < 0 || raw > 1) return { valid: false, rows: [] };
      ratio = raw;
    }
    const labelRaw = atPath(doc, api.windowPath);
    const label = typeof labelRaw === "string" && labelRaw.trim() ? labelRaw.trim().slice(0, 80) : api.window || "Quota";
    const ts = finite(atPath(doc, api.timestampPath));
    return { valid: true, rows: [sample(provider, label, ratio, source, Number.isFinite(ts) && ts > 0 ? ts : timestamp, reset)] };
  }
  const list = atPath(doc, api.windowsPath || "windows");
  if (!Array.isArray(list) || list.length > 64) return { valid: false, rows: [] };
  const base = finite(atPath(doc, api.timestampPath));
  const rows: QuotaWindow[] = [];
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const row = item as Record<string, unknown>;
    const window = typeof row.window === "string" ? row.window.trim().slice(0, 80) : "";
    const remaining = finite(row.remaining);
    if (!window || !Number.isFinite(remaining) || remaining < 0 || remaining > 1) continue;
    const itemTs = finite(row.timestamp);
    rows.push(sample(provider, window, remaining, source, Number.isFinite(itemTs) && itemTs > 0 ? itemTs : Number.isFinite(base) && base > 0 ? base : timestamp, resetMs(row.resetAt)));
  }
  return { valid: true, rows };
}

const NATIVE_QUERIES: Record<string, QuotaApiConfig> = {
  openrouter: {
    provider: "openrouter",
    url: "https://openrouter.ai/api/v1/credits",
    env: "OPENROUTER_API_KEY",
    authHeader: "Authorization",
    authPrefix: "Bearer ",
    format: "openrouter-credits",
    window: "Credits",
  },
};

const POLL_MS = 5 * 60_000;
const MIN_GAP_MS = 60_000;
const MAX_BODY = 256 * 1024;

async function fetchQuota(api: QuotaApiConfig, fetchImpl: typeof fetch): Promise<unknown> {
  if (!validQuotaUrl(api.url)) throw new Error("invalid quota URL");
  const headers: Record<string, string> = { Accept: "application/json" };
  if (api.env) {
    const token = process.env[api.env];
    if (!token) throw new Error("quota credential unavailable");
    const name = api.authHeader ?? "Authorization";
    headers[name] = `${api.authPrefix ?? (name === "Authorization" ? "Bearer " : "")}${token}`;
  }
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), 8000);
  timer.unref?.();
  try {
    const response = await fetchImpl(api.url, {
      method: "GET",
      headers,
      redirect: "error",
      signal: abort.signal,
    });
    if (!response.ok) throw new Error("quota request failed");
    const length = Number(response.headers?.get?.("content-length"));
    if (Number.isFinite(length) && length > MAX_BODY) throw new Error("quota response too large");
    let text = "";
    const reader = response.body?.getReader?.();
    if (reader) {
      const chunks: Uint8Array[] = [];
      let total = 0;
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (!value) continue;
        total += value.byteLength;
        if (total > MAX_BODY) {
          await reader.cancel().catch(() => {});
          throw new Error("quota response too large");
        }
        chunks.push(value);
      }
      text = Buffer.concat(chunks).toString("utf8");
    } else {
      text = await response.text();
      if (Buffer.byteLength(text, "utf8") > MAX_BODY) throw new Error("quota response too large");
    }
    return JSON.parse(text);
  } finally {
    clearTimeout(timer);
  }
}

export function installQuota(
  pi: ExtensionAPI,
  publish: (ctx: ExtensionContext, data: QuotaWindow[], mode?: QuotaMergeMode, provider?: string, origin?: string) => void,
  options: {
    config?: { quotaProviders?: Record<string, boolean>; quotaApis?: QuotaApiConfig[] };
    fetch?: typeof fetch;
    resolveProvider?: (ctx: ExtensionContext) => string | undefined;
  } = {},
) {
  let stopped = false;
  let activeCtx: ExtensionContext | undefined;
  let interval: ReturnType<typeof setInterval> | undefined;
  const snapshots = new Map<string, QuotaWindow[]>();
  const lastRun = new Map<string, number>();
  const customApis = options.config?.quotaApis ?? [];
  const disabled = (provider: string) => options.config?.quotaProviders?.[provider] === false;
  const fetchImpl = options.fetch ?? globalThis.fetch;

  const runQuery = async (
    ctx: ExtensionContext | undefined,
    api: QuotaApiConfig,
    gap: number,
    mode: "api" | "remote" = "api",
    origin = mode === "remote" ? `native:${api.provider}` : "api:0",
  ) => {
    if (stopped || process.env.PI_OFFLINE === "1" || !fetchImpl || disabled(api.provider)) return;
    const now = Date.now();
    const key = `${api.provider}\0${api.url}`;
    if (now - (lastRun.get(key) ?? 0) < gap) return;
    lastRun.set(key, now);
    try {
      const doc = await fetchQuota(api, fetchImpl);
      if (stopped) return;
      const parsed = parseQuotaPayloadResult(api.provider, api, doc, Date.now(), mode === "remote" ? "Account" : "API");
      if (!parsed.valid || !activeCtx) return;
      // The origin stays in-process; never include endpoint URLs in telemetry.
      publish(activeCtx, parsed.rows.map(row => ({ ...row, origin })), mode, api.provider, origin);
    } catch {
      // Missing credentials, network failures and malformed bodies keep the
      // last valid snapshot. Never log URLs, response bodies or credentials.
    }
  };

  const nativeFor = (ctx: ExtensionContext) => {
    const name = (ctx.model?.provider ?? "").toLowerCase();
    const native = NATIVE_QUERIES[name];
    return native ? [native] : [];
  };

  const startPolling = (ctx: ExtensionContext) => {
    activeCtx = ctx;
    // Replay snapshots that arrived before a session context was available.
    for (const [provider, rows] of snapshots) {
      publish(ctx, rows, "provider", provider, "event");
    }
    for (const [index, api] of customApis.entries()) void runQuery(ctx, api, 0, "api", `api:${index}`);
    for (const api of nativeFor(ctx)) void runQuery(ctx, api, MIN_GAP_MS, "remote", `native:${api.provider}`);
    if (!interval) {
      interval = setInterval(() => {
        if (!activeCtx) return;
        for (const [index, api] of customApis.entries()) void runQuery(activeCtx, api, MIN_GAP_MS, "api", `api:${index}`);
        for (const api of nativeFor(activeCtx)) void runQuery(activeCtx, api, MIN_GAP_MS, "remote", `native:${api.provider}`);
      }, POLL_MS);
      interval.unref?.();
    }
  };

  pi.on("session_start", (_, ctx) => startPolling(ctx));
  pi.on("model_select", (_, ctx) => {
    activeCtx = ctx;
    if (!interval) startPolling(ctx);
    else for (const api of nativeFor(ctx)) void runQuery(ctx, api, MIN_GAP_MS, "remote", `native:${api.provider}`);
  });
  const bus = (pi as unknown as {
    events?: { on?: (channel: string, handler: (data: unknown) => void) => () => void };
  }).events;
  const unsubscribe = bus?.on?.(PROVIDER_QUOTA_EVENT, (raw) => {
    if (stopped) return;
    const parsed = parseProviderQuotaEvent(raw);
    if (!parsed) return;
    snapshots.set(parsed.provider, parsed.rows);
    if (activeCtx) publish(activeCtx, parsed.rows, "provider", parsed.provider, "event");
  });
  pi.on("session_shutdown", () => {
    stopped = true;
    if (interval) clearInterval(interval);
    interval = undefined;
    unsubscribe?.();
  });
  pi.on("after_provider_response", (event, ctx) => {
    if (!ctx.model) return;
    // Orchestrator virtual models need the physical dispatch target supplied by
    // the model router; never attribute a routed response to pi-harness itself.
    const provider = ctx.model.api === "pi-virtual" || ctx.model.provider === "pi-harness"
      ? options.resolveProvider?.(ctx)
      : ctx.model.provider;
    if (!provider || provider === "pi-harness" || provider === "pi-virtual") return;
    const rows = responseWindows(provider, event.headers);
    // An HTTP response without subscription headers is not proof that a
    // previously observed window disappeared. Only explicit samples replace it.
    if (rows.length) publish(ctx, rows, "merge");
  });
  pi.on("provider_stream_event", (event, ctx) => {
    if (!event.provider || event.provider === "pi-harness" || event.api === "pi-virtual") return;
    const rows = codexStreamWindows(event.provider, event.data);
    // Stream events arrive repeatedly; only rate-limit snapshots produce rows
    // and an event without one never clears previously observed windows.
    if (rows.length) publish(ctx, rows, "merge");
  });
}
