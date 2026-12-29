import { randomUUID } from "node:crypto";
import { resolve } from "node:path";
import type { Model } from "@earendil-works/pi-ai";
import { ArtifactStore } from "./context-pack.ts";
import { BudgetExceededError, CancelledError, PermissionError, ProviderError, TimeoutError } from "./errors.ts";
import { formatPeerMessagesForModel } from "./experimental.ts";
import type { ResolvedAdaptivePaths } from "./paths.ts";
import { clampEffort, type ClampThinkingFn } from "./resources.ts";
import type {
  ComputeExecutor,
  ConsultInput,
  ConsultOutput,
  Effort,
  SpawnInput,
  SpawnOutput,
  SpawnValidationInput,
  WorkspaceMode,
} from "./types.ts";
import {
  normalizeUsage,
  nonCachedTokens,
  terminalCompletionsUsage,
  terminalResponsesUsage,
  type ProviderUsageLike,
  type UsageRecord,
} from "./usage.ts";
import { evaluateWorkspaceGuard } from "./workspace-guard.ts";
import { createIsolatedWorktree, getGitRepoInfo } from "./worktree.ts";

const WORKSPACE_RANK: Record<WorkspaceMode, number> = {
  readonly: 0,
  isolated: 1,
  shared: 2,
};

const READONLY_TOOLS = new Set(["read", "grep", "find", "ls"]);
const EDIT_TOOLS = new Set(["read", "grep", "find", "ls", "edit", "write"]);

export interface PiAdaptiveExecutorOptions {
  cwd: string;
  paths: ResolvedAdaptivePaths;
  subagentWorkspace: WorkspaceMode;
  workspaceGuard?: boolean;
  isProjectTrusted: () => boolean;
  resolveModel: (provider: string, modelId: string) => Model<any> | undefined;
  modelRegistry?: () => unknown;
  streamSimple?: (model: Model<any>, context: unknown, options: Record<string, unknown>) => Promise<unknown> | AsyncIterable<unknown>;
  complete?: (model: Model<any>, context: unknown, options: Record<string, unknown>) => Promise<unknown>;
  getApiKey?: (provider: string, modelId: string) => Promise<string | undefined>;
  artifacts?: ArtifactStore;
  clampFn?: ClampThinkingFn;
}

function extractTextFromAssistantMessage(message: unknown): string {
  if (!message || typeof message !== "object") return "";
  const m = message as { content?: unknown };
  if (typeof m.content === "string") return m.content;
  if (!Array.isArray(m.content)) return "";
  return m.content
    .filter((b): b is { type: string; text: string } => Boolean(b && typeof b === "object" && (b as any).type === "text" && typeof (b as any).text === "string"))
    .map((b) => b.text)
    .join("\n")
    .trim();
}

/**
 * Self-contained executor running consults via provider streamSimple/complete and
 * subagents via lazy `await import("@earendil-works/pi-coding-agent")` sessions.
 * Zero static runtime imports from Pi or TypeBox.
 */
export class PiAdaptiveExecutor implements ComputeExecutor {
  readonly #options: PiAdaptiveExecutorOptions;

  constructor(options: PiAdaptiveExecutorOptions) {
    this.#options = options;
  }

