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

export type ResolvedQuotaAuth = {
  token: string;
  scheme?: "Bearer" | "token";
  isOAuth: boolean;
  baseUrl?: string;
};

export type ParseQuotaResult = {
  valid: boolean;
  rows: QuotaWindow[];
  authError?: boolean;
};

export type BuiltinQuotaAdapter = {
  provider: string;
  pollIntervalMs: number;
  minRefreshGapMs: number;
  envVars?: string[];
  /** Return false to skip querying this credential (e.g. non-OAuth key for OAuth-only endpoints). */
  acceptsAuth?: (auth: ResolvedQuotaAuth) => boolean;
  url: (auth: ResolvedQuotaAuth) => string;
  headers: (auth: ResolvedQuotaAuth) => Record<string, string>;
  parse: (doc: unknown, timestamp: number) => ParseQuotaResult;
  /** Optional fallback endpoint tried only when primary fails or yields no valid windows. */
  fallback?: {
    url: (auth: ResolvedQuotaAuth) => string;
    headers: (auth: ResolvedQuotaAuth) => Record<string, string>;
    parse: (doc: unknown, timestamp: number) => ParseQuotaResult;
  };
};

const finite = (value: unknown) => typeof value === "number" || (typeof value === "string" && value.trim()) ? Number(value) : NaN;

function percentValue(value: unknown): number {
  if (typeof value === "number") return Number.isFinite(value) ? value : NaN;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return NaN;
    return Number(trimmed.endsWith("%") ? trimmed.slice(0, -1).trim() : trimmed);
  }
  return NaN;
}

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
  if (!(minutes > 0 && Number.isFinite(minutes))) return fallback;
  const rounded = Math.round(minutes);
  if (rounded <= 0) return fallback;
  if (rounded % 1440 === 0) return `${rounded / 1440}d`;
  if (rounded % 60 === 0) return `${rounded / 60}h`;
  return `${rounded}m`;
}

function extractChatGptAccountId(token: string): string | undefined {
  try {
    const parts = token.split(".");
    if (parts.length !== 3 || !parts[1]) return undefined;
    const payload = JSON.parse(Buffer.from(parts[1], "base64url").toString("utf8")) as Record<string, unknown>;
    const auth = payload["https://api.openai.com/auth"];
    if (!auth || typeof auth !== "object" || Array.isArray(auth)) return undefined;
    const accountId = (auth as Record<string, unknown>).chatgpt_account_id;
    return typeof accountId === "string" && accountId.trim() ? accountId.trim() : undefined;
  } catch {
    return undefined;
  }
}

function nextUtcResetMs(kind: string, nowMs: number): number | undefined {
  const now = new Date(nowMs);
  if (kind === "daily") {
    return Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate() + 1);
  }
  if (kind === "weekly") {
    // OpenRouter weekly limits reset on Mondays 00:00 UTC.
    const day = now.getUTCDay(); // 0 = Sunday, 1 = Monday, ...
    const daysUntilMonday = day === 0 ? 1 : 8 - day;
    return Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate() + daysUntilMonday);
  }
  if (kind === "monthly") {
    return Date.UTC(now.getUTCFullYear(), now.getUTCMonth() + 1, 1);
  }
  return undefined;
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
  limit_window_seconds?: number | string;
  limitWindowSeconds?: number | string;
  reset_after_seconds?: number | string;
  resetAfterSeconds?: number | string;
  reset_at?: number | string;
  resets_at?: number | string;
  resetAt?: number | string;
  reset?: number | string;
};

function codexWindowRows(provider: string, limits: unknown, timestamp: number, source: string): QuotaWindow[] {
  if (!limits || typeof limits !== "object" || Array.isArray(limits)) return [];
  const root = limits as Record<string, unknown>;
  const rows: QuotaWindow[] = [];
  for (const key of ["primary", "secondary"] as const) {
    const item = root[key] ?? root[`${key}_window`] ?? root[`${key}Window`];
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const raw = item as CodexWindow;
    const used = finite(raw.used_percent ?? raw.usedPercent);
    if (!Number.isFinite(used) || used < 0 || used > 100) continue;
    const limitSecs = finite(raw.limit_window_seconds ?? raw.limitWindowSeconds);
    const minutes = Number.isFinite(limitSecs) && limitSecs > 0
      ? limitSecs / 60
      : finite(raw.window_minutes ?? raw.windowMinutes);
    const label = windowMinutesLabel(minutes, key);
    const resetAfter = finite(raw.reset_after_seconds ?? raw.resetAfterSeconds);
    const reset = resetMs(raw.reset_at ?? raw.resets_at ?? raw.resetAt ?? raw.reset)
      ?? (Number.isFinite(resetAfter) && resetAfter > 0 ? timestamp + Math.round(resetAfter * 1000) : undefined);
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

function parseCodexUsageResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const root = doc as Record<string, unknown>;
  const limitObj = root.rate_limit ?? root.rate_limits ?? root.rateLimits;
  if (!limitObj || typeof limitObj !== "object" || Array.isArray(limitObj)) return { valid: false, rows: [] };
  const rows = codexWindowRows(provider, limitObj, timestamp, source);
  return { valid: true, rows };
}

export function parseCodexUsagePayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseCodexUsageResult(provider, doc, timestamp, source).rows;
}

function parseAnthropicUsageResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const root = doc as Record<string, unknown>;
  const rows: QuotaWindow[] = [];
  const mapping: ReadonlyArray<[string, string]> = [
    ["five_hour", "5h"],
    ["seven_day", "7d"],
    ["seven_day_sonnet", "7d Sonnet"],
    ["seven_day_opus", "7d Opus"],
  ];
  let sawKnownField = false;
  for (const [key, label] of mapping) {
    if (key in root) sawKnownField = true;
    const item = root[key];
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const obj = item as Record<string, unknown>;
    const utilization = finite(obj.utilization);
    if (!Number.isFinite(utilization) || utilization < 0 || utilization > 100) continue;
    const reset = resetMs(obj.resets_at ?? obj.reset_at ?? obj.resetAt);
    rows.push(sample(provider, label, 1 - utilization / 100, source, timestamp, reset));
  }
  const extra = root.extra_usage;
  if (extra && typeof extra === "object" && !Array.isArray(extra)) {
    sawKnownField = true;
    const obj = extra as Record<string, unknown>;
    if (obj.is_enabled === true) {
      const monthlyLimit = finite(obj.monthly_limit);
      const usedCredits = finite(obj.used_credits);
      const utilization = finite(obj.utilization);
      if (Number.isFinite(monthlyLimit) && monthlyLimit > 0 && Number.isFinite(usedCredits) && usedCredits >= 0) {
        rows.push(sample(provider, "Extra", (monthlyLimit - usedCredits) / monthlyLimit, source, timestamp));
      } else if (Number.isFinite(utilization) && utilization >= 0 && utilization <= 100) {
        rows.push(sample(provider, "Extra", 1 - utilization / 100, source, timestamp));
      }
    }
  }
  return { valid: sawKnownField, rows };
}

export function parseAnthropicUsagePayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseAnthropicUsageResult(provider, doc, timestamp, source).rows;
}

function parseOpenRouterCreditsResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const data = atPath(doc, "data") as Record<string, unknown> | undefined;
  const total = finite(data?.total_credits);
  const used = finite(data?.total_usage);
  if (!(total > 0 && Number.isFinite(total) && used >= 0 && Number.isFinite(used))) return { valid: false, rows: [] };
  return { valid: true, rows: [sample(provider, "Credits", (total - used) / total, source, timestamp)] };
}

export function parseOpenRouterCreditsPayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseOpenRouterCreditsResult(provider, doc, timestamp, source).rows;
}

function parseOpenRouterKeyResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const data = atPath(doc, "data") as Record<string, unknown> | undefined;
  if (!data || typeof data !== "object" || Array.isArray(data)) return { valid: false, rows: [] };
  const limit = finite(data.limit);
  const remaining = finite(data.limit_remaining);
  if (!(Number.isFinite(limit) && limit > 0 && Number.isFinite(remaining) && remaining >= 0)) {
    return { valid: true, rows: [] };
  }
  const resetKind = typeof data.limit_reset === "string" ? data.limit_reset.trim().toLowerCase() : "";
  const label = resetKind === "daily" ? "24h"
    : resetKind === "weekly" ? "7d"
    : resetKind === "monthly" ? "30d"
    : "Credits";
  const reset = resetKind ? nextUtcResetMs(resetKind, timestamp) : undefined;
  return { valid: true, rows: [sample(provider, label, remaining / limit, source, timestamp, reset)] };
}

export function parseOpenRouterKeyPayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseOpenRouterKeyResult(provider, doc, timestamp, source).rows;
}

function kimiWindowLabel(windowObj: unknown): string | undefined {
  if (!windowObj || typeof windowObj !== "object" || Array.isArray(windowObj)) return undefined;
  const w = windowObj as Record<string, unknown>;
  const duration = finite(w.duration);
  if (!(Number.isFinite(duration) && duration > 0)) return undefined;
  const unit = typeof w.timeUnit === "string" ? w.timeUnit.toUpperCase() : "";
  const minutes = unit.includes("WEEK") ? duration * 7 * 1440
    : unit.includes("DAY") ? duration * 1440
    : unit.includes("HOUR") ? duration * 60
    : unit.includes("MINUTE") ? duration
    : NaN;
  return Number.isFinite(minutes) && minutes > 0 ? windowMinutesLabel(minutes, "") || undefined : undefined;
}

function kimiFraction(detail: Record<string, unknown>): number | undefined {
  const limit = finite(detail.limit);
  if (!(Number.isFinite(limit) && limit > 0)) return undefined;
  const remaining = finite(detail.remaining);
  if (Number.isFinite(remaining) && remaining >= 0) return remaining / limit;
  const used = finite(detail.used);
  if (Number.isFinite(used) && used >= 0) return (limit - used) / limit;
  return undefined;
}

function parseKimiUsageResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const root = doc as Record<string, unknown>;
  const rows: QuotaWindow[] = [];
  let sawKnownField = false;
  if (Array.isArray(root.limits)) {
    sawKnownField = true;
    for (const item of root.limits) {
      if (!item || typeof item !== "object" || Array.isArray(item)) continue;
      const entry = item as Record<string, unknown>;
      const detail = entry.detail;
      if (!detail || typeof detail !== "object" || Array.isArray(detail)) continue;
      const frac = kimiFraction(detail as Record<string, unknown>);
      if (frac === undefined) continue;
      const label = kimiWindowLabel(entry.window) ?? "Quota";
      const reset = resetMs((detail as Record<string, unknown>).resetTime);
      rows.push(sample(provider, label, frac, source, timestamp, reset));
    }
  }
  if (root.usage && typeof root.usage === "object" && !Array.isArray(root.usage)) {
    sawKnownField = true;
    const usage = root.usage as Record<string, unknown>;
    const frac = kimiFraction(usage);
    if (frac !== undefined) {
      const reset = resetMs(usage.resetTime);
      rows.push(sample(provider, "Quota", frac, source, timestamp, reset));
    }
  }
  return { valid: sawKnownField, rows };
}

