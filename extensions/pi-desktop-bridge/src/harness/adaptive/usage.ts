import { randomUUID } from "node:crypto";
import type { FailureCategory } from "./errors.ts";
import { classifyFailure } from "./resources.ts";

export interface UsageRecord {
  inputTokens?: number;
  outputTokens?: number;
  cacheReadTokens?: number;
  cacheWriteTokens?: number;
  reasoningTokens?: number;
  totalTokens?: number;
  costUsd?: number;
  durationMs?: number;
  /** Provider-reported usage kept for trace/audit only; stripped before model-facing tool returns. */
  rawUsage?: unknown;
}

export interface ProviderUsageLike {
  input?: number;
  output?: number;
  cacheRead?: number;
  cacheWrite?: number;
  reasoning?: number;
  totalTokens?: number;
  cost?: { total?: number };
}

export function normalizeUsage(raw: ProviderUsageLike | undefined, durationMs?: number): UsageRecord {
  if (raw === undefined) return durationMs === undefined ? {} : { durationMs };
  const components = [raw.input, raw.output, raw.cacheRead, raw.cacheWrite];
  const totalTokens =
    raw.totalTokens ??
    (components.every((value): value is number => value !== undefined)
      ? components.reduce((sum, value) => sum + value, 0)
      : undefined);
  return {
    ...(raw.input === undefined ? {} : { inputTokens: raw.input }),
    ...(raw.output === undefined ? {} : { outputTokens: raw.output }),
    ...(raw.cacheRead === undefined ? {} : { cacheReadTokens: raw.cacheRead }),
    ...(raw.cacheWrite === undefined ? {} : { cacheWriteTokens: raw.cacheWrite }),
    ...(raw.reasoning === undefined ? {} : { reasoningTokens: raw.reasoning }),
    ...(totalTokens === undefined ? {} : { totalTokens }),
    ...(raw.cost?.total === undefined ? {} : { costUsd: raw.cost.total }),
    ...(durationMs === undefined ? {} : { durationMs }),
    rawUsage: structuredClone(raw),
  };
}

/**
 * Strips raw provider usage blobs before returning UsageRecord to the LLM
 * (adaptive-pi v1.7 C2 audit: rawUsage accounted for 13%-25% of wait_agents payload chars).
 */
export function sanitizeUsageForModel(usage?: UsageRecord): Omit<UsageRecord, "rawUsage"> | undefined {
  if (!usage) return undefined;
  const out: Omit<UsageRecord, "rawUsage"> = {};
  if (usage.inputTokens !== undefined) out.inputTokens = usage.inputTokens;
  if (usage.outputTokens !== undefined) out.outputTokens = usage.outputTokens;
  if (usage.cacheReadTokens !== undefined) out.cacheReadTokens = usage.cacheReadTokens;
  if (usage.cacheWriteTokens !== undefined) out.cacheWriteTokens = usage.cacheWriteTokens;
  if (usage.reasoningTokens !== undefined) out.reasoningTokens = usage.reasoningTokens;
  if (usage.totalTokens !== undefined) out.totalTokens = usage.totalTokens;
  if (usage.costUsd !== undefined) out.costUsd = usage.costUsd;
  if (usage.durationMs !== undefined) out.durationMs = usage.durationMs;
  return out;
}

/** Only a terminal Responses event with consistent counters can rescue a cancelled stream. */
export function terminalResponsesUsage(event: unknown): UsageRecord | undefined {
  const e = event as {
    type?: string;
    response?: {
      status?: string;
      usage?: {
        input_tokens?: number;
        output_tokens?: number;
        total_tokens?: number;
        input_tokens_details?: { cached_tokens?: number; cache_write_tokens?: number };
      };
    };
  } | undefined;
  if (e?.type !== "response.completed" || e.response?.status !== "completed") return undefined;
  const u = e.response.usage;
  if (!u) return undefined;
  const { input_tokens: input, output_tokens: output, total_tokens: totalTokens } = u;
  const cacheRead = u.input_tokens_details?.cached_tokens ?? 0;
  const cacheWrite = u.input_tokens_details?.cache_write_tokens ?? 0;
  if (
    input === undefined ||
    output === undefined ||
    totalTokens === undefined ||
    ![input, output, totalTokens, cacheRead, cacheWrite].every((n) => Number.isSafeInteger(n) && n >= 0) ||
    input + output !== totalTokens ||
    totalTokens === 0 ||
    input < cacheRead + cacheWrite
  ) {
    return undefined;
  }
  return normalizeUsage({ input: input - cacheRead - cacheWrite, output, cacheRead, cacheWrite, totalTokens });
}

/** Raw chat-completions usage chunk, before Pi synthesizes a message_end. */
export function terminalCompletionsUsage(event: unknown): UsageRecord | undefined {
  const u = (event as {
    usage?: {
      prompt_tokens?: number;
      completion_tokens?: number;
      prompt_tokens_details?: { cached_tokens?: number; cache_write_tokens?: number };
      prompt_cache_hit_tokens?: number;
      cached_tokens?: number;
    };
  } | undefined)?.usage;
  if (!u) return undefined;
  const prompt = u.prompt_tokens;
  const output = u.completion_tokens;
  const cacheRead = u.prompt_tokens_details?.cached_tokens ?? u.prompt_cache_hit_tokens ?? u.cached_tokens ?? 0;
  const cacheWrite = u.prompt_tokens_details?.cache_write_tokens ?? 0;
  if (
    prompt === undefined ||
    output === undefined ||
    ![prompt, output, cacheRead, cacheWrite].every((n) => Number.isSafeInteger(n) && n >= 0) ||
    prompt + output === 0 ||
    prompt < cacheRead + cacheWrite
  ) {
    return undefined;
  }
  const input = prompt - cacheRead - cacheWrite;
  return normalizeUsage({ input, output, cacheRead, cacheWrite, totalTokens: input + output + cacheRead + cacheWrite });
}

