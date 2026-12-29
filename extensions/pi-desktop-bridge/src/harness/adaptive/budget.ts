import { randomUUID } from "node:crypto";
import { BudgetExceededError, ConcurrencyLimitError, TimeoutError } from "./errors.ts";
import type { TaskControlState } from "./handoff.ts";
import type { ComputeResource } from "./resources.ts";
import type { TraceEvent } from "./telemetry.ts";
import type { TokenBudgetBasis, TurnUsageSource } from "./types.ts";
import {
  hasMeteredTokens,
  mergeUsage,
  nonCachedTokens,
  terminalCompletionsUsage,
  terminalResponsesUsage,
  type UsageRecord,
} from "./usage.ts";

export interface RuntimeConstraints {
  maxConcurrency: number;
  maxRequests: number;
  maxAgents: number;
  maxRecursion: number;
  maxTokens?: number;
  tokenBudgetBasis?: TokenBudgetBasis;
  maxCostUsd?: number;
  defaultTimeoutMs: number;
  maxTimeoutMs?: number;
}

export type BudgetGuaranteeLevel = "exact" | "reserved_upper_bound" | "settled_only" | "unbounded";

export interface BudgetReservationRequest {
  requests?: number;
  tokens?: number;
  costUsd?: number;
}

export interface BudgetReservation {
  readonly id: string;
  readonly requests: number;
  readonly tokens: number;
  readonly costUsd: number;
  settled: boolean;
}

export interface BudgetSnapshot {
  active: number;
  requestsUsed: number;
  agentsSpawned: number;
  tokensSettled: number;
  nonCachedTokensSettled: number;
  tokenBudgetBasis: TokenBudgetBasis;
  costSettled: number;
  reservedRequests: number;
  reservedTokens: number;
  reservedCostUsd: number;
  outstandingReservations: number;
  unknownTokenSettlements: number;
  unknownNonCachedTokenSettlements: number;
  unknownCostSettlements: number;
  maxConcurrency: number;
  maxRequests: number;
  maxAgents: number;
  defaultTimeoutMs: number;
  maxTimeoutMs: number;
  maxTokens?: number;
  maxCostUsd?: number;
  availableConcurrency: number;
  availableRequests: number;
  availableAgents: number;
  availableTokens?: number;
  availableCostUsd?: number;
  guarantees: {
    concurrency: BudgetGuaranteeLevel;
    requests: BudgetGuaranteeLevel;
    agents: BudgetGuaranteeLevel;
    tokens: BudgetGuaranteeLevel;
    costUsd: BudgetGuaranteeLevel;
  };
}

export class RuntimeBudget {
  readonly constraints: RuntimeConstraints;
  readonly #tokenBasis: TokenBudgetBasis;
  #active = 0;
  #requestsUsed = 0;
  #agentsSpawned = 0;
  #tokensSettled = 0;
  #nonCachedTokensSettled = 0;
  #costSettled = 0;
  #unknownTokenSettlements = 0;
  #unknownNonCachedTokenSettlements = 0;
  #unknownCostSettlements = 0;
  readonly #reservations = new Map<string, BudgetReservation>();

  constructor(constraints: RuntimeConstraints) {
    for (const key of ["maxConcurrency", "maxRequests", "maxAgents", "defaultTimeoutMs"] as const) {
      const value = constraints[key];
      if (!Number.isInteger(value) || value <= 0) throw new Error(`Invalid runtime constraint ${key}: ${value}`);
    }
    if (!Number.isInteger(constraints.maxRecursion) || constraints.maxRecursion < 0) {
      throw new Error(`Invalid runtime constraint maxRecursion: ${constraints.maxRecursion}`);
    }
    if (constraints.maxTokens !== undefined && constraints.maxTokens <= 0) throw new Error("maxTokens must be positive");
    if (constraints.maxCostUsd !== undefined && constraints.maxCostUsd <= 0) throw new Error("maxCostUsd must be positive");
    if (
      constraints.maxTimeoutMs !== undefined &&
      (!Number.isInteger(constraints.maxTimeoutMs) || constraints.maxTimeoutMs < constraints.defaultTimeoutMs)
    ) {
      throw new Error(`Invalid runtime constraint maxTimeoutMs: ${constraints.maxTimeoutMs}`);
    }
    this.constraints = { ...constraints };
    this.#tokenBasis = constraints.tokenBudgetBasis ?? "non_cached";
  }

  get active(): number {
    return this.#active;
  }

  get requestsUsed(): number {
    return this.#requestsUsed;
  }

  get agentsSpawned(): number {
    return this.#agentsSpawned;
  }

  get tokensSettled(): number {
    return this.#tokensSettled;
  }

  get nonCachedTokensSettled(): number {
    return this.#nonCachedTokensSettled;
  }

  get costSettled(): number {
    return this.#costSettled;
  }