export function parseKimiUsagePayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseKimiUsageResult(provider, doc, timestamp, source).rows;
}

function parseZaiUsageResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const root = doc as Record<string, unknown>;
  const data = root.data && typeof root.data === "object" && !Array.isArray(root.data)
    ? root.data as Record<string, unknown>
    : undefined;
  const limits = data?.limits;
  if (!Array.isArray(limits)) return { valid: false, rows: [] };
  const rows: QuotaWindow[] = [];
  for (const item of limits) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    const type = typeof entry.type === "string" ? entry.type.toUpperCase() : "";
    if (type !== "TOKENS_LIMIT" && type !== "CREDIT_LIMIT") continue;
    const unit = finite(entry.unit);
    const num = finite(entry.number);
    const label = unit === 3 ? `${Number.isFinite(num) && num > 0 ? Math.round(num) : 5}h`
      : unit === 6 ? `${(Number.isFinite(num) && num > 0 ? Math.round(num) : 1) * 7}d`
      : unit === 5 ? `${Number.isFinite(num) && num > 0 ? Math.round(num) : 1}mo`
      : "Quota";
    const pct = finite(entry.percentage);
    let frac: number | undefined;
    if (Number.isFinite(pct) && pct >= 0 && pct <= 100) {
      frac = 1 - pct / 100;
    } else {
      const usage = finite(entry.usage);
      const remaining = finite(entry.remaining);
      if (Number.isFinite(usage) && usage > 0 && Number.isFinite(remaining) && remaining >= 0) {
        frac = remaining / usage;
      }
    }
    if (frac === undefined) continue;
    const reset = resetMs(entry.nextResetTime);
    rows.push(sample(provider, label, frac, source, timestamp, reset));
  }
  return { valid: true, rows };
}

export function parseZaiUsagePayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseZaiUsageResult(provider, doc, timestamp, source).rows;
}

function parseMinimaxUsageResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const root = doc as Record<string, unknown>;
  if (root.base_resp && typeof root.base_resp === "object" && !Array.isArray(root.base_resp)) {
    const statusCode = Number((root.base_resp as Record<string, unknown>).status_code);
    if (Number.isFinite(statusCode) && statusCode !== 0) {
      return { valid: false, rows: [], authError: true };
    }
  }
  const list = root.model_remains;
  if (!Array.isArray(list)) return { valid: false, rows: [] };
  const objects = list.filter((x): x is Record<string, unknown> => !!x && typeof x === "object" && !Array.isArray(x));
  if (objects.length === 0) return { valid: true, rows: [] };
  const preferred = objects.find(item => {
    const name = typeof item.model_name === "string" ? item.model_name : "";
    return /general|text|minimax|m2/i.test(name);
  }) ?? objects.find(item =>
    Number(item.current_interval_status) !== 3 && (
      item.current_interval_used_percent !== undefined ||
      item.current_interval_total_count !== undefined
    ) ||
    Number(item.current_weekly_status) !== 3 && (
      item.current_weekly_used_percent !== undefined ||
      item.current_weekly_total_count !== undefined
    )
  ) ?? objects[0];
  const rows: QuotaWindow[] = [];
  if (Number(preferred.current_interval_status) !== 3) {
    const usedPct = percentValue(preferred.current_interval_used_percent);
    const total = finite(preferred.current_interval_total_count);
    // MiniMax's current_interval_usage_count actually reports the remaining count.
    const remCount = finite(preferred.current_interval_usage_count);
    let frac: number | undefined;
    if (Number.isFinite(usedPct) && usedPct >= 0 && usedPct <= 100) {
      frac = 1 - usedPct / 100;
    } else if (Number.isFinite(total) && total > 0 && Number.isFinite(remCount) && remCount >= 0) {
      frac = remCount / total;
    }
    if (frac !== undefined) {
      const remainsTime = finite(preferred.remains_time);
      const reset = resetMs(preferred.end_time)
        ?? (Number.isFinite(remainsTime) && remainsTime > 0 ? timestamp + Math.round(remainsTime) : undefined);
      rows.push(sample(provider, "5h", frac, source, timestamp, reset));
    }
  }
  if (Number(preferred.current_weekly_status) !== 3) {
    const usedPct = percentValue(preferred.current_weekly_used_percent);
    const total = finite(preferred.current_weekly_total_count);
    const remCount = finite(preferred.current_weekly_usage_count);
    let frac: number | undefined;
    if (Number.isFinite(usedPct) && usedPct >= 0 && usedPct <= 100) {
      frac = 1 - usedPct / 100;
    } else if (Number.isFinite(total) && total > 0 && Number.isFinite(remCount) && remCount >= 0) {
      frac = remCount / total;
    }
    if (frac !== undefined) {
      const remainsTime = finite(preferred.weekly_remains_time);
      const reset = resetMs(preferred.weekly_end_time)
        ?? (Number.isFinite(remainsTime) && remainsTime > 0 ? timestamp + Math.round(remainsTime) : undefined);
      rows.push(sample(provider, "7d", frac, source, timestamp, reset));
    }
  }
  return { valid: true, rows };
}

export function parseMinimaxUsagePayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseMinimaxUsageResult(provider, doc, timestamp, source).rows;
}

