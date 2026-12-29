import { mergePreservingUnknown } from "../../config-core.ts";
import type { ComputeResource } from "./resources.ts";
import type { UsageRecord } from "./usage.ts";
import type { PeerMailboxCoordinator } from "./experimental.ts";

export type Effort = "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";
export type WorkspaceMode = "readonly" | "isolated" | "shared";
export type MessageDeliveryMode = "steer" | "followUp";
export type TurnUsageSource = "message_end" | "terminal_receipt" | "unknown";
export type ComputeExposure = "full" | "compact";
export type ResourceDescriptionMode = "full" | "minimal";
export type TokenBudgetBasis = "non_cached" | "total";
export type MemoryMode = "off" | "knowledge" | "observations" | "full" | "auto_recall";
export type JournalMode = "off" | "refs" | "indexed";
export type DisclosureMode = "off" | "counts" | "recall" | "entity_counts";
export type InplaceSupersessionMode = "off" | "mark_only" | "replace_value";
export type RecallDelivery = "system" | "message";
export type VerificationEvidenceMode = "off" | "summary";
export type PreDeliveryReviewMode = "off" | "tool_only" | "gate";
export type PeerCommunicationMode =
  | "off"
  | "terminal_only"
  | "bidirectional"
  | "root_star"
  | "all_directed";

export interface SpawnContextSpec {
  files?: string[];
  artifactRefs?: string[];
  memoryRefs?: string[];
  contextPackId?: string;
}

export interface AgentMessageChannel {
  send(message: string, mode?: MessageDeliveryMode): Promise<void> | void;
}

export interface ConsultInput {
  resource: ComputeResource;
  prompt: string;
  systemPrompt?: string;
  effort?: Effort;
  maxTokens?: number;
  signal: AbortSignal;
}

export interface ConsultOutput {
  summary: string;
  usage: UsageRecord;
}

export interface SpawnValidationInput {
  resource: ComputeResource;
  workspace: WorkspaceMode;
  tools?: string[];
  allowNetwork?: boolean;
  context?: SpawnContextSpec;
}

export interface SpawnPeerContext {
  taskId: string;
  peerId: string;
  controlVersion: number;
  mailbox: PeerMailboxCoordinator;
  disableSideChannels?: boolean;
}

export interface SpawnInput {
  agentId: string;
  taskId?: string;
  resource: ComputeResource;
  objective: string;
  workspace: WorkspaceMode;
  tools?: string[];
  allowNetwork?: boolean;
  effort?: Effort;
  context?: SpawnContextSpec;
  resolvedContextText?: string;
  limits?: {
    maxRequests?: number;
    maxTokens?: number;
    timeoutMs?: number;
  };
  signal: AbortSignal;
  reserveNextRequest?: () => void;
  claimRequest: () => void;
  onSession?: (sessionId: string) => void;
  onUsage?: (usage: UsageRecord, source?: TurnUsageSource) => void;
  onPartialSummary?: (summary: string) => void;
  onPartialArtifacts?: (artifacts: string[], evidence: string[]) => void;
  onMessageChannel?: (channel: AgentMessageChannel) => void;
  peerContext?: SpawnPeerContext;
}

export interface SpawnOutput {
  sessionId: string;
  summary: string;
  usage: UsageRecord;
  artifacts: string[];
  evidence: string[];
  unresolvedIssues: string[];
}

export interface ComputeExecutor {
  validateSpawn?(input: SpawnValidationInput): void;
  consult(input: ConsultInput): Promise<ConsultOutput>;
  spawn(input: SpawnInput): Promise<SpawnOutput>;
}

export interface AdaptiveOptions {
  computeExposure: ComputeExposure;
  resourceDescriptions: ResourceDescriptionMode;
  maxConcurrency: number;
  maxRequests: number;
  maxAgents: number;
  defaultTimeoutMs: number;
  maxTimeoutMs: number;
  tokenBudgetBasis: TokenBudgetBasis;
  maxTokens: number;
  maxCostUsd: number;
  deadlineMs: number;
  envelopeMaxRequests: number;
  envelopeMaxNonCachedTokens: number;
  envelopeMaxCostUsd: number;
  allowedResources: string[];
  subagentWorkspace: WorkspaceMode;
  recoveryLimit: number;
  workspaceGuard: boolean;
  handoffSealChildren: boolean;
  postUpgradeLock: boolean;
  telemetryEnabled: boolean;
  indexObservations: boolean;
  verificationEvidence: VerificationEvidenceMode;
  memoryMode: MemoryMode;
  journalMode: JournalMode;
  projectHistoryIndex: boolean;
  memoryDisclosure: DisclosureMode;
  memoryInplaceSupersession: InplaceSupersessionMode;
  recallDelivery: RecallDelivery;
  archivalHint: boolean;
  preDeliveryReview: PreDeliveryReviewMode;
  inferenceFrames: boolean;
  peerCommunication: PeerCommunicationMode;
}

