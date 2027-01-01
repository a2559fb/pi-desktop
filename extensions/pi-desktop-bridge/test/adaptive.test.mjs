import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { TelemetryTracker } from "../src/telemetry.ts";
import { harnessLayers, parseHarness, patchHarness, patchProject } from "../src/harness/config.ts";
import { installAdaptive } from "../src/harness/adaptive/index.ts";
import {
  adaptiveDefaults,
  intersectAllowedResources,
  narrowAdaptiveProjectOverrides,
  parseAdaptiveOptions,
} from "../src/harness/adaptive/types.ts";
import { resolveAdaptivePaths } from "../src/harness/adaptive/paths.ts";
import {
  classifyFailure,
  extractProviderPayloadEffort,
  modelsToResources,
  resolveEffortAudit,
  ResourceRegistry,
} from "../src/harness/adaptive/resources.ts";
import { AgentMeter, RootMeter, RuntimeBudget, TaskEnvelopeTracker } from "../src/harness/adaptive/budget.ts";
import {
  hasMeteredTokens,
  inferenceSummary,
  nonCachedTokens,
  normalizeUsage,
  sanitizeUsageForModel,
  terminalCompletionsUsage,
  terminalResponsesUsage,
} from "../src/harness/adaptive/usage.ts";
import { TaskControlManager } from "../src/harness/adaptive/handoff.ts";
import { ArtifactStore } from "../src/harness/adaptive/context-pack.ts";
import { classifyInvocation, evaluateWorkspaceGuard } from "../src/harness/adaptive/workspace-guard.ts";
import {
  assessEvidence,
  classifyVerificationFailure,
  computeWorkspaceIdentity,
  extractExitCode,
  parseVerificationCounts,
  VerificationLedger,
} from "../src/harness/adaptive/verification.ts";
import { ActionObserver, accountingEvents, createEvaluation, NullTraceRecorder, summarizeTrace } from "../src/harness/adaptive/telemetry.ts";
import {
  authorizedChain,
  buildSafeFtsQuery,
  extractSearchTokens,
  MemoryStore,
  redactSensitiveText,
} from "../src/harness/adaptive/memory-store.ts";
import {
  DeterministicIndexer,
  MemoryAggregation,
  MemoryRecall,
  MemoryRetrieval,
  SearchDiagnosticsTracker,
} from "../src/harness/adaptive/memory-ops.ts";
import { ProjectHistoryIndex } from "../src/harness/adaptive/history-index.ts";
import { ProjectHistoryStore } from "../src/harness/project-history.ts";
import { BudgetExceededError, ControlConflictError, MemoryAuthorityError, ProviderError } from "../src/harness/adaptive/errors.ts";