function parseCopilotUsageResult(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  const root = doc as Record<string, unknown>;
  const snapshots = root.quota_snapshots;
  if (!snapshots || typeof snapshots !== "object" || Array.isArray(snapshots)) return { valid: false, rows: [] };
  const snapObj = snapshots as Record<string, unknown>;
  const reset = resetMs(root.quota_reset_date ?? root.quota_reset_date_utc);
  const rows: QuotaWindow[] = [];
  const mapping: ReadonlyArray<[string, string]> = [
    ["premium_interactions", "Premium"],
    ["chat", "Chat"],
    ["completions", "Completions"],
  ];
  for (const [key, label] of mapping) {
    const item = snapObj[key];
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    if (entry.unlimited === true) continue;
    const pctRemaining = finite(entry.percent_remaining);
    let frac: number | undefined;
    if (Number.isFinite(pctRemaining) && pctRemaining >= 0 && pctRemaining <= 100) {
      frac = pctRemaining / 100;
    } else {
      const entitlement = finite(entry.entitlement);
      const remaining = finite(entry.remaining);
      if (Number.isFinite(entitlement) && entitlement > 0 && Number.isFinite(remaining) && remaining >= 0) {
        frac = remaining / entitlement;
      }
    }
    if (frac === undefined) continue;
    rows.push(sample(provider, label, frac, source, timestamp, reset));
  }
  return { valid: true, rows };
}

export function parseCopilotUsagePayload(provider: string, doc: unknown, timestamp = Date.now(), source = "Account"): QuotaWindow[] {
  return parseCopilotUsageResult(provider, doc, timestamp, source).rows;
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

function parseQuotaPayloadResult(provider: string, api: QuotaApiConfig, doc: unknown, timestamp = Date.now(), source = "API"): ParseQuotaResult {
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return { valid: false, rows: [] };
  if (api.format === "budget") {
    const info = atPath(doc, "info");
    if (!info || typeof info !== "object") return { valid: false, rows: [] };
    return { valid: true, rows: budgetWindows(provider, doc as { info?: BudgetInfo }).map(row => ({ ...row, source, timestamp })) };
  }
  if (api.format === "openrouter-credits") {
    const res = parseOpenRouterCreditsResult(provider, doc, timestamp, source);
    if (!res.valid) return res;
    return { valid: true, rows: res.rows.map(row => ({ ...row, window: api.window || row.window })) };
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

function copilotUsageUrl(auth: ResolvedQuotaAuth): string {
  if (auth.baseUrl) {
    try {
      const parsed = new URL(auth.baseUrl);
      if (parsed.protocol === "https:" && parsed.hostname.startsWith("copilot-api.")) {
        const enterprise = parsed.hostname.slice("copilot-api.".length);
        if (enterprise) {
          const candidate = `https://api.${enterprise}/copilot_internal/user`;
          if (validQuotaUrl(candidate)) return candidate;
        }
      }
    } catch {
      // Fallback to public GitHub API endpoint.
    }
  }
  return "https://api.github.com/copilot_internal/user";
}

export const BUILTIN_QUOTA_ADAPTERS: Readonly<Record<string, BuiltinQuotaAdapter>> = {
  "openai-codex": {
    provider: "openai-codex",
    pollIntervalMs: 30_000,
    minRefreshGapMs: 10_000,
    acceptsAuth: (auth) => auth.isOAuth || Boolean(extractChatGptAccountId(auth.token)),
    url: () => "https://chatgpt.com/backend-api/wham/usage",
    headers: (auth) => {
      const accountId = extractChatGptAccountId(auth.token);
      return {
        Accept: "application/json",
        Authorization: `Bearer ${auth.token}`,
        ...(accountId ? { "ChatGPT-Account-Id": accountId } : {}),
      };
    },
    parse: (doc, timestamp) => parseCodexUsageResult("openai-codex", doc, timestamp, "Account"),
  },
  anthropic: {
    provider: "anthropic",
    pollIntervalMs: 60_000,
    minRefreshGapMs: 15_000,
    envVars: ["ANTHROPIC_OAUTH_TOKEN"],
    acceptsAuth: (auth) => auth.isOAuth || auth.token.includes("sk-ant-oat"),
    url: () => "https://api.anthropic.com/api/oauth/usage",
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `Bearer ${auth.token}`,
      "anthropic-beta": "oauth-2025-04-20",
      "User-Agent": "claude-cli/2.1.322",
    }),
    parse: (doc, timestamp) => parseAnthropicUsageResult("anthropic", doc, timestamp, "Account"),
  },
  openrouter: {
    provider: "openrouter",
    pollIntervalMs: 30_000,
    minRefreshGapMs: 10_000,
    envVars: ["OPENROUTER_API_KEY"],
    url: () => "https://openrouter.ai/api/v1/credits",
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `Bearer ${auth.token}`,
    }),
    parse: (doc, timestamp) => parseOpenRouterCreditsResult("openrouter", doc, timestamp, "Account"),
    fallback: {
      url: () => "https://openrouter.ai/api/v1/key",
      headers: (auth) => ({
        Accept: "application/json",
        Authorization: `Bearer ${auth.token}`,
      }),
      parse: (doc, timestamp) => parseOpenRouterKeyResult("openrouter", doc, timestamp, "Account"),
    },
  },
  "kimi-coding": {
    provider: "kimi-coding",
    pollIntervalMs: 30_000,
    minRefreshGapMs: 10_000,
    envVars: ["KIMI_API_KEY"],
    url: () => "https://api.kimi.com/coding/v1/usages",
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `Bearer ${auth.token}`,
    }),
    parse: (doc, timestamp) => parseKimiUsageResult("kimi-coding", doc, timestamp, "Account"),
  },
  zai: {
    provider: "zai",
    pollIntervalMs: 30_000,
    minRefreshGapMs: 10_000,
    envVars: ["ZAI_API_KEY"],
    url: () => "https://api.z.ai/api/monitor/usage/quota/limit",
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `Bearer ${auth.token}`,
    }),
    parse: (doc, timestamp) => parseZaiUsageResult("zai", doc, timestamp, "Account"),
  },
  "zai-coding-cn": {
    provider: "zai-coding-cn",
    pollIntervalMs: 30_000,
    minRefreshGapMs: 10_000,
    envVars: ["ZAI_CODING_CN_API_KEY"],
    url: () => "https://open.bigmodel.cn/api/monitor/usage/quota/limit",
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `Bearer ${auth.token}`,
    }),
    parse: (doc, timestamp) => parseZaiUsageResult("zai-coding-cn", doc, timestamp, "Account"),
  },
  minimax: {
    provider: "minimax",
    pollIntervalMs: 30_000,
    minRefreshGapMs: 10_000,
    envVars: ["MINIMAX_API_KEY"],
    url: () => "https://api.minimax.io/v1/api/openplatform/coding_plan/remains",
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `Bearer ${auth.token}`,
    }),
    parse: (doc, timestamp) => parseMinimaxUsageResult("minimax", doc, timestamp, "Account"),
  },
  "minimax-cn": {
    provider: "minimax-cn",
    pollIntervalMs: 30_000,
    minRefreshGapMs: 10_000,
    envVars: ["MINIMAX_CN_API_KEY"],
    url: () => "https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains",
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `Bearer ${auth.token}`,
    }),
    parse: (doc, timestamp) => parseMinimaxUsageResult("minimax-cn", doc, timestamp, "Account"),
  },
  "github-copilot": {
    provider: "github-copilot",
    pollIntervalMs: 60_000,
    minRefreshGapMs: 15_000,
    envVars: ["COPILOT_GITHUB_TOKEN"],
    url: copilotUsageUrl,
    headers: (auth) => ({
      Accept: "application/json",
      Authorization: `${auth.token.startsWith("tid=") ? "Bearer" : "token"} ${auth.token}`,
      "Editor-Version": "vscode/1.107.0",
      "Copilot-Integration-Id": "vscode-chat",
    }),
    parse: (doc, timestamp) => parseCopilotUsageResult("github-copilot", doc, timestamp, "Account"),
  },
};

