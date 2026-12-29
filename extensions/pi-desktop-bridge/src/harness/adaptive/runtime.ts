import { randomUUID } from "node:crypto";
import type { QuotaWindow } from "../quota.ts";
import { AgentMeter, RuntimeBudget, TaskEnvelopeTracker, type BudgetSnapshot } from "./budget.ts";
import {
  ArtifactStore,
  formatContextPackBrief,
  isProviderAllowed,
  type ArtifactRef,
} from "./context-pack.ts";
import {
  AgentNotFoundError,
  BudgetExceededError,
  CancelledError,
  ControlConflictError,
  PermissionError,
  ResourceUnavailableError,
  RuntimeError,
  TimeoutError,
} from "./errors.ts";
import type { PeerMailboxCoordinator } from "./experimental.ts";
import {
  TaskControlManager,
  type HandoffCheckpoint,
  type HandoffRequest,
  type HandoffResult,
  type HandoffReturnBlockedReason,
  type HandoffReturnOutcome,
  type HandoffReturnRequest,
  type PendingHandoffReturn,
  type TaskControlState,
} from "./handoff.ts";
import {
  classifyFailure,
  clampEffort,
  ResourceRegistry,
  type ClampThinkingFn,
  type ComputeResource,
} from "./resources.ts";
import { createEvaluation, NullTraceRecorder, type Evaluation, type TraceEvent, type TraceRecorder } from "./telemetry.ts";
import type {
  AgentMessageChannel,
  ComputeExecutor,
  Effort,
  MessageDeliveryMode,
  SpawnContextSpec,
  WorkspaceMode,
} from "./types.ts";
import {
  meteredIO,
  nonCachedTokens,
  receiptUsage,
  sanitizeUsageForModel,
  type InferenceBinding,
  type UsageRecord,
} from "./usage.ts";

export type AgentStatus = "queued" | "running" | "completed" | "failed" | "cancelled" | "timeout";

export interface AgentView {
  agentId: string;
  taskId: string;
  resourceId: string;
  objective: string;
  workspace: WorkspaceMode;
  status: AgentStatus;
  effort?: Effort;
  sessionId?: string;
  startedAt: number;
  endedAt?: number;
  summary: string;
  partialSummary?: string;
  artifacts: string[];
  evidence: string[];
  unresolvedIssues: string[];
  usage?: UsageRecord;
  error?: string;
  failureCategory?: string;
  requestClaims: number;
  unknownUsageRequests: number;
  controlVersion: number;
}

/**
 * Removes rawUsage provider blobs before returning AgentView to the LLM
 * (adaptive-pi v1.7 C2 audit: rawUsage consumed 13%-25% of wait_agents payload).
 */
export function sanitizeAgentViewForModel(view: AgentView) {
  return {
    agentId: view.agentId,
    taskId: view.taskId,
    resourceId: view.resourceId,
    objective: view.objective,
    workspace: view.workspace,
    status: view.status,
    ...(view.effort ? { effort: view.effort } : {}),
    ...(view.sessionId ? { sessionId: view.sessionId } : {}),
    startedAt: view.startedAt,
    ...(view.endedAt === undefined ? {} : { endedAt: view.endedAt }),
    summary: view.summary,
    ...(view.partialSummary ? { partialSummary: view.partialSummary } : {}),
    artifacts: [...view.artifacts],
    evidence: [...view.evidence],
    unresolvedIssues: [...view.unresolvedIssues],
    ...(view.usage ? { usage: sanitizeUsageForModel(view.usage) } : {}),
    ...(view.error ? { error: view.error } : {}),
    ...(view.failureCategory ? { failureCategory: view.failureCategory } : {}),
    requestClaims: view.requestClaims,
    unknownUsageRequests: view.unknownUsageRequests,
    controlVersion: view.controlVersion,
  };
}

interface InternalAgentRecord {
  view: AgentView;
  controller: AbortController;
  meter: AgentMeter;
  promise: Promise<AgentView>;
  channel?: AgentMessageChannel;
}