  validateSpawn(input: SpawnValidationInput): void {
    const requestedRank = WORKSPACE_RANK[input.workspace];
    const ceilingRank = WORKSPACE_RANK[this.#options.subagentWorkspace];
    if (requestedRank > ceilingRank) {
      throw new PermissionError(
        `Requested workspace '${input.workspace}' exceeds configured subagentWorkspace ceiling '${this.#options.subagentWorkspace}'`,
      );
    }
    if (input.allowNetwork === true) {
      throw new PermissionError("Subagent allowNetwork=true is not permitted by adaptive runtime safety policy");
    }
    if (input.tools?.some((t) => t === "bash" || t === "powershell")) {
      throw new PermissionError("Subagent shell tool ('bash'/'powershell') is blocked by adaptive runtime policy");
    }
    const allowedSet = input.workspace === "readonly" ? READONLY_TOOLS : EDIT_TOOLS;
    if (input.tools) {
      for (const tool of input.tools) {
        if (!allowedSet.has(tool)) {
          throw new PermissionError(`Tool '${tool}' is not permitted in '${input.workspace}' subagent workspace`);
        }
      }
    }
    if (input.workspace !== "readonly" && !this.#options.isProjectTrusted()) {
      throw new PermissionError(
        `Workspace mode '${input.workspace}' requires a trusted project`,
      );
    }
    if (input.workspace === "isolated") {
      if (this.#options.paths.disableIsolated || !this.#options.paths.worktreesRoot) {
        throw new PermissionError("Isolated worktree mode is disabled because external runtime paths are unsafe");
      }
      if (!getGitRepoInfo(this.#options.cwd)) {
        throw new PermissionError("Workspace mode 'isolated' requires a Git repository with at least one commit");
      }
    }
  }

  async consult(input: ConsultInput): Promise<ConsultOutput> {
    const model = this.#options.resolveModel(input.resource.provider, input.resource.model);
    if (!model) {
      throw new ProviderError(`Model not found in registry: ${input.resource.id}`, {
        category: "protocol_error",
      });
    }
    const effort: Effort | undefined = input.effort
      ? clampEffort(model as { reasoning?: boolean; thinkingLevelMap?: Record<string, unknown> }, input.effort, this.#options.clampFn)
      : undefined;
    const apiKey = await this.#options.getApiKey?.(input.resource.provider, input.resource.model);
    const context = {
      ...(input.systemPrompt ? { systemPrompt: input.systemPrompt } : {}),
      messages: [{ role: "user", content: input.prompt, timestamp: Date.now() }],
    };
    const callOptions: Record<string, unknown> = {
      signal: input.signal,
      ...(apiKey ? { apiKey } : {}),
      ...(input.maxTokens === undefined ? {} : { maxTokens: input.maxTokens }),
      ...(effort && effort !== "off" ? { reasoning: effort } : {}),
    };

    const startedAt = Date.now();
    if (this.#options.streamSimple) {
      const stream = await this.#options.streamSimple(model, context, callOptions);
      if (stream && typeof (stream as AsyncIterable<any>)[Symbol.asyncIterator] === "function") {
        let text = "";
        let finalMessage: any;
        for await (const ev of stream as AsyncIterable<any>) {
          if (input.signal.aborted) throw input.signal.reason ?? new CancelledError();
          if (ev?.type === "text_delta" && typeof ev.delta === "string") text += ev.delta;
          if (ev?.type === "done" && ev.message) finalMessage = ev.message;
          if (ev?.type === "error") {
            throw new ProviderError(ev.error?.errorMessage ?? ev.error?.message ?? "consult stream failed");
          }
        }
        const summary = text.trim() || extractTextFromAssistantMessage(finalMessage);
        const usage = normalizeUsage(finalMessage?.usage as ProviderUsageLike | undefined, Date.now() - startedAt);
        return { summary, usage };
      }
      if (stream && typeof (stream as { result?: () => Promise<any> }).result === "function") {
        const finalMessage = await (stream as { result: () => Promise<any> }).result();
        const summary = extractTextFromAssistantMessage(finalMessage);
        const usage = normalizeUsage(finalMessage?.usage as ProviderUsageLike | undefined, Date.now() - startedAt);
        return { summary, usage };
      }
    }

    if (this.#options.complete) {
      const finalMessage = (await this.#options.complete(model, context, callOptions)) as {
        usage?: ProviderUsageLike;
        stopReason?: string;
        errorMessage?: string;
      };
      if (finalMessage?.stopReason === "error") {
        throw new ProviderError(finalMessage.errorMessage ?? "consult provider error");
      }
      const summary = extractTextFromAssistantMessage(finalMessage);
      const usage = normalizeUsage(finalMessage?.usage, Date.now() - startedAt);
      return { summary, usage };
    }

    throw new ProviderError("No provider inference client available for adaptive consult", {
      category: "protocol_error",
    });
  }

  async spawn(input: SpawnInput): Promise<SpawnOutput> {
    this.validateSpawn({
      resource: input.resource,
      workspace: input.workspace,
      ...(input.tools ? { tools: input.tools } : {}),
      ...(input.allowNetwork === undefined ? {} : { allowNetwork: input.allowNetwork }),
      ...(input.context ? { context: input.context } : {}),
    });

    const pi = (await import("@earendil-works/pi-coding-agent")) as Record<string, any>;
    const createAgentSession = pi.createAgentSession;
    const SessionManager = pi.SessionManager;
    const DefaultResourceLoader = pi.DefaultResourceLoader;
    if (typeof createAgentSession !== "function") {
      throw new ProviderError("createAgentSession unavailable in @earendil-works/pi-coding-agent", {
        category: "protocol_error",
      });
    }

    const worktree =
      input.workspace === "isolated"
        ? createIsolatedWorktree(this.#options.cwd, input.agentId, this.#options.paths.worktreesRoot)
        : undefined;
    const childCwd = worktree ? worktree.worktreePath : resolve(this.#options.cwd);
    const model = this.#options.resolveModel(input.resource.provider, input.resource.model);
    if (!model) {
      worktree?.cleanup();
      throw new ProviderError(`Model not found in registry: ${input.resource.id}`, {
        category: "protocol_error",
      });
    }

    const sessionId = `child:${input.agentId}:${randomUUID().slice(0, 8)}`;
    input.onSession?.(sessionId);

    const allowedTools = input.tools
      ? [...input.tools]
      : input.workspace === "readonly"
        ? ["read", "grep", "find", "ls"]
        : ["read", "grep", "find", "ls", "edit", "write"];

    const maxRequests = input.limits?.maxRequests;
    const maxTokens = input.limits?.maxTokens;
    const timeoutMs = input.limits?.timeoutMs ?? 120_000;
    const startedAt = Date.now();
    let requestCount = 0;
    let unknownTokens = false;
    let consumedNonCached = 0;
    let lastTerminalUsage: UsageRecord | undefined;
    let partialSummary = "";
    const artifacts: string[] = [];
    const evidence: string[] = [];
    let softNoticeSent = false;
    let childSession: any;

    const childGuard = (childPi: any): void => {
      childPi.on("before_provider_headers", () => {
        if (input.signal.aborted) throw input.signal.reason ?? new CancelledError();
        if (maxRequests !== undefined && requestCount >= maxRequests) {
          throw new BudgetExceededError(`agent.maxRequests (${maxRequests})`);
        }
        if (maxTokens !== undefined) {
          if (unknownTokens) {
            throw new BudgetExceededError(
              `agent.maxTokens (${maxTokens}) blocked because prior turn usage is unknown`,
            );
          }
          if (consumedNonCached >= maxTokens) {
            throw new BudgetExceededError(
              `agent.maxTokens (${maxTokens}) exceeded: consumed ${consumedNonCached} non-cached tokens`,
            );
          }
        }
        requestCount += 1;
        lastTerminalUsage = undefined;
        input.claimRequest();
      });

      childPi.on("provider_stream_event", (ev: any) => {
        const api = (model as { api?: string }).api ?? "";
        const rescued =
          api === "openai-responses"
            ? terminalResponsesUsage(ev?.data ?? ev)
            : api === "openai-completions"
              ? terminalCompletionsUsage(ev?.data ?? ev)
              : undefined;
        if (rescued) lastTerminalUsage = rescued;
      });

      childPi.on("message_end", (ev: any) => {
        const msg = ev?.message;
        if (!msg || msg.role !== "assistant") return;
        const text = extractTextFromAssistantMessage(msg);
        if (text) {
          partialSummary = text;
          input.onPartialSummary?.(text);
        }
        const normalized = normalizeUsage(msg.usage as ProviderUsageLike | undefined);
        const nc = nonCachedTokens(normalized);
        if (nc !== undefined) {
          consumedNonCached += nc;
          input.onUsage?.(normalized, "message_end");
        } else if (lastTerminalUsage && nonCachedTokens(lastTerminalUsage) !== undefined) {
          consumedNonCached += nonCachedTokens(lastTerminalUsage)!;
          input.onUsage?.(lastTerminalUsage, "terminal_receipt");
        } else {
          unknownTokens = true;
          input.onUsage?.({}, "unknown");
        }
      });

      childPi.on("context", (ev: any) => {
        const msgs = Array.isArray(ev?.messages) ? [...ev.messages] : [];
        const elapsed = Date.now() - startedAt;
        if (!softNoticeSent && elapsed >= timeoutMs * 0.6) {
          softNoticeSent = true;
          msgs.push({
            role: "user",
            content: `[Runtime notice] ~${Math.round((elapsed / timeoutMs) * 100)}% of your subagent time budget (${Math.round(timeoutMs / 1000)}s) has elapsed. Stop broad exploration and wrap up with your current verified findings.`,
            timestamp: Date.now(),
          });
        }
        if (input.peerContext) {
          const drained = input.peerContext.mailbox.drain(input.peerContext.taskId, input.peerContext.peerId);
          if (drained.length > 0) {
            msgs.push({
              role: "user",
              content: formatPeerMessagesForModel(drained),
              timestamp: Date.now(),
            });
          }
        }
        return { messages: msgs };
      });

      childPi.on("tool_call", (ev: any) => {
        const name = String(ev?.toolName ?? "");
        if (!allowedTools.includes(name)) {
          return { block: true, reason: `Subagent tool '${name}' is not allowed in workspace '${input.workspace}'` };
        }
        if (this.#options.workspaceGuard) {
          const decision = evaluateWorkspaceGuard(childCwd, name, ev?.input as Record<string, unknown> | undefined);
          if (decision.block) return decision;
        }
        return undefined;
      });
    };

    try {
      const resourceLoader =
        typeof DefaultResourceLoader === "function"
          ? new DefaultResourceLoader({
              cwd: childCwd,
              extensionFactories: [childGuard],
              noExtensions: true,
              noSkills: true,
            })
          : undefined;
      if (resourceLoader && typeof resourceLoader.reload === "function") {
        await resourceLoader.reload();
      }
      const created = await createAgentSession({
        cwd: childCwd,
        model,
        ...(input.effort ? { thinkingLevel: input.effort } : {}),
        ...(SessionManager?.inMemory ? { sessionManager: SessionManager.inMemory() } : {}),
        ...(resourceLoader ? { resourceLoader } : {}),
        ...(this.#options.modelRegistry ? { modelRegistry: this.#options.modelRegistry() } : {}),
      });
      childSession = created?.session ?? created;

      input.onMessageChannel?.({
        send: async (message, mode) => {
          if (mode === "followUp" && typeof childSession?.followUp === "function") {
            await childSession.followUp(message);
          } else if (typeof childSession?.steer === "function") {
            await childSession.steer(message);
          }
        },
      });

      const abortHandler = () => {
        if (typeof childSession?.abort === "function") {
          void Promise.resolve(childSession.abort()).catch(() => {});
        }
      };
      input.signal.addEventListener("abort", abortHandler, { once: true });
      const promptText = [
        input.objective,
        input.resolvedContextText ? `\n${input.resolvedContextText}` : "",
        `\nRuntime limits: workspace=${input.workspace}, tools=${allowedTools.join(",")}, timeoutMs=${timeoutMs}${maxRequests ? `, maxRequests=${maxRequests}` : ""}${maxTokens ? `, maxTokens=${maxTokens}` : ""}.`,
      ].join("\n");

      try {
        await childSession.prompt(promptText);
      } finally {
        input.signal.removeEventListener("abort", abortHandler);
      }

      if (input.signal.aborted) {
        throw input.signal.reason ?? new TimeoutError(timeoutMs);
      }

      if (worktree) {
        const changes = worktree.captureChanges();
        if (changes.hasChanges && this.#options.artifacts) {
          const patchRef = this.#options.artifacts.writeTextArtifact({
            kind: "patch",
            filename: `${input.agentId}.patch`,
            content: changes.patch,
            revision: changes.baseRevision,
            ...(input.taskId ? { taskId: input.taskId } : {}),
            sessionId,
          });
          artifacts.push(patchRef.id);
          evidence.push(`diff:${changes.modifiedFiles.length}m/${changes.untrackedFiles.length}u`);
          input.onPartialArtifacts?.(artifacts, evidence);
        }
      }

      const finalSummary = partialSummary || String(childSession?.getLastAssistantText?.() ?? "").trim();
      return {
        sessionId,
        summary: finalSummary,
        usage: { durationMs: Date.now() - startedAt },
        artifacts,
        evidence,
        unresolvedIssues: [],
      };
    } finally {
      if (worktree) {
        try {
          const changes = worktree.captureChanges();
          if (changes.hasChanges && artifacts.length === 0 && this.#options.artifacts) {
            const patchRef = this.#options.artifacts.writeTextArtifact({
              kind: "patch",
              filename: `${input.agentId}-partial.patch`,
              content: changes.patch,
              revision: changes.baseRevision,
              ...(input.taskId ? { taskId: input.taskId } : {}),
              sessionId,
            });
            artifacts.push(patchRef.id);
            input.onPartialArtifacts?.(artifacts, evidence);
          }
        } catch {
          // Best-effort partial capture before cleanup.
        }
        worktree.cleanup();
      }
      if (typeof childSession?.dispose === "function") {
        try {
          await childSession.dispose();
        } catch {
          // Ignore disposal errors on teardown.
        }
      }
    }
  }
}