const POLL_MS = 15_000;
const MIN_GAP_MS = 10_000;
const CUSTOM_API_MIN_GAP_MS = 5_000;
const AUTH_TIMEOUT_MS = 5_000;
const FETCH_TIMEOUT_MS = 8_000;
const MIN_RATE_LIMIT_MS = 30_000;
const MAX_BACKOFF_MS = 10 * 60_000;
const AUTH_ERROR_COOLDOWN_MS = 5 * 60_000;
const MAX_BODY = 256 * 1024;

class QuotaFetchError extends Error {
  status?: number;
  retryAfterMs?: number;
  constructor(message: string, status?: number, retryAfterMs?: number) {
    super(message);
    this.status = status;
    this.retryAfterMs = retryAfterMs;
  }
}

function parseRetryAfterMs(raw: string | null | undefined): number | undefined {
  if (!raw) return undefined;
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  const secs = Number(trimmed);
  if (Number.isFinite(secs) && secs >= 0) {
    return Math.min(MAX_BACKOFF_MS, Math.max(MIN_RATE_LIMIT_MS, Math.round(secs * 1000)));
  }
  const dateMs = Date.parse(trimmed);
  if (Number.isFinite(dateMs)) {
    const delta = dateMs - Date.now();
    return Math.min(MAX_BACKOFF_MS, Math.max(MIN_RATE_LIMIT_MS, Math.round(delta)));
  }
  return undefined;
}

async function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<T>((_, reject) => {
        timer = setTimeout(() => reject(new Error("timeout")), ms);
        timer.unref?.();
      }),
    ]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

function parseAuthHeader(headers: Record<string, string> | undefined): { token: string; scheme?: "Bearer" | "token" } | undefined {
  if (!headers || typeof headers !== "object") return undefined;
  for (const [key, raw] of Object.entries(headers)) {
    if (key.toLowerCase() !== "authorization" || typeof raw !== "string") continue;
    const trimmed = raw.trim();
    if (!trimmed) continue;
    if (/^bearer\s+/i.test(trimmed)) {
      const token = trimmed.replace(/^bearer\s+/i, "").trim();
      return token ? { token, scheme: "Bearer" } : undefined;
    }
    if (/^token\s+/i.test(trimmed)) {
      const token = trimmed.replace(/^token\s+/i, "").trim();
      return token ? { token, scheme: "token" } : undefined;
    }
    return { token: trimmed };
  }
  return undefined;
}

/**
 * Resolve runtime auth through Pi's public ModelRegistry APIs (never reading auth.json directly).
 * Falls back to explicit envVars only for minimal/test contexts.
 */
