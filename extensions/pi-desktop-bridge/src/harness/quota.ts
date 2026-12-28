import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

export type QuotaWindow = { provider: string; window: string; remaining: number; source: string; timestamp: number; resetAt?: number };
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
  return { provider, window, remaining: Math.min(1, Math.max(0, fraction)), source, timestamp, ...(resetAt ? { resetAt } : {}) };
}

// Parse only documented subscription windows exposed by Pi's built-in
// provider adapters. Never infer quotas from request/minute limits or local cost.
export function responseWindows(provider: string, headers: Record<string, string>) {
  const result: QuotaWindow[] = [];
  headers = Object.fromEntries(Object.entries(headers).map(([key,value])=>[key.toLowerCase(),value]));
  for (const [key, raw] of Object.entries(headers)) {
    const name = key.toLowerCase();
    const value = finite(raw);
    if (!Number.isFinite(value) || value < 0) continue;
    const used = name.match(/^x-codex-(primary|secondary)-used-percent$/);
    const utilization = name.match(/^anthropic-ratelimit-unified-(5h|7d)-utilization$/);
    if (used && value <= 100) {
      const minutes = finite(headers[`x-codex-${used[1]}-window-minutes`]);
      const label = minutes > 0 && Number.isInteger(minutes) ? (minutes % 60 ? `${minutes}m` : `${minutes / 60}h`) : used[1];
      const reset = resetMs(headers[`x-codex-${used[1]}-reset-at`] ?? headers[`x-codex-${used[1]}-reset`] ?? headers[`x-codex-${used[1]}-resets-at`]);
      result.push(sample(provider, label, 1 - value / 100, "HTTP", Date.now(), reset));
    } else if (utilization && value <= 1) {
      const reset = resetMs(headers[`anthropic-ratelimit-unified-${utilization[1]}-reset`] ?? headers[`anthropic-ratelimit-unified-${utilization[1]}-reset-at`]);
      result.push(sample(provider, utilization[1], 1 - value, "HTTP", Date.now(), reset));
    }
  }
  return result;
}

type Budget = { budget_duration?: string; max_budget?: number; remaining_budget?: number; spend?: number; current_spend?: number };
type BudgetInfo = Budget & { budget_limits?: Budget[]; budget_limits_usage?: Record<string, Budget> };
export function budgetWindows(provider: string, doc: {info?: BudgetInfo}) {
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
 *
 * Provider extensions that query their own account/key quota (using their own
 * authorization) can publish normalized snapshots on `provider:quota`:
 *
 * {
 *   provider: "my-provider",
 *   timestamp?: number, // ms; defaults to now
 *   windows: [{ window: "5h", remaining: 0.72, source?: "Key" | "Account" | "Provider", timestamp?: number }]
 * }
 *
 * remaining is a 0..1 fraction. Empty windows clear this provider's snapshot.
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
  return { provider, rows };
}

export function installQuota(pi: ExtensionAPI, publish: (ctx: ExtensionContext, data: QuotaWindow[], mode?: "merge" | "http" | "remote" | "provider") => void) {
  let stopped = false;
  let activeCtx: ExtensionContext | undefined;
  const snapshots = new Map<string, QuotaWindow[]>();
  const emitSnapshot = (ctx: ExtensionContext) => {
    const provider = ctx.model?.provider;
    publish(ctx, provider ? (snapshots.get(provider) ?? []) : [], "provider");
  };
  const start = (ctx: ExtensionContext) => {
    activeCtx = ctx;
    emitSnapshot(ctx);
  };
  pi.on("session_start", (_, ctx) => start(ctx));
  pi.on("model_select", (_, ctx) => start(ctx));
  const bus = (pi as unknown as {
    events?: { on?: (channel: string, handler: (data: unknown) => void) => () => void };
  }).events;
  const unsubscribe = bus?.on?.(PROVIDER_QUOTA_EVENT, (raw) => {
    if (stopped) return;
    const parsed = parseProviderQuotaEvent(raw);
    if (!parsed) return;
    snapshots.set(parsed.provider, parsed.rows);
    if (activeCtx?.model?.provider === parsed.provider) publish(activeCtx, parsed.rows, "provider");
  });
  pi.on("session_shutdown", () => {
    stopped = true;
    unsubscribe?.();
  });
  pi.on("after_provider_response", (event, ctx) => {
    // A virtual model's routed response cannot safely be attributed to its
    // wrapper or guessed provider.
    if (!ctx.model || ctx.model.api === "pi-virtual") return;
    const rows = responseWindows(ctx.model.provider, event.headers);
    // An HTTP response without subscription headers is not proof that a
    // previously observed window disappeared. Only explicit samples replace it.
    if (rows.length) publish(ctx, rows, "merge");
  });
}