export const adaptiveDefaults: AdaptiveOptions = {
  computeExposure: "full",
  resourceDescriptions: "full",
  maxConcurrency: 4,
  maxRequests: 64,
  maxAgents: 16,
  defaultTimeoutMs: 120_000,
  maxTimeoutMs: 600_000,
  tokenBudgetBasis: "non_cached",
  maxTokens: 0,
  maxCostUsd: 0,
  deadlineMs: 0,
  envelopeMaxRequests: 0,
  envelopeMaxNonCachedTokens: 0,
  envelopeMaxCostUsd: 0,
  allowedResources: [],
  subagentWorkspace: "readonly",
  recoveryLimit: 1,
  workspaceGuard: false,
  handoffSealChildren: false,
  postUpgradeLock: false,
  telemetryEnabled: true,
  indexObservations: true,
  verificationEvidence: "off",
  memoryMode: "full",
  journalMode: "off",
  projectHistoryIndex: false,
  memoryDisclosure: "off",
  memoryInplaceSupersession: "off",
  recallDelivery: "message",
  archivalHint: false,
  preDeliveryReview: "off",
  inferenceFrames: false,
  peerCommunication: "off",
};

export interface AdaptiveAgentSummary {
  agentId: string;
  resourceId: string;
  status: string;
  workspace: string;
  startedAt: number;
  endedAt?: number;
  requestClaims: number;
  unknownUsageRequests: number;
}

export interface AdaptiveBudgetSummary {
  active: number;
  maxConcurrency: number;
  requestsUsed: number;
  maxRequests: number;
  agentsSpawned: number;
  maxAgents: number;
  nonCachedTokensSettled: number;
  maxTokens?: number;
  costSettled: number;
  maxCostUsd?: number;
  defaultTimeoutMs: number;
  unknownTokenSettlements: number;
}

export interface AdaptiveEnvelopeSummary {
  remainingMs?: number;
  deadlineAt?: number;
  requests: number;
  maxRequests?: number;
  nonCachedTokens: number;
  maxNonCachedTokens?: number;
  costUsd: number;
  maxCostUsd?: number;
}

export interface AdaptiveVerificationSummary {
  totalChecks: number;
  latestOutcome?: string;
  latestValidity?: string;
  latestCriterion?: string;
}

export interface AdaptiveMemorySummary {
  mode: string;
  recordCount: number;
  observationCount: number;
  evaluationCount: number;
  journalCount: number;
  safePaths: boolean;
  historyIndexSegments: number;
}

export interface AdaptiveTelemetrySnapshot {
  activeController?: string;
  controlVersion: number;
  pendingReturnPolicy?: string;
  pendingReturnTo?: string;
  resourcesAvailable: number;
  resourcesDegraded: number;
  resourcesOffline: number;
  budget: AdaptiveBudgetSummary;
  envelope?: AdaptiveEnvelopeSummary;
  runningAgents: AdaptiveAgentSummary[];
  verification: AdaptiveVerificationSummary;
  memory: AdaptiveMemorySummary;
}

const RESOURCE_ID_RE = /^[^/\s]+\/\S+$/;

function invalid(key: string): never {
  throw new Error(`Invalid pi-harness.json: models.adaptive.${key}`);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === "object" && !Array.isArray(value));
}

function checkInt(value: unknown, min: number, max: number, key: string): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max) {
    invalid(key);
  }
  return value;
}

function checkNonNegativeFloat(value: unknown, key: string): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) {
    invalid(key);
  }
  return value;
}

function checkBool(value: unknown, key: string): boolean {
  if (typeof value !== "boolean") invalid(key);
  return value;
}

function checkEnum<T extends string>(value: unknown, allowed: readonly T[], key: string): T {
  if (typeof value !== "string" || !allowed.includes(value as T)) invalid(key);
  return value as T;
}

export function validateAllowedResources(value: unknown, key = "allowedResources"): string[] {
  if (!Array.isArray(value)) invalid(key);
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of value) {
    if (typeof item !== "string") invalid(key);
    const trimmed = item.trim();
    if (!trimmed) continue;
    if (!RESOURCE_ID_RE.test(trimmed)) invalid(key);
    if (!seen.has(trimmed)) {
      seen.add(trimmed);
      out.push(trimmed);
    }
  }
  return out;
}