export async function resolveProviderAuth(
  ctx: ExtensionContext | undefined,
  provider: string,
  envVars: readonly string[] = [],
): Promise<ResolvedQuotaAuth | undefined> {
  const registry = ctx?.modelRegistry as {
    getProviderAuth?: (p: string) => Promise<{ auth?: { apiKey?: string; headers?: Record<string, string>; baseUrl?: string }; source?: string } | undefined>;
    getApiKeyForProvider?: (p: string) => Promise<string | undefined>;
    isUsingOAuth?: (model: { provider: string }) => boolean;
  } | undefined;

  if (typeof registry?.getProviderAuth === "function") {
    try {
      const res = await withTimeout(registry.getProviderAuth(provider), AUTH_TIMEOUT_MS);
      const auth = res?.auth;
      const fromKey = typeof auth?.apiKey === "string" && auth.apiKey.trim() ? auth.apiKey.trim() : undefined;
      const fromHeader = fromKey ? undefined : parseAuthHeader(auth?.headers);
      const token = fromKey ?? fromHeader?.token;
      if (token) {
        let isOAuth = res?.source === "OAuth";
        if (!isOAuth && typeof registry.isUsingOAuth === "function") {
          try {
            isOAuth = registry.isUsingOAuth({ provider }) === true;
          } catch {
            // Ignore registry lookup errors.
          }
        }
        if (!isOAuth && provider === "anthropic" && token.includes("sk-ant-oat")) {
          isOAuth = true;
        }
        const baseUrl = typeof auth?.baseUrl === "string" && auth.baseUrl.trim() ? auth.baseUrl.trim() : undefined;
        return {
          token,
          ...(fromHeader?.scheme ? { scheme: fromHeader.scheme } : {}),
          isOAuth,
          ...(baseUrl ? { baseUrl } : {}),
        };
      }
    } catch {
      // Timed out or unavailable; fall through to weaker lookups.
    }
  }

  if (typeof registry?.getApiKeyForProvider === "function") {
    try {
      const key = await withTimeout(registry.getApiKeyForProvider(provider), AUTH_TIMEOUT_MS);
      if (typeof key === "string" && key.trim()) {
        const token = key.trim();
        let isOAuth = false;
        if (typeof registry.isUsingOAuth === "function") {
          try {
            isOAuth = registry.isUsingOAuth({ provider }) === true;
          } catch {
            // Ignore registry lookup errors.
          }
        }
        if (!isOAuth && provider === "anthropic" && token.includes("sk-ant-oat")) {
          isOAuth = true;
        }
        return { token, isOAuth };
      }
    } catch {
      // Timed out or unavailable; fall through to env vars.
    }
  }

  for (const name of envVars) {
    const val = process.env[name]?.trim();
    if (!val) continue;
    return {
      token: val,
      isOAuth: provider === "anthropic" && val.includes("sk-ant-oat"),
    };
  }

  return undefined;
}

async function fetchJson(url: string, headers: Record<string, string>, fetchImpl: typeof fetch): Promise<unknown> {
  if (!validQuotaUrl(url)) throw new QuotaFetchError("invalid quota URL");
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), FETCH_TIMEOUT_MS);
  timer.unref?.();
  try {
    const response = await fetchImpl(url, {
      method: "GET",
      headers,
      redirect: "error",
      signal: abort.signal,
    });
    if (!response.ok) {
      const retryAfter = response.status === 429
        ? parseRetryAfterMs(response.headers?.get?.("retry-after"))
        : undefined;
      throw new QuotaFetchError("quota request failed", response.status, retryAfter);
    }
    const length = Number(response.headers?.get?.("content-length"));
    if (Number.isFinite(length) && length > MAX_BODY) throw new QuotaFetchError("quota response too large");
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
          throw new QuotaFetchError("quota response too large");
        }
        chunks.push(value);
      }
      text = Buffer.concat(chunks).toString("utf8");
    } else {
      text = await response.text();
      if (Buffer.byteLength(text, "utf8") > MAX_BODY) throw new QuotaFetchError("quota response too large");
    }
    return JSON.parse(text);
  } finally {
    clearTimeout(timer);
  }
}

async function fetchQuota(api: QuotaApiConfig, fetchImpl: typeof fetch): Promise<unknown> {
  const headers: Record<string, string> = { Accept: "application/json" };
  if (api.env) {
    const token = process.env[api.env];
    if (!token) throw new QuotaFetchError("quota credential unavailable");
    const name = api.authHeader ?? "Authorization";
    headers[name] = `${api.authPrefix ?? (name === "Authorization" ? "Bearer " : "")}${token}`;
  }
  return fetchJson(api.url, headers, fetchImpl);
}

export function nativeAdaptersFor(
  ctx: ExtensionContext | undefined,
  disabled: (provider: string) => boolean,
  resolveProvider?: (ctx: ExtensionContext) => string | undefined,
): BuiltinQuotaAdapter[] {
  const discovered = new Set<string>();
  const activeProvider = ctx?.model
    ? (ctx.model.api === "pi-virtual" || ctx.model.provider === "pi-harness"
      ? (ctx ? resolveProvider?.(ctx) : undefined)
      : ctx.model.provider)
    : undefined;
  if (activeProvider) discovered.add(activeProvider.toLowerCase());

  const registry = ctx?.modelRegistry as {
    getAvailable?: () => Array<{ provider: string }>;
    getProviderAuthStatus?: (p: string) => { configured?: boolean } | string | undefined;
  } | undefined;

  if (typeof registry?.getAvailable === "function") {
    try {
      for (const m of registry.getAvailable()) {
        if (m?.provider) discovered.add(m.provider.toLowerCase());
      }
    } catch {
      // Ignore registry lookup errors.
    }
  }

  for (const [id, adapter] of Object.entries(BUILTIN_QUOTA_ADAPTERS)) {
    if (discovered.has(id)) continue;
    let configured = false;
    if (typeof registry?.getProviderAuthStatus === "function") {
      try {
        const status = registry.getProviderAuthStatus(id);
        configured = typeof status === "object" && status !== null
          ? status.configured === true
          : typeof status === "string" && status === "configured";
      } catch {
        // Ignore registry lookup errors.
      }
    }
    if (!configured && adapter.envVars?.some(name => !!process.env[name]?.trim())) {
      configured = true;
    }
    if (configured) discovered.add(id);
  }

  const adapters: BuiltinQuotaAdapter[] = [];
  for (const id of discovered) {
    if (disabled(id)) continue;
    const adapter = BUILTIN_QUOTA_ADAPTERS[id];
    if (adapter) adapters.push(adapter);
  }
  return adapters;
}

