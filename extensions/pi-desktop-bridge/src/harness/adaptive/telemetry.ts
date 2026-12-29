import { createHash, randomUUID } from "node:crypto";
import { appendFileSync, mkdirSync } from "node:fs";
import { dirname, isAbsolute, relative, resolve } from "node:path";
import type { FailureCategory } from "./errors.ts";
import { nonCachedTokens, type UsageRecord } from "./usage.ts";

export type TraceEventType =
  | "root_inference"
  | "consult"
  | "spawn_agent"
  | "wait_agents"
  | "inspect_agent"
  | "cancel_agent"
  | "send_message"
  | "set_next_effort"
  | "handoff"
  | "handoff_return"
  | "peer_message"
  | "review_diff"
  | "run_frame"
  | "tool_action"
  | "verification"
  | "memory_op"
  | "resource_health"
  | "budget_warning"
  | "error";

export type TraceEventStatus = "completed" | "failed" | "timeout" | "cancelled" | "rejected" | "blocked";

export interface TraceEvent {
  traceId: string;
  spanId: string;
  parentSpanId?: string;
  taskId: string;
  handoffId?: string;
  resourceId?: string;
  agentId?: string;
  type: TraceEventType;
  startedAt: number;
  endedAt: number;
  status: TraceEventStatus;
  usage?: UsageRecord;
  metadata?: Record<string, unknown>;
}

export interface TraceRecorder {
  readonly traceId: string;
  record(event: Omit<TraceEvent, "traceId"> & { traceId?: string }): TraceEvent;
  list(): TraceEvent[];
  flush?(): void;
}

export class NullTraceRecorder implements TraceRecorder {
  readonly traceId: string;

  constructor(traceId = randomUUID()) {
    this.traceId = traceId;
  }

  record(event: Omit<TraceEvent, "traceId"> & { traceId?: string }): TraceEvent {
    return {
      ...event,
      traceId: event.traceId ?? this.traceId,
    };
  }

  list(): TraceEvent[] {
    return [];
  }
}

export class JsonlTraceRecorder implements TraceRecorder {
  readonly traceId: string;
  readonly filePath: string;
  readonly #events: TraceEvent[] = [];
  readonly #maxInMemory: number;
  #writeFailed = false;

  constructor(filePath: string, options?: { traceId?: string; maxInMemory?: number }) {
    this.filePath = resolve(filePath);
    this.traceId = options?.traceId ?? randomUUID();
    this.#maxInMemory = options?.maxInMemory ?? 2000;
  }

  record(event: Omit<TraceEvent, "traceId"> & { traceId?: string }): TraceEvent {
    const full: TraceEvent = {
      ...event,
      traceId: event.traceId ?? this.traceId,
    };
    this.#events.push(full);
    if (this.#events.length > this.#maxInMemory) {
      this.#events.splice(0, this.#events.length - this.#maxInMemory);
    }
    if (!this.#writeFailed) {
      try {
        mkdirSync(dirname(this.filePath), { recursive: true, mode: 0o700 });
        appendFileSync(this.filePath, `${JSON.stringify(full)}\n`, { encoding: "utf8", mode: 0o600 });
      } catch {
        this.#writeFailed = true;
      }
    }
    return structuredClone(full);
  }

  list(): TraceEvent[] {
    return this.#events.map((event) => structuredClone(event));
  }

  flush(): void {
    // Synchronous appends require no separate flush.
  }
}

export const INVOCATION_TYPES = new Set<TraceEventType>([
  "root_inference",
  "consult",
  "spawn_agent",
  "review_diff",
  "run_frame",
]);

/**
 * Filters trace events to canonical accounting spans:
 * - excludes wrapper summary rows (`usageAccounting === "summary"`)
 * - deduplicates repeated spans by `spanId`, keeping the latest terminal entry.
 */
export function accountingEvents(events: readonly TraceEvent[]): TraceEvent[] {
  const bySpan = new Map<string, TraceEvent>();
  const keyless: TraceEvent[] = [];
  for (const event of events) {
    if (event.metadata?.usageAccounting === "summary") continue;
    if (!event.spanId) {
      keyless.push(event);
      continue;
    }
    bySpan.set(event.spanId, event);
  }
  return [...bySpan.values(), ...keyless];
}

export interface TraceSummary {
  totalEvents: number;
  invocationCount: number;
  completedCount: number;
  failedCount: number;
  cancelledCount: number;
  timeoutCount: number;
  totalTokens: number;
  nonCachedTokens: number;
  costUsd: number;
  unknownUsageCount: number;
  byResource: Record<
    string,
    {
      count: number;
      completed: number;
      failed: number;
      nonCachedTokens: number;
      costUsd: number;
      unknownUsageCount: number;
      latenciesMs: number[];
    }
  >;
  failuresByCategory: Record<string, number>;
}