export function parseAdaptiveOptions(raw: unknown): AdaptiveOptions {
  if (raw === undefined || raw === null) {
    return structuredClone(adaptiveDefaults);
  }
  if (!isPlainObject(raw)) {
    throw new Error("Invalid pi-harness.json: models.adaptive");
  }
  const merged = mergePreservingUnknown(
    structuredClone(adaptiveDefaults) as unknown as Record<string, unknown>,
    raw,
  );
  const opts = merged as unknown as AdaptiveOptions;
  opts.computeExposure = checkEnum(opts.computeExposure, ["full", "compact"], "computeExposure");
  opts.resourceDescriptions = checkEnum(opts.resourceDescriptions, ["full", "minimal"], "resourceDescriptions");
  opts.maxConcurrency = checkInt(opts.maxConcurrency, 1, 16, "maxConcurrency");
  opts.maxRequests = checkInt(opts.maxRequests, 1, 500, "maxRequests");
  opts.maxAgents = checkInt(opts.maxAgents, 1, 100, "maxAgents");
  opts.defaultTimeoutMs = checkInt(opts.defaultTimeoutMs, 5_000, 600_000, "defaultTimeoutMs");
  opts.maxTimeoutMs = checkInt(opts.maxTimeoutMs, 5_000, 1_800_000, "maxTimeoutMs");
  if (opts.maxTimeoutMs < opts.defaultTimeoutMs) {
    // When only defaultTimeoutMs was raised above default maxTimeoutMs in a patch, reject explicitly
    // unless raw omitted maxTimeoutMs, in which case raise maxTimeoutMs to match safely.
    if (raw.maxTimeoutMs === undefined) {
      opts.maxTimeoutMs = opts.defaultTimeoutMs;
    } else {
      invalid("maxTimeoutMs");
    }
  }
  opts.tokenBudgetBasis = checkEnum(opts.tokenBudgetBasis, ["non_cached", "total"], "tokenBudgetBasis");
  opts.maxTokens = checkInt(opts.maxTokens, 0, Number.MAX_SAFE_INTEGER, "maxTokens");
  opts.maxCostUsd = checkNonNegativeFloat(opts.maxCostUsd, "maxCostUsd");
  opts.deadlineMs = checkInt(opts.deadlineMs, 0, 86_400_000, "deadlineMs");
  opts.envelopeMaxRequests = checkInt(opts.envelopeMaxRequests, 0, Number.MAX_SAFE_INTEGER, "envelopeMaxRequests");
  opts.envelopeMaxNonCachedTokens = checkInt(
    opts.envelopeMaxNonCachedTokens,
    0,
    Number.MAX_SAFE_INTEGER,
    "envelopeMaxNonCachedTokens",
  );
  opts.envelopeMaxCostUsd = checkNonNegativeFloat(opts.envelopeMaxCostUsd, "envelopeMaxCostUsd");
  opts.allowedResources = validateAllowedResources(opts.allowedResources, "allowedResources");
  opts.subagentWorkspace = checkEnum(opts.subagentWorkspace, ["readonly", "isolated", "shared"], "subagentWorkspace");
  opts.recoveryLimit = checkInt(opts.recoveryLimit, 0, 5, "recoveryLimit");
  opts.workspaceGuard = checkBool(opts.workspaceGuard, "workspaceGuard");
  opts.handoffSealChildren = checkBool(opts.handoffSealChildren, "handoffSealChildren");
  opts.postUpgradeLock = checkBool(opts.postUpgradeLock, "postUpgradeLock");
  opts.telemetryEnabled = checkBool(opts.telemetryEnabled, "telemetryEnabled");
  opts.indexObservations = checkBool(opts.indexObservations, "indexObservations");
  opts.verificationEvidence = checkEnum(opts.verificationEvidence, ["off", "summary"], "verificationEvidence");
  opts.memoryMode = checkEnum(opts.memoryMode, ["off", "knowledge", "observations", "full", "auto_recall"], "memoryMode");
  opts.journalMode = checkEnum(opts.journalMode, ["off", "refs", "indexed"], "journalMode");
  opts.projectHistoryIndex = checkBool(opts.projectHistoryIndex, "projectHistoryIndex");
  opts.memoryDisclosure = checkEnum(opts.memoryDisclosure, ["off", "counts", "recall", "entity_counts"], "memoryDisclosure");
  opts.memoryInplaceSupersession = checkEnum(
    opts.memoryInplaceSupersession,
    ["off", "mark_only", "replace_value"],
    "memoryInplaceSupersession",
  );
  opts.recallDelivery = checkEnum(opts.recallDelivery, ["system", "message"], "recallDelivery");
  opts.archivalHint = checkBool(opts.archivalHint, "archivalHint");
  opts.preDeliveryReview = checkEnum(opts.preDeliveryReview, ["off", "tool_only", "gate"], "preDeliveryReview");
  opts.inferenceFrames = checkBool(opts.inferenceFrames, "inferenceFrames");
  opts.peerCommunication = checkEnum(
    opts.peerCommunication,
    ["off", "terminal_only", "bidirectional", "root_star", "all_directed"],
    "peerCommunication",
  );
  return opts;
}

/**
 * Project overrides may ONLY narrow `allowedResources`. All capability flags,
 * budgets, workspace limits, and experimental switches are strictly global.
 */
export function narrowAdaptiveProjectOverrides(raw: unknown): Record<string, unknown> {
  if (!isPlainObject(raw)) return {};
  if (!Object.hasOwn(raw, "allowedResources")) return {};
  if (raw.allowedResources === null) return { allowedResources: null };
  return { allowedResources: validateAllowedResources(raw.allowedResources, "allowedResources") };
}

/**
 * Intersects global and project allowedResources so a project override can
 * NEVER widen global resource authorization.
 */
export function intersectAllowedResources(
  globalList: readonly string[],
  projectList: readonly string[],
): string[] {
  if (globalList.length === 0) return [...projectList];
  if (projectList.length === 0) return [...globalList];
  const globalSet = new Set(globalList);
  return projectList.filter((id) => globalSet.has(id));
}
