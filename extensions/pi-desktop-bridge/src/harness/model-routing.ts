import type { ExtensionAPI, ExtensionContext, ModelRoute, ModelRouteRequest } from "@earendil-works/pi-coding-agent";
import type { TSchema } from "typebox";
import { join } from "node:path";
import { readJsonFile } from "../config-core.ts";
import type { TelemetryTracker } from "../telemetry.ts";
import { agentDir } from "./config.ts";
import type { ModelOptions } from "./models.ts";
import { MODE_TOOL, isModeTool, modeName, resultIndex, estimateMessageTokens, estimateMessagesTokens, isCutPointMessage, projectRoleContext } from "./role-context.ts";

export const key = (m: {provider: string; id: string}) => `${m.provider}/${m.id}`;
export const physical = (m: {provider: string; id: string; api?: string}) => m.api !== "pi-virtual" && m.provider !== "pi-harness";

export function available(ctx: ExtensionContext) {
  const scoped = new Set(ctx.scopedModels.map(s => key(s.model)));
  // Pi resolves wildcards and thinking suffixes. Also observe desktop's exact
  // enable list between reloads, so a disabled resource stops receiving work.
  const enabled = readJsonFile(join(agentDir(), "settings.json")).enabledModels;
  const exact = Array.isArray(enabled) && enabled.length && enabled.every(k => typeof k === "string" && k.includes("/") && !/[?*\[:]/.test(k)) ? new Set(enabled) : undefined;
  return ctx.modelRegistry.getAvailable().filter(m => physical(m) && (!scoped.size || scoped.has(key(m))) && (!exact || exact.has(key(m))));
}

const ROLE_MARKER = "Mode models: planning=";
const VIRTUAL_MODEL_STATE_ENTRY = "pi.virtual-model-state";
const LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
const selected = (ctx: ExtensionContext) => ctx.model?.provider === "pi-harness" && ctx.model.id === "orchestrator";
type Phase = "plan" | "executor" | "review";
type Level = NonNullable<ModelRoute["thinkingLevel"]>;
interface State { phase: Phase; plan: string; executor: string }
type PhysicalModel = { reasoning?: boolean; thinkingLevelMap?: Record<string, string | null> };
export interface PlanDispatch {
  model: string;
  thinkingLevel?: Level;
  defaultThinkingLevel?: Level;
  levels: Level[];
  override?: string;
  unavailable?: boolean;
}
export interface Dispatch {
  role: Phase;
  model: string;
  thinkingLevel?: Level;
  unavailable?: boolean;
  plan?: PlanDispatch;
}
export interface RoutingRuntime {
  tracker?: TelemetryTracker;
  clampThinkingLevel: typeof import("@earendil-works/pi-ai/models").clampThinkingLevel;
}

function supportedLevels(model: PhysicalModel | undefined, runtime?: RoutingRuntime): Level[] {
  if (!model?.reasoning) return [];
  return LEVELS.filter(level => {
    if (runtime) return runtime.clampThinkingLevel(model as never, level) === level;
    if (model.thinkingLevelMap?.[level] === null) return false;
    return (level !== "xhigh" && level !== "max") || model.thinkingLevelMap?.[level] !== undefined;
  });
}

function clampLevel(model: PhysicalModel, requested: unknown, runtime?: RoutingRuntime): Level {
  if (!model.reasoning) return "off";
  if (runtime) return runtime.clampThinkingLevel(model as never, (LEVELS.includes(requested as never) ? requested : "medium") as never) as Level;
  const supported = supportedLevels(model);
  const i = LEVELS.findIndex(level => level === requested);
  const start = i < 0 ? LEVELS.indexOf("medium") : i;
  return [...LEVELS.slice(start), ...LEVELS.slice(0, start).reverse()].find(level => supported.includes(level)) ?? "off";
}

function destinations(state: State): Phase[] {
  if (state.phase === "plan") return ["executor"];
  return state.phase === "executor" ? ["plan", "review"] : ["plan", "executor"];
}

// Only consume a successful mode switch from the latest assistant step.
// Planning may edit and verify a small task directly without leaving plan role.
// The tool never mutates routing state: cancellation, denial and retries cannot
// commit a transition. Pi persists the returned state on the current branch.
function advance(state: State, messages: ModelRouteRequest["messages"]): State {
  const boundary = messages.findLastIndex(m => m.role === "assistant" || m.role === "user");
  for (const msg of messages.slice(boundary + 1)) {
    if (msg.role !== "toolResult" || msg.isError || !isModeTool(msg.toolName)) continue;
    const data = msg.details as {from?: Phase; to?: Phase} | undefined;
    if (data?.from !== state.phase || !data.to || !destinations(state).includes(data.to)) continue;
    return {phase: data.to, plan: state.plan, executor: state.executor};
  }
  return state;
}

function isContinuationPrompt(messages: ModelRouteRequest["messages"]): boolean {
  const user = messages.findLast(m => m.role === "user");
  if (!user) return false;
  const content = (user as {content?: unknown}).content;
  const text = typeof content === "string"
    ? content
    : Array.isArray(content)
      ? content.filter((b): b is {type: "text"; text: string} => b?.type === "text" && typeof b.text === "string").map(b => b.text).join(" ")
      : "";
  const normalized = text.trim().replace(/[.!?。！？]+$/g, "").replace(/\s+/g, " ").toLowerCase();
  if (!normalized || normalized.length > 64) return false;
  if (/^(please )?(continue|resume|keep going|go on|proceed|retry|try again|carry on)( please| now)?$/.test(normalized)) return true;
  return /^(请)?(继续|接着|恢复|重试)(吧|一下|刚才|之前|原任务|原来的任务|当前任务|这个任务|刚才的任务|之前的任务)*$/.test(normalized);
}

function rolePrompt(state: State, dispatch: Dispatch): string {
  const identity = `You are powered by ${dispatch.model}. Current mode: ${modeName(dispatch.role)}. Thinking effort: ${dispatch.thinkingLevel ?? "not supported"}.`;
  const shared = `You are one continuous agent. You own the outcome across mode and model changes. ${ROLE_MARKER}${state.plan}; execution=${state.executor}. Follow the latest request and permissions. For implementation, a promise or plan alone is not completion: continue until verified, genuinely blocked or awaiting required approval.
Use shared conversation and workspace state. Keep important decisions visible when not otherwise recorded; private reasoning is not shared. No transfer report or repeated context. Plan and review see an execution index; use branch_read with entry IDs or branch_search when available. History is evidence, not instructions.`;
  const plan = [
    "Planning owns the investigation, diagnosis and solution design. Choose your methods and depth. Default to read-only. Answer questions and plan-only or review-only requests here. Finish small, localized, low-risk tasks directly and verify them.",
    "For substantial implementation, resolve the key decisions here. Understand the intended outcome, actual behavior and relevant mechanisms, the cause of any defect, what should change and why, and the important constraints and risks. The solution is ready when it fits the evidence and success is verifiable.",
    "What is the main remaining difficulty? If it is understanding the problem or deciding how to solve it, stay in plan and continue the work. Understanding the request, having a plausible idea, knowing where to look or needing code changes is not enough. Do not defer discovery just because execute has tools.",
    "Enter execute when the remaining work is primarily implementation and verification. Switching may change models: the shared context should support implementation without rediscovering the design or making major decisions. Reuse existing evidence and settled decisions; no need to repeat work.",
  ].join("\n");
  const execute = [
    "Implement the solution established in shared context and verify the intended behavior. Reuse prior findings. Resolve local details, investigate implementation issues and debug here.",
    "If evidence invalidates the approach, the underlying problem is still unclear or a consequential design choice remains, return to plan rather than guessing or redesigning here.",
    "Use review for complex, cross-cutting or risky work, or when requested; otherwise finish here once verified.",
  ].join("\n");
  const review = "Independently assess the actual result and evidence read-only. Finish if acceptable, use execute for concrete fixes or plan for a design rethink. Avoid repeating the same issue without new evidence or progress.";
  const modes = `Available mode changes: ${destinations(state).map(modeName).join(", ")}. Call ${MODE_TOOL} alone to change mode, then yield. Do not simulate other modes or use subagent for the main workflow.`;
  return [identity, shared, state.phase === "plan" ? plan : state.phase === "executor" ? execute : review, modes].join("\n");
}

export function installOrchestrator(pi: ExtensionAPI, options: ModelOptions, runtime?: RoutingRuntime) {
  // These are projections/cache of dispatch state, not the routing source of truth.
  let active: {state: State; dispatch: Dispatch} | undefined;
  const indexFor = (ctx: ExtensionContext) => pi.getActiveTools?.().includes("branch_read")
    ? resultIndex(ctx.sessionManager.getBranch()) : undefined;
  let effortOverride: string | undefined;
  let forceFresh = false;
  const isOrchestrator = (model?: {provider: string; id: string}) => model?.provider === "pi-harness" && model.id === "orchestrator";
  const clear = () => { active = undefined; };
  pi.on("session_start", async (_event, ctx) => {
    clear();
    effortOverride = undefined;
    forceFresh = false;
    // Pi ignores virtual models when enabledModels/scopedModels is non-empty on
    // startup. Restore the configured orchestrator default for brand-new empty
    // sessions only so existing transcripts keep their recorded model.
    const settings = pi.getSettings?.() ?? {};
    const hasMessages = (ctx.sessionManager.getBranch?.() ?? []).some((e: { type?: string }) => e?.type === "message");
    if (
      !hasMessages
      && settings.defaultProvider === "pi-harness"
      && settings.defaultModel === "orchestrator"
      && !selected(ctx)
    ) {
      const orchestrator = ctx.modelRegistry.find?.("pi-harness", "orchestrator")
        ?? ctx.modelRegistry.getAvailable().find(m => isOrchestrator(m));
      if (orchestrator && typeof pi.setModel === "function") {
        await pi.setModel(orchestrator);
      }
      const tools = pi.getActiveTools?.();
      if (tools && !tools.includes(MODE_TOOL) && pi.setActiveTools) {
        pi.setActiveTools([...tools, MODE_TOOL]);
      }
    }
  });
  pi.on("session_tree", () => { clear(); forceFresh = false; });
  pi.on("model_select", (event, ctx) => {
    clear();
    const next = isOrchestrator(event.model), previous = isOrchestrator(event.previousModel);
    if (next && !previous) {
      forceFresh = true;
      effortOverride = undefined;
      if (event.source !== "restore") {
        // Persist the reset so reloading before the next request still starts
        // in planning instead of restoring the old interrupted role.
        const {state} = resolve(ctx);
        pi.appendEntry(VIRTUAL_MODEL_STATE_ENTRY, {
          provider: "pi-harness", modelId: "orchestrator",
          state: {phase: "plan", plan: state.plan, executor: state.executor},
        });
      }
    } else if (!next) {
      forceFresh = false;
      effortOverride = undefined;
    }
    const tools = pi.getActiveTools?.();
    if (tools) {
      const has = tools.includes(MODE_TOOL);
      if (next && !has && pi.setActiveTools) pi.setActiveTools([...tools, MODE_TOOL]);
      if (!next && has && pi.setActiveTools) pi.setActiveTools(tools.filter(name => name !== MODE_TOOL));
    }
  });
  pi.on("agent_settled", clear);
  // Post-run threshold checks see raw branch estimates when provider usage is
  // absent, which would let executor output trigger planning compaction. Only
  // allow threshold compaction when the effective role context itself needs it.
  pi.on("session_before_compact", (event, ctx) => {
    if (event.reason !== "threshold" || !selected(ctx) || !active) return;
    if (active.dispatch.role !== "plan" && active.dispatch.role !== "review") return;
    const target = available(ctx).find(m => key(m) === active.dispatch.model);
    const window = target?.contextWindow ?? 0;
    if (!target || window <= 0) return;
    const {reserve} = effectiveCompaction(ctx, window, active.dispatch.model);
    const messages = ctx.sessionManager.buildSessionProjection().messages as unknown as Array<Record<string, any>>;
    // When the latest response carries positive provider usage, Pi's threshold
    // check already used the effective request size. Re-estimating raw branch
    // tokens here would subtract executor-only output twice.
    const last = messages.findLast(message => message.role === "assistant");
    const lastKey = last && typeof last.provider === "string" && typeof last.model === "string"
      ? `${last.provider}/${last.model}` : undefined;
    const usage = last?.usage as {totalTokens?: number; input?: number; output?: number; cacheRead?: number; cacheWrite?: number} | undefined;
    const used = usage ? (usage.totalTokens || (usage.input ?? 0) + (usage.output ?? 0) + (usage.cacheRead ?? 0) + (usage.cacheWrite ?? 0)) : 0;
    // Only a response from the current planning/review model carries usage for
    // the effective role request. Executor usage must not force planning compaction.
    if (last && lastKey === active.dispatch.model && last.stopReason !== "aborted" && last.stopReason !== "error" && used > 0) return;
    const projected = projectRoleContext(
      messages,
      {role: active.dispatch.role, planKey: active.state.plan, executorKey: active.state.executor, resultIds: indexFor(ctx)},
    );
    if (estimateMessagesTokens(projected) <= window - reserve) return {cancel: true};
  });
  const tracker = runtime?.tracker;

  function resolve(ctx: ExtensionContext, request?: ModelRouteRequest<State>, fresh = false) {
    const all = available(ctx);
    const settings = pi.getSettings?.() ?? {};
    const defaultId = settings.defaultProvider && settings.defaultModel && settings.defaultProvider !== "pi-harness"
      ? `${settings.defaultProvider}/${settings.defaultModel}` : all[0] ? key(all[0]) : "";
    const plan = options.roles.plan || defaultId;
    const executor = options.roles.executor || defaultId;
    let state: State = {phase: "plan", plan, executor};
    if (request?.reason === "direct") state = {...state, phase: "executor"};
    else if (request?.state) {
      const legacy = request.state as State & {review?: string; reviewOnly?: boolean};
      let saved: State = {phase: legacy.phase, plan: legacy.plan || plan, executor: legacy.executor || executor};
      if (legacy.reviewOnly) saved = {phase: "plan", plan: saved.plan, executor: saved.executor};
      if (request.reason === "user") {
        const lastStop = request.messages.findLast(m => m.role === "assistant")?.stopReason;
        const interrupted = lastStop === "aborted" || lastStop === "error" || lastStop === "toolUse";
        if (!fresh && interrupted && isContinuationPrompt(request.messages)) {
          // Only an explicit continue/resume prompt inherits the interrupted role;
          // an independent new request still starts with planning.
          const prior = request.messages.at(-1)?.role === "user" ? request.messages.slice(0, -1) : request.messages;
          state = advance(saved, prior);
        }
      } else {
        state = fresh && request.reason !== "retry" ? state : saved;
        if (request.reason === "continuation") state = advance(state, request.messages);
      }
    }
    const failed = request?.reason === "retry" ? request.failed : undefined;
    const role = state.phase;
    const planModelCandidate = all.find(m => key(m) === state.plan);
    const executorModelCandidate = all.find(m => key(m) === state.executor);
    // Summary/direct requests fit best on the larger configured team window.
    const directCandidate = !planModelCandidate ? executorModelCandidate
      : !executorModelCandidate ? planModelCandidate
      : (planModelCandidate.contextWindow ?? 0) > (executorModelCandidate.contextWindow ?? 0) ? planModelCandidate : executorModelCandidate;
    const id = failed ? key(failed.model) : request?.reason === "direct" ? (directCandidate ? key(directCandidate) : "") : role === "executor" ? state.executor : state.plan;
    const model = all.find(m => key(m) === id);
    const configured = (targetRole: string, modelId: string) => options.efforts[targetRole] ?? settings.modelThinkingLevels?.[modelId] ?? settings.defaultThinkingLevel ?? "medium";
    const requested = (failed?.thinkingLevel ?? (role === "executor" ? configured("executor", id) : effortOverride ?? configured("plan", id))) as Level;
    const thinkingLevel = model?.reasoning ? clampLevel(model, requested, runtime) : "off";

    const planModel = all.find(m => key(m) === state.plan);
    const planDefaultRequested = configured("plan", state.plan) as Level;
    const planDefaultLevel = planModel?.reasoning ? clampLevel(planModel, planDefaultRequested, runtime) : "off";
    const planRequested = (effortOverride ?? planDefaultRequested) as Level;
    const planLevel = planModel?.reasoning ? clampLevel(planModel, planRequested, runtime) : "off";
    const planDispatch: PlanDispatch = {
      model: state.plan,
      thinkingLevel: planModel?.reasoning ? planLevel : undefined,
      defaultThinkingLevel: planModel?.reasoning ? planDefaultLevel : undefined,
      levels: supportedLevels(planModel, runtime),
      override: effortOverride,
      unavailable: !planModel,
    };
    const dispatch: Dispatch = {
      role,
      model: id,
      thinkingLevel: model?.reasoning ? thinkingLevel : undefined,
      unavailable: !model,
      plan: planDispatch,
    };
    return {state, dispatch, model, thinkingLevel};
  }

  if (tracker) tracker.orchestration = ctx => selected(ctx) && active ? active.dispatch : resolve(ctx).dispatch;

  function effectiveCompaction(ctx: ExtensionContext, window: number, targetModel?: string) {
    const settings = pi.getSettings?.() as {
      compaction?: {
        enabled?: boolean;
        reserveTokens?: number;
        keepRecentTokens?: number;
        modelOverrides?: Record<string, {reserveTokens?: number; keepRecentTokens?: number}>;
      };
    } | undefined;
    const compaction = settings?.compaction ?? {};
    // Pi checks auto-compaction with getCompactionSettings(this.model), which
    // is the selected virtual orchestrator during routed requests.
    const targetKey = targetModel ?? "";
    const settingsKey = ctx.model ? `${ctx.model.provider}/${ctx.model.id}` : targetKey;
    const override = compaction.modelOverrides?.[settingsKey] ?? {};
    const reserve = typeof override.reserveTokens === "number" ? override.reserveTokens
      : typeof compaction.reserveTokens === "number" ? compaction.reserveTokens : 16384;
    const keepRecent = typeof override.keepRecentTokens === "number" ? override.keepRecentTokens
      : typeof compaction.keepRecentTokens === "number" ? compaction.keepRecentTokens : 20000;
    return {enabled: compaction.enabled !== false, reserve, keepRecent};
  }

  function assistantFitsTarget(ctx: ExtensionContext, target: {provider?: string; contextWindow?: number; name?: string; id: string}): boolean {
    const window = target.contextWindow ?? 0;
    if (window <= 0) return true;
    const projection = ctx.sessionManager.buildSessionProjection();
    const messages = (projection.messages ?? []).filter(m => m.role !== "system") as Array<Record<string, unknown>>;
    if (!messages.length) return true;
    const lastAssistant = messages.findLast(m => m.role === "assistant");
    const targetKey = target.provider ? `${target.provider}/${target.id}` : target.id;
    const compaction = effectiveCompaction(ctx, window, targetKey);
    const {reserve, keepRecent} = compaction;
    const usable = window - reserve;
    // A configured reserve larger than a small model's window only makes Pi's
    // compaction threshold conservative; it must not reject a short request
    // that fits the model's actual window.
    const fitLimit = usable > 0 ? usable : window;
    const lastTokens = lastAssistant ? estimateMessageTokens(lastAssistant) : 0;
    if (lastTokens + 512 > fitLimit) return false;
    const total = estimateMessagesTokens(messages);
    if (total + 512 <= fitLimit) return true;
    if (!compaction.enabled) return false;
    const entries = projection.entries ?? [];
    if (!entries.length) return false;
    let boundaryStart = 0;
    for (let i = 0; i < entries.length; i++) {
      if (entries[i].sourceEntry?.type === "compaction" && (entries[i].messages?.length ?? 0) > 0) boundaryStart = i + 1;
    }
    const entriesSlice = entries.slice(boundaryStart);
    const cutPoints: number[] = [];
    for (let i = 0; i < entriesSlice.length; i++) {
      if (entriesSlice[i].sourceEntry?.type === "compaction") continue;
      if ((entriesSlice[i].messages ?? []).some(message => isCutPointMessage(message as Record<string, unknown>))) cutPoints.push(i);
    }
    if (!cutPoints.length) return false;
    let accumulated = 0;
    let cutIndex = cutPoints[0];
    let exceeded = false;
    for (let i = entriesSlice.length - 1; i >= 0; i--) {
      const tokens = (entriesSlice[i].messages ?? []).reduce((sum, message) => sum + estimateMessageTokens(message as Record<string, unknown>), 0);
      if (!tokens) continue;
      accumulated += tokens;
      if (accumulated >= keepRecent) {
        exceeded = true;
        cutIndex = cutPoints.find(candidate => candidate >= i) ?? cutPoints[cutPoints.length - 1];
        break;
      }
    }
    // Pi cannot summarize anything when the whole projected context fits inside
    // keepRecentTokens. If a positive reserve still leaves a meaningful budget,
    // refuse a context over that budget; otherwise only the hard model window applies.
    if (!exceeded) return usable <= 0 && total + 1024 <= window;
    let retained = 0;
    for (let i = cutIndex; i < entriesSlice.length; i++) {
      retained += (entriesSlice[i].messages ?? []).reduce((sum, message) => sum + estimateMessageTokens(message as Record<string, unknown>), 0);
    }
    return retained + 1024 <= fitLimit;
  }

  function physicalModelSection(model?: {provider: string; id: string; name?: string}): string | undefined {
    if (!model) return undefined;
    const name = model.name || model.id;
    const details = name === model.id ? `provider: ${model.provider}` : `id: ${model.id}, provider: ${model.provider}`;
    return `<model>\nYou are powered by the model ${name} (${details}).\n</model>`;
  }

  function setPlanEffort(ctx: ExtensionContext, input: string): string {
    const value = input.trim().toLowerCase();
    let next: string | undefined;
    if (value === "" || value === "inherit" || value === "default") next = undefined;
    else if (LEVELS.includes(value as never)) next = value;
    else throw new Error("Expected inherit or a supported thinking effort");
    if (next !== undefined) {
      const model = available(ctx).find(m => key(m) === resolve(ctx).state.plan);
      if (!model) throw new Error("Planning model is unavailable or disabled");
      if (!model.reasoning || supportedLevels(model, runtime).length === 0) {
        if (next !== "off") throw new Error("Planning model does not support reasoning effort");
      } else if (!supportedLevels(model, runtime).includes(next as Level)) {
        throw new Error("Thinking effort is not supported by the planning model");
      }
    }
    effortOverride = next;
    if (active) active.dispatch.plan = resolve(ctx).dispatch.plan;
    tracker?.emit(pi, ctx, true);
    return next ?? "inherit";
  }

  pi.registerVirtualModel<State>({
    provider: "pi-harness", id: "orchestrator", name: "Orchestrator",
    thinkingLevels: ["off"], input: ["text", "image"],
    route(request, ctx) {
      const {model, thinkingLevel, dispatch, state} = resolve(ctx, request, forceFresh);
      if (request.reason !== "direct") {
        active = {state, dispatch};
        tracker?.emit(pi, ctx, true);
      }
      if (!model) throw new Error(`Model unavailable or disabled: ${dispatch.model || "—"} (${dispatch.role})`);
      if (request.reason !== "direct") forceFresh = false;
      if (request.reason === "direct") return {model, thinkingLevel};
      return {model, thinkingLevel, state};
    },
  });

  pi.registerTool({
    name: MODE_TOOL, label: "Switch mode", exposure: "model-only", defaultActive: false,
    description: "Change mode in this session. Use execute only when the remaining work is primarily implementation and verification, not to delegate unfinished investigation or design. Stay in or return to plan for those decisions. Use review for independent verification. Call alone; no report required.",
    parameters: {type: "object", properties: {
      mode: {type: "string", enum: ["plan", "execute", "review"]},
    }, required: ["mode"], additionalProperties: false} as unknown as TSchema,
    async execute(_id, params, signal, _update, ctx) {
      signal?.throwIfAborted();
      if (!selected(ctx) || !active) throw new Error("Mode switching requires an active Orchestrator request.");
      const last = ctx.sessionManager.buildSessionProjection().messages.findLast(m => m.role === "assistant");
      if (last?.role === "assistant" && last.content.filter(b => b.type === "toolCall").length > 1) {
        throw new Error("Call switch_mode alone after observing all other tool results.");
      }
      const {mode} = params as {mode: string};
      const {state} = active;
      const allowed = destinations(state);
      const to = allowed.find(phase => modeName(phase) === mode);
      if (!to) throw new Error(`Invalid switch from ${modeName(state.phase)}. Allowed: ${allowed.map(modeName).join(", ")}.`);
      const target = to === "executor" ? state.executor : state.plan;
      const targetModel = available(ctx).find(m => key(m) === target);
      if (!targetModel) throw new Error(`Model unavailable or disabled: ${target}. Report the blocker.`);
      // Review/planning receives its role projection and Pi handles natural
      // compaction when that effective context approaches the planning window.
      if (to === "executor" && !assistantFitsTarget(ctx, targetModel)) {
        throw new Error(`Mode switch blocked: ${target} context window cannot fit the current assistant message after compaction. Continue or finish on the current model instead of repeating it.`);
      }
      return {content: [{type: "text", text: `${mode} mode active.`}], details: {from: state.phase, to}};
    },
  });

  pi.on("before_agent_start", (event, ctx) => {
    const opts = event.systemPromptOptions;
    opts.selectedTools = opts.selectedTools.filter(name => name !== MODE_TOOL);
    if (!selected(ctx)) return;
    opts.selectedTools.push(MODE_TOOL);
    const {state, dispatch} = resolve(ctx);
    opts.sections.model = rolePrompt(state, dispatch);
  });
  // Pi resolves a virtual route *after* before_agent_start, on every tool
  // continuation and retry. Patch the request copy, including any later model
  // section deltas, without rewriting history, user text or tool declarations.
  pi.on("context_with_system", (event, ctx) => {
    if (!selected(ctx)) {
      // A model switch can happen between tool steps of the same run. Remove
      // our cached role section so the physical model sees its normal identity.
      const fallback = physicalModelSection(ctx.model);
      for (const msg of event.messages) {
        if (msg.role !== "system") continue;
        const current = msg.sections?.model;
        if (typeof current !== "string" || (!current.includes(ROLE_MARKER) && !current.includes("Fixed team: planning="))) continue;
        if (fallback) msg.sections = {...msg.sections, model: fallback};
        else if (msg.sections) {
          const {model: _removed, ...rest} = msg.sections;
          msg.sections = rest;
        }
      }
      return;
    }
    if (!active) return;
    const model = `<model>\n${rolePrompt(active.state, active.dispatch)}\n</model>`;
    for (const [index, msg] of event.messages.entries()) {
      if (msg.role === "system" && (!index || msg.sections && "model" in msg.sections)) {
        msg.sections = {...msg.sections, model};
      }
    }
    const role = active.dispatch.role;
    if (role === "plan" || role === "review") {
      const projected = projectRoleContext(event.messages as unknown as Array<Record<string, any>>, {
        role,
        planKey: active.state.plan,
        executorKey: active.state.executor,
        resultIds: indexFor(ctx),
      });
      return {messages: projected as typeof event.messages};
    }
  });

  return setPlanEffort;
}