type TargetState = {
  lastRun: number;
  cooldownUntil: number;
  rateLimitUntil: number;
  consecutiveFailures: number;
};

export type QuotaPollerOptions = {
  fetch?: typeof fetch;
  resolveProvider?: (ctx: ExtensionContext) => string | undefined;
  onUpdate?: (
    ctx: ExtensionContext,
    rows: QuotaWindow[],
    mode: "api" | "remote",
    provider: string,
    origin: string,
  ) => void;
};

export type QuotaPoller = {
  refresh: (
    ctx: ExtensionContext,
    options?: {
      config?: { quotaProviders?: Record<string, boolean>; quotaApis?: QuotaApiConfig[] };
      force?: boolean;
      gap?: number;
    },
  ) => Promise<void>;
  allSnapshots: () => QuotaWindow[];
  clear: () => void;
  dispose: () => void;
};

export function createQuotaPoller(options: QuotaPollerOptions = {}): QuotaPoller {
  let stopped = false;
  const fetchImpl = options.fetch ?? globalThis.fetch;
  const targetStates = new Map<string, TargetState>();
  const inFlight = new Set<string>();
  const snapshotsByOrigin = new Map<string, QuotaWindow[]>();

  const getState = (key: string): TargetState => {
    let state = targetStates.get(key);
    if (!state) {
      state = { lastRun: 0, cooldownUntil: 0, rateLimitUntil: 0, consecutiveFailures: 0 };
      targetStates.set(key, state);
    }
    return state;
  };

  const canRun = (state: TargetState, now: number, requiredGap: number, force: boolean): boolean => {
    if (now < state.rateLimitUntil) return false;
    if (now - state.lastRun < requiredGap) return false;
    if (!force && now < state.cooldownUntil) return false;
    return true;
  };

  const recordSuccess = (state: TargetState, now: number) => {
    state.lastRun = now;
    state.consecutiveFailures = 0;
    state.cooldownUntil = 0;
    state.rateLimitUntil = 0;
  };

  const recordFailure = (state: TargetState, now: number, err: unknown, isAuthError = false) => {
    state.lastRun = now;
    state.consecutiveFailures += 1;
    if (err instanceof QuotaFetchError && err.status === 429) {
      const backoff = err.retryAfterMs ?? Math.min(MAX_BACKOFF_MS, 60_000 * 2 ** (state.consecutiveFailures - 1));
      state.rateLimitUntil = now + backoff;
      return;
    }
    if (isAuthError || (err instanceof QuotaFetchError && (err.status === 401 || err.status === 403))) {
      state.cooldownUntil = now + (state.consecutiveFailures >= 2 ? MAX_BACKOFF_MS : AUTH_ERROR_COOLDOWN_MS);
      return;
    }
    const backoff = Math.min(MAX_BACKOFF_MS, 30_000 * 2 ** (state.consecutiveFailures - 1));
    state.cooldownUntil = now + backoff;
  };

  const commit = (
    ctx: ExtensionContext,
    origin: string,
    mode: "api" | "remote",
    provider: string,
    rows: QuotaWindow[],
  ) => {
    const stamped = rows.map(row => ({ ...row, origin }));
    snapshotsByOrigin.set(origin, stamped);
    options.onUpdate?.(ctx, stamped, mode, provider, origin);
  };

  const runCustomApi = async (
    ctx: ExtensionContext,
    api: QuotaApiConfig,
    origin: string,
    requiredGap: number,
    force: boolean,
  ) => {
    if (stopped || process.env.PI_OFFLINE === "1" || !fetchImpl) return;
    const key = `${origin}\0${api.provider}`;
    if (inFlight.has(key)) return;
    const state = getState(key);
    const now = Date.now();
    if (!canRun(state, now, requiredGap, force)) return;
    inFlight.add(key);
    try {
      const doc = await fetchQuota(api, fetchImpl);
      if (stopped) return;
      const parsed = parseQuotaPayloadResult(api.provider, api, doc, Date.now(), "API");
      if (!parsed.valid) {
        recordFailure(state, Date.now(), new Error("invalid payload"), parsed.authError);
        return;
      }
      recordSuccess(state, Date.now());
      // Origin stays in-process; never include endpoint URLs in telemetry.
      commit(ctx, origin, "api", api.provider, parsed.rows);
    } catch (err) {
      if (!stopped) recordFailure(state, Date.now(), err);
    } finally {
      inFlight.delete(key);
    }
  };

  const runBuiltinAdapter = async (
    ctx: ExtensionContext,
    adapter: BuiltinQuotaAdapter,
    requiredGap: number,
    force: boolean,
  ) => {
    if (stopped || process.env.PI_OFFLINE === "1" || !fetchImpl) return;
    const origin = `native:${adapter.provider}`;
    const key = `${origin}\0${adapter.provider}`;
    if (inFlight.has(key)) return;
    const state = getState(key);
    const now = Date.now();
    if (!canRun(state, now, requiredGap, force)) return;
    inFlight.add(key);
    try {
      const auth = await resolveProviderAuth(ctx, adapter.provider, adapter.envVars);
      if (stopped || !auth) return;
      if (adapter.acceptsAuth && !adapter.acceptsAuth(auth)) return;

      let parsed: ParseQuotaResult | undefined;
      let primaryErr: unknown;
      try {
        const doc = await fetchJson(adapter.url(auth), adapter.headers(auth), fetchImpl);
        if (stopped) return;
        parsed = adapter.parse(doc, Date.now());
      } catch (err) {
        primaryErr = err;
      }

      if (adapter.fallback && (!parsed || !parsed.valid || parsed.rows.length === 0)) {
        // Don't hit fallback endpoint when rate limited.
        if (primaryErr instanceof QuotaFetchError && primaryErr.status === 429) {
          throw primaryErr;
        }
        try {
          const fallbackDoc = await fetchJson(adapter.fallback.url(auth), adapter.fallback.headers(auth), fetchImpl);
          if (stopped) return;
          const fallbackParsed = adapter.fallback.parse(fallbackDoc, Date.now());
          if (fallbackParsed.valid) parsed = fallbackParsed;
        } catch (fallbackErr) {
          if (!primaryErr) primaryErr = fallbackErr;
        }
      }

      if (!parsed || !parsed.valid) {
        recordFailure(state, Date.now(), primaryErr ?? new Error("invalid payload"), parsed?.authError);
        return;
      }

      recordSuccess(state, Date.now());
      commit(ctx, origin, "remote", adapter.provider, parsed.rows);
    } catch (err) {
      if (!stopped) recordFailure(state, Date.now(), err);
    } finally {
      inFlight.delete(key);
    }
  };

  const pruneOrigins = (activeOrigins: Set<string>) => {
    for (const origin of snapshotsByOrigin.keys()) {
      if (!activeOrigins.has(origin)) {
        snapshotsByOrigin.delete(origin);
      }
    }
  };

  const refresh: QuotaPoller["refresh"] = async (ctx, refreshOpts = {}) => {
    if (stopped) return;
    const cfg = refreshOpts.config ?? {};
    const customApis = cfg.quotaApis ?? [];
    const disabled = (provider: string) => cfg.quotaProviders?.[provider] === false;
    const force = refreshOpts.force === true;
    const explicitGap = refreshOpts.gap;

    const adapters = nativeAdaptersFor(ctx, disabled, options.resolveProvider);
    const activeOrigins = new Set<string>();
    const tasks: Promise<void>[] = [];

    for (let index = 0; index < customApis.length; index++) {
      const api = customApis[index];
      if (disabled(api.provider)) continue;
      const origin = `api:${index}`;
      activeOrigins.add(origin);
      const requiredGap = explicitGap !== undefined
        ? explicitGap
        : force ? CUSTOM_API_MIN_GAP_MS : POLL_MS;
      tasks.push(runCustomApi(ctx, api, origin, requiredGap, force));
    }

    for (const adapter of adapters) {
      const origin = `native:${adapter.provider}`;
      activeOrigins.add(origin);
      const requiredGap = explicitGap !== undefined
        ? explicitGap
        : force ? adapter.minRefreshGapMs : adapter.pollIntervalMs;
      tasks.push(runBuiltinAdapter(ctx, adapter, requiredGap, force));
    }

    pruneOrigins(activeOrigins);
    await Promise.all(tasks);
  };

  return {
    refresh,
    allSnapshots: () => Array.from(snapshotsByOrigin.values()).flat(),
    clear: () => {
      snapshotsByOrigin.clear();
    },
    dispose: () => {
      stopped = true;
      snapshotsByOrigin.clear();
      inFlight.clear();
    },
  };
}

