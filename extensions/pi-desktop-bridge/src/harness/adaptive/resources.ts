import type { Model } from "@earendil-works/pi-ai";
import type { QuotaWindow } from "../quota.ts";
import {
  BudgetExceededError,
  CancelledError,
  ConcurrencyLimitError,
  ControlConflictError,
  PermissionError,
  ProviderError,
  RuntimeError,
  TimeoutError,
  UnknownResourceError,
  type FailureCategory,
} from "./errors.ts";
import type { Effort } from "./types.ts";

export interface FailureClassification {
  category: FailureCategory;
  retryable: boolean;
  affectsAvailability: boolean;
  statusCode?: number;
}

const HTTP_STATUS_RE = /(?:\b(?:http\s*|status(?:\s*code)?[:=\s]+)|api\s+error\s*\()([45]\d{2})\b/i;

export function extractHttpStatus(message: string): number | undefined {
  const match = HTTP_STATUS_RE.exec(message);
  if (!match) return undefined;
  const parsed = Number(match[1]);
  return Number.isInteger(parsed) ? parsed : undefined;
}

/**
 * Classifies runtime and provider failures so infrastructure/rate-limit/protocol
 * issues are never conflated with model task-solving capability.
 */
export function classifyFailure(error: unknown): FailureClassification {
  if (error instanceof TimeoutError) {
    return { category: "timeout", retryable: true, affectsAvailability: false };
  }
  if (error instanceof CancelledError) {
    return { category: "cancelled", retryable: false, affectsAvailability: false };
  }
  if (error instanceof BudgetExceededError || error instanceof ConcurrencyLimitError) {
    return { category: "budget_exceeded", retryable: false, affectsAvailability: false };
  }
  if (error instanceof PermissionError) {
    return { category: "permission_denied", retryable: false, affectsAvailability: false };
  }
  if (error instanceof ControlConflictError) {
    return { category: "control_conflict", retryable: false, affectsAvailability: false };
  }

  const message = error instanceof Error ? error.message : String(error ?? "");
  const statusCode =
    error instanceof ProviderError && error.statusCode !== undefined
      ? error.statusCode
      : extractHttpStatus(message);

  if (error instanceof RuntimeError && error.category && error.category !== "provider_error") {
    return {
      category: error.category,
      retryable: error.category === "rate_limit" || error.category === "network_error",
      affectsAvailability:
        error.category === "rate_limit" ||
        error.category === "network_error" ||
        error.category === "protocol_error" ||
        error.category === "auth_error",
      ...(statusCode === undefined ? {} : { statusCode }),
    };
  }

  const lower = message.toLowerCase();
  if (
    statusCode === 429 ||
    lower.includes("rate limit") ||
    lower.includes("rate_limit") ||
    lower.includes("too many requests") ||
    lower.includes("quota exceeded") ||
    lower.includes("overloaded")
  ) {
    return {
      category: "rate_limit",
      retryable: true,
      affectsAvailability: true,
      ...(statusCode === undefined ? {} : { statusCode }),
    };
  }

  if (
    statusCode === 401 ||
    statusCode === 403 ||
    lower.includes("unauthorized") ||
    lower.includes("invalid api key") ||
    lower.includes("authentication") ||
    lower.includes("forbidden")
  ) {
    return {
      category: "auth_error",
      retryable: false,
      affectsAvailability: true,
      ...(statusCode === undefined ? {} : { statusCode }),
    };
  }

  if (
    statusCode === 404 ||
    statusCode === 405 ||
    statusCode === 400 ||
    statusCode === 422 ||
    lower.includes("unsupported protocol") ||
    lower.includes("not found") ||
    lower.includes("invalid_request_error") ||
    lower.includes("unknown model")
  ) {
    return {
      category: "protocol_error",
      retryable: false,
      affectsAvailability: true,
      ...(statusCode === undefined ? {} : { statusCode }),
    };
  }

  if (
    lower.includes("econnrefused") ||
    lower.includes("econnreset") ||
    lower.includes("etimedout") ||
    lower.includes("enotfound") ||
    lower.includes("socket hang up") ||
    lower.includes("fetch failed") ||
    lower.includes("network")
  ) {
    return {
      category: "network_error",
      retryable: true,
      affectsAvailability: true,
      ...(statusCode === undefined ? {} : { statusCode }),
    };
  }

  if (
    (statusCode !== undefined && statusCode >= 500) ||
    error instanceof ProviderError ||
    lower.includes("bad gateway") ||
    lower.includes("service unavailable") ||
    lower.includes("no_available_workers") ||
    lower.includes("internal server error")
  ) {
    return {
      category: "provider_error",
      retryable: true,
      affectsAvailability: true,
      ...(statusCode === undefined ? {} : { statusCode }),
    };
  }

  return {
    category: "unknown",
    retryable: false,
    affectsAvailability: false,
    ...(statusCode === undefined ? {} : { statusCode }),
  };
}

export const ALL_EFFORTS: readonly Effort[] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const CHILD_TOOL_CAPABILITIES = ["read", "grep", "find", "ls", "edit", "write"] as const;

export function inferSupportedEfforts(
  model: { reasoning?: boolean; thinkingLevelMap?: Record<string, unknown> },
): Effort[] {
  if (!model.reasoning) return ["off"];
  const map = model.thinkingLevelMap;
  if (!map) return ["off", "minimal", "low", "medium", "high"];
  return ALL_EFFORTS.filter((level) => {
    if (map[level] === null) return false;
    if ((level === "xhigh" || level === "max") && map[level] === undefined) return false;
    return true;
  });
}

export type ClampThinkingFn = (model: Model<any>, requested: any) => any;

export function clampEffort(
  model: { reasoning?: boolean; thinkingLevelMap?: Record<string, unknown> } | undefined,
  requested: Effort,
  clampFn?: ClampThinkingFn,
): Effort {
  if (!model) return requested;
  if (clampFn) {
    try {
      const clamped = clampFn(model as Model<any>, requested);
      if (typeof clamped === "string" && ALL_EFFORTS.includes(clamped as Effort)) {
        return clamped as Effort;
      }
    } catch {
      // Fall back to local effort table when host helper rejects mock shapes.
    }
  }
  const supported = inferSupportedEfforts(model);
  if (supported.includes(requested)) return requested;
  const idx = ALL_EFFORTS.indexOf(requested);
  if (idx < 0) return supported[0] ?? "off";
  for (let i = idx; i < ALL_EFFORTS.length; i += 1) {
    if (supported.includes(ALL_EFFORTS[i]!)) return ALL_EFFORTS[i]!;
  }
  for (let i = idx - 1; i >= 0; i -= 1) {
    if (supported.includes(ALL_EFFORTS[i]!)) return ALL_EFFORTS[i]!;
  }
  return supported[0] ?? "off";
}

export interface EffortResolutionAudit {
  requestedEffort: string;
  piResolvedEffort: string;
  supportedEfforts: string[];
  effortClamped: boolean;
  providerPayloadEffort: string;
  providerObservedEffort: string;
}

/**
 * Tracks requested vs Pi-resolved vs outbound-payload vs receipt-attested effort
 * to surface silent clamping (e.g., medium -> high on models omitting medium).
 */
export function resolveEffortAudit(options: {
  model?: { reasoning?: boolean; thinkingLevelMap?: Record<string, unknown> };
  requestedEffort?: string;
  piResolvedEffort?: string;
  providerPayloadEffort?: string;
  providerObservedEffort?: string;
  clampFn?: ClampThinkingFn;
}): EffortResolutionAudit {
  const supportedEfforts = options.model ? inferSupportedEfforts(options.model) : [];
  const requested = options.requestedEffort ?? options.piResolvedEffort ?? "unknown";
  let resolved = options.piResolvedEffort;
  if (!resolved && options.model && options.requestedEffort && ALL_EFFORTS.includes(options.requestedEffort as Effort)) {
    resolved = clampEffort(options.model, options.requestedEffort as Effort, options.clampFn);
  }
  const effectiveResolved = resolved ?? "unknown";
  const effortClamped =
    requested !== "unknown" && effectiveResolved !== "unknown" && requested !== effectiveResolved;
  return {
    requestedEffort: requested,
    piResolvedEffort: effectiveResolved,
    supportedEfforts,
    effortClamped,
    providerPayloadEffort: options.providerPayloadEffort ?? "unknown",
    providerObservedEffort: options.providerObservedEffort ?? "unknown",
  };
}

/** Read-only inspection of outbound request payloads across OpenAI, Anthropic, and Gemini formats. */
export function extractProviderPayloadEffort(payload: unknown): string | undefined {
  if (!payload || typeof payload !== "object") return undefined;
  const obj = payload as Record<string, unknown>;
  if (obj.reasoning && typeof obj.reasoning === "object") {
    const effort = (obj.reasoning as Record<string, unknown>).effort;
    if (typeof effort === "string" && effort.trim().length > 0) return effort.trim();
  }
  if (typeof obj.reasoning_effort === "string" && obj.reasoning_effort.trim().length > 0) {
    return obj.reasoning_effort.trim();
  }
  if (obj.output_config && typeof obj.output_config === "object") {
    const effort = (obj.output_config as Record<string, unknown>).effort;
    if (typeof effort === "string" && effort.trim().length > 0) return effort.trim();
  }
  if (obj.thinking && typeof obj.thinking === "object") {
    const t = obj.thinking as Record<string, unknown>;
    if (t.type === "disabled") return "off";
    if (typeof t.budget_tokens === "number") return `budget:${t.budget_tokens}`;
  }
  const genCfg = obj.generationConfig as Record<string, unknown> | undefined;
  const thinkingCfg =
    (genCfg?.thinkingConfig as Record<string, unknown> | undefined) ??
    (obj.thinkingConfig as Record<string, unknown> | undefined);
  if (thinkingCfg && typeof thinkingCfg === "object") {
    if (typeof thinkingCfg.thinkingLevel === "string" && thinkingCfg.thinkingLevel.trim().length > 0) {
      return thinkingCfg.thinkingLevel.trim().toLowerCase();
    }
    if (typeof thinkingCfg.thinkingBudget === "number") {
      return thinkingCfg.thinkingBudget === 0 ? "off" : `budget:${thinkingCfg.thinkingBudget}`;
    }
  }
  return undefined;
}

export function extractProviderReceiptEffort(message: unknown): string {
  if (!message || typeof message !== "object") return "unknown";
  const m = message as Record<string, unknown>;
  const receipt = m.providerObservedEffort ?? m.observedEffort;
  if (typeof receipt === "string" && receipt.trim().length > 0) return receipt.trim();
  return "unknown";
}

export interface ResourceFailureInfo {
  category: FailureCategory;
  statusCode?: number;
  observedAt: number;
  consecutiveFailures: number;
}

export interface ResourceLatencyInfo {
  p50Ms?: number;
  p90Ms?: number;
  sampleSize: number;
  source?: "observed" | "configured";
  simulated?: boolean;
}

export interface ResourceCostInfo {
  basis: string;
  estimated: boolean;
  simulated?: boolean;
  inputPer1MUsd?: number;
  outputPer1MUsd?: number;
  cacheReadPer1MUsd?: number;
  cacheWritePer1MUsd?: number;
}

export type ResourceQuotaStatus = "abundant" | "limited" | "scarce" | "exhausted" | "unknown";

export interface ComputeResource {
  id: string;
  provider: string;
  model: string;
  revision?: string;
  effort?: string;
  supportedEfforts?: string[];
  harness: string;
  capabilities: {
    contextWindow: number;
    maxOutputTokens?: number;
    modalities: string[];
    toolCalling: boolean;
  };
  toolCapabilities?: string[];
  availability: {
    state: "available" | "degraded" | "offline";
    concurrencyLimit?: number;
    availableSlots?: number;
    recentFailure?: ResourceFailureInfo;
  };
  quota: {
    type: "token" | "request" | "subscription";
    status?: ResourceQuotaStatus;
    remaining?: number;
    confidence: "exact" | "estimated" | "unknown";
    simulated?: boolean;
    source?: string;
    window?: string;
    resetAt?: number;
  };
  latency?: ResourceLatencyInfo;
  cost?: ResourceCostInfo;
  notes?: string;
}

export function resourceId(provider: string, model: string): string {
  return `${provider}/${model}`;
}

export function filterResourcesByAllowlist(
  resources: readonly ComputeResource[],
  allowlist: readonly string[] | undefined,
): ComputeResource[] {
  if (!allowlist || allowlist.length === 0) return resources.map((r) => structuredClone(r));
  const allowed = new Set(allowlist.map((id) => id.trim()).filter((id) => id.length > 0));
  if (allowed.size === 0) return resources.map((r) => structuredClone(r));
  return resources.filter((resource) => allowed.has(resource.id)).map((r) => structuredClone(r));
}

export function stripToMinimalResource(resource: ComputeResource): ComputeResource {
  const copy = structuredClone(resource);
  delete copy.supportedEfforts;
  delete copy.toolCapabilities;
  delete copy.latency;
  delete copy.cost;
  delete copy.notes;
  copy.quota = { type: copy.quota.type, confidence: "unknown" };
  return copy;
}

function projectQuotaForProvider(provider: string, quotas: readonly QuotaWindow[] | undefined): ComputeResource["quota"] {
  if (!quotas || quotas.length === 0) {
    return { type: "subscription", status: "unknown", confidence: "unknown" };
  }
  const matches = quotas.filter((q) => q.provider === provider && Number.isFinite(q.remaining));
  if (matches.length === 0) {
    return { type: "subscription", status: "unknown", confidence: "unknown" };
  }
  let tightest = matches[0]!;
  for (let i = 1; i < matches.length; i += 1) {
    const candidate = matches[i]!;
    if (candidate.remaining < tightest.remaining || (candidate.remaining === tightest.remaining && candidate.timestamp > tightest.timestamp)) {
      tightest = candidate;
    }
  }
  const rem = Math.min(1, Math.max(0, tightest.remaining));
  const status: ResourceQuotaStatus =
    rem <= 0 ? "exhausted" : rem <= 0.15 ? "scarce" : rem <= 0.5 ? "limited" : "abundant";
  return {
    type: "subscription",
    status,
    remaining: rem,
    confidence: tightest.source === "Broadcast" ? "estimated" : "exact",
    source: tightest.source,
    window: tightest.window,
    ...(tightest.resetAt ? { resetAt: tightest.resetAt } : {}),
  };
}

export function modelsToResources(
  models: readonly Model<any>[],
  liveQuotas?: readonly QuotaWindow[],
): ComputeResource[] {
  return models
    .filter((model) => (model as { api?: string }).api !== "pi-virtual")
    .map((model) => {
      const cost = model.cost;
      const hasPricing =
        cost !== undefined &&
        (cost.input > 0 || cost.output > 0 || cost.cacheRead > 0 || cost.cacheWrite > 0);
      return {
        id: resourceId(model.provider, model.id),
        provider: model.provider,
        model: model.id,
        supportedEfforts: inferSupportedEfforts(model as { reasoning?: boolean; thinkingLevelMap?: Record<string, unknown> }),
        harness: "pi",
        capabilities: {
          contextWindow: model.contextWindow ?? 0,
          ...(model.maxTokens === undefined ? {} : { maxOutputTokens: model.maxTokens }),
          modalities: Array.isArray(model.input) ? [...model.input] : ["text"],
          toolCalling: true,
        },
        toolCapabilities: [...CHILD_TOOL_CAPABILITIES],
        availability: { state: "available" },
        quota: projectQuotaForProvider(model.provider, liveQuotas),
        cost: hasPricing
          ? {
              basis: "usd_per_1m_tokens",
              estimated: false,
              inputPer1MUsd: cost.input,
              outputPer1MUsd: cost.output,
              cacheReadPer1MUsd: cost.cacheRead,
              cacheWritePer1MUsd: cost.cacheWrite,
            }
          : {
              basis: "unknown",
              estimated: true,
            },
      };
    });
}

const MAX_LATENCY_SAMPLES = 200;

function latencyPercentile(sorted: readonly number[], p: number): number | undefined {
  if (sorted.length === 0) return undefined;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil(sorted.length * p) - 1));
  return sorted[idx];
}