export function summarizeTrace(events: readonly TraceEvent[]): TraceSummary {
  const canonical = accountingEvents(events);
  const summary: TraceSummary = {
    totalEvents: events.length,
    invocationCount: 0,
    completedCount: 0,
    failedCount: 0,
    cancelledCount: 0,
    timeoutCount: 0,
    totalTokens: 0,
    nonCachedTokens: 0,
    costUsd: 0,
    unknownUsageCount: 0,
    byResource: {},
    failuresByCategory: {},
  };

  for (const event of canonical) {
    if (!INVOCATION_TYPES.has(event.type)) continue;
    summary.invocationCount += 1;
    if (event.status === "completed") summary.completedCount += 1;
    else if (event.status === "cancelled") summary.cancelledCount += 1;
    else if (event.status === "timeout") summary.timeoutCount += 1;
    else summary.failedCount += 1;

    const category = typeof event.metadata?.failureCategory === "string" ? event.metadata.failureCategory : undefined;
    if (category && event.status !== "completed") {
      summary.failuresByCategory[category] = (summary.failuresByCategory[category] ?? 0) + 1;
    }

    const nc = nonCachedTokens(event.usage);
    const hasTotal = event.usage?.totalTokens !== undefined;
    if (hasTotal) summary.totalTokens += event.usage!.totalTokens!;
    if (nc !== undefined) summary.nonCachedTokens += nc;
    else summary.unknownUsageCount += 1;
    if (event.usage?.costUsd !== undefined) summary.costUsd += event.usage.costUsd;

    if (event.resourceId) {
      let bucket = summary.byResource[event.resourceId];
      if (!bucket) {
        bucket = {
          count: 0,
          completed: 0,
          failed: 0,
          nonCachedTokens: 0,
          costUsd: 0,
          unknownUsageCount: 0,
          latenciesMs: [],
        };
        summary.byResource[event.resourceId] = bucket;
      }
      bucket.count += 1;
      if (event.status === "completed") bucket.completed += 1;
      else bucket.failed += 1;
      if (nc !== undefined) bucket.nonCachedTokens += nc;
      else bucket.unknownUsageCount += 1;
      if (event.usage?.costUsd !== undefined) bucket.costUsd += event.usage.costUsd;
      const dur = event.usage?.durationMs ?? Math.max(0, event.endedAt - event.startedAt);
      if (Number.isFinite(dur) && dur >= 0) bucket.latenciesMs.push(dur);
    }
  }
  return summary;
}

export type EvaluationOutcome = "pass" | "fail" | "partial" | "timeout" | "cancelled" | "unknown";

export interface Evaluation {
  id: string;
  taskId: string;
  targetType: "agent" | "resource" | "check" | "handoff" | "session" | "review";
  targetId: string;
  resourceId?: string;
  outcome: EvaluationOutcome;
  criterion: string;
  evidenceRefs: string[];
  failureCategory?: FailureCategory;
  notes?: string;
  createdAt: number;
  metadata?: Record<string, unknown>;
}

export function createEvaluation(input: Omit<Evaluation, "id" | "createdAt"> & { id?: string; createdAt?: number }): Evaluation {
  return {
    id: input.id ?? `eval:${randomUUID()}`,
    taskId: input.taskId,
    targetType: input.targetType,
    targetId: input.targetId,
    outcome: input.outcome,
    criterion: input.criterion,
    evidenceRefs: [...input.evidenceRefs],
    createdAt: input.createdAt ?? Date.now(),
    ...(input.resourceId === undefined ? {} : { resourceId: input.resourceId }),
    ...(input.failureCategory === undefined ? {} : { failureCategory: input.failureCategory }),
    ...(input.notes === undefined ? {} : { notes: input.notes }),
    ...(input.metadata === undefined ? {} : { metadata: structuredClone(input.metadata) }),
  };
}

export interface ActionReceipt {
  id: string;
  taskId: string;
  toolName: string;
  actionKind: "read" | "write" | "exec" | "control" | "other";
  startedAt: number;
  endedAt: number;
  durationMs: number;
  isError: boolean;
  exitCode?: number | null;
  targetRefs: string[];
  controlVersion?: number;
  resourceId?: string;
  agentId?: string;
}

const MAX_REFS = 8;
const MAX_REF_LEN = 120;

function sha12(value: string): string {
  return createHash("sha256").update(value).digest("hex").slice(0, 12);
}

function classifyToolAction(toolName: string): ActionReceipt["actionKind"] {
  if (["read", "grep", "find", "ls", "memory_search", "memory_read", "history_search", "history_read"].includes(toolName)) {
    return "read";
  }
  if (["edit", "write", "memory_write", "memory_revise"].includes(toolName)) {
    return "write";
  }
  if (["bash", "powershell"].includes(toolName)) {
    return "exec";
  }
  if (["handoff", "spawn_agent", "cancel_agent", "set_next_effort", "send_message"].includes(toolName)) {
    return "control";
  }
  return "other";
}