/** Pi may supply an all-zero initialization object after abort, not a measurement. */
export function hasMeteredTokens(usage: UsageRecord): boolean {
  const { inputTokens, outputTokens, totalTokens, cacheReadTokens = 0, cacheWriteTokens = 0 } = usage;
  return (
    inputTokens !== undefined &&
    outputTokens !== undefined &&
    totalTokens !== undefined &&
    totalTokens > 0 &&
    [inputTokens, outputTokens, totalTokens, cacheReadTokens, cacheWriteTokens].every(
      (n) => Number.isSafeInteger(n) && n >= 0,
    ) &&
    inputTokens + outputTokens + cacheReadTokens + cacheWriteTokens === totalTokens
  );
}

function sumKnown(a: number | undefined, b: number | undefined): number | undefined {
  return a === undefined || b === undefined ? undefined : a + b;
}

function appendRawUsage(current: unknown, next: unknown): unknown {
  if (current === undefined) return next;
  if (next === undefined) return current;
  return Array.isArray(current) ? [...current, next] : [current, next];
}

/**
 * Computes billable / non-cached tokens (input + output + cacheWrite, excluding cacheRead).
 * Returns undefined whenever inputTokens or outputTokens is unknown (never assumes zero).
 */
export function nonCachedTokens(usage: UsageRecord | undefined): number | undefined {
  if (!usage) return undefined;
  if (usage.inputTokens === undefined || usage.outputTokens === undefined) return undefined;
  return usage.inputTokens + usage.outputTokens + (usage.cacheWriteTokens ?? 0);
}

export function mergeUsage(current: UsageRecord | undefined, next: UsageRecord): UsageRecord {
  if (current === undefined) return structuredClone(next);
  const merged: UsageRecord = {
    ...(sumKnown(current.inputTokens, next.inputTokens) === undefined
      ? {}
      : { inputTokens: sumKnown(current.inputTokens, next.inputTokens) }),
    ...(sumKnown(current.outputTokens, next.outputTokens) === undefined
      ? {}
      : { outputTokens: sumKnown(current.outputTokens, next.outputTokens) }),
    ...(sumKnown(current.cacheReadTokens, next.cacheReadTokens) === undefined
      ? {}
      : { cacheReadTokens: sumKnown(current.cacheReadTokens, next.cacheReadTokens) }),
    ...(sumKnown(current.cacheWriteTokens, next.cacheWriteTokens) === undefined
      ? {}
      : { cacheWriteTokens: sumKnown(current.cacheWriteTokens, next.cacheWriteTokens) }),
    ...(sumKnown(current.reasoningTokens, next.reasoningTokens) === undefined
      ? {}
      : { reasoningTokens: sumKnown(current.reasoningTokens, next.reasoningTokens) }),
    ...(sumKnown(current.totalTokens, next.totalTokens) === undefined
      ? {}
      : { totalTokens: sumKnown(current.totalTokens, next.totalTokens) }),
    ...(sumKnown(current.costUsd, next.costUsd) === undefined
      ? {}
      : { costUsd: sumKnown(current.costUsd, next.costUsd) }),
    ...(sumKnown(current.durationMs, next.durationMs) === undefined
      ? {}
      : { durationMs: sumKnown(current.durationMs, next.durationMs) }),
  };
  const rawUsage = appendRawUsage(current.rawUsage, next.rawUsage);
  if (rawUsage !== undefined) merged.rawUsage = rawUsage;
  return merged;
}

export interface InferenceReceipt {
  traceId: string;
  spanId: string;
  parentSpanId?: string;
  taskId: string;
  resourceId: string;
  status: "completed" | "failed" | "timeout" | "cancelled";
  usage?: Omit<UsageRecord, "rawUsage">;
  failureCategory?: FailureCategory;
  statusCode?: number;
}

export interface InferenceBinding {
  parentSpanId?: string;
  onReceipt?: (receipt: InferenceReceipt) => void;
}

export function receiptUsage(usage: UsageRecord): InferenceReceipt["usage"] {
  return sanitizeUsageForModel(usage);
}

export function meteredIO(usage: UsageRecord) {
  const clean = sanitizeUsageForModel(usage) ?? {};
  const tokens = nonCachedTokens(usage);
  return { ...clean, ...(tokens === undefined ? { unknown: true } : { nonCachedTokens: tokens }) };
}

/**
 * Links a one-shot frame/review summary event to its inner consult dispatch
 * so trace summaries and SQLite aggregations never double-count usage.
 */
export function inferenceSummary() {
  const spanId = randomUUID();
  let receipt: InferenceReceipt | undefined;
  return {
    spanId,
    binding: {
      parentSpanId: spanId,
      onReceipt: (value: InferenceReceipt) => {
        receipt = value;
      },
    } satisfies InferenceBinding,
    get span() {
      return { spanId, ...(receipt ? { traceId: receipt.traceId } : {}) };
    },
    get metadata() {
      return {
        usageAccounting: "summary",
        ...(receipt ? { inferenceSpanId: receipt.spanId } : {}),
      };
    },
    failure(error: unknown) {
      const category = receipt?.failureCategory ?? classifyFailure(error).category;
      return {
        status: !receipt ? "rejected" : receipt.status === "completed" ? "failed" : receipt.status,
        calls: receipt ? 1 : 0,
        metadata: {
          failureCategory: category,
          ...(receipt?.statusCode !== undefined ? { statusCode: receipt.statusCode } : {}),
          usageUnknown: Boolean(receipt && nonCachedTokens(receipt.usage) === undefined),
        },
      };
    },
  };
}