function makeTempEnv(t) {
  const root = mkdtempSync(join(tmpdir(), "pi-adaptive-test-"));
  const agent = join(root, "agent");
  const cwd = join(root, "repo");
  const data = join(root, "adaptive-data");
  mkdirSync(agent, { recursive: true });
  mkdirSync(cwd, { recursive: true });
  const prev = process.env.PI_CODING_AGENT_DIR;
  process.env.PI_CODING_AGENT_DIR = agent;
  t.after(() => {
    if (prev === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = prev;
    rmSync(root, { recursive: true, force: true });
  });
  return { root, agent, cwd, data };
}

function makeMockPi() {
  const events = new Map();
  const tools = {};
  const commands = {};
  let currentModel = { provider: "openai", id: "gpt-4.1", api: "openai-responses", contextWindow: 128000, maxTokens: 4096, cost: { input: 2, output: 8, cacheRead: 0.5, cacheWrite: 2 } };
  const pi = {
    on(name, handler) {
      const list = events.get(name) ?? [];
      list.push(handler);
      events.set(name, list);
    },
    registerTool(def) { tools[def.name] = def; },
    registerCommand(name, def) { commands[name] = def; },
    setModel: async (m) => { currentModel = m; return true; },
    setThinkingLevel: () => {},
    sendUserMessage: () => {},
    appendUsage: () => {},
    getActiveTools: () => Object.keys(tools),
    getAllTools: () => Object.values(tools).map((t) => ({ name: t.name, description: t.description })),
  };
  const emit = async (name, ev, ctx) => {
    let last;
    for (const fn of events.get(name) ?? []) {
      last = await fn(ev, ctx);
    }
    return last;
  };
  return { pi, events, tools, commands, emit, getCurrentModel: () => currentModel };
}

test("1. config defaults, strict validation, legacy flag compatibility, and project override narrowing", (t) => {
  makeTempEnv(t);
  assert.equal(adaptiveDefaults.workspaceGuard, false);
  assert.equal(adaptiveDefaults.projectHistoryIndex, false);
  assert.equal(adaptiveDefaults.defaultTimeoutMs, 120_000);
  assert.equal(adaptiveDefaults.maxTimeoutMs, 600_000);
  assert.equal(adaptiveDefaults.tokenBudgetBasis, "non_cached");

  // Legacy removed flags in existing config files must load cleanly without throwing.
  const legacy = parseAdaptiveOptions({
    peerCommunication: "off",
    preDeliveryReview: "off",
    inferenceFrames: false,
    journalMode: "off",
    memoryDisclosure: "off",
    memoryInplaceSupersession: "off",
    verificationEvidence: "off",
    handoffSealChildren: false,
    postUpgradeLock: false,
    archivalHint: false,
  });
  assert.equal(legacy.workspaceGuard, false);
  assert.equal(legacy.projectHistoryIndex, false);

  assert.throws(() => parseAdaptiveOptions({ maxConcurrency: 0 }), /maxConcurrency/);
  assert.throws(() => parseAdaptiveOptions({ subagentWorkspace: "unsafe" }), /subagentWorkspace/);
  assert.throws(() => parseAdaptiveOptions({ allowedResources: ["no-slash"] }), /allowedResources/);
  assert.throws(() => parseAdaptiveOptions({ defaultTimeoutMs: 50000, maxTimeoutMs: 10000 }), /maxTimeoutMs/);

  assert.throws(() => parseAdaptiveOptions({ defaultTimeoutMs: 650_000 }), /defaultTimeoutMs/);
  const okRaised = parseAdaptiveOptions({ defaultTimeoutMs: 400_000 });
  assert.equal(okRaised.maxTimeoutMs, 600_000);

  assert.deepEqual(
    narrowAdaptiveProjectOverrides({ allowedResources: ["a/b"], maxConcurrency: 16, workspaceGuard: true }),
    { allowedResources: ["a/b"] },
  );
  assert.deepEqual(intersectAllowedResources(["a/1", "a/2"], ["a/2", "b/1"]), ["a/2"]);
  assert.deepEqual(intersectAllowedResources([], ["a/2"]), ["a/2"]);
  assert.deepEqual(intersectAllowedResources(["a/1"], []), ["a/1"]);
});

test("2. external runtime paths prevent repo pollution and degrade safely on symlink/inside-workspace", (t) => {
  const { cwd, data } = makeTempEnv(t);
  const safePaths = resolveAdaptivePaths({ cwd, baseDir: data });
  assert.equal(safePaths.safe, true);
  assert.equal(safePaths.persistRuntime, true);
  assert.equal(safePaths.disableIsolated, false);
  assert.ok(!safePaths.memoryDbPath.startsWith(cwd));
  assert.ok(safePaths.memoryDbPath.endsWith("memory.sqlite"));

  const inside = resolveAdaptivePaths({ cwd, baseDir: join(cwd, "nested-runtime"), createDirs: false });
  assert.equal(inside.safe, false);
  assert.equal(inside.memoryDbPath, ":memory:");
  assert.equal(inside.disableIsolated, true);

  const linkDir = join(data, "link-to-repo");
  symlinkSync(cwd, linkDir);
  const viaLink = resolveAdaptivePaths({ cwd, baseDir: linkDir, createDirs: false });
  assert.equal(viaLink.safe, false);
  assert.equal(viaLink.memoryDbPath, ":memory:");
});

test("3. resource registry health, cooldown, resetHealth, latency p50/p90, live quota, fuzzy hint, effort audit", () => {
  let now = 1_000_000;
  const resources = modelsToResources(
    [
      { provider: "openai", id: "gpt-4.1", contextWindow: 128000, maxTokens: 4096, reasoning: true, thinkingLevelMap: { medium: null }, cost: { input: 2, output: 8, cacheRead: 0.5, cacheWrite: 0 } },
      { provider: "pi-harness", id: "orchestrator", api: "pi-virtual", contextWindow: 128000, cost: { input: 0, output: 0 } },
    ],
    [{ provider: "openai", window: "5h", remaining: 0.12, source: "HTTP", timestamp: now }],
  );
  assert.equal(resources.length, 1);
  assert.equal(resources[0].quota.status, "scarce");
  assert.equal(resources[0].quota.confidence, "exact");

  const reg = new ResourceRegistry(resources, { now: () => now, degradedCooldownMs: 60_000 });
  assert.throws(() => reg.get("gpt-4.1"), /did you mean 'openai\/gpt-4\.1'/);

  reg.recordFailure("openai/gpt-4.1", classifyFailure(new ProviderError("HTTP 429 rate limit", { statusCode: 429 })));
  assert.equal(reg.get("openai/gpt-4.1").availability.state, "degraded");
  reg.recordFailure("openai/gpt-4.1", classifyFailure(new ProviderError("HTTP 500 server error", { statusCode: 500 })));
  reg.recordFailure("openai/gpt-4.1", classifyFailure(new ProviderError("HTTP 502 bad gateway", { statusCode: 502 })));
  assert.equal(reg.get("openai/gpt-4.1").availability.state, "offline");
  now += 120_000;
  assert.equal(reg.get("openai/gpt-4.1").availability.state, "available");

  reg.recordFailure("openai/gpt-4.1", classifyFailure(new ProviderError("HTTP 401 unauthorized", { statusCode: 401 })));
  assert.equal(reg.get("openai/gpt-4.1").availability.state, "offline");
  assert.equal(reg.resetHealth(), 1);
  assert.equal(reg.get("openai/gpt-4.1").availability.state, "available");

  reg.hydrateLatencies(new Map([["openai/gpt-4.1", [100, 200, 300, 400, 500, 600, 700, 800, 900, 1000]]]));
  const lat = reg.get("openai/gpt-4.1").latency;
  assert.equal(lat.p50Ms, 500);
  assert.equal(lat.p90Ms, 900);

  const audit = resolveEffortAudit({
    model: { reasoning: true, thinkingLevelMap: { medium: null } },
    requestedEffort: "medium",
    providerPayloadEffort: extractProviderPayloadEffort({ reasoning: { effort: "high" } }),
  });
  assert.equal(audit.effortClamped, true);
  assert.equal(audit.piResolvedEffort, "high");
  assert.equal(audit.providerPayloadEffort, "high");
});

test("4. budgets, task envelope, usage normalization, and summary de-duplication", () => {
  const zeroAbort = normalizeUsage({ input: 0, output: 0, totalTokens: 0 });
  assert.equal(hasMeteredTokens(zeroAbort), false);

  const resp = terminalResponsesUsage({
    type: "response.completed",
    response: { status: "completed", usage: { input_tokens: 100, output_tokens: 20, total_tokens: 120, input_tokens_details: { cached_tokens: 40 } } },
  });
  assert.equal(nonCachedTokens(resp), 80);

  const comp = terminalCompletionsUsage({
    usage: { prompt_tokens: 200, completion_tokens: 50, prompt_tokens_details: { cached_tokens: 50 } },
  });
  assert.equal(nonCachedTokens(comp), 200);
  assert.equal(sanitizeUsageForModel(comp).rawUsage, undefined);

  const budget = new RuntimeBudget({
    maxConcurrency: 2,
    maxRequests: 10,
    maxAgents: 4,
    maxRecursion: 1,
    tokenBudgetBasis: "non_cached",
    maxTokens: 100,
    defaultTimeoutMs: 120_000,
  });
  const res = budget.reserve({ requests: 1 });
  budget.chargeRequest(res);
  budget.recordTurnUsageOnReservation(res, {}); // unknown usage
  budget.releaseReservation(res);
  assert.equal(budget.snapshot().unknownNonCachedTokenSettlements, 1);
  assert.throws(() => budget.reserve({ requests: 1 }), BudgetExceededError);

  const env = new TaskEnvelopeTracker({ taskId: "t1", startedAt: 100, deadlineAt: 10_100, limits: { maxRequests: 2 } }, () => 500);
  const r1 = env.reserveRequest("openai/gpt-4.1", "root");
  env.settleReservation(r1, { inputTokens: 10, outputTokens: 5, totalTokens: 15 });
  const root = new RootMeter(env);
  root.begin("openai/gpt-4.1", { taskId: "t1", controlVersion: 1, inTransition: false, recoveryCount: 0, recoveryLimit: 1, updatedAt: 0 });
  assert.ok(root.interrupt("t1", "cancelled"));

  const sum = inferenceSummary();
  const events = accountingEvents([
    { traceId: "tr", spanId: sum.spanId, taskId: "t1", type: "review_diff", startedAt: 0, endedAt: 10, status: "completed", usage: { inputTokens: 500, outputTokens: 100, totalTokens: 600 }, metadata: sum.metadata },
    { traceId: "tr", spanId: "c1", taskId: "t1", resourceId: "openai/gpt-4.1", type: "consult", startedAt: 0, endedAt: 10, status: "completed", usage: { inputTokens: 50, outputTokens: 10, totalTokens: 60 } },
  ]);
  const summary = summarizeTrace(events);
  assert.equal(summary.invocationCount, 1);
  assert.equal(summary.nonCachedTokens, 60);
});

test("5. compute tools, rawUsage stripping, waitHint, truncatedInReasoning, and external model_select sync", async (t) => {
  const { cwd, data } = makeTempEnv(t);
  const { pi, tools, emit } = makeMockPi();
  const modelA = { provider: "openai", id: "gpt-4.1", api: "openai-responses", contextWindow: 128000, maxTokens: 4096, cost: { input: 2, output: 8 } };
  const modelB = { provider: "google", id: "flash", api: "google-generative-ai", contextWindow: 100000, maxTokens: 4096, cost: { input: 0.1, output: 0.4 } };
  const ctx = {
    cwd,
    model: modelA,
    scopedModels: [],
    hasUI: false,
    isProjectTrusted: () => true,
    modelRegistry: { getAvailable: () => [modelA, modelB] },
  };
  let releaseAgent;
  const executor = {
    consult: async () => ({
      summary: "",
      usage: { inputTokens: 10, outputTokens: 0, reasoningTokens: 500, totalTokens: 510, rawUsage: { giant: "x".repeat(2000) } },
    }),
    spawn: async (input) => {
      await new Promise((resolveWait) => { releaseAgent = resolveWait; });
      return {
        sessionId: "s-1",
        summary: "done",
        usage: { inputTokens: 10, outputTokens: 5, totalTokens: 15, rawUsage: { giant: "y".repeat(2000) } },
        artifacts: [],
        evidence: [],
        unresolvedIssues: [],
      };
    },
  };
  const handle = installAdaptive(pi, parseAdaptiveOptions({ memoryMode: "full" }), { cwd, baseDir: data, executor });
  t.after(() => handle.dispose());
  await emit("session_start", {}, ctx);
  assert.match(tools.spawn_agent.description, /defaultTimeoutMs=120000/);
  assert.match(tools.spawn_agent.description, /maxTimeoutMs=600000/);

  const consultRes = JSON.parse((await tools.consult_model.execute("c1", { resourceId: "google/flash", prompt: "hi" }, undefined, undefined, ctx)).content[0].text);
  assert.equal(consultRes.truncatedInReasoning, true);
  assert.equal(consultRes.usage.rawUsage, undefined);

  const spawned = JSON.parse((await tools.spawn_agent.execute("s1", { resourceId: "google/flash", objective: "inspect" }, undefined, undefined, ctx)).content[0].text);
  const shortWait = JSON.parse((await tools.wait_agents.execute("w1", { agentIds: [spawned.agentId], timeoutMs: 200 }, undefined, undefined, ctx)).content[0].text);
  assert.match(shortWait.waitHint, /short poll/i);
  releaseAgent();
  const doneWait = JSON.parse((await tools.wait_agents.execute("w2", { agentIds: [spawned.agentId], timeoutMs: 5000 }, undefined, undefined, ctx)).content[0].text);
  assert.equal(doneWait.agents[0].status, "completed");
  assert.equal(doneWait.agents[0].usage.rawUsage, undefined);

  // Verify cancel records endedAt (not finishedAt).
  const spawned2 = JSON.parse((await tools.spawn_agent.execute("s2", { resourceId: "google/flash", objective: "cancellable" }, undefined, undefined, ctx)).content[0].text);
  const cancelled = JSON.parse((await tools.cancel_agent.execute("x2", { agentId: spawned2.agentId }, undefined, undefined, ctx)).content[0].text);
  assert.equal(cancelled.status, "cancelled");
  assert.equal(typeof cancelled.endedAt, "number");
  assert.equal(cancelled.finishedAt, undefined);
  releaseAgent();

  ctx.model = modelB;
  await emit("model_select", {}, ctx);
  assert.equal(handle.telemetrySnapshot(ctx).activeController, "google/flash");
});

test("6. transactional handoff, CAS conflict, rollback, and at-most-once auto-return", async () => {
  const mgr = new TaskControlManager({ recoveryLimit: 1 });
  mgr.initializeController("t1", "openai/gpt-4.1");
  await assert.rejects(
    () => mgr.transfer({ taskId: "t1", targetResourceId: "google/flash", objective: "go", expectedControlVersion: 99 }, {}, async () => {}),
    ControlConflictError,
  );
  await assert.rejects(
    () => mgr.transfer({ taskId: "t1", targetResourceId: "google/flash", objective: "go" }, {}, async () => { throw new Error("boom"); }),
    /boom/,
  );
  assert.equal(mgr.getState("t1").activeControllerId, "openai/gpt-4.1");

  const moved = await mgr.transfer(
    { taskId: "t1", targetResourceId: "google/flash", objective: "delegate", returnPolicy: "on_failure" },
    {},
    async () => {},
  );
  assert.equal(moved.controlVersion, 2);

  const cancelled = await mgr.executeAutomaticReturn(
    { taskId: "t1", trigger: "on_failure", terminalEventKey: "evt-c", cancelled: true },
    {},
    () => ({ ok: true }),
    async () => {},
  );
  assert.equal(cancelled.returned, false);
  assert.equal(cancelled.reason, "cancelled");

  const returned = await mgr.executeAutomaticReturn(
    { taskId: "t1", trigger: "on_failure", terminalEventKey: "evt-1", failureReason: "timeout" },
    {},
    () => ({ ok: true }),
    async () => {},
  );
  assert.equal(returned.returned, true);
  assert.equal(returned.toResourceId, "openai/gpt-4.1");

  const dup = await mgr.executeAutomaticReturn(
    { taskId: "t1", trigger: "on_failure", terminalEventKey: "evt-1" },
    {},
    () => ({ ok: true }),
    async () => {},
  );
  assert.equal(dup.returned, false);
});

test("7. action observer, workspace guard, verification ledger, and assessEvidence", (t) => {
  const { cwd } = makeTempEnv(t);
  writeFileSync(join(cwd, "a.txt"), "hello\n");
  assert.equal(evaluateWorkspaceGuard(cwd, "read", { path: "../secret" }).block, true);
  assert.equal(evaluateWorkspaceGuard(cwd, "bash", { command: "cat ~/.ssh/id_rsa" }).block, true);
  assert.equal(evaluateWorkspaceGuard(cwd, "bash", { command: "ls ~/.pi/agent/pi-adaptive" }).block, true);
  assert.equal(evaluateWorkspaceGuard(cwd, "read", { path: "a.txt" }).block, false);

  assert.equal(classifyInvocation("cargo test --offline").classification, "verification");
  assert.equal(classifyInvocation("cargo fmt --all -- --check").classification, "verification");
  assert.equal(classifyInvocation("cd sub && cargo clippy").classification, "verification");
  assert.equal(classifyInvocation("echo $(cargo test)").classification, "unknown");
  assert.equal(classifyInvocation("ls && cargo test").classification, "unknown");

  assert.equal(extractExitCode("exited with code 1\nexited with code 0"), 0);
  assert.equal(extractExitCode("exited with code 0", { timedOut: true }), null);
  assert.deepEqual(parseVerificationCounts("test result: ok. 12 passed; 0 failed; 2 ignored;"), { passed: 12, failed: 0, skipped: 2 });
  assert.equal(classifyVerificationFailure("SyntaxError: unexpected token"), "syntax_or_type_error");

  const obs = new ActionObserver(cwd);
  obs.begin("c1", "read", { path: "/etc/passwd", command: "secret-arg" });
  const receipt = obs.finish("c1", { taskId: "t1", toolName: "read", isError: false });
  assert.ok(receipt.targetRefs.some((r) => r.startsWith("path:external:")));
  assert.ok(!JSON.stringify(receipt).includes("/etc/passwd"));

  const id1 = computeWorkspaceIdentity(cwd);
  const ledger = new VerificationLedger(id1.digest, id1.digestComplete);
  const rec = ledger.record({ taskId: "t1", command: "cargo test", output: "test result: ok. 3 passed; 0 failed; 0 ignored;", isError: false, identity: id1 });
  assert.equal(ledger.hasCurrentPublicCheckPass(id1.digest), true);
  const store = new MemoryStore(":memory:");
  t.after(() => store.close());
  const mem = store.write({ projectId: "p1", kind: "fact", title: "x", body: "y" }, { projectId: "p1", actor: "root", actorRole: "root" });
  const ev = assessEvidence([{ kind: "memory", id: mem.id, revision: 1 }, { kind: "check", id: rec.id, digest: id1.digest }], { memoryStore: store, ledger, currentDigest: id1.digest });
  assert.equal(ev[0].status, "valid");
  assert.equal(ev[1].status, "valid");
  ledger.noteEdit();
  assert.equal(ledger.assess(id1.digest).validity, "stale_after_edit");
});

test("8. memory store FTS5/CJK, provenance, hard delete, diagnostics, indexer, aggregation, and recall", async (t) => {
  const store = new MemoryStore(":memory:");
  t.after(() => store.close());
  const rootCtx = { projectId: "p1", actor: "openai/gpt-4.1", actorRole: "root", provider: "openai", sessionId: "s1" };
  assert.throws(() => store.write({ projectId: "p1", kind: "observation", title: "o", body: "b" }, rootCtx), MemoryAuthorityError);
  assert.ok(redactSensitiveText("token=sk-1234567890abcdefghijklmnop").includes("[REDACTED"));
  assert.ok(extractSearchTokens("模型调度").includes("模型"));
  assert.ok(buildSafeFtsQuery('foo "bar"').includes('"foo"'));

  const d1 = store.write({ projectId: "p1", kind: "decision", title: "缓存策略", body: "使用非缓存 Token 统计并记录 旧版独占", entities: ["budget"] }, rootCtx);
  const d2 = store.write({ projectId: "p1", kind: "decision", title: "新缓存策略", body: "更新后的 非缓存 策略与 模型调度 指标", supersedesId: d1.id, entities: ["budget"] }, rootCtx);
  assert.equal(authorizedChain(store, d2.id, rootCtx).length, 2);
  store.write({ projectId: "p1", kind: "decision", title: "分叉", body: "fork", supersedesId: d1.id }, rootCtx);
  assert.equal(authorizedChain(store, d2.id, rootCtx), undefined);

  const retrieval = new MemoryRetrieval(store, new SearchDiagnosticsTracker());
  assert.equal(retrieval.search("旧版独占", rootCtx).hits.length, 0);
  const s1 = retrieval.search("模型调度", rootCtx);
  assert.ok(s1.hits.length >= 1);
  assert.equal(s1.hits[0].id, d2.id);
  const s2 = retrieval.search("模型调度", rootCtx);
  assert.equal(s2.diagnostics.cached, true);
  assert.equal(s2.diagnostics.repeated, true);

  const beforeDel = store.deletionRevision;
  assert.equal(store.delete(d1.id, rootCtx), true);
  assert.equal(store.deletionRevision, beforeDel + 1);

  const indexer = new DeterministicIndexer(store, "p1", { indexObservations: true });
  indexer.indexTraceEvent({ traceId: "tr", spanId: "sp1", taskId: "s1", resourceId: "google/flash", type: "consult", startedAt: 0, endedAt: 120, status: "completed", usage: { inputTokens: 20, outputTokens: 10, totalTokens: 30 } }, true);
  indexer.indexEvaluation(createEvaluation({ taskId: "s1", targetType: "agent", targetId: "agent-1", resourceId: "google/flash", outcome: "pass", criterion: "ok", evidenceRefs: [] }), true);
  await indexer.drainPassive();
  const agg = new MemoryAggregation(store, "p1").aggregate("resource");
  assert.equal(agg.smallSampleWarning, true);
  assert.equal(agg.rows[0].resourceId, "google/flash");

  assert.ok(new MemoryRecall(store).recall("策略", rootCtx, 4).length >= 1);
});

test("9. ProjectHistoryIndex O+G+J rebuild, ACL fail-closed, source-balanced BM25, and +/-1 neighbor read", (t) => {
  const { cwd, data, agent } = makeTempEnv(t);
  execFileSync("git", ["init"], { cwd, stdio: "ignore" });
  execFileSync("git", ["config", "user.email", "t@example.com"], { cwd, stdio: "ignore" });
  execFileSync("git", ["config", "user.name", "Test"], { cwd, stdio: "ignore" });
  writeFileSync(join(cwd, "README.md"), "# Guide\n\nAdaptive history alpha token.\n");
  execFileSync("git", ["add", "."], { cwd, stdio: "ignore" });
  execFileSync("git", ["commit", "-m", "init adaptive alpha"], { cwd, stdio: "ignore" });

  const sessionsDir = join(agent, "sessions");
  const nestedSessionsDir = join(sessionsDir, "encoded-cwd");
  mkdirSync(nestedSessionsDir, { recursive: true });
  writeFileSync(
    join(nestedSessionsDir, "sess-1.jsonl"),
    [
      JSON.stringify({ id: "m1", type: "message", message: { role: "user", content: [{ type: "text", text: "alpha step one" }] } }),
      JSON.stringify({ id: "m2-sib", parentId: "m1", type: "message", message: { role: "assistant", content: [{ type: "text", text: "sibling noise alpha" }] } }),
      JSON.stringify({ id: "m2", parentId: "m1", type: "message", message: { role: "assistant", content: [{ type: "thinking", thinking: "hidden alpha thought" }, { type: "text", text: "alpha step two api_key=sk-secret1234567890abcdef" }] } }),
      JSON.stringify({ id: "m3", parentId: "m2", type: "message", message: { role: "user", content: [{ type: "text", text: "alpha step three" }] } }),
    ].join("\n"),
  );

  const mem = new MemoryStore(":memory:");
  t.after(() => mem.close());
  mem.write({ projectId: "p1", kind: "decision", title: "Restricted alpha", body: "alpha secret decision", allowedProviders: ["anthropic"] }, { projectId: "p1", actor: "root", actorRole: "root" });

  const hIdx = new ProjectHistoryIndex({ indexPath: join(data, "history.sqlite"), cwd, projectId: "p1", memoryStore: mem, sessionsDir });
  t.after(() => hIdx.close());
  const built = hIdx.rebuild();
  assert.equal(built.ok, true);
  assert.ok(built.segments >= 4);

  const openRes = hIdx.search("alpha", { projectId: "p1", actor: "root", actorRole: "root", provider: "openai" }, { limit: 10 });
  assert.equal(openRes.status, "ok");
  assert.equal(openRes.rerank, "none");
  assert.ok(!openRes.hits.some((h) => h.title.includes("Restricted")));
  assert.ok(openRes.hits.some((h) => h.source === "session"));
  assert.ok(openRes.hits.some((h) => h.source === "git" || h.source === "markdown"));

  const anthRes = hIdx.search("alpha", { projectId: "p1", actor: "root", actorRole: "root", provider: "anthropic" }, { sources: ["knowledge"], limit: 5 });
  assert.equal(anthRes.hits.length, 1);

  const sessHit = openRes.hits.find((h) => h.source === "session" && h.snippet.includes("step two"));
  assert.ok(sessHit);
  assert.ok(!sessHit.snippet.includes("sk-secret"));
  const readSeg = hIdx.readSegment(sessHit.segmentId, { projectId: "p1", actor: "root", actorRole: "root", provider: "openai" }, 1);
  assert.equal(readSeg.status, "ok");
  assert.ok(readSeg.neighbors.length >= 1);
  assert.ok(!JSON.stringify(readSeg).includes("hidden alpha thought"));
  assert.ok(!JSON.stringify(readSeg).includes("sibling noise"));

  const deniedRead = hIdx.readSegment(anthRes.hits[0].segmentId, { projectId: "p1", actor: "root", actorRole: "root", provider: "openai" });
  assert.equal(deniedRead.status, "unavailable");
});

test("9b. unified history integrates file diffs, memory revisions and session sources with live authorization", (t) => {
  const { cwd, data, agent } = makeTempEnv(t);
  const sessionsDir = join(agent, "sessions");
  mkdirSync(join(sessionsDir, "encoded-cwd"), { recursive: true });
  writeFileSync(
    join(sessionsDir, "encoded-cwd", "session-unified.jsonl"),
    [
      JSON.stringify({ type: "session", id: "s", cwd }),
      JSON.stringify({ id: "u1", type: "message", message: { role: "user", content: [{ type: "text", text: "sessionbeacon first" }] } }),
      JSON.stringify({ id: "a1", parentId: "u1", type: "message", message: { role: "assistant", content: [{ type: "text", text: "sessionbeacon reply" }] } }),
    ].join("\n"),
  );

  const mem = new MemoryStore(":memory:");
  t.after(() => mem.close());
  const rootCtx = { projectId: "p1", actor: "openai/gpt-4.1", actorRole: "root", provider: "openai", sessionId: "s1" };
  const record = mem.write({ projectId: "p1", kind: "decision", title: "old memorybeacon", body: "alphaoldmemorytoken body" }, rootCtx);
  mem.revise(record.id, { title: "new memorybeacon", body: "alphanewmemorytoken body" }, { ...rootCtx, actor: "user", actorRole: "user" });
  assert.match(mem.revisionDiff(record.id, 1, 2), /-alphaoldmemorytoken body/);
  assert.match(mem.revisionDiff(record.id, 1, 2), /\+alphanewmemorytoken body/);

  const restricted = mem.write(
    { projectId: "p1", kind: "fact", title: "restricted memorybeacon", body: "restrictedoldtoken body", allowedProviders: ["anthropic"] },
    rootCtx,
  );
  mem.revise(restricted.id, { body: "restrictednewtoken body" }, { ...rootCtx, actor: "user", actorRole: "user" });

  const fileHistory = new ProjectHistoryStore({ cwd, baseDir: data });
  t.after(() => fileHistory.close());
  const commit = fileHistory.createCommit({
    workspace: cwd,
    reason: "checkpoint",
    sessionKey: "session-unified.jsonl",
    changes: [{
      file: join(cwd, "src", "delta.ts"),
      before: { content: Buffer.from("line one\nold delta line\n"), mode: 0o600 },
      after: { content: Buffer.from("line one\nnew delta line\n"), mode: 0o600 },
    }],
  });
  const after = commit.changes[0];
  assert.ok(after.afterHash);
  assert.ok(after.beforeHash);
  assert.match(after.patch, /-old delta line/);
  assert.match(after.patch, /\+new delta line/);
  const objectRow = fileHistory.db.prepare("SELECT format, base_hash FROM history_file_objects WHERE hash = ?").get(after.afterHash);
  assert.equal(objectRow.format, "diff");
  assert.equal(objectRow.base_hash, after.beforeHash);
  assert.equal(fileHistory.getContent(after.afterHash).toString("utf8"), "line one\nnew delta line\n");

  const hIdx = new ProjectHistoryIndex({
    indexPath: join(data, "unified-history.sqlite"),
    cwd,
    projectId: "p1",
    memoryStore: mem,
    fileHistory,
    sessionsDir,
  });
  t.after(() => hIdx.close());
  const built = hIdx.rebuild();
  assert.equal(built.ok, true);

  const fileRes = hIdx.search("delta", rootCtx, { sources: ["file"], limit: 5 });
  assert.equal(fileRes.status, "ok");
  assert.ok(fileRes.hits.some((h) => h.source === "file" && h.sourceRevision === after.afterHash));
  const fileSegment = hIdx.readSegment(fileRes.hits[0].segmentId, rootCtx, 0);
  assert.equal(fileSegment.status, "ok");
  assert.match(fileSegment.segment.text, /\+new delta line/);
  assert.equal(fileSegment.segment.metadata.commitId, commit.id);
  assert.equal(fileSegment.segment.metadata.afterHash, after.afterHash);

  const oldRevision = hIdx.search("alphaoldmemorytoken", rootCtx, { sources: ["memory_revision"], limit: 10 });
  assert.ok(oldRevision.hits.some((h) => h.source === "memory_revision" && h.seq === 1));
  const oldRead = hIdx.readSegment(oldRevision.hits.find((h) => h.seq === 1).segmentId, rootCtx, 0);
  assert.equal(oldRead.status, "ok");
  assert.equal(oldRead.validity, "changed");
  assert.match(oldRead.segment.text, /alphaoldmemorytoken body/);
  const newRevision = hIdx.search("alphanewmemorytoken", rootCtx, { sources: ["memory_revision"], limit: 10 });
  const newRead = hIdx.readSegment(newRevision.hits.find((h) => h.seq === 2).segmentId, rootCtx, 0);
  assert.equal(newRead.status, "ok");
  assert.equal(newRead.validity, "current");
  assert.match(newRead.segment.text, /Diff rev 1 -> rev 2/);

  const sessionRes = hIdx.search("sessionbeacon", rootCtx, { sources: ["session"], limit: 5 });
  assert.ok(sessionRes.hits.length >= 1);
  assert.ok(sessionRes.hits.every((h) => typeof h.sourceRevision === "string" && h.sourceRevision.length > 0));

  const denied = hIdx.search("restrictedoldtoken", rootCtx, { sources: ["memory_revision"], limit: 10 });
  assert.equal(denied.hits.length, 0);
  const allowedCtx = { ...rootCtx, provider: "anthropic" };
  const allowed = hIdx.search("restrictedoldtoken", allowedCtx, { sources: ["memory_revision"], limit: 10 });
  assert.ok(allowed.hits.length >= 1);
  const allowedSeg = hIdx.readSegment(allowed.hits[0].segmentId, allowedCtx, 0);
  assert.equal(allowedSeg.status, "ok");

  mem.delete(record.id, { ...rootCtx, actor: "user", actorRole: "user" });
  assert.equal(hIdx.search("alphaoldmemorytoken", rootCtx, { sources: ["memory_revision"], limit: 10 }).hits.length, 0);
  assert.equal(hIdx.readSegment(oldRead.segment.segmentId, rootCtx, 0).status, "unavailable");
});

test("10. /adaptive command, workbench, and TelemetryTracker.adaptive", async (t) => {
  const { cwd, data } = makeTempEnv(t);
  const { pi, commands, tools, emit } = makeMockPi();
  const tracker = new TelemetryTracker();
  const ctx = {
    cwd,
    model: { provider: "openai", id: "gpt-4.1", api: "openai-responses", contextWindow: 128000, maxTokens: 4096, cost: { input: 2, output: 8 } },
    scopedModels: [],
    hasUI: true,
    ui: { notify: () => {} },
    isProjectTrusted: () => true,
    modelRegistry: { getAvailable: () => [ctx.model] },
  };
  const handle = installAdaptive(pi, parseAdaptiveOptions({ projectHistoryIndex: true }), { cwd, baseDir: data });
  t.after(() => handle.dispose());
  tracker.adaptive = (c) => handle.telemetrySnapshot(c);
  await emit("session_start", {}, ctx);
  assert.ok(commands.adaptive);
  assert.equal(tools.list_peers, undefined);
  assert.equal(tools.wait_messages, undefined);
  assert.equal(tools.review_diff, undefined);
  assert.equal(tools.run_frame, undefined);
  await commands.adaptive.handler("status", ctx);
  const panel = await handle.workbench(ctx, "list", "", (en) => en);
  assert.ok(panel.rows.some((r) => r.action === "section"));
  assert.ok(panel.actions.some((a) => a.action === "adaptive:reset-health"));
  assert.ok(panel.actions.some((a) => a.action === "adaptive:history-index"));
  const snap = tracker.snapshot(pi, ctx);
  assert.equal(snap.adaptive.activeController, "openai/gpt-4.1");
  assert.equal(snap.adaptive.memory.safePaths, true);
});