export function installQuota(
  pi: ExtensionAPI,
  publish: (ctx: ExtensionContext, data: QuotaWindow[], mode?: QuotaMergeMode, provider?: string, origin?: string) => void,
  options: {
    config?: { quotaProviders?: Record<string, boolean>; quotaApis?: QuotaApiConfig[] };
    fetch?: typeof fetch;
    resolveProvider?: (ctx: ExtensionContext) => string | undefined;
    backgroundPoll?: boolean;
  } = {},
) {
  let stopped = false;
  let activeCtx: ExtensionContext | undefined;
  let interval: ReturnType<typeof setInterval> | undefined;
  const snapshots = new Map<string, QuotaWindow[]>();
  const backgroundPoll = options.backgroundPoll !== false;

  const poller = createQuotaPoller({
    fetch: options.fetch,
    resolveProvider: options.resolveProvider,
    onUpdate: (ctx, rows, mode, provider, origin) => {
      if (!stopped && activeCtx) {
        publish(activeCtx, rows, mode, provider, origin);
      } else if (!stopped) {
        publish(ctx, rows, mode, provider, origin);
      }
    },
  });

  const refresh = async (ctx: ExtensionContext, gap = MIN_GAP_MS) => {
    if (stopped) return;
    activeCtx = ctx;
    await poller.refresh(ctx, {
      config: options.config,
      force: true,
      gap,
    });
  };

  const startPolling = (ctx: ExtensionContext) => {
    activeCtx = ctx;
    // Replay snapshots that arrived before a session context was available.
    for (const [provider, rows] of snapshots) {
      publish(ctx, rows, "provider", provider, "event");
    }
    if (!backgroundPoll) return;
    void refresh(ctx, 0);
    if (!interval) {
      interval = setInterval(() => {
        if (activeCtx) void poller.refresh(activeCtx, { config: options.config, force: false });
      }, POLL_MS);
      interval.unref?.();
    }
  };

  pi.on("session_start", (_, ctx) => startPolling(ctx));
  pi.on("model_select", (_, ctx) => {
    activeCtx = ctx;
    if (!backgroundPoll) return;
    if (!interval) startPolling(ctx);
    else void refresh(ctx, MIN_GAP_MS);
  });
  pi.on("agent_settled", (_, ctx) => {
    activeCtx = ctx;
    if (!backgroundPoll) return;
    void poller.refresh(ctx, { config: options.config, force: false });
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
    poller.dispose();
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
  return refresh;
}