  #effectiveTokensSettled(): number {
    return this.#tokenBasis === "non_cached" ? this.#nonCachedTokensSettled : this.#tokensSettled;
  }

  #effectiveUnknownTokens(): number {
    return this.#tokenBasis === "non_cached" ? this.#unknownNonCachedTokenSettlements : this.#unknownTokenSettlements;
  }

  get reservedRequests(): number {
    let total = 0;
    for (const r of this.#reservations.values()) total += r.requests;
    return total;
  }

  get reservedTokens(): number {
    let total = 0;
    for (const r of this.#reservations.values()) total += r.tokens;
    return total;
  }

  get reservedCostUsd(): number {
    let total = 0;
    for (const r of this.#reservations.values()) total += r.costUsd;
    return total;
  }

  reserve(request: BudgetReservationRequest): BudgetReservation {
    const requests = request.requests ?? 0;
    const tokens = request.tokens ?? 0;
    const costUsd = request.costUsd ?? 0;
    if (requests < 0 || !Number.isInteger(requests)) throw new Error(`Invalid request reservation: ${requests}`);
    if (tokens < 0 || !Number.isFinite(tokens)) throw new Error(`Invalid token reservation: ${tokens}`);
    if (costUsd < 0 || !Number.isFinite(costUsd)) throw new Error(`Invalid cost reservation: ${costUsd}`);

    if (this.#requestsUsed + this.reservedRequests + requests > this.constraints.maxRequests) {
      throw new BudgetExceededError("maxRequests");
    }
    if (this.constraints.maxTokens !== undefined) {
      if (this.#effectiveUnknownTokens() > 0) throw new BudgetExceededError("maxTokens");
      if (tokens > 0 && this.#effectiveTokensSettled() + this.reservedTokens + tokens > this.constraints.maxTokens) {
        throw new BudgetExceededError("maxTokens");
      }
      if (this.#effectiveTokensSettled() + this.reservedTokens >= this.constraints.maxTokens) {
        throw new BudgetExceededError("maxTokens");
      }
    }
    if (this.constraints.maxCostUsd !== undefined) {
      if (this.#unknownCostSettlements > 0) throw new BudgetExceededError("maxCostUsd");
      if (costUsd > 0 && this.#costSettled + this.reservedCostUsd + costUsd > this.constraints.maxCostUsd) {
        throw new BudgetExceededError("maxCostUsd");
      }
      if (this.#costSettled + this.reservedCostUsd >= this.constraints.maxCostUsd) {
        throw new BudgetExceededError("maxCostUsd");
      }
    }

    const reservation: BudgetReservation = { id: randomUUID(), requests, tokens, costUsd, settled: false };
    this.#reservations.set(reservation.id, reservation);
    return reservation;
  }

  settleReservation(reservation: BudgetReservation | undefined, usage: UsageRecord | undefined): void {
    if (reservation?.settled) return;
    this.releaseReservation(reservation);
    this.settle(usage);
  }

  releaseReservation(reservation: BudgetReservation | undefined): void {
    if (reservation && !reservation.settled) {
      reservation.settled = true;
      this.#reservations.delete(reservation.id);
    }
  }

  startOperation(kind: "consult" | "spawn", reserveHint?: { tokens?: number; costUsd?: number }): BudgetReservation {
    if (this.#active >= this.constraints.maxConcurrency) {
      throw new ConcurrencyLimitError(this.constraints.maxConcurrency);
    }
    if (kind === "spawn" && this.#agentsSpawned >= this.constraints.maxAgents) {
      throw new BudgetExceededError("maxAgents");
    }
    this.assertRequestAvailable();
    const reservation = this.reserve({
      requests: 0,
      ...(reserveHint?.tokens === undefined ? {} : { tokens: reserveHint.tokens }),
      ...(reserveHint?.costUsd === undefined ? {} : { costUsd: reserveHint.costUsd }),
    });
    this.#active += 1;
    if (kind === "spawn") this.#agentsSpawned += 1;
    else this.#requestsUsed += 1;
    return reservation;
  }

  recordTurnUsageOnReservation(reservation: BudgetReservation, usage: UsageRecord): void {
    const active = this.#reservations.get(reservation.id);
    if (!active || active.settled) return;
    const tokens = this.#tokenBasis === "non_cached" ? nonCachedTokens(usage) : usage.totalTokens;
    this.#reservations.set(reservation.id, {
      ...active,
      tokens: Math.max(0, active.tokens - (tokens ?? 0)),
      costUsd: Math.max(0, active.costUsd - (usage.costUsd ?? 0)),
    });
    this.settle(usage);
  }

  reserveNextRequest(reservation: BudgetReservation): void {
    const active = this.#reservations.get(reservation.id);
    if (!active || active.requests !== 0) throw new Error("Expected a live agent without a pending request");
    this.assertRequestAvailable(reservation);
    this.#reservations.set(active.id, { ...active, requests: 1 });
  }

  chargeRequest(reservation?: BudgetReservation): void {
    this.assertRequestAvailable(reservation);
    const active = reservation && this.#reservations.get(reservation.id);
    if (active?.requests) this.#reservations.set(active.id, { ...active, requests: active.requests - 1 });
    this.#requestsUsed += 1;
  }

  assertRequestAvailable(reservation?: BudgetReservation): void {
    const own = reservation && this.#reservations.get(reservation.id);
    if (this.#requestsUsed + this.reservedRequests - (own?.requests ?? 0) >= this.constraints.maxRequests) {
      throw new BudgetExceededError("maxRequests");
    }
    if (
      this.constraints.maxTokens !== undefined &&
      (this.#effectiveUnknownTokens() > 0 ||
        this.#effectiveTokensSettled() + this.reservedTokens - (own?.tokens ?? 0) >= this.constraints.maxTokens)
    ) {
      throw new BudgetExceededError("maxTokens");
    }
    if (
      this.constraints.maxCostUsd !== undefined &&
      (this.#unknownCostSettlements > 0 ||
        this.#costSettled + this.reservedCostUsd - (own?.costUsd ?? 0) >= this.constraints.maxCostUsd)
    ) {
      throw new BudgetExceededError("maxCostUsd");
    }
  }

  settle(usage: UsageRecord | undefined): void {
    if (!usage) return;
    if (usage.totalTokens === undefined) this.#unknownTokenSettlements += 1;
    else this.#tokensSettled += usage.totalTokens;
    const nc = nonCachedTokens(usage);
    if (nc === undefined) this.#unknownNonCachedTokenSettlements += 1;
    else this.#nonCachedTokensSettled += nc;
    if (usage.costUsd === undefined) this.#unknownCostSettlements += 1;
    else this.#costSettled += usage.costUsd;
  }

  abortStart(kind: "consult" | "spawn", reservation?: BudgetReservation): void {
    this.releaseReservation(reservation);
    this.#active -= 1;
    if (this.#active < 0) throw new Error("Runtime slot accounting underflow");
    if (kind === "spawn") this.#agentsSpawned -= 1;
    else this.#requestsUsed -= 1;
  }

  release(): void {
    this.#active -= 1;
    if (this.#active < 0) throw new Error("Runtime slot accounting underflow");
  }

  snapshot(): BudgetSnapshot {
    const reservedRequests = this.reservedRequests;
    const reservedTokens = this.reservedTokens;
    const reservedCostUsd = this.reservedCostUsd;
    const maxTimeoutMs = this.constraints.maxTimeoutMs ?? this.constraints.defaultTimeoutMs;
    return {
      active: this.#active,
      requestsUsed: this.#requestsUsed,
      agentsSpawned: this.#agentsSpawned,
      tokensSettled: this.#tokensSettled,
      nonCachedTokensSettled: this.#nonCachedTokensSettled,
      tokenBudgetBasis: this.#tokenBasis,
      costSettled: this.#costSettled,
      reservedRequests,
      reservedTokens,
      reservedCostUsd,
      outstandingReservations: this.#reservations.size,
      unknownTokenSettlements: this.#unknownTokenSettlements,
      unknownNonCachedTokenSettlements: this.#unknownNonCachedTokenSettlements,
      unknownCostSettlements: this.#unknownCostSettlements,
      maxConcurrency: this.constraints.maxConcurrency,
      maxRequests: this.constraints.maxRequests,
      maxAgents: this.constraints.maxAgents,
      defaultTimeoutMs: this.constraints.defaultTimeoutMs,
      maxTimeoutMs,
      ...(this.constraints.maxTokens === undefined
        ? {}
        : {
            maxTokens: this.constraints.maxTokens,
            availableTokens: Math.max(0, this.constraints.maxTokens - this.#effectiveTokensSettled() - reservedTokens),
          }),
      ...(this.constraints.maxCostUsd === undefined
        ? {}
        : {
            maxCostUsd: this.constraints.maxCostUsd,
            availableCostUsd: Math.max(0, this.constraints.maxCostUsd - this.#costSettled - reservedCostUsd),
          }),
      availableConcurrency: Math.max(0, this.constraints.maxConcurrency - this.#active),
      availableRequests: Math.max(0, this.constraints.maxRequests - this.#requestsUsed - reservedRequests),
      availableAgents: Math.max(0, this.constraints.maxAgents - this.#agentsSpawned),
      guarantees: {
        concurrency: "exact",
        requests: "exact",
        agents: "exact",
        tokens:
          this.constraints.maxTokens === undefined
            ? "unbounded"
            : reservedTokens > 0
              ? "reserved_upper_bound"
              : "settled_only",
        costUsd:
          this.constraints.maxCostUsd === undefined
            ? "unbounded"
            : reservedCostUsd > 0
              ? "reserved_upper_bound"
              : "settled_only",
      },
    };
  }
}

export interface ResourceLimit {
  maxRequests?: number;
  maxTotalTokens?: number;
  maxNonCachedTokens?: number;
  maxCostUsd?: number;
}

export interface TaskEnvelopeLimits {
  maxRequests?: number;
  maxAgents?: number;
  maxConcurrency?: number;
  maxTotalTokens?: number;
  maxNonCachedTokens?: number;
  maxCostUsd?: number;
  resourceLimits?: Record<string, ResourceLimit>;
}

export interface TaskEnvelope {
  taskId: string;
  startedAt: number;
  deadlineAt?: number;
  limits: TaskEnvelopeLimits;
}

export interface ResourceEnvelopeUsage {
  requests: number;
  totalTokens: number;
  nonCachedTokens: number;
  costUsd: number;
  unknownTokenEvents: number;
  unknownCostEvents: number;
}

export interface EnvelopeReservation {
  readonly id: number;
  readonly resourceId?: string;
  readonly role: "root" | "child" | "agent";
  reservedTotalTokens: number;
  reservedNonCachedTokens: number;
  reservedCostUsd: number;
  settled: boolean;
}

export interface EnvelopeReservationEstimate {
  totalTokens?: number;
  nonCachedTokens?: number;
  costUsd?: number;
}

export interface TaskEnvelopeSnapshot {
  taskId: string;
  startedAt: number;
  deadlineAt?: number;
  remainingMs?: number;
  requests: number;
  rootRequests: number;
  childRequests: number;
  agentsSpawned: number;
  totalTokens: number;
  nonCachedTokens: number;
  costUsd: number;
  reservedRequests: number;
  reservedTotalTokens: number;
  reservedNonCachedTokens: number;
  reservedCostUsd: number;
  unknownTokenEvents: number;
  unknownCostEvents: number;
  byResource: Record<string, ResourceEnvelopeUsage>;
  limits: TaskEnvelopeLimits;
}

/**
 * Global non-resettable budget & deadline envelope covering root turns, child agents,
 * consults, retries, and handoffs.
 */
export class TaskEnvelopeTracker {
  readonly envelope: TaskEnvelope;
  readonly #now: () => number;
  #requests = 0;
  #rootRequests = 0;
  #childRequests = 0;
  #agentsSpawned = 0;
  #totalTokens = 0;
  #nonCachedTokens = 0;
  #costUsd = 0;
  #unknownTokenEvents = 0;
  #unknownCostEvents = 0;
  #reservedRequests = 0;
  #reservedAgents = 0;
  #reservedTotalTokens = 0;
  #reservedNonCachedTokens = 0;
  #reservedCostUsd = 0;
  #nextReservationId = 1;
  readonly #byResource = new Map<string, ResourceEnvelopeUsage>();
  readonly #reservedByResource = new Map<
    string,
    { requests: number; totalTokens: number; nonCachedTokens: number; costUsd: number }
  >();

  constructor(envelope: TaskEnvelope, now: () => number = Date.now) {
    this.envelope = {
      taskId: envelope.taskId,
      startedAt: envelope.startedAt,
      ...(envelope.deadlineAt === undefined ? {} : { deadlineAt: envelope.deadlineAt }),
      limits: {
        ...envelope.limits,
        ...(envelope.limits.resourceLimits ? { resourceLimits: structuredClone(envelope.limits.resourceLimits) } : {}),
      },
    };
    this.#now = now;
  }

  static classifyLimitError(
    error: unknown,
    resourceId?: string,
  ): "global_deadline" | "global_budget" | "resource_budget" | "other" {
    if (error instanceof TimeoutError) return "global_deadline";
    if (error instanceof BudgetExceededError) {
      if (resourceId && error.message.includes(`envelope.resource.${resourceId}.`)) return "resource_budget";
      if (error.message.includes("envelope.resource.")) return "resource_budget";
      return "global_budget";
    }
    return "other";
  }

  remainingMs(now = this.#now()): number | undefined {
    if (this.envelope.deadlineAt === undefined) return undefined;
    return Math.max(0, this.envelope.deadlineAt - now);
  }

  capTimeoutMs(requestedMs: number, now = this.#now()): number {
    const rem = this.remainingMs(now);
    if (rem === undefined) return requestedMs;
    if (rem <= 0) throw new TimeoutError(Math.max(1, now - this.envelope.startedAt));
    return Math.min(requestedMs, rem);
  }

  assertWithinLimits(
    resourceId?: string,
    kind: "root" | "child" | "agent" = "child",
    now = this.#now(),
    additional?: EnvelopeReservationEstimate,
  ): void {
    const lim = this.envelope.limits;
    if (this.envelope.deadlineAt !== undefined && now >= this.envelope.deadlineAt) {
      throw new TimeoutError(Math.max(1, now - this.envelope.startedAt));
    }
    const addTotal = Math.max(0, additional?.totalTokens ?? 0);
    const addNonCached = Math.max(0, additional?.nonCachedTokens ?? 0);
    const addCost = Math.max(0, additional?.costUsd ?? 0);
    const effRequests = this.#requests + this.#reservedRequests;
    const effAgents = this.#agentsSpawned + this.#reservedAgents;
    const effTotalTokens = this.#totalTokens + this.#reservedTotalTokens;
    const effNonCachedTokens = this.#nonCachedTokens + this.#reservedNonCachedTokens;
    const effCostUsd = this.#costUsd + this.#reservedCostUsd;

    if (lim.maxRequests !== undefined && effRequests >= lim.maxRequests) {
      throw new BudgetExceededError("envelope.maxRequests");
    }
    if (kind === "agent" && lim.maxAgents !== undefined && effAgents >= lim.maxAgents) {
      throw new BudgetExceededError("envelope.maxAgents");
    }
    if (
      lim.maxTotalTokens !== undefined &&
      (this.#unknownTokenEvents > 0 || effTotalTokens >= lim.maxTotalTokens || (addTotal > 0 && effTotalTokens + addTotal > lim.maxTotalTokens))
    ) {
      throw new BudgetExceededError("envelope.maxTotalTokens");
    }
    if (
      lim.maxNonCachedTokens !== undefined &&
      (this.#unknownTokenEvents > 0 ||
        effNonCachedTokens >= lim.maxNonCachedTokens ||
        (addNonCached > 0 && effNonCachedTokens + addNonCached > lim.maxNonCachedTokens))
    ) {
      throw new BudgetExceededError("envelope.maxNonCachedTokens");
    }
    if (
      lim.maxCostUsd !== undefined &&
      (this.#unknownCostEvents > 0 || effCostUsd >= lim.maxCostUsd || (addCost > 0 && effCostUsd + addCost > lim.maxCostUsd))
    ) {
      throw new BudgetExceededError("envelope.maxCostUsd");
    }

    if (resourceId && lim.resourceLimits?.[resourceId]) {
      const rLim = lim.resourceLimits[resourceId]!;
      const rUsage = this.#byResource.get(resourceId);
      const rRes = this.#reservedByResource.get(resourceId);
      const rEffReq = (rUsage?.requests ?? 0) + (rRes?.requests ?? 0);
      const rEffTot = (rUsage?.totalTokens ?? 0) + (rRes?.totalTokens ?? 0);
      const rEffNc = (rUsage?.nonCachedTokens ?? 0) + (rRes?.nonCachedTokens ?? 0);
      const rEffCost = (rUsage?.costUsd ?? 0) + (rRes?.costUsd ?? 0);
      const rUnkTok = rUsage?.unknownTokenEvents ?? 0;
      const rUnkCost = rUsage?.unknownCostEvents ?? 0;

      if (rLim.maxRequests !== undefined && rEffReq >= rLim.maxRequests) {
        throw new BudgetExceededError(`envelope.resource.${resourceId}.maxRequests`);
      }
      if (
        rLim.maxTotalTokens !== undefined &&
        (rUnkTok > 0 || rEffTot >= rLim.maxTotalTokens || (addTotal > 0 && rEffTot + addTotal > rLim.maxTotalTokens))
      ) {
        throw new BudgetExceededError(`envelope.resource.${resourceId}.maxTotalTokens`);
      }
      if (
        rLim.maxNonCachedTokens !== undefined &&
        (rUnkTok > 0 || rEffNc >= rLim.maxNonCachedTokens || (addNonCached > 0 && rEffNc + addNonCached > rLim.maxNonCachedTokens))
      ) {
        throw new BudgetExceededError(`envelope.resource.${resourceId}.maxNonCachedTokens`);
      }
      if (
        rLim.maxCostUsd !== undefined &&
        (rUnkCost > 0 || rEffCost >= rLim.maxCostUsd || (addCost > 0 && rEffCost + addCost > rLim.maxCostUsd))
      ) {
        throw new BudgetExceededError(`envelope.resource.${resourceId}.maxCostUsd`);
      }
    }
  }

  reserveModelRequest(resource: ComputeResource, role: "root" | "agent" | "child"): EnvelopeReservation {
    const { contextWindow, maxOutputTokens } = resource.capabilities;
    const limits = this.envelope.limits;
    const local = limits.resourceLimits?.[resource.id];
    const bound = contextWindow + (maxOutputTokens ?? contextWindow);
    if (!Number.isSafeInteger(bound) || bound <= 0) throw new BudgetExceededError("invalid token bound");
    let costUsd = 0;
    if (limits.maxCostUsd !== undefined || local?.maxCostUsd !== undefined) {
      const c = resource.cost;
      const rates = [c?.inputPer1MUsd, c?.cacheReadPer1MUsd, c?.cacheWritePer1MUsd, c?.outputPer1MUsd];
      if (
        !c ||
        c.estimated ||
        c.simulated ||
        c.basis !== "usd_per_1m_tokens" ||
        rates.some((r) => r === undefined || !Number.isFinite(r) || r < 0)
      ) {
        throw new BudgetExceededError("unknown request cost bound");
      }
      costUsd = (bound * Math.max(...(rates as number[]))) / 1_000_000;
    }
    return this.reserveRequest(resource.id, role, { totalTokens: bound, nonCachedTokens: bound, costUsd });
  }

  reserveRequest(
    resourceId: string | undefined,
    role: "root" | "child" | "agent",
    estimates?: EnvelopeReservationEstimate,
    now = this.#now(),
  ): EnvelopeReservation {
    if (this.envelope.limits.maxConcurrency !== undefined && this.#reservedRequests >= this.envelope.limits.maxConcurrency) {
      throw new BudgetExceededError("envelope.maxConcurrency");
    }
    const reservedTotalTokens = Math.max(0, estimates?.totalTokens ?? 0);
    const reservedNonCachedTokens = Math.max(0, estimates?.nonCachedTokens ?? 0);
    const reservedCostUsd = Math.max(0, estimates?.costUsd ?? 0);
    this.assertWithinLimits(resourceId, role, now, {
      totalTokens: reservedTotalTokens,
      nonCachedTokens: reservedNonCachedTokens,
      costUsd: reservedCostUsd,
    });
    this.#reservedRequests += 1;
    if (role === "agent") this.#reservedAgents += 1;
    this.#reservedTotalTokens += reservedTotalTokens;
    this.#reservedNonCachedTokens += reservedNonCachedTokens;
    this.#reservedCostUsd += reservedCostUsd;
    if (resourceId) {
      const rRes = this.#ensureReservedResource(resourceId);
      rRes.requests += 1;
      rRes.totalTokens += reservedTotalTokens;
      rRes.nonCachedTokens += reservedNonCachedTokens;
      rRes.costUsd += reservedCostUsd;
    }
    return {
      id: this.#nextReservationId++,
      ...(resourceId === undefined ? {} : { resourceId }),
      role,
      reservedTotalTokens,
      reservedNonCachedTokens,
      reservedCostUsd,
      settled: false,
    };
  }

  activateAgent(reservation: EnvelopeReservation): EnvelopeReservation {
    if (reservation.role !== "agent" || reservation.settled) throw new Error("Expected an active agent reservation");
    this.#reservedAgents -= 1;
    this.#agentsSpawned += 1;
    reservation.settled = true;
    return { ...reservation, role: "child", settled: false };
  }

  recordTurnUsageOnReservation(reservation: EnvelopeReservation, usage?: UsageRecord): void {
    if (!usage || reservation.settled) return;
    const total = usage.totalTokens ?? 0;
    const nc = nonCachedTokens(usage) ?? 0;
    const cost = usage.costUsd ?? 0;
    const decTotal = Math.min(reservation.reservedTotalTokens, Math.max(0, total));
    const decNc = Math.min(reservation.reservedNonCachedTokens, Math.max(0, nc));
    const decCost = Math.min(reservation.reservedCostUsd, Math.max(0, cost));
    reservation.reservedTotalTokens -= decTotal;
    reservation.reservedNonCachedTokens -= decNc;
    reservation.reservedCostUsd -= decCost;
    this.#reservedTotalTokens = Math.max(0, this.#reservedTotalTokens - decTotal);
    this.#reservedNonCachedTokens = Math.max(0, this.#reservedNonCachedTokens - decNc);
    this.#reservedCostUsd = Math.max(0, this.#reservedCostUsd - decCost);
    if (reservation.resourceId) {
      const rRes = this.#reservedByResource.get(reservation.resourceId);
      if (rRes) {
        rRes.totalTokens = Math.max(0, rRes.totalTokens - decTotal);
        rRes.nonCachedTokens = Math.max(0, rRes.nonCachedTokens - decNc);
        rRes.costUsd = Math.max(0, rRes.costUsd - decCost);
      }
    }
    this.recordUsage(reservation.resourceId, usage);
  }

  settleReservation(reservation: EnvelopeReservation, usage?: UsageRecord): void {
    if (reservation.settled) return;
    this.#releaseReservationCounters(reservation);
    reservation.settled = true;
    this.recordRequest(reservation.resourceId, reservation.role);
    this.recordUsage(reservation.resourceId, usage);
  }

  releaseReservation(reservation: EnvelopeReservation): void {
    if (reservation.settled) return;
    this.#releaseReservationCounters(reservation);
    reservation.settled = true;
  }

  canResourceProceed(
    resourceId?: string,
    kind: "root" | "child" | "agent" = "root",
    now = this.#now(),
  ): { ok: true } | { ok: false; reason: "deadline_exceeded" | "budget_exceeded"; detail: string; scope: "global" | "resource" } {
    try {
      this.assertWithinLimits(resourceId, kind, now);
      return { ok: true };
    } catch (error) {
      if (error instanceof TimeoutError) {
        return { ok: false, reason: "deadline_exceeded", detail: error.message, scope: "global" };
      }
      if (error instanceof BudgetExceededError) {
        const isResourceScoped = error.message.includes("envelope.resource.");
        return { ok: false, reason: "budget_exceeded", detail: error.message, scope: isResourceScoped ? "resource" : "global" };
      }
      throw error;
    }
  }

  recordRequest(resourceId: string | undefined, role: "root" | "child" | "agent"): void {
    this.#requests += 1;
    if (role === "root") this.#rootRequests += 1;
    else this.#childRequests += 1;
    if (role === "agent") this.#agentsSpawned += 1;
    if (resourceId) {
      this.#ensureResource(resourceId).requests += 1;
    }
  }

  recordUsage(resourceId: string | undefined, usage?: UsageRecord): void {
    if (!usage) return;
    const nc = nonCachedTokens(usage);
    const hasTot = usage.totalTokens !== undefined;
    const hasCost = usage.costUsd !== undefined;
    if (!hasTot || nc === undefined) this.#unknownTokenEvents += 1;
    if (hasTot) this.#totalTokens += usage.totalTokens!;
    if (nc !== undefined) this.#nonCachedTokens += nc;
    if (!hasCost) this.#unknownCostEvents += 1;
    else this.#costUsd += usage.costUsd!;

    if (resourceId) {
      const r = this.#ensureResource(resourceId);
      if (!hasTot || nc === undefined) r.unknownTokenEvents += 1;
      if (hasTot) r.totalTokens += usage.totalTokens!;
      if (nc !== undefined) r.nonCachedTokens += nc;
      if (!hasCost) r.unknownCostEvents += 1;
      else r.costUsd += usage.costUsd!;
    }
  }

  snapshot(now = this.#now()): TaskEnvelopeSnapshot {
    const byResource: Record<string, ResourceEnvelopeUsage> = {};
    for (const [k, v] of this.#byResource.entries()) byResource[k] = { ...v };
    const remainingMs = this.remainingMs(now);
    return {
      taskId: this.envelope.taskId,
      startedAt: this.envelope.startedAt,
      ...(this.envelope.deadlineAt === undefined ? {} : { deadlineAt: this.envelope.deadlineAt }),
      ...(remainingMs === undefined ? {} : { remainingMs }),
      requests: this.#requests,
      rootRequests: this.#rootRequests,
      childRequests: this.#childRequests,
      agentsSpawned: this.#agentsSpawned,
      totalTokens: this.#totalTokens,
      nonCachedTokens: this.#nonCachedTokens,
      costUsd: this.#costUsd,
      reservedRequests: this.#reservedRequests,
      reservedTotalTokens: this.#reservedTotalTokens,
      reservedNonCachedTokens: this.#reservedNonCachedTokens,
      reservedCostUsd: this.#reservedCostUsd,
      unknownTokenEvents: this.#unknownTokenEvents,
      unknownCostEvents: this.#unknownCostEvents,
      byResource,
      limits: structuredClone(this.envelope.limits),
    };
  }

  #releaseReservationCounters(reservation: EnvelopeReservation): void {
    this.#reservedRequests = Math.max(0, this.#reservedRequests - 1);
    if (reservation.role === "agent") this.#reservedAgents = Math.max(0, this.#reservedAgents - 1);
    this.#reservedTotalTokens = Math.max(0, this.#reservedTotalTokens - reservation.reservedTotalTokens);
    this.#reservedNonCachedTokens = Math.max(0, this.#reservedNonCachedTokens - reservation.reservedNonCachedTokens);
    this.#reservedCostUsd = Math.max(0, this.#reservedCostUsd - reservation.reservedCostUsd);
    if (reservation.resourceId) {
      const rRes = this.#reservedByResource.get(reservation.resourceId);
      if (rRes) {
        rRes.requests = Math.max(0, rRes.requests - 1);
        rRes.totalTokens = Math.max(0, rRes.totalTokens - reservation.reservedTotalTokens);
        rRes.nonCachedTokens = Math.max(0, rRes.nonCachedTokens - reservation.reservedNonCachedTokens);
        rRes.costUsd = Math.max(0, rRes.costUsd - reservation.reservedCostUsd);
      }
    }
  }

  #ensureResource(resourceId: string): ResourceEnvelopeUsage {
    let entry = this.#byResource.get(resourceId);
    if (!entry) {
      entry = { requests: 0, totalTokens: 0, nonCachedTokens: 0, costUsd: 0, unknownTokenEvents: 0, unknownCostEvents: 0 };
      this.#byResource.set(resourceId, entry);
    }
    return entry;
  }

  #ensureReservedResource(resourceId: string) {
    let entry = this.#reservedByResource.get(resourceId);
    if (!entry) {
      entry = { requests: 0, totalTokens: 0, nonCachedTokens: 0, costUsd: 0 };
      this.#reservedByResource.set(resourceId, entry);
    }
    return entry;
  }
}

function hasCounters(turn: UsageRecord): boolean {
  return (
    turn.totalTokens !== undefined ||
    turn.inputTokens !== undefined ||
    turn.outputTokens !== undefined ||
    turn.costUsd !== undefined ||
    turn.cacheReadTokens !== undefined ||
    turn.cacheWriteTokens !== undefined
  );
}

/** Never manufacture an I+O pair from two half-reported turns. */
function mergeTurn(prior: UsageRecord | undefined, turn: UsageRecord): UsageRecord | undefined {
  if (!hasCounters(turn)) return prior;
  const merged = mergeUsage(prior, turn);
  if (!prior) return merged;
  const total = prior.totalTokens ?? turn.totalTokens;
  if (total !== undefined) merged.totalTokens ??= total;
  const metered = [prior, turn].filter((u) => nonCachedTokens(u) !== undefined);
  if (metered.length === 1) {
    merged.inputTokens = metered[0]!.inputTokens;
    merged.outputTokens = metered[0]!.outputTokens;
  }
  for (const key of ["cacheReadTokens", "cacheWriteTokens"] as const) {
    const values = metered.flatMap((u) => (u[key] === undefined ? [] : [u[key]!]));
    if (values.length) merged[key] = values.reduce((sum, value) => sum + value, 0);
  }
  return merged;
}

export class AgentMeter {
  readonly #options: {
    resource: ComputeResource;
    budget: RuntimeBudget;
    reservation: BudgetReservation;
    envelope?: TaskEnvelopeTracker;
    initial?: EnvelopeReservation;
    perDispatch: boolean;
  };
  #slot?: EnvelopeReservation;
  #phase: "initial" | "reserved" | "pending" | "reported" | "closed" = "initial";
  #usage?: UsageRecord;
  #claims = 0;
  #unknown = 0;

  constructor(options: {
    resource: ComputeResource;
    budget: RuntimeBudget;
    reservation: BudgetReservation;
    envelope?: TaskEnvelopeTracker;
    initial?: EnvelopeReservation;
    perDispatch: boolean;
  }) {
    this.#options = options;
    if (options.initial && options.envelope) {
      this.#slot = options.envelope.activateAgent(options.initial);
    }
  }

  get usage(): UsageRecord | undefined {
    return this.#usage;
  }

  get claims(): number {
    return this.#claims;
  }

  get unknownUsageRequests(): number {
    return this.#unknown;
  }

  reserveNextRequest(): void {
    if (this.#phase === "reserved") throw new Error("Next request already reserved");
    this.#admit("reserve");
    this.#phase = "reserved";
  }

  claimRequest(): void {
    this.#admit("dispatch");
    this.#phase = "pending";
    this.#claims += 1;
  }

  #admit(mode: "reserve" | "dispatch"): void {
    if (this.#phase === "closed") throw new Error("Agent meter already closed");
    if (this.#phase === "pending") this.report({}, "unknown");
    const { resource, envelope, budget, reservation, perDispatch } = this.#options;
    const previous = this.#slot;
    if (envelope) {
      this.#slot = undefined;
      if (previous) {
        if (this.#phase === "reported") envelope.settleReservation(previous);
        else envelope.releaseReservation(previous);
      }
      this.#slot = perDispatch
        ? envelope.reserveModelRequest(resource, "child")
        : envelope.reserveRequest(resource.id, "child", {
            totalTokens: previous?.reservedTotalTokens,
            nonCachedTokens: previous?.reservedNonCachedTokens,
            costUsd: previous?.reservedCostUsd,
          });
    }
    try {
      if (mode === "reserve") budget.reserveNextRequest(reservation);
      else budget.chargeRequest(reservation);
    } catch (error) {
      if (this.#slot) envelope!.releaseReservation(this.#slot);
      this.#slot = undefined;
      throw error;
    }
  }

  report(usage: UsageRecord, source?: TurnUsageSource): void {
    if (this.#phase === "initial") this.claimRequest();
    if (this.#phase !== "pending") return;
    this.#phase = "reported";
    const { envelope, budget, reservation, perDispatch } = this.#options;
    const counters = source === "unknown" ? {} : usage;
    if (nonCachedTokens(counters) === undefined || counters.totalTokens === undefined) this.#unknown += 1;
    budget.recordTurnUsageOnReservation(reservation, counters);
    if (this.#slot) {
      if (perDispatch) {
        envelope!.settleReservation(this.#slot, counters);
        this.#slot = undefined;
      } else {
        envelope!.recordTurnUsageOnReservation(this.#slot, counters);
      }
    }
    this.#usage = mergeTurn(this.#usage, counters);
  }

  complete(aggregate: UsageRecord): void {
    if (this.#phase === "initial" && hasCounters(aggregate)) this.claimRequest();
    if (this.#phase === "pending" && this.#claims === 1) this.report(aggregate);
  }

  close(): void {
    if (this.#phase === "closed") return;
    const { envelope, budget, reservation } = this.#options;
    if (this.#phase === "pending") this.report({}, "unknown");
    if (this.#slot) {
      if (this.#phase === "reported") envelope!.settleReservation(this.#slot);
      else envelope!.releaseReservation(this.#slot);
    }
    this.#phase = "closed";
    budget.releaseReservation(reservation);
    budget.release();
  }
}

interface RootDispatch {
  spanId: string;
  resourceId: string;
  startedAt: number;
  controlVersion: number;
  handoffId?: string;
  reservation?: EnvelopeReservation;
  terminal?: UsageRecord;
}

function makeRootDispatch(resourceId: string, control: TaskControlState): RootDispatch {
  return {
    spanId: randomUUID(),
    resourceId,
    startedAt: Date.now(),
    controlVersion: control.controlVersion,
    ...(control.activeHandoffId ? { handoffId: control.activeHandoffId } : {}),
  };
}

export class RootMeter {
  readonly #envelope?: TaskEnvelopeTracker;
  #sawHeader = false;
  #pending?: RootDispatch;

  constructor(envelope?: TaskEnvelopeTracker) {
    this.#envelope = envelope;
  }

  get spanId(): string | undefined {
    return this.#pending?.spanId;
  }

  begin(
    resourceId: string,
    control: TaskControlState,
    reserveBounded?: (envelope: TaskEnvelopeTracker) => EnvelopeReservation,
  ): void {
    if (this.#pending) throw new Error("Unsettled root dispatch");
    this.#sawHeader = true;
    const reservation =
      this.#envelope &&
      (reserveBounded ? reserveBounded(this.#envelope) : this.#envelope.reserveRequest(resourceId, "root"));
    this.#pending = { ...makeRootDispatch(resourceId, control), ...(reservation ? { reservation } : {}) };
  }

  observeStream(resourceId: string, api: string, data: unknown): void {
    const pending = this.#pending;
    if (!pending || pending.resourceId !== resourceId) return;
    const usage =
      api === "openai-responses"
        ? terminalResponsesUsage(data)
        : api === "openai-completions"
          ? terminalCompletionsUsage(data)
          : undefined;
    if (usage) pending.terminal = usage;
  }

  rejectPayload(): void {
    if (this.#pending?.reservation) this.#envelope!.releaseReservation(this.#pending.reservation);
    this.#pending = undefined;
  }

  finish(resourceId: string, control: TaskControlState, message: UsageRecord) {
    if (!this.#pending && !this.#sawHeader) this.#pending = makeRootDispatch(resourceId, control);
    if (this.#pending?.resourceId !== resourceId || this.#pending.controlVersion !== control.controlVersion) {
      return undefined;
    }
    return this.#settle(message);
  }

  interrupt(taskId: string, reason: "retry" | "settled" | "shutdown"): Omit<TraceEvent, "traceId"> | undefined {
    if (!this.#pending) return undefined;
    const { startedAt, spanId, resourceId } = this.#pending;
    const { usage, metadata } = this.#settle();
    return {
      taskId,
      spanId,
      resourceId,
      type: "root_inference",
      startedAt,
      endedAt: Date.now(),
      status: reason === "retry" ? "failed" : "cancelled",
      ...(usage ? { usage } : {}),
      metadata: { ...metadata, sessionId: taskId, missingMessageEnd: reason },
    };
  }

  #settle(message?: UsageRecord) {
    const pending = this.#pending!;
    this.#pending = undefined;
    const partial =
      message &&
      [message.inputTokens, message.outputTokens, message.totalTokens, message.cacheReadTokens, message.cacheWriteTokens].some(
        (value) => value !== undefined && value > 0,
      );
    const usage = message && hasMeteredTokens(message) ? message : pending.terminal ?? (partial ? message : undefined);
    if (pending.reservation) this.#envelope!.settleReservation(pending.reservation, usage ?? {});
    else if (!this.#sawHeader) {
      this.#envelope?.recordRequest(pending.resourceId, "root");
      this.#envelope?.recordUsage(pending.resourceId, usage ?? {});
    }
    return {
      spanId: pending.spanId,
      usage,
      metadata: {
        controlVersion: pending.controlVersion,
        ...(pending.handoffId ? { handoffId: pending.handoffId } : {}),
        usageSource: !usage ? "unknown" : usage === message ? "message_end" : "terminal_receipt",
        ...(usage?.totalTokens === undefined || nonCachedTokens(usage) === undefined ? { usageIncomplete: true } : {}),
      },
    };
  }
}