interface HealthState {
  manualOffline: boolean;
  consecutiveFailures: number;
  lastFailure?: ResourceFailureInfo;
  recoveredAt?: number;
}

export interface ResourceRegistryOptions {
  now?: () => number;
  degradedCooldownMs?: number;
  degradeThreshold?: number;
  offlineThreshold?: number;
}

export class ResourceRegistry {
  readonly #resources = new Map<string, ComputeResource>();
  readonly #health = new Map<string, HealthState>();
  readonly #latencySamples = new Map<string, number[]>();
  readonly #now: () => number;
  readonly #degradedCooldownMs: number;
  readonly #degradeThreshold: number;
  readonly #offlineThreshold: number;

  constructor(resources: readonly ComputeResource[] = [], options: ResourceRegistryOptions = {}) {
    this.#now = options.now ?? Date.now;
    this.#degradedCooldownMs = options.degradedCooldownMs ?? 60_000;
    this.#degradeThreshold = options.degradeThreshold ?? 1;
    this.#offlineThreshold = options.offlineThreshold ?? 3;
    for (const resource of resources) this.register(resource);
  }

  register(resource: ComputeResource): void {
    if (!resource.id || this.#resources.has(resource.id)) {
      throw new Error(`Duplicate or invalid resource id: ${resource.id}`);
    }
    const copy = structuredClone(resource);
    this.#resources.set(copy.id, copy);
    this.#health.set(copy.id, {
      manualOffline: copy.availability.state === "offline",
      consecutiveFailures: 0,
    });
  }

  has(id: string): boolean {
    return this.#resources.has(id);
  }

  unregister(id: string): boolean {
    const removed = this.#resources.delete(id);
    this.#health.delete(id);
    this.#latencySamples.delete(id);
    return removed;
  }

  updateLiveQuotas(quotas: readonly QuotaWindow[]): void {
    for (const resource of this.#resources.values()) {
      if (resource.quota.simulated) continue;
      resource.quota = projectQuotaForProvider(resource.provider, quotas);
    }
  }

  get(id: string): ComputeResource {
    const resource = this.#resources.get(id);
    if (!resource) {
      let hint: string | undefined;
      if (!id.includes("/")) {
        const lower = id.toLowerCase();
        const matches = [...this.#resources.values()]
          .filter((r) => r.model === id || r.model.toLowerCase() === lower)
          .map((r) => `'${r.id}'`);
        if (matches.length > 0) hint = `did you mean ${matches.join(" or ")}?`;
      }
      throw new UnknownResourceError(id, hint);
    }
    return this.#project(resource);
  }

  list(): ComputeResource[] {
    return [...this.#resources.values()].map((resource) => this.#project(resource));
  }

  setState(id: string, state: ComputeResource["availability"]["state"]): void {
    const resource = this.#resources.get(id);
    if (!resource) throw new UnknownResourceError(id);
    resource.availability.state = state;
    const health = this.#health.get(id)!;
    health.manualOffline = state === "offline";
    if (state === "available") {
      health.consecutiveFailures = 0;
      delete health.lastFailure;
      health.recoveredAt = this.#now();
    }
  }

  resetHealth(): number {
    let resetCount = 0;
    const now = this.#now();
    for (const [id, resource] of this.#resources.entries()) {
      const health = this.#health.get(id);
      if (!health || health.manualOffline) continue;
      if (resource.availability.state !== "available" || health.consecutiveFailures > 0 || health.lastFailure) {
        resource.availability.state = "available";
        health.consecutiveFailures = 0;
        delete health.lastFailure;
        health.recoveredAt = now;
        resetCount += 1;
      }
    }
    return resetCount;
  }

  recordLatency(id: string, durationMs: number | undefined): void {
    if (durationMs === undefined || !Number.isFinite(durationMs) || durationMs < 0) return;
    if (!this.#resources.has(id)) return;
    let list = this.#latencySamples.get(id);
    if (!list) {
      list = [];
      this.#latencySamples.set(id, list);
    }
    list.push(Math.round(durationMs));
    if (list.length > MAX_LATENCY_SAMPLES) {
      list.splice(0, list.length - MAX_LATENCY_SAMPLES);
    }
  }

  hydrateLatencies(samplesByResource: ReadonlyMap<string, readonly number[]>): void {
    for (const [id, samples] of samplesByResource) {
      if (!this.#resources.has(id)) continue;
      for (const sample of samples) this.recordLatency(id, sample);
    }
  }

  recordSuccess(id: string, durationMs?: number): void {
    const resource = this.#resources.get(id);
    const health = this.#health.get(id);
    if (!resource || !health) return;
    health.consecutiveFailures = 0;
    delete health.lastFailure;
    health.recoveredAt = this.#now();
    if (!health.manualOffline) resource.availability.state = "available";
    if (durationMs !== undefined) this.recordLatency(id, durationMs);
  }

  recordFailure(id: string, classification: FailureClassification): void {
    const resource = this.#resources.get(id);
    const health = this.#health.get(id);
    if (!resource || !health || !classification.affectsAvailability) return;
    const now = this.#now();
    health.consecutiveFailures += 1;
    health.lastFailure = {
      category: classification.category,
      ...(classification.statusCode === undefined ? {} : { statusCode: classification.statusCode }),
      observedAt: now,
      consecutiveFailures: health.consecutiveFailures,
    };
    if (classification.category === "auth_error" || classification.category === "protocol_error") {
      resource.availability.state = "offline";
    } else if (health.consecutiveFailures >= this.#offlineThreshold) {
      resource.availability.state = "offline";
    } else if (health.consecutiveFailures >= this.#degradeThreshold) {
      resource.availability.state = "degraded";
    }
  }

  #project(resource: ComputeResource): ComputeResource {
    const copy = structuredClone(resource);
    const health = this.#health.get(resource.id);
    if (health && !health.manualOffline && health.lastFailure) {
      const elapsed = this.#now() - health.lastFailure.observedAt;
      const transient =
        health.lastFailure.category !== "auth_error" && health.lastFailure.category !== "protocol_error";
      if (transient && elapsed >= this.#degradedCooldownMs && copy.availability.state !== "available") {
        copy.availability.state = "degraded";
        if (elapsed >= this.#degradedCooldownMs * 2) {
          copy.availability.state = "available";
        }
      }
      copy.availability.recentFailure = { ...health.lastFailure };
    }
    const samples = this.#latencySamples.get(resource.id);
    if (!copy.latency?.simulated && samples && samples.length > 0) {
      const sorted = [...samples].sort((a, b) => a - b);
      const p50Ms = latencyPercentile(sorted, 0.5);
      const p90Ms = latencyPercentile(sorted, 0.9);
      copy.latency = {
        ...(p50Ms === undefined ? {} : { p50Ms }),
        ...(p90Ms === undefined ? {} : { p90Ms }),
        sampleSize: sorted.length,
        source: "observed",
      };
    }
    return copy;
  }
}