function safeTargetRef(cwd: string, rawPath: unknown): string | undefined {
  if (typeof rawPath !== "string" || rawPath.trim().length === 0) return undefined;
  const trimmed = rawPath.trim();
  const absCwd = resolve(cwd);
  const absTarget = resolve(absCwd, trimmed);
  const rel = relative(absCwd, absTarget);
  if (rel === "" || (!rel.startsWith("..") && !isAbsolute(rel))) {
    return (rel || ".").slice(0, MAX_REF_LEN);
  }
  return `external:${sha12(absTarget)}`;
}

/**
 * Observes tool executions into bounded, secret-free receipts.
 * Never persists raw tool arguments, command text, outputs, or stack traces.
 */
export class ActionObserver {
  readonly #cwd: string;
  readonly #pending = new Map<string, { startedAt: number; toolName: string; targetRefs: string[] }>();
  readonly #receipts: ActionReceipt[] = [];
  readonly #maxReceipts: number;

  constructor(cwd: string, options?: { maxReceipts?: number }) {
    this.#cwd = resolve(cwd);
    this.#maxReceipts = options?.maxReceipts ?? 500;
  }

  begin(callId: string, toolName: string, input?: Record<string, unknown>): void {
    const refs: string[] = [];
    if (input) {
      for (const key of ["path", "file_path", "targetResourceId", "resourceId", "agentId", "id"]) {
        if (refs.length >= MAX_REFS) break;
        const val = input[key];
        if (key === "path" || key === "file_path") {
          const ref = safeTargetRef(this.#cwd, val);
          if (ref) refs.push(`${key}:${ref}`);
        } else if (typeof val === "string" && val.trim().length > 0) {
          refs.push(`${key}:${val.trim().slice(0, 64)}`);
        }
      }
      if (typeof input.command === "string" && input.command.trim().length > 0 && refs.length < MAX_REFS) {
        refs.push(`cmd:${sha12(input.command)}`);
      }
    }
    this.#pending.set(callId, {
      startedAt: Date.now(),
      toolName,
      targetRefs: refs,
    });
  }

  finish(
    callId: string,
    options: {
      taskId: string;
      toolName: string;
      isError: boolean;
      exitCode?: number | null;
      controlVersion?: number;
      resourceId?: string;
      agentId?: string;
    },
  ): ActionReceipt {
    const started = this.#pending.get(callId);
    this.#pending.delete(callId);
    const endedAt = Date.now();
    const startedAt = started?.startedAt ?? endedAt;
    const receipt: ActionReceipt = {
      id: `act:${randomUUID()}`,
      taskId: options.taskId,
      toolName: started?.toolName ?? options.toolName,
      actionKind: classifyToolAction(started?.toolName ?? options.toolName),
      startedAt,
      endedAt,
      durationMs: Math.max(0, endedAt - startedAt),
      isError: options.isError,
      targetRefs: started?.targetRefs ?? [],
      ...(options.exitCode === undefined ? {} : { exitCode: options.exitCode }),
      ...(options.controlVersion === undefined ? {} : { controlVersion: options.controlVersion }),
      ...(options.resourceId === undefined ? {} : { resourceId: options.resourceId }),
      ...(options.agentId === undefined ? {} : { agentId: options.agentId }),
    };
    this.#receipts.push(receipt);
    if (this.#receipts.length > this.#maxReceipts) {
      this.#receipts.splice(0, this.#receipts.length - this.#maxReceipts);
    }
    return structuredClone(receipt);
  }

  list(): ActionReceipt[] {
    return this.#receipts.map((r) => structuredClone(r));
  }
}

export function actionTraceEvent(receipt: ActionReceipt): Omit<TraceEvent, "traceId"> {
  return {
    spanId: receipt.id,
    taskId: receipt.taskId,
    ...(receipt.resourceId === undefined ? {} : { resourceId: receipt.resourceId }),
    ...(receipt.agentId === undefined ? {} : { agentId: receipt.agentId }),
    type: "tool_action",
    startedAt: receipt.startedAt,
    endedAt: receipt.endedAt,
    status: receipt.isError ? "failed" : "completed",
    metadata: {
      toolName: receipt.toolName,
      actionKind: receipt.actionKind,
      durationMs: receipt.durationMs,
      targetRefs: receipt.targetRefs,
      ...(receipt.exitCode === undefined ? {} : { exitCode: receipt.exitCode }),
      ...(receipt.controlVersion === undefined ? {} : { controlVersion: receipt.controlVersion }),
    },
  };
}