export interface ComputeRuntimeOptions {
  registry: ResourceRegistry;
  executor: ComputeExecutor;
  budget: RuntimeBudget;
  trace?: TraceRecorder;
  envelope?: TaskEnvelopeTracker;
  control?: TaskControlManager;
  artifacts?: ArtifactStore;
  peerMailbox?: PeerMailboxCoordinator;
  handoffSealChildren?: boolean;
  postUpgradeLock?: boolean;
  clampFn?: ClampThinkingFn;
  onSetEffort?: (effort: Effort) => void;
  validateHandoffPolicy?: (request: HandoffRequest) => { ok: true } | { ok: false; reason: string };
  onHandoff?: (checkpoint: HandoffCheckpoint) => Promise<void>;
  onHandoffReturn?: (pending: PendingHandoffReturn, checkpoint: HandoffCheckpoint) => Promise<void>;
  isReturnResourceAuthorized?: (resourceId: string) => boolean;
  resolveMemoryRef?: (id: string, provider?: string) => string | undefined;
  onTraceEvent?: (event: TraceEvent) => void;
  onEvaluation?: (evaluation: Evaluation) => void;
  onChildUsage?: (resourceId: string, usage: UsageRecord) => void;
  getLiveQuotas?: () => QuotaWindow[];
}

export class ComputeRuntime {
  readonly registry: ResourceRegistry;
  readonly executor: ComputeExecutor;
  readonly budget: RuntimeBudget;
  readonly trace: TraceRecorder;
  readonly envelope?: TaskEnvelopeTracker;
  readonly control: TaskControlManager;
  readonly artifacts?: ArtifactStore;
  readonly peerMailbox?: PeerMailboxCoordinator;
  readonly #options: ComputeRuntimeOptions;
  readonly #agents = new Map<string, InternalAgentRecord>();
  readonly #sealedTasks = new Set<string>();
  #nextAgentSeq = 1;

  constructor(options: ComputeRuntimeOptions) {
    this.#options = options;
    this.registry = options.registry;
    this.executor = options.executor;
    this.budget = options.budget;
    this.trace = options.trace ?? new NullTraceRecorder();
    if (options.envelope) this.envelope = options.envelope;
    this.control = options.control ?? new TaskControlManager();
    if (options.artifacts) this.artifacts = options.artifacts;
    if (options.peerMailbox) this.peerMailbox = options.peerMailbox;
  }

  #emitTrace(event: Omit<TraceEvent, "traceId">): TraceEvent {
    const full = this.trace.record(event);
    this.#options.onTraceEvent?.(full);
    return full;
  }

  #refreshQuotas(): void {
    const quotas = this.#options.getLiveQuotas?.();
    if (quotas) this.registry.updateLiveQuotas(quotas);
  }

  listResources(): ComputeResource[] {
    this.#refreshQuotas();
    return this.registry.list();
  }

  budgetSnapshot(): BudgetSnapshot {
    return this.budget.snapshot();
  }

  getControlState(taskId: string): TaskControlState {
    return this.control.getState(taskId);
  }

  listAgents(filter?: { taskId?: string; status?: AgentStatus }): AgentView[] {
    const out: AgentView[] = [];
    for (const rec of this.#agents.values()) {
      if (filter?.taskId && rec.view.taskId !== filter.taskId) continue;
      if (filter?.status && rec.view.status !== filter.status) continue;
      out.push(structuredClone(rec.view));
    }
    return out;
  }

  #ensureAvailable(resourceId: string): ComputeResource {
    this.#refreshQuotas();
    const resource = this.registry.get(resourceId);
    if (resource.availability.state === "offline") {
      throw new ResourceUnavailableError(
        resourceId,
        resource.availability.recentFailure?.category ?? "offline",
      );
    }
    return resource;
  }

  #resolveContextText(context: SpawnContextSpec | undefined, resource: ComputeResource): string | undefined {
    if (!context) return undefined;
    const sections: string[] = [];
    if (context.contextPackId && this.artifacts) {
      const pack = this.artifacts.getContextPack(context.contextPackId);
      if (pack) {
        if (!isProviderAllowed(pack.allowedProviders, resource.provider)) {
          throw new PermissionError(
            `ContextPack '${pack.id}' is not authorized for provider '${resource.provider}'`,
          );
        }
        sections.push(formatContextPackBrief(pack));
      }
    }
    if (context.artifactRefs && context.artifactRefs.length > 0 && this.artifacts) {
      for (const refId of context.artifactRefs) {
        const ref = this.artifacts.getArtifact(refId);
        if (!ref) continue;
        if (!isProviderAllowed(ref.allowedProviders, resource.provider)) {
          throw new PermissionError(
            `Artifact '${ref.id}' is not authorized for provider '${resource.provider}'`,
          );
        }
        sections.push(`[Artifact ${ref.id}] kind=${ref.kind} path=${ref.path}${ref.hash ? ` sha256=${ref.hash.slice(0, 12)}` : ""}`);
      }
    }
    if (context.memoryRefs && context.memoryRefs.length > 0 && this.#options.resolveMemoryRef) {
      for (const memId of context.memoryRefs) {
        const snippet = this.#options.resolveMemoryRef(memId, resource.provider);
        if (snippet) sections.push(snippet);
      }
    }
    if (context.files && context.files.length > 0) {
      sections.push(`Focus files:\n${context.files.map((f) => `- ${f}`).join("\n")}`);
    }
    return sections.length > 0 ? sections.join("\n\n") : undefined;
  }

  async consult(
    input: {
      taskId: string;
      resourceId: string;
      prompt: string;
      systemPrompt?: string;
      effort?: Effort;
      maxTokens?: number;
      signal?: AbortSignal;
      expectedControlVersion?: number;
    },
    binding?: InferenceBinding,
  ): Promise<{
    resourceId: string;
    summary: string;
    usage: Omit<UsageRecord, "rawUsage">;
    truncatedInReasoning?: boolean;
    spanId: string;
  }> {
    if (input.expectedControlVersion !== undefined) {
      this.control.assertActiveController(input.taskId, input.expectedControlVersion);
    }
    const resource = this.#ensureAvailable(input.resourceId);
    const timeoutMs = this.envelope
      ? this.envelope.capTimeoutMs(this.budget.constraints.defaultTimeoutMs)
      : this.budget.constraints.defaultTimeoutMs;
    const spanId = randomUUID();
    const startedAt = Date.now();
    const envRes = this.envelope ? this.envelope.reserveModelRequest(resource, "child") : undefined;
    let res;
    try {
      res = this.budget.startOperation("consult");
    } catch (error) {
      if (envRes) this.envelope!.releaseReservation(envRes);
      throw error;
    }

    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(new TimeoutError(timeoutMs)), timeoutMs);
    const onAbort = () => ac.abort(input.signal?.reason ?? new CancelledError());
    input.signal?.addEventListener("abort", onAbort, { once: true });

    try {
      const out = await this.executor.consult({
        resource,
        prompt: input.prompt,
        ...(input.systemPrompt === undefined ? {} : { systemPrompt: input.systemPrompt }),
        ...(input.effort === undefined ? {} : { effort: input.effort }),
        ...(input.maxTokens === undefined ? {} : { maxTokens: input.maxTokens }),
        signal: ac.signal,
      });
      const durationMs = Date.now() - startedAt;
      const usageWithDuration: UsageRecord = { ...out.usage, durationMs: out.usage.durationMs ?? durationMs };
      this.budget.settleReservation(res, usageWithDuration);
      if (envRes) this.envelope!.settleReservation(envRes, usageWithDuration);
      this.registry.recordSuccess(resource.id, usageWithDuration.durationMs);
      this.#options.onChildUsage?.(resource.id, usageWithDuration);

      const truncatedInReasoning =
        out.summary.trim().length === 0 && (usageWithDuration.reasoningTokens ?? 0) > 0;
      const cleanUsage = sanitizeUsageForModel(usageWithDuration) ?? {};
      this.#emitTrace({
        spanId,
        ...(binding?.parentSpanId ? { parentSpanId: binding.parentSpanId } : {}),
        taskId: input.taskId,
        resourceId: resource.id,
        type: "consult",
        startedAt,
        endedAt: Date.now(),
        status: "completed",
        usage: usageWithDuration,
        metadata: {
          ...meteredIO(usageWithDuration),
          ...(truncatedInReasoning ? { truncatedInReasoning: true } : {}),
        },
      });
      binding?.onReceipt?.({
        traceId: this.trace.traceId,
        spanId,
        ...(binding.parentSpanId ? { parentSpanId: binding.parentSpanId } : {}),
        taskId: input.taskId,
        resourceId: resource.id,
        status: "completed",
        usage: receiptUsage(usageWithDuration),
      });
      return {
        resourceId: resource.id,
        summary: out.summary,
        usage: cleanUsage,
        ...(truncatedInReasoning ? { truncatedInReasoning: true } : {}),
        spanId,
      };
    } catch (rawError) {
      const error =
        ac.signal.aborted && ac.signal.reason instanceof RuntimeError ? ac.signal.reason : rawError;
      const cls = classifyFailure(error);
      const status =
        cls.category === "timeout"
          ? "timeout"
          : cls.category === "cancelled"
            ? "cancelled"
            : "failed";
      this.budget.releaseReservation(res);
      if (envRes) this.envelope!.settleReservation(envRes);
      this.registry.recordFailure(resource.id, cls);
      this.#emitTrace({
        spanId,
        ...(binding?.parentSpanId ? { parentSpanId: binding.parentSpanId } : {}),
        taskId: input.taskId,
        resourceId: resource.id,
        type: "consult",
        startedAt,
        endedAt: Date.now(),
        status,
        metadata: {
          failureCategory: cls.category,
          ...(cls.statusCode === undefined ? {} : { statusCode: cls.statusCode }),
        },
      });
      binding?.onReceipt?.({
        traceId: this.trace.traceId,
        spanId,
        ...(binding.parentSpanId ? { parentSpanId: binding.parentSpanId } : {}),
        taskId: input.taskId,
        resourceId: resource.id,
        status,
        failureCategory: cls.category,
        ...(cls.statusCode === undefined ? {} : { statusCode: cls.statusCode }),
      });
      throw error;
    } finally {
      clearTimeout(timer);
      input.signal?.removeEventListener("abort", onAbort);
      this.budget.release();
    }
  }

  spawn(input: {
    taskId: string;
    resourceId: string;
    objective: string;
    workspace: WorkspaceMode;
    tools?: string[];
    allowNetwork?: boolean;
    effort?: Effort;
    context?: SpawnContextSpec;
    limits?: { maxRequests?: number; maxTokens?: number; timeoutMs?: number };
    expectedControlVersion?: number;
  }): AgentView {
    if (this.#options.handoffSealChildren && this.#sealedTasks.has(input.taskId)) {
      throw new ControlConflictError(`Task '${input.taskId}' is sealed after handoff; spawning new children is blocked`);
    }
    if (input.expectedControlVersion !== undefined) {
      this.control.assertActiveController(input.taskId, input.expectedControlVersion);
    }
    const resource = this.#ensureAvailable(input.resourceId);
    this.executor.validateSpawn?.({
      resource,
      workspace: input.workspace,
      ...(input.tools ? { tools: input.tools } : {}),
      ...(input.allowNetwork === undefined ? {} : { allowNetwork: input.allowNetwork }),
      ...(input.context ? { context: input.context } : {}),
    });

    const resolvedContextText = this.#resolveContextText(input.context, resource);
    const maxTimeoutMs = this.budget.constraints.maxTimeoutMs ?? this.budget.constraints.defaultTimeoutMs;
    const rawTimeoutMs = Math.min(
      maxTimeoutMs,
      Math.max(5_000, input.limits?.timeoutMs ?? this.budget.constraints.defaultTimeoutMs),
    );
    const effectiveTimeoutMs = this.envelope ? this.envelope.capTimeoutMs(rawTimeoutMs) : rawTimeoutMs;

    const envInitial = this.envelope ? this.envelope.reserveModelRequest(resource, "agent") : undefined;
    let budgetRes;
    try {
      budgetRes = this.budget.startOperation("spawn");
    } catch (error) {
      if (envInitial) this.envelope!.releaseReservation(envInitial);
      throw error;
    }

    const agentId = `agent-${this.#nextAgentSeq++}`;
    const spanId = randomUUID();
    const startedAt = Date.now();
    const controller = new AbortController();
    const controlVersion = this.control.getState(input.taskId).controlVersion;
    const meter = new AgentMeter({
      resource,
      budget: this.budget,
      reservation: budgetRes,
      ...(this.envelope ? { envelope: this.envelope } : {}),
      ...(envInitial ? { initial: envInitial } : {}),
      perDispatch: true,
    });

    const view: AgentView = {
      agentId,
      taskId: input.taskId,
      resourceId: resource.id,
      objective: input.objective,
      workspace: input.workspace,
      status: "running",
      ...(input.effort ? { effort: input.effort } : {}),
      startedAt,
      summary: "",
      artifacts: [],
      evidence: [],
      unresolvedIssues: [],
      requestClaims: 0,
      unknownUsageRequests: 0,
      controlVersion,
    };

    if (this.peerMailbox) {
      this.peerMailbox.registerPeer(input.taskId, "root");
      this.peerMailbox.registerPeer(input.taskId, agentId);
    }

    const timer = setTimeout(() => {
      controller.abort(new TimeoutError(effectiveTimeoutMs));
    }, effectiveTimeoutMs);

    const record: InternalAgentRecord = {
      view,
      controller,
      meter,
      promise: Promise.resolve(view),
    };
    this.#agents.set(agentId, record);

    const run = async (): Promise<AgentView> => {
      try {
        const out = await this.executor.spawn({
          agentId,
          taskId: input.taskId,
          resource,
          objective: input.objective,
          workspace: input.workspace,
          ...(input.tools ? { tools: input.tools } : {}),
          ...(input.allowNetwork === undefined ? {} : { allowNetwork: input.allowNetwork }),
          ...(input.effort ? { effort: input.effort } : {}),
          ...(input.context ? { context: input.context } : {}),
          ...(resolvedContextText ? { resolvedContextText } : {}),
          limits: {
            ...(input.limits?.maxRequests === undefined ? {} : { maxRequests: input.limits.maxRequests }),
            ...(input.limits?.maxTokens === undefined ? {} : { maxTokens: input.limits.maxTokens }),
            timeoutMs: effectiveTimeoutMs,
          },
          signal: controller.signal,
          reserveNextRequest: () => meter.reserveNextRequest(),
          claimRequest: () => {
            meter.claimRequest();
            view.requestClaims = meter.claims;
          },
          onSession: (sid) => {
            view.sessionId = sid;
          },
          onUsage: (usage, source) => {
            meter.report(usage, source);
            view.unknownUsageRequests = meter.unknownUsageRequests;
            if (meter.usage) view.usage = meter.usage;
          },
          onPartialSummary: (text) => {
            view.partialSummary = text;
          },
          onPartialArtifacts: (arts, evs) => {
            view.artifacts = [...new Set([...view.artifacts, ...arts])];
            view.evidence = [...new Set([...view.evidence, ...evs])];
          },
          onMessageChannel: (channel) => {
            record.channel = channel;
          },
          ...(this.peerMailbox
            ? {
                peerContext: {
                  taskId: input.taskId,
                  peerId: agentId,
                  controlVersion,
                  mailbox: this.peerMailbox,
                },
              }
            : {}),
        });

        meter.complete(out.usage);
        const endedAt = Date.now();
        const finalUsage: UsageRecord = {
          ...(meter.usage ?? out.usage),
          durationMs: (meter.usage?.durationMs ?? out.usage.durationMs) ?? endedAt - startedAt,
        };
        view.status = "completed";
        view.endedAt = endedAt;
        view.summary = out.summary;
        view.sessionId = out.sessionId || view.sessionId;
        view.artifacts = [...new Set([...view.artifacts, ...out.artifacts])];
        view.evidence = [...new Set([...view.evidence, ...out.evidence])];
        view.unresolvedIssues = [...out.unresolvedIssues];
        view.usage = finalUsage;
        view.requestClaims = meter.claims;
        view.unknownUsageRequests = meter.unknownUsageRequests;
        this.registry.recordSuccess(resource.id, finalUsage.durationMs);
        this.#options.onChildUsage?.(resource.id, finalUsage);

        this.#emitTrace({
          spanId,
          taskId: input.taskId,
          resourceId: resource.id,
          agentId,
          type: "spawn_agent",
          startedAt,
          endedAt,
          status: "completed",
          usage: finalUsage,
          metadata: {
            ...meteredIO(finalUsage),
            workspace: input.workspace,
            requestClaims: view.requestClaims,
            unknownUsageRequests: view.unknownUsageRequests,
          },
        });
        this.#options.onEvaluation?.(
          createEvaluation({
            taskId: input.taskId,
            targetType: "agent",
            targetId: agentId,
            resourceId: resource.id,
            outcome: "pass",
            criterion: input.objective.slice(0, 120),
            evidenceRefs: view.evidence.length > 0 ? view.evidence : [`trace:${this.trace.traceId}:${spanId}`],
          }),
        );
      } catch (rawError) {
        const error =
          controller.signal.aborted && controller.signal.reason instanceof RuntimeError
            ? controller.signal.reason
            : rawError;
        const cls = classifyFailure(error);
        const endedAt = Date.now();
        view.endedAt = endedAt;
        view.status =
          cls.category === "timeout"
            ? "timeout"
            : cls.category === "cancelled"
              ? "cancelled"
              : "failed";
        view.error = error instanceof Error ? error.message : String(error);
        view.failureCategory = cls.category;
        view.requestClaims = meter.claims;
        view.unknownUsageRequests = meter.unknownUsageRequests;
        if (meter.usage) view.usage = meter.usage;
        this.registry.recordFailure(resource.id, cls);

        this.#emitTrace({
          spanId,
          taskId: input.taskId,
          resourceId: resource.id,
          agentId,
          type: "spawn_agent",
          startedAt,
          endedAt,
          status: view.status,
          ...(view.usage ? { usage: view.usage } : {}),
          metadata: {
            failureCategory: cls.category,
            workspace: input.workspace,
            requestClaims: view.requestClaims,
            unknownUsageRequests: view.unknownUsageRequests,
          },
        });
        this.#options.onEvaluation?.(
          createEvaluation({
            taskId: input.taskId,
            targetType: "agent",
            targetId: agentId,
            resourceId: resource.id,
            outcome: view.status === "timeout" ? "timeout" : view.status === "cancelled" ? "cancelled" : "fail",
            criterion: input.objective.slice(0, 120),
            failureCategory: cls.category,
            evidenceRefs: [`trace:${this.trace.traceId}:${spanId}`],
            notes: view.error.slice(0, 300),
          }),
        );
      } finally {
        clearTimeout(timer);
        meter.close();
      }
      return structuredClone(view);
    };

    record.promise = run();
    return structuredClone(view);
  }

  inspect(agentId: string): AgentView {
    const rec = this.#agents.get(agentId);
    if (!rec) throw new AgentNotFoundError(agentId);
    return structuredClone(rec.view);
  }

  async wait(agentIds: readonly string[], timeoutMs = 60_000): Promise<AgentView[]> {
    if (agentIds.length === 0) return [];
    const recs = agentIds.map((id) => {
      const rec = this.#agents.get(id);
      if (!rec) throw new AgentNotFoundError(id);
      return rec;
    });
    const waitMs = Math.max(100, timeoutMs);
    let timer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      Promise.allSettled(recs.map((r) => r.promise)),
      new Promise<void>((resolveWait) => {
        timer = setTimeout(resolveWait, waitMs);
      }),
    ]);
    if (timer) clearTimeout(timer);
    return recs.map((r) => structuredClone(r.view));
  }

  cancel(agentId: string, reason = "Cancelled by caller"): AgentView {
    const rec = this.#agents.get(agentId);
    if (!rec) throw new AgentNotFoundError(agentId);
    if (rec.view.status === "running" || rec.view.status === "queued") {
      rec.view.status = "cancelled";
      rec.view.finishedAt = Date.now();
      rec.controller.abort(new CancelledError(reason));
    }
    return structuredClone(rec.view);
  }

  cancelAll(reason = "Runtime shutting down"): void {
    for (const rec of this.#agents.values()) {
      if (rec.view.status === "running" || rec.view.status === "queued") {
        rec.controller.abort(new CancelledError(reason));
      }
    }
  }

  async sendMessage(agentId: string, message: string, mode: MessageDeliveryMode = "steer"): Promise<void> {
    const rec = this.#agents.get(agentId);
    if (!rec) throw new AgentNotFoundError(agentId);
    if (rec.view.status !== "running") {
      throw new RuntimeError("agent_not_running", `Agent '${agentId}' is not running (status=${rec.view.status})`);
    }
    if (!rec.channel) {
      throw new RuntimeError("message_channel_unavailable", `Agent '${agentId}' has no active message channel`);
    }
    await rec.channel.send(message, mode);
  }

  setNextEffort(effort: Effort, taskId = "default"): Effort {
    const currentId = this.control.getState(taskId).activeControllerId;
    const resource = currentId && this.registry.has(currentId) ? this.registry.get(currentId) : undefined;
    const resolved = resource
      ? clampEffort({ reasoning: true, ...(resource.supportedEfforts ? { thinkingLevelMap: Object.fromEntries(resource.supportedEfforts.map((l) => [l, l])) } : {}) }, effort, this.#options.clampFn)
      : effort;
    this.#options.onSetEffort?.(resolved);
    return resolved;
  }

  async handoff(request: HandoffRequest): Promise<HandoffResult> {
    const resource = this.#ensureAvailable(request.targetResourceId);
    if (this.#options.validateHandoffPolicy) {
      const verdict = this.#options.validateHandoffPolicy(request);
      if (!verdict.ok) {
        throw new PermissionError(`Handoff rejected by policy: ${verdict.reason}`);
      }
    }
    if (this.#options.postUpgradeLock) {
      const st = this.control.getState(request.taskId);
      if (st.activeControllerId && st.activeControllerId !== resource.id) {
        const policy = this.#options.validateHandoffPolicy?.(request);
        if (policy && !policy.ok) {
          throw new PermissionError(`Post-upgrade lock rejected handoff: ${policy.reason}`);
        }
      }
    }
    const startedAt = Date.now();
    const result = await this.control.transfer(request, this.budget.snapshot(), async (checkpoint) => {
      if (this.#options.onHandoff) await this.#options.onHandoff(checkpoint);
    });
    if (this.#options.handoffSealChildren) {
      this.#sealedTasks.add(request.taskId);
    }
    this.#emitTrace({
      spanId: randomUUID(),
      taskId: request.taskId,
      handoffId: result.handoffId,
      resourceId: resource.id,
      type: "handoff",
      startedAt,
      endedAt: Date.now(),
      status: "completed",
      metadata: {
        fromResourceId: result.fromResourceId,
        toResourceId: result.toResourceId,
        controlVersion: result.controlVersion,
        returnPolicy: result.returnPolicy,
        checkpointId: result.checkpointId,
      },
    });
    return result;
  }

  async triggerAutomaticReturn(request: HandoffReturnRequest): Promise<HandoffReturnOutcome> {
    const startedAt = Date.now();
    const outcome = await this.control.executeAutomaticReturn(
      request,
      this.budget.snapshot(),
      (pending) => {
        if (this.#options.isReturnResourceAuthorized && !this.#options.isReturnResourceAuthorized(pending.returnToResourceId)) {
          return { ok: false, reason: "permission_denied", detail: `Return resource '${pending.returnToResourceId}' is no longer authorized` };
        }
        if (!this.registry.has(pending.returnToResourceId)) {
          return { ok: false, reason: "permission_denied", detail: `Return resource '${pending.returnToResourceId}' is unavailable` };
        }
        if (this.envelope) {
          const check = this.envelope.canResourceProceed(pending.returnToResourceId, "root");
          if (!check.ok) {
            return {
              ok: false,
              reason: check.reason === "deadline_exceeded" ? "deadline_exceeded" : "budget_exceeded",
              detail: check.detail,
            };
          }
        }
        try {
          this.budget.assertRequestAvailable();
        } catch (error) {
          const reason: HandoffReturnBlockedReason =
            error instanceof TimeoutError ? "deadline_exceeded" : "budget_exceeded";
          return { ok: false, reason, detail: error instanceof Error ? error.message : String(error) };
        }
        return { ok: true };
      },
      async (pending, checkpoint) => {
        if (this.#options.onHandoffReturn) await this.#options.onHandoffReturn(pending, checkpoint);
      },
    );
    this.#emitTrace({
      spanId: randomUUID(),
      taskId: request.taskId,
      ...(outcome.returned ? { handoffId: outcome.returnHandoffId } : {}),
      ...(outcome.returned ? { resourceId: outcome.toResourceId } : {}),
      type: "handoff_return",
      startedAt,
      endedAt: Date.now(),
      status: outcome.returned ? "completed" : "blocked",
      metadata: outcome.returned
        ? {
            fromResourceId: outcome.fromResourceId,
            toResourceId: outcome.toResourceId,
            trigger: outcome.trigger,
            controlVersion: outcome.controlVersion,
          }
        : {
            reason: outcome.reason,
            detail: outcome.detail,
            controlVersion: outcome.controlVersion,
          },
    });
    return outcome;
  }

  registerArtifact(ref: ArtifactRef): void {
    void ref;
  }

  resetBudgetCheck(): { unknownTokens: number; nonCachedSettled: number } {
    const snap = this.budget.snapshot();
    return {
      unknownTokens: snap.unknownNonCachedTokenSettlements,
      nonCachedSettled: snap.nonCachedTokensSettled,
    };
  }
}

export function formatBudgetErrorHint(err: unknown): string {
  if (err instanceof BudgetExceededError) return err.message;
  return err instanceof Error ? err.message : String(err);
}

export { nonCachedTokens };
