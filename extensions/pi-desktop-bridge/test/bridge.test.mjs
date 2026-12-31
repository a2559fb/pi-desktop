import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { createServer } from "node:http";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const BRIDGE_ENTRY = resolve(__dirname, "../src/index.ts");

test("session activity separates prompts and responses across UTF-8 chunks", async (t) => {
  const { sessionTimes } = await import("../src/session-times.ts");
  const dir = mkdtempSync(join(tmpdir(), "pi-session-times-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, "test.jsonl");
  const record = (role, timestamp, text = "") => JSON.stringify({ type: "message", message: { role, timestamp, text } });
  const records = [record("user", 11), record("assistant", 12, "中\u2028文\u2029".repeat(12000)), record("toolResult", 14)];
  writeFileSync(path, records.join("\n") + "\n{broken");
  assert.deepEqual(await sessionTimes([path]), [{ lastPromptMs: 11, lastResponseMs: 12 }]);
  writeFileSync(path, [...records, record("user", 21)].join("\n") + "\n");
  assert.deepEqual(await sessionTimes([path, join(dir, "missing")]), [
    { lastPromptMs: 21, lastResponseMs: 12 }, { lastPromptMs: 0, lastResponseMs: 0 },
  ]);
});

function createRpcClient(agentDir, cwd, session, confirm, select) {
  const sessionArgs = session ? ["--session", session] : ["--no-session"];
  const proc = spawn("pi", ["--mode", "rpc", ...sessionArgs, "-e", BRIDGE_ENTRY], {
    cwd,
    env: {
      ...process.env,
      PI_CODING_AGENT_DIR: agentDir,
      PI_DESKTOP_BRIDGE: "1",
      PI_OFFLINE: "1",
    },
    stdio: ["pipe", "pipe", "pipe"],
  });

  let stdoutBuf = Buffer.alloc(0);
  const responses = new Map();
  const bridgeResponses = new Map();
  const telemetryEvents = [];
  let stderr = "";

  proc.stderr.on("data", (chunk) => {
    stderr += chunk.toString("utf8");
  });

  proc.stdout.on("data", (chunk) => {
    stdoutBuf = Buffer.concat([stdoutBuf, chunk]);
    let nlIdx;
    while ((nlIdx = stdoutBuf.indexOf(0x0a)) !== -1) {
      let lineBuf = stdoutBuf.subarray(0, nlIdx);
      stdoutBuf = stdoutBuf.subarray(nlIdx + 1);
      if (lineBuf.length > 0 && lineBuf[lineBuf.length - 1] === 0x0d) {
        lineBuf = lineBuf.subarray(0, lineBuf.length - 1);
      }
      if (lineBuf.length === 0) continue;
      const record = JSON.parse(lineBuf.toString("utf8"));
      if (record.type === "response" && record.id && responses.has(record.id)) {
        const resolveFn = responses.get(record.id);
        responses.delete(record.id);
        resolveFn(record);
      } else if (record.type === "extension_ui_request" && record.method === "select" && select) {
        proc.stdin.write(`${JSON.stringify({ type: "extension_ui_response", id: record.id, value: select(record) })}\n`);
      } else if (record.type === "extension_ui_request" && record.method === "confirm" && confirm) {
        proc.stdin.write(`${JSON.stringify({ type: "extension_ui_response", id: record.id, confirmed: confirm(record) })}\n`);
      } else if (
        record.type === "extension_ui_request" &&
        record.method === "setStatus"
      ) {
        if (record.statusKey === "__pi_desktop__.resp" && record.statusText) {
          const parsed = JSON.parse(record.statusText);
          if (parsed.reqId && bridgeResponses.has(parsed.reqId)) {
            const resolveFn = bridgeResponses.get(parsed.reqId);
            bridgeResponses.delete(parsed.reqId);
            resolveFn(parsed);
          }
        } else if (record.statusKey === "__pi_desktop__.telemetry" && record.statusText) {
          telemetryEvents.push(JSON.parse(record.statusText));
        }
      }
    }
  });

  let seq = 0;
  function callRpc(cmd) {
    const id = `rpc-${++seq}`;
    return new Promise((resolveFn, rejectFn) => {
      const timer = setTimeout(() => {
        responses.delete(id);
        rejectFn(new Error(`RPC timeout for ${cmd.type}. stderr=${stderr}`));
      }, 10000);
      responses.set(id, (msg) => {
        clearTimeout(timer);
        resolveFn(msg);
      });
      proc.stdin.write(`${JSON.stringify({ id, ...cmd })}\n`);
    });
  }

  function callBridge(name, payload) {
    const reqId = `br-${++seq}`;
    const message = payload !== undefined
      ? `/desktop:${name} ${reqId} ${JSON.stringify(payload)}`
      : `/desktop:${name} ${reqId}`;
    const bridgePromise = new Promise((resolveFn, rejectFn) => {
      const timer = setTimeout(() => {
        bridgeResponses.delete(reqId);
        rejectFn(new Error(`Bridge timeout for ${name}. stderr=${stderr}`));
      }, 10000);
      bridgeResponses.set(reqId, (msg) => {
        clearTimeout(timer);
        resolveFn(msg);
      });
    });
    return callRpc({ type: "prompt", message }).then(async (promptResp) => {
      assert.equal(promptResp.success, true, `prompt failed: ${JSON.stringify(promptResp)}`);
      assert.equal(promptResp.data?.disposition, "handled", `expected handled: ${JSON.stringify(promptResp)}`);
      return bridgePromise;
    });
  }

  async function close() {
    proc.stdin.end();
    await new Promise((resolveFn) => {
      const timer = setTimeout(() => {
        proc.kill("SIGTERM");
        resolveFn();
      }, 3000);
      proc.once("exit", () => {
        clearTimeout(timer);
        resolveFn();
      });
    });
  }

  return { callRpc, callBridge, telemetryEvents, close, getStderr: () => stderr };
}

test("bridge analytics aggregation handles assistant, toolCall, usage, compaction", async () => {
  const { aggregateFiles, localDayKey } = await import("../src/analytics-core.ts");
  const tempDir = mkdtempSync(join(tmpdir(), "pi-desktop-analytics-"));
  try {
    const nowMs = Date.now();
    const todayIso = new Date(nowMs).toISOString();
    const oldMs = nowMs - 40 * 24 * 60 * 60 * 1000;
    const oldIso = new Date(oldMs).toISOString();
    const file = join(tempDir, "session.jsonl");
    const lines = [
      { type: "session", version: 3, id: "s1", timestamp: oldIso, cwd: "/proj/a" },
      { type: "message", id: "m1", parentId: null, timestamp: todayIso, message: { role: "user", content: "hi", timestamp: nowMs } },
      {
        type: "message",
        id: "m2",
        parentId: "m1",
        timestamp: todayIso,
        message: {
          role: "assistant",
          provider: "anthropic",
          model: "claude-sonnet",
          content: [
            { type: "toolCall", id: "t1", name: "read", arguments: {} },
            { type: "toolCall", id: "t2", name: "bash", arguments: {} },
          ],
          usage: {
            input: 1000,
            output: 200,
            cacheRead: 3000,
            cacheWrite: 0,
            totalTokens: 4200,
            cost: { input: 0.01, output: 0.02, cacheRead: 0.003, cacheWrite: 0, total: 0.033 },
          },
          timestamp: nowMs,
        },
      },
      {
        type: "compaction",
        id: "c1",
        parentId: "m2",
        timestamp: todayIso,
        summary: "sum",
        firstKeptEntryId: "m2",
        tokensBefore: 4200,
        usage: {
          input: 500,
          output: 100,
          cacheRead: 0,
          cacheWrite: 0,
          totalTokens: 600,
          cost: { input: 0.005, output: 0.005, cacheRead: 0, cacheWrite: 0, total: 0.01 },
        },
      },
      {
        type: "usage",
        id: "u1",
        parentId: "c1",
        timestamp: todayIso,
        kind: "cache_warm",
        provider: "anthropic",
        model: "claude-sonnet",
        usage: {
          input: 0,
          output: 0,
          cacheRead: 1000,
          cacheWrite: 0,
          totalTokens: 1000,
          cost: { input: 0, output: 0, cacheRead: 0.001, cacheWrite: 0, total: 0.001 },
        },
      },
      {
        type: "message",
        id: "old1",
        parentId: null,
        timestamp: oldIso,
        message: {
          role: "assistant",
          provider: "openai",
          model: "gpt-4",
          content: [],
          usage: {
            input: 100,
            output: 50,
            cacheRead: 0,
            cacheWrite: 0,
            totalTokens: 150,
            cost: { input: 0.01, output: 0.01, cacheRead: 0, cacheWrite: 0, total: 0.02 },
          },
          timestamp: oldMs,
        },
      },
    ];
    writeFileSync(file, lines.map((l) => JSON.stringify(l)).join("\n") + "\n{malformed\n");

    const res30d = aggregateFiles([{ path: file, cwd: "/proj/a" }], { range: "30d", nowMs });
    assert.equal(res30d.totals.sessions, 1);
    assert.equal(res30d.totals.userMessages, 1);
    assert.equal(res30d.totals.assistantMessages, 1);
    assert.equal(res30d.totals.toolCalls, 2);
    assert.equal(res30d.totals.totalTokens, 5800);
    assert.ok(Math.abs(res30d.totals.costTotal - 0.044) < 1e-6);
    assert.equal(res30d.daily[0].day, localDayKey(nowMs));
    assert.equal(res30d.topTools.length, 2);
    assert.ok(Math.abs(res30d.today.costTotal - 0.044) < 1e-6);

    const resAll = aggregateFiles([{ path: file, cwd: "/proj/a" }], { range: "all", nowMs });
    assert.equal(resAll.totals.totalTokens, 5950);
    assert.ok(Math.abs(resAll.totals.costTotal - 0.064) < 1e-6);
    assert.equal(resAll.byModel.length, 2);
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
});

test("config merge preserves unknown keys", async () => {
  const { mergePreservingUnknown } = await import("../src/config-core.ts");
  const existing = {
    deviceId: "dev-123",
    lastChangelogVersion: "1.12.0",
    compaction: { enabled: true, reserveTokens: 16384, customUnknown: 42 },
  };
  const merged = mergePreservingUnknown(existing, {
    defaultThinkingLevel: "high",
    compaction: { reserveTokens: 8192 },
  });
  assert.equal(merged.deviceId, "dev-123");
  assert.equal(merged.lastChangelogVersion, "1.12.0");
  assert.equal(merged.defaultThinkingLevel, "high");
  assert.equal(merged.compaction.enabled, true);
  assert.equal(merged.compaction.reserveTokens, 8192);
  assert.equal(merged.compaction.customUnknown, 42);
});

test("models-core handles provider/model upsert, overrides, thinkingLevelMap, and enabledModels", async () => {
  const {
    upsertProviderConfig,
    upsertModelConfig,
    resetModelOverride,
    deleteCustomModel,
    computeNextEnabledModels,
    updateModelThinkingLevel,
  } = await import("../src/models-core.ts");

  let doc = { unknownRoot: true };
  doc = upsertProviderConfig(doc, {
    id: "my-proxy",
    name: "My Proxy",
    baseUrl: "https://proxy.example/v1",
    api: "openai-completions",
    apiKey: "$MY_KEY",
    authHeader: true,
  });
  assert.equal(doc.unknownRoot, true);
  assert.equal(doc.providers["my-proxy"].apiKey, "$MY_KEY");

  doc = upsertModelConfig(doc, {
    provider: "my-proxy",
    id: "r1",
    name: "R1 Custom",
    isCustom: true,
    reasoning: true,
    input: ["text", "image"],
    contextWindow: 256000,
    maxTokens: 32768,
    cost: { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 0 },
    thinkingLevelMap: { minimal: null, xhigh: "extra_high" },
  });
  assert.equal(doc.providers["my-proxy"].models.length, 1);
  assert.equal(doc.providers["my-proxy"].models[0].thinkingLevelMap.xhigh, "extra_high");
  assert.equal(doc.providers["my-proxy"].models[0].thinkingLevelMap.minimal, null);

  doc = upsertModelConfig(doc, {
    provider: "anthropic",
    id: "claude-sonnet-4",
    isCustom: false,
    reasoning: true,
    input: ["text", "image"],
    contextWindow: 200000,
    maxTokens: 16384,
    thinkingLevelMap: { max: "max" },
  });
  assert.equal(doc.providers.anthropic.modelOverrides["claude-sonnet-4"].thinkingLevelMap.max, "max");

  doc = resetModelOverride(doc, "anthropic", "claude-sonnet-4");
  assert.equal(doc.providers.anthropic.modelOverrides, undefined);

  doc = deleteCustomModel(doc, "my-proxy", "r1");
  assert.equal(doc.providers["my-proxy"].models, undefined);

  const enabled1 = computeNextEnabledModels(undefined, ["a/1", "a/2", "b/1"], [{ key: "a/2", enabled: false }]);
  assert.deepEqual(enabled1.sort(), ["a/1", "b/1"]);

  let settings = {};
  settings = updateModelThinkingLevel(settings, "a", "1", "high");
  assert.equal(settings.modelThinkingLevels["a/1"], "high");
  settings = updateModelThinkingLevel(settings, "a", "1", "inherit");
  assert.equal(settings.modelThinkingLevels, undefined);
});

test("git HEAD parsing handles branches, tags, and detached HEAD", async () => {
  const { parseGitHeadContent } = await import("../src/git.ts");
  assert.equal(parseGitHeadContent("ref: refs/heads/main\n"), "main");
  assert.equal(parseGitHeadContent("ref: refs/heads/feat/desktop-ui\n"), "feat/desktop-ui");
  assert.equal(parseGitHeadContent("ref: refs/tags/v1.0.0\n"), "tag:v1.0.0");
  assert.equal(parseGitHeadContent("abcdef1234567890abcdef1234567890abcdef12\n"), "abcdef1");
});

function enterExecution(content) {
  return {content, tool_calls:[{index:0,id:"call_exec",type:"function",function:{
    name:"switch_mode",arguments:JSON.stringify({mode:"execute"})
  }}]};
}

test("live Orchestrator projects each physical identity into provider requests", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-rpc-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const requests = [];
  let largeStage = 0, smallStage = 0;
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const lastUser = request.messages.findLast(m=>m.role==="user");
    const isSmall = JSON.stringify(lastUser?.content).includes("small task");
    let delta, finish;
    if (isSmall) {
      if (smallStage++ === 0) {
        delta = {tool_calls:[{index:0,id:"call_write",type:"function",function:{
          name:"write",arguments:JSON.stringify({path:"small.txt",content:"ok"})
        }}]};
        finish = "tool_calls";
      } else { delta = {content:"small done"}; finish = "stop"; }
    } else if (largeStage++ === 0) {
      delta = enterExecution(""); finish = "tool_calls";
    } else {
      const to = largeStage === 2 ? "review" : undefined;
      if (to) {
        delta = {tool_calls:[{index:0,id:"call_"+to,type:"function",function:{
          name:"switch_mode",arguments:JSON.stringify({mode:to})
        }}]};
        finish = "tool_calls";
      } else { delta = {content:"done"}; finish = "stop"; }
    }
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},finish]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const windows = {a:8192,b:16384,c:16000};
  const models = ["a","b","c"].map(id => ({id,name:id,reasoning:true,contextWindow:windows[id],maxTokens:4096}));
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({defaultProvider:"fixture",defaultModel:"b"}));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a",review:"fixture/c"},efforts:{plan:"high",executor:"high"}}}));
  const client = createRpcClient(agent,dir);
  try {
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    const preview = (await client.callBridge("ping")).data.telemetry.orchestration;
    assert.equal(preview.thinkingLevel,"high");
    assert.equal(preview.model,"fixture/a");
    assert.deepEqual(preview.plan.levels,["off","minimal","low","medium","high"]);
    assert.equal(preview.plan.override,undefined);
    assert.equal((await client.callBridge("workbench",{action:"models:effort",input:"low"})).data.text,"");
    const adjusted = (await client.callBridge("ping")).data.telemetry.orchestration;
    assert.equal(adjusted.model,"fixture/a");
    assert.equal(adjusted.thinkingLevel,"low");
    assert.equal(adjusted.plan.override,"low");
    await client.callRpc({type:"prompt",message:"test team"});
    for (let i=0;i<100 && (await client.callRpc({type:"get_state"})).data.isStreaming;i++) await delay(30);
    assert.deepEqual(requests.map(r=>r.model),["a","b","a"]);
    for (const [i,r] of requests.entries()) {
      const system = JSON.stringify(r.messages.filter(m=>["system","developer"].includes(m.role)));
      assert.ok(system.includes("fixture/"+r.model+". Current mode: "+["plan","execute","review"][i]),system);
      assert.ok(system.includes("Thinking effort: "+["low","high","low"][i]),system);
      const modeTool = r.tools.find(t=>t.function.name==="switch_mode").function;
      assert.match(modeTool.description, /not to delegate unfinished investigation or design/);
      assert.deepEqual(Object.keys(modeTool.parameters.properties), ["mode"]);
      if (i === 0) {
        assert.match(system, /stay in plan and continue the work/);
        assert.match(system, /without rediscovering the design/);
      } else if (i === 1) {
        assert.match(system, /return to plan rather than guessing or redesigning here/);
        assert.doesNotMatch(system, /Planning owns the investigation/);
      }
    }
    assert.match(JSON.stringify(requests[1].messages), /execute mode active/);
    assert.equal((await client.callRpc({type:"get_state"})).data.model.provider,"pi-harness");
    // A small task writes and finishes on the planning model without a handoff.
    await client.callRpc({type:"prompt",message:"small task"});
    for (let i=0;i<100 && (requests.length<5 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(30);
    assert.deepEqual(requests.slice(3).map(r=>r.model),["a","a"]);
    assert.equal(readFileSync(join(dir,"small.txt"),"utf8"),"ok");
    const last = requests.at(-1);
    assert.ok(JSON.stringify(last.messages).includes("Current mode: plan"));
    assert.ok(JSON.stringify(last.messages).includes("Thinking effort: low"));
    assert.equal((await client.callBridge("workbench",{action:"models:effort",input:"inherit"})).data.text,"");
    const restored = (await client.callBridge("ping")).data.telemetry.orchestration;
    assert.equal(restored.thinkingLevel,"high");
    assert.equal(restored.plan.override,undefined);
  } finally { await client.close(); }
});

test("live Orchestrator resumes interrupted work and starts fresh after a manual model switch", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-resume-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const requests = [];
  let executorAbortSeen = false;
  let resolveExecutorSeen, resolveSwitchSeen;
  const executorSeen = new Promise(resolve => { resolveExecutorSeen = resolve; });
  const switchSeen = new Promise(resolve => { resolveSwitchSeen = resolve; });
  let switchExecutorSeen = false;
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const system = JSON.stringify(request.messages.filter(m=>["system","developer"].includes(m.role)));
    const lastUser = request.messages.findLast(m=>m.role==="user");
    const text = JSON.stringify(lastUser?.content);
    const role = system.match(/Current mode: (plan|execute|review)/)?.[1];
    let delta, finish;
    if (!role) {
      delta = {content:"physical done"}; finish = "stop";
    } else if (role === "execute" && text.includes("abort task") && !executorAbortSeen) {
      executorAbortSeen = true;
      resolveExecutorSeen();
      await delay(600);
      if (!res.destroyed && !res.writableEnded) res.end();
      return;
    } else if (role === "execute" && text.includes("switch mid") && !switchExecutorSeen) {
      switchExecutorSeen = true;
      resolveSwitchSeen();
      await delay(300);
      delta = {tool_calls:[{index:0,id:"call_read",type:"function",function:{name:"read",arguments:JSON.stringify({path:"missing.txt"})}}]};
      finish = "tool_calls";
    } else if (role === "plan" && (text.includes("abort task") || text.includes("switch mid"))) {
      delta = enterExecution("Apply the agreed migration plan and check both clients.");
      finish = "tool_calls";
    } else if (role === "execute") {
      delta = {tool_calls:[{index:0,id:"call_review",type:"function",function:{name:"switch_mode",arguments:JSON.stringify({mode:"review"})}}]};
      finish = "tool_calls";
    } else if (role === "review") {
      delta = {content:"review done"}; finish = "stop";
    } else {
      delta = {content:"fresh plan done"}; finish = "stop";
    }
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},finish]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const models = ["a","b"].map(id => ({id,name:id,reasoning:false,contextWindow:32000,maxTokens:1024}));
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({defaultProvider:"fixture",defaultModel:"b"}));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a"}}}));
  const client = createRpcClient(agent,dir);
  try {
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    await client.callRpc({type:"prompt",message:"abort task"});
    await Promise.race([executorSeen, delay(5000).then(() => { throw new Error("executor request not observed"); })]);
    await client.callRpc({type:"abort"});
    for (let i=0;i<100 && (await client.callRpc({type:"get_state"})).data.isStreaming;i++) await delay(20);
    const beforeContinue = requests.length;
    await client.callRpc({type:"prompt",message:"continue"});
    for (let i=0;i<100 && (requests.length < beforeContinue + 2 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(20);
    const resumed = requests.slice(beforeContinue);
    assert.deepEqual(resumed.map(r=>r.model),["b","a"]);
    assert.ok(JSON.stringify(resumed[0].messages).includes("Current mode: execute"));
    assert.ok(JSON.stringify(resumed[1].messages).includes("Current mode: review"));
    // Switching to a single physical model drops orchestrator tools and instructions.
    assert.equal((await client.callRpc({type:"set_model",provider:"fixture",modelId:"b"})).success,true);
    const beforePhysical = requests.length;
    await client.callRpc({type:"prompt",message:"physical task"});
    for (let i=0;i<100 && (requests.length <= beforePhysical || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(20);
    const physical = requests.at(-1);
    assert.ok(!physical.tools.some(t=>t.function.name==="switch_mode"));
    assert.ok(!JSON.stringify(physical.messages.filter(m=>["system","developer"].includes(m.role))).includes("Current mode:"));
    // Switching back starts in plan rather than restoring the old review role.
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    const beforeFresh = requests.length;
    await client.callRpc({type:"prompt",message:"fresh task"});
    for (let i=0;i<100 && (requests.length <= beforeFresh || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(20);
    const fresh = requests.at(-1);
    assert.equal(fresh.model,"a");
    assert.ok(JSON.stringify(fresh.messages).includes("Current mode: plan"));
    assert.ok(fresh.tools.some(t=>t.function.name==="switch_mode"));
    // Switching to a physical model while a routed request is still in flight
    // must not leave the cached orchestrator role prompt on tool continuations.
    const beforeSwitch = requests.length;
    await client.callRpc({type:"prompt",message:"switch mid task"});
    await Promise.race([switchSeen, delay(5000).then(() => { throw new Error("switch request not observed"); })]);
    assert.equal((await client.callRpc({type:"set_model",provider:"fixture",modelId:"b"})).success,true);
    for (let i=0;i<150 && (requests.length < beforeSwitch + 2 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(20);
    const switched = requests.at(-1);
    assert.ok(!switched.tools.some(t=>t.function.name==="switch_mode"));
    const switchedSystem = JSON.stringify(switched.messages.filter(m=>["system","developer"].includes(m.role)));
    assert.ok(!switchedSystem.includes("Current mode:"));
    assert.ok(switchedSystem.includes("You are powered by the model b"), switchedSystem.slice(0,500));
  } finally { await client.close(); }
});

test("live Orchestrator projects a compact planning view while keeping the raw branch", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-context-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const requests = [];
  const oldHuge = ("OLD_CONTEXT_".repeat(10) + "\n").repeat(380) + "OLD_KEEP_END";
  const recentHuge = ("RECENT_KEEP_".repeat(10) + "\n").repeat(380) + "RECENT_KEEP_END";
  writeFileSync(join(dir,"old.txt"),oldHuge);
  writeFileSync(join(dir,"recent.txt"),recentHuge);
  let executorTurns = 0, reviewTurns = 0;
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const system = JSON.stringify(request.messages.filter(m=>["system","developer"].includes(m.role)));
    let delta, finish;
    if (system.includes("context summarization assistant")) {
      delta = {content:"CONDENSED SHARED SUMMARY"}; finish = "stop";
    } else if (system.includes("Current mode: plan")) {
      delta = enterExecution("Apply the agreed migration plan and check both clients.");
      finish = "tool_calls";
    } else if (system.includes("Current mode: execute")) {
      executorTurns++;
      if (executorTurns === 1) {
        delta = {tool_calls:[{index:0,id:"call_read_old",type:"function",function:{name:"read",arguments:JSON.stringify({path:"old.txt"})}}]};
        finish = "tool_calls";
      } else if (executorTurns === 2) {
        delta = {tool_calls:[{index:0,id:"call_read_recent",type:"function",function:{name:"read",arguments:JSON.stringify({path:"recent.txt"})}}]};
        finish = "tool_calls";
      } else if (executorTurns === 3) {
        delta = {tool_calls:[
          {index:0,id:"call_read_recent2",type:"function",function:{name:"read",arguments:JSON.stringify({path:"recent.txt"})}},
          {index:1,id:"call_read_recent3",type:"function",function:{name:"read",arguments:JSON.stringify({path:"recent.txt"})}},
        ]};
        finish = "tool_calls";
      } else if (executorTurns === 4) {
        delta = {tool_calls:[{index:0,id:"call_review",type:"function",function:{name:"switch_mode",arguments:JSON.stringify({mode:"review"})}}]};
        finish = "tool_calls";
      } else {
        delta = {content:"improvement done"}; finish = "stop";
      }
    } else if (system.includes("Current mode: review")) {
      reviewTurns++;
      if (reviewTurns === 1) {
        const id = JSON.stringify(request.messages).match(/read: old\.txt \[result:([^\]]+)\]/)?.[1];
        delta = {tool_calls:[{index:0,id:"call_recover",type:"function",function:{name:"branch_read",arguments:JSON.stringify({id,limit:80})}}]};
        finish = "tool_calls";
      } else if (reviewTurns === 2) {
        delta = {tool_calls:[{index:0,id:"call_improve",type:"function",function:{name:"switch_mode",arguments:JSON.stringify({mode:"execute"})}}]};
        finish = "tool_calls";
      } else {
        delta = {content:"review accepted"}; finish = "stop";
      }
    } else if (!system.includes("Current mode:")) {
      delta = {content:"MANUAL_HISTORY_ANSWER"}; finish = "stop";
    } else {
      throw new Error("unexpected request: " + system.slice(0,200));
    }
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},finish]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const models = [
    {id:"a",name:"plan-small",reasoning:false,contextWindow:34000,maxTokens:512},
    {id:"b",name:"exec-large",reasoning:false,contextWindow:200000,maxTokens:2048},
  ];
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({
    defaultProvider:"fixture",defaultModel:"b",retry:{enabled:false},
    compaction:{enabled:true},
  }));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a",executor:"fixture/b"}},memory:{enabled:true}}));
  const client = createRpcClient(agent,dir);
  try {
    // Existing manual history on the same executor model must not be mistaken
    // for execution work once the session switches to Orchestrator.
    await client.callRpc({type:"prompt",message:"manual history question"});
    for (let i=0;i<100 && (requests.length < 1 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(20);
    assert.equal(requests.length,1);
    assert.equal(requests[0].model,"b");
    assert.ok(!JSON.stringify(requests[0].messages).includes("Current mode:"));
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    await client.callRpc({type:"prompt",message:"context task"});
    for (let i=0;i<250 && (requests.length < 9 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(30);
    const systemOf = r => JSON.stringify(r.messages.filter(m=>["system","developer"].includes(m.role)));
    const summaryRequests = requests.filter(r=>systemOf(r).includes("context summarization assistant"));
    assert.equal(summaryRequests.length,0);
    const roleRequests = requests.filter(r=>systemOf(r).includes("Current mode:"));
    assert.deepEqual(roleRequests.map(r=>r.model),["a","b","b","b","b","a","a","b"]);
    assert.ok(systemOf(roleRequests[5]).includes("Current mode: review"));
    assert.match(JSON.stringify(roleRequests[6].messages.at(-1)), /OLD_CONTEXT_/);
    assert.ok(systemOf(roleRequests[7]).includes("Current mode: execute"));
    // Planning/review receive a deterministic role projection: user requests,
    // planning/review messages, and a compact executor ledger without raw output.
    const reviewSent = JSON.stringify(roleRequests[5].messages);
    assert.ok(roleRequests[5].messages.some(message => message.role === "assistant" && JSON.stringify(message.content ?? "").includes("MANUAL_HISTORY_ANSWER")));
    assert.ok(reviewSent.includes("Role-scoped context"));
    assert.ok(reviewSent.includes("read: old.txt"));
    assert.ok(reviewSent.includes("read: recent.txt"));
    assert.ok(reviewSent.includes("Mode: execute -> review"));
    assert.ok(!reviewSent.includes("OLD_KEEP_END"));
    assert.ok(!reviewSent.includes("RECENT_KEEP_END"));
    assert.ok(reviewSent.length < JSON.stringify(roleRequests[7].messages).length / 5);
    // The executor keeps the full raw history within its larger window.
    const executorSent = JSON.stringify(roleRequests[7].messages);
    assert.ok(executorSent.includes("OLD_KEEP_END"));
    assert.ok(executorSent.includes("RECENT_KEEP_END"));
    // Raw branch history and tree stay intact; planning projection does not
    // trigger shared-branch compaction.
    const entries = (await client.callRpc({type:"get_entries"})).data.entries;
    assert.ok(!entries.some(entry => entry.type === "compaction"));
    const rawEntries = JSON.stringify(entries);
    const result = entries.find(e => e.message?.toolCallId === "call_read_old");
    assert.ok(result && reviewSent.includes("[result:" + result.id + "]"));
    assert.ok(rawEntries.includes("MANUAL_HISTORY_ANSWER"));
    assert.ok(rawEntries.includes("OLD_KEEP_END"));
    assert.ok(rawEntries.includes("RECENT_KEEP_END"));
  } finally { await client.close(); }
});

test("live Orchestrator lets planning compact naturally and keeps the raw branch searchable", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-natural-compact-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const requests = [];
  const oldPlan = "OLD_PLAN_UNIQUE " + ("OLD_PLAN_BODY_".repeat(10) + "\n").repeat(380) + "OLD_PLAN_END";
  const recentPlan = ("RECENT_PLAN_BODY_".repeat(10) + "\n").repeat(380) + "RECENT_PLAN_END";
  writeFileSync(join(dir,"old-plan.txt"),oldPlan);
  writeFileSync(join(dir,"recent-plan.txt"),recentPlan);
  let planTurns = 0;
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const system = JSON.stringify(request.messages.filter(m=>["system","developer"].includes(m.role)));
    let delta, finish;
    if (system.includes("context summarization assistant")) {
      delta = {content:"NATURAL_PLAN_SUMMARY"}; finish = "stop";
    } else if (system.includes("Current mode: plan")) {
      planTurns++;
      if (planTurns === 1) {
        delta = {tool_calls:[{index:0,id:"call_read_old_plan",type:"function",function:{name:"read",arguments:JSON.stringify({path:"old-plan.txt"})}}]};
        finish = "tool_calls";
      } else if (planTurns === 2) {
        delta = {tool_calls:[{index:0,id:"call_read_recent_plan",type:"function",function:{name:"read",arguments:JSON.stringify({path:"recent-plan.txt"})}}]};
        finish = "tool_calls";
      } else if (planTurns === 3) {
        delta = {tool_calls:[{index:0,id:"call_search_old",type:"function",function:{name:"branch_search",arguments:JSON.stringify({query:"OLD_PLAN_UNIQUE"})}}]};
        finish = "tool_calls";
      } else {
        delta = {content:"plan searched raw history"}; finish = "stop";
      }
    } else {
      throw new Error("unexpected request: " + system.slice(0,200));
    }
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},finish]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const models = [
    {id:"a",name:"plan-small",reasoning:false,contextWindow:34000,maxTokens:512},
    {id:"b",name:"exec-large",reasoning:false,contextWindow:200000,maxTokens:2048},
  ];
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({defaultProvider:"fixture",defaultModel:"b",retry:{enabled:false},compaction:{enabled:true}}));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a",executor:"fixture/b"}},memory:{enabled:true}}));
  const client = createRpcClient(agent,dir);
  try {
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    await client.callRpc({type:"prompt",message:"natural planning compaction task"});
    for (let i=0;i<300 && (requests.length < 5 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(30);
    const systemOf = r => JSON.stringify(r.messages.filter(m=>["system","developer"].includes(m.role)));
    const summaryRequests = requests.filter(r=>systemOf(r).includes("context summarization assistant"));
    assert.ok(summaryRequests.length >= 1);
    assert.ok(summaryRequests.every(r=>r.model==="b"), JSON.stringify(summaryRequests.map(r=>r.model)));
    const roleRequests = requests.filter(r=>systemOf(r).includes("Current mode: plan"));
    assert.ok(roleRequests.length >= 4);
    assert.ok(roleRequests.every(r=>r.model==="a"));
    const postSummary = roleRequests.filter(r=>JSON.stringify(r.messages).includes("NATURAL_PLAN_SUMMARY"));
    assert.ok(postSummary.length >= 2);
    assert.ok(!JSON.stringify(postSummary[0].messages).includes("OLD_PLAN_UNIQUE"));
    assert.ok(postSummary.slice(1).some(r=>JSON.stringify(r.messages).includes("OLD_PLAN_UNIQUE")), "planning should recover compacted raw history via branch_search");
    const entries = (await client.callRpc({type:"get_entries"})).data.entries;
    assert.ok(entries.some(entry => entry.type === "compaction"));
    assert.ok(JSON.stringify(entries).includes("OLD_PLAN_UNIQUE"));
  } finally { await client.close(); }
});

test("live Orchestrator keeps a long request on a 272K planner after 500K execution", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-context-real-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const requests = [];
  const requirement = "USER_START_" + "a".repeat(40000) + "USER_MIDDLE" + "b".repeat(40000) + "USER_END";
  const rawWork = "EXEC_RAW_FILE_".repeat(2000) + "EXEC_RAW_FILE_END";
  writeFileSync(join(dir,"work.txt"),rawWork);
  let executorTurns = 0;
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const system = JSON.stringify(request.messages.filter(m=>["system","developer"].includes(m.role)));
    let delta, finish;
    if (system.includes("context summarization assistant")) {
      throw new Error("unexpected summarization request");
    } else if (system.includes("Current mode: plan")) {
      delta = enterExecution("Apply the agreed migration plan and check both clients.");
      finish = "tool_calls";
    } else if (system.includes("Current mode: execute")) {
      executorTurns++;
      if (executorTurns === 1) {
        delta = {tool_calls:[{index:0,id:"call_read_work",type:"function",function:{name:"read",arguments:JSON.stringify({path:"work.txt"})}}]};
      } else {
        delta = {tool_calls:[{index:0,id:"call_review",type:"function",function:{name:"switch_mode",arguments:JSON.stringify({mode:"review"})}}]};
      }
      finish = "tool_calls";
    } else if (system.includes("Current mode: review")) {
      delta = {content:"review accepted"}; finish = "stop";
    } else {
      throw new Error("unexpected request: " + system.slice(0,200));
    }
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},finish]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const models = [
    {id:"a",name:"plan-272k",reasoning:false,contextWindow:272000,maxTokens:8192},
    {id:"b",name:"exec-500k",reasoning:false,contextWindow:500000,maxTokens:16384},
  ];
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({defaultProvider:"fixture",defaultModel:"b",retry:{enabled:false},compaction:{enabled:true}}));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a",executor:"fixture/b"}}}));
  const client = createRpcClient(agent,dir);
  try {
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    await client.callRpc({type:"prompt",message:requirement});
    for (let i=0;i<250 && (requests.length < 4 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(30);
    assert.deepEqual(requests.map(r=>r.model),["a","b","b","a"]);
    const maxTokensOf = request => request.max_completion_tokens ?? request.max_tokens;
    assert.equal(maxTokensOf(requests[0]),8192);
    assert.equal(maxTokensOf(requests[3]),8192);
    const reviewSent = JSON.stringify(requests[3].messages);
    assert.ok(reviewSent.includes("USER_MIDDLE"));
    assert.ok(reviewSent.includes("USER_END"));
    assert.ok(reviewSent.includes("Role-scoped context"));
    assert.ok(reviewSent.includes("read: work.txt"));
    assert.ok(!reviewSent.includes("EXEC_RAW_FILE_END"));
    const executorSent = JSON.stringify(requests[2].messages);
    assert.ok(executorSent.includes("USER_MIDDLE"));
    assert.ok(executorSent.includes("EXEC_RAW_FILE_END"));
    const entries = (await client.callRpc({type:"get_entries"})).data.entries;
    assert.ok(!entries.some(entry => entry.type === "compaction"));
    assert.ok(JSON.stringify(entries).includes("EXEC_RAW_FILE_END"));
  } finally { await client.close(); }
});

test("live Orchestrator uses the larger team model for compaction before a smaller executor", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-context-reverse-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const requests = [];
  const oldHuge = ("OLD_REVERSE_".repeat(10) + "\n").repeat(380) + "OLD_REVERSE_END";
  const recentHuge = ("RECENT_REV_".repeat(10) + "\n").repeat(380) + "RECENT_REVERSE_END";
  writeFileSync(join(dir,"old.txt"),oldHuge);
  writeFileSync(join(dir,"recent.txt"),recentHuge);
  let planTurns = 0;
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const system = JSON.stringify(request.messages.filter(m=>["system","developer"].includes(m.role)));
    let delta, finish;
    if (system.includes("context summarization assistant")) {
      delta = {content:"REVERSE CONDENSED SUMMARY"}; finish = "stop";
    } else if (system.includes("Current mode: plan")) {
      planTurns++;
      if (planTurns === 1) {
        delta = {tool_calls:[{index:0,id:"call_read_old",type:"function",function:{name:"read",arguments:JSON.stringify({path:"old.txt"})}}]};
      } else if (planTurns === 2) {
        delta = {tool_calls:[{index:0,id:"call_read_recent",type:"function",function:{name:"read",arguments:JSON.stringify({path:"recent.txt"})}}]};
      } else {
        delta = enterExecution("Compare old.txt with recent.txt and verify the retained changes.");
      }
      finish = "tool_calls";
    } else if (system.includes("Current mode: execute")) {
      delta = {content:"executor accepted"}; finish = "stop";
    } else {
      throw new Error("unexpected request: " + system.slice(0,200));
    }
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},finish]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const models = [
    {id:"a",name:"plan-large",reasoning:false,contextWindow:200000,maxTokens:2048},
    {id:"b",name:"exec-small",reasoning:false,contextWindow:34000,maxTokens:512},
  ];
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({
    defaultProvider:"fixture",defaultModel:"b",retry:{enabled:false},
    compaction:{enabled:true},
  }));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a",executor:"fixture/b"}}}));
  const client = createRpcClient(agent,dir);
  try {
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    await client.callRpc({type:"prompt",message:"reverse context task"});
    for (let i=0;i<250 && (requests.filter(r=>JSON.stringify(r.messages).includes("context summarization assistant")).length < 1 || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(30);
    const summaryRequests = requests.filter(r=>JSON.stringify(r.messages).includes("context summarization assistant"));
    assert.ok(summaryRequests.length >= 1);
    assert.ok(summaryRequests.every(r=>r.model==="a"), JSON.stringify(summaryRequests.map(r=>r.model)));
    const roleRequests = requests.filter(r=>!JSON.stringify(r.messages).includes("context summarization assistant"));
    assert.deepEqual(roleRequests.map(r=>r.model),["a","a","a","b"]);
    const executorRequest = JSON.stringify(roleRequests[3].messages);
    assert.ok(executorRequest.includes("REVERSE CONDENSED SUMMARY"));
    assert.ok(executorRequest.includes("RECENT_REVERSE_END"));
    assert.ok(!executorRequest.includes("OLD_REVERSE_END"));
  } finally { await client.close(); }
});

test("live Orchestrator persists a manual switch reset across session restart", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-switch-restart-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const session = join(dir,"session.jsonl");
  const requests = [];
  let abortSeen = false;
  let resolveAbortSeen;
  const abortPromise = new Promise(resolve => { resolveAbortSeen = resolve; });
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const system = JSON.stringify(request.messages.filter(m=>["system","developer"].includes(m.role)));
    const text = JSON.stringify(request.messages.findLast(m=>m.role==="user")?.content);
    const role = system.match(/Current mode: (plan|execute|review)/)?.[1];
    let delta, finish;
    if (!role) {
      delta = {content:"physical done"}; finish = "stop";
    } else if (role === "plan" && text.includes("abort task")) {
      delta = enterExecution("Apply the agreed migration plan and check both clients.");
      finish = "tool_calls";
    } else if (role === "execute" && text.includes("abort task") && !abortSeen) {
      abortSeen = true;
      resolveAbortSeen();
      await delay(600);
      if (!res.destroyed && !res.writableEnded) res.end();
      return;
    } else {
      delta = {content:"fresh plan done"}; finish = "stop";
    }
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},finish]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const models = ["a","b"].map(id => ({id,name:id,reasoning:false,contextWindow:32000,maxTokens:1024}));
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({defaultProvider:"fixture",defaultModel:"b"}));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a"}}}));
  let client = createRpcClient(agent,dir,session);
  try {
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    await client.callRpc({type:"prompt",message:"abort task"});
    await Promise.race([abortPromise, delay(5000).then(() => { throw new Error("executor request not observed"); })]);
    await client.callRpc({type:"abort"});
    for (let i=0;i<100 && (await client.callRpc({type:"get_state"})).data.isStreaming;i++) await delay(20);
    assert.equal((await client.callRpc({type:"set_model",provider:"fixture",modelId:"b"})).success,true);
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    await client.close();
    const beforeRestart = requests.length;
    client = createRpcClient(agent,dir,session);
    assert.equal((await client.callRpc({type:"prompt",message:"continue"})).success,true);
    for (let i=0;i<100 && (requests.length <= beforeRestart || (await client.callRpc({type:"get_state"})).data.isStreaming);i++) await delay(20);
    const resumed = requests.at(-1);
    assert.equal(resumed.model,"a");
    assert.ok(JSON.stringify(resumed.messages).includes("Current mode: plan"));
  } finally { await client.close(); }
});

test("live Pi uses the configured helper for title and side questions without adding chat messages", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-model-rpc-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const cwd = join(dir, "project"), agent = join(dir, "agent");
  mkdirSync(cwd); mkdirSync(agent);
  const requests = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    const request = JSON.parse(body);
    requests.push(request);
    const isTitleReq = JSON.stringify(request.messages).includes("short descriptive title") || (typeof request.messages?.[0]?.content === "string" && request.messages[0].content.includes("short descriptive title"));
    const isSideReq = JSON.stringify(request.messages).includes("visibleConversation");
    const isReviewReq = JSON.stringify(request.messages).includes("independent reviewer");
    const content = isTitleReq
      ? "Generated title"
      : isSideReq
        ? "Side result"
        : isReviewReq
          ? "Review advice"
          : request.messages?.some(m => m.role === "tool")
            ? "First answer"
            : null;
    res.writeHead(200, { "Content-Type": "text/event-stream", "X-Codex-Primary-Used-Percent": "25", "X-Codex-Primary-Window-Minutes": "300", "X-Codex-Primary-Reset-At": "1700000000" });
    const chunk = (delta, finish_reason) => res.write(`data: ${JSON.stringify({
      id: "fixture", object: "chat.completion.chunk", model: request.model,
      choices: [{ index: 0, delta, finish_reason }],
      usage: { prompt_tokens: 10, completion_tokens: 3, total_tokens: 13 },
    })}\n\n`);
    if (content === null) {
      const calls = [
        ["ask", { question: "Continue?", choices: ["Yes", "No"] }],
        ["write", { path: "created.txt", content: "file contents" }],
        ["subagent", { action: "consult", role: "review", prompt: "Check design" }],
      ];
      chunk({ role: "assistant", tool_calls: calls.map(([name, args], index) => ({
        index, id: `fixture_${name}`, type: "function", function: { name, arguments: JSON.stringify(args) },
      })) }, null);
      chunk({}, "tool_calls");
    } else {
      chunk({ role: "assistant", content }, null);
      chunk({}, "stop");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  const models = ["main", "small"].map(id => ({id, name: id, contextWindow: 64000, maxTokens: 4096}));
  writeFileSync(join(agent, "models.json"), JSON.stringify({ providers: { fixture: {
    baseUrl: `http://127.0.0.1:${server.address().port}/v1`, api: "openai-completions", apiKey: "fixture-only", models,
  } } }));
  writeFileSync(join(agent, "settings.json"), JSON.stringify({ defaultProvider: "fixture", defaultModel: "main", enabledModels: ["fixture/main", "fixture/small"] }));
  writeFileSync(join(agent, "pi-harness.json"), JSON.stringify({
    quota: true, history: true, tools: { ask: true }, permissions: { enabled: true },
    models: { mode: "roles", title: true, side: true, roles: {
      review: "fixture/small", title: "fixture/small", side: "fixture/small",
    } },
  }));
  const prompts = [];
  const client = createRpcClient(agent, cwd, undefined, r => r.message.includes("created.txt"), r => {
    prompts.push(r.title);
    return r.title.includes("Continue?") ? "Yes" : "Allow once";
  });
  try {
    const state = async () => (await client.callRpc({type: "get_state"})).data;
    assert.equal((await state()).model?.provider, "fixture");
    assert.equal((await client.callRpc({type: "prompt", message: "hello"})).success, true);
    for (let i = 0; i < 100 && !(await state()).sessionName; i++) await delay(30);
    assert.equal((await state()).sessionName, "Generated title");
    // Wait for the main tool turn to finish before asking a side question so
    // the visible conversation includes the assistant reply deterministically.
    for (let i = 0; i < 200; i++) {
      const messages = (await client.callRpc({ type: "get_messages" })).data.messages;
      if (JSON.stringify(messages).includes("First answer") && !(await state()).isStreaming) break;
      await delay(20);
    }
    const quota = (await client.callBridge("ping")).data.telemetry.quotas;
    assert.deepEqual(quota.map(q => [q.provider, q.window, q.remaining, q.source, q.resetAt]), [["fixture", "5h", .75, "HTTP", 1700000000000]]);
    const panel = async (action, input = "") => (await client.callBridge("workbench", {action, input})).data;
    const side = await panel("side", "clarify");
    assert.match(side.side[0].answer, /Side result/);
    assert.deepEqual((await panel("side")).side, side.side);
    assert.deepEqual((await panel("side:clear")).side, []);
    const mainToolReq = requests.find(r => r.model === "main" && r.messages?.some(m => m.role === "tool"));
    const sideReq = requests.find(r => JSON.stringify(r.messages).includes("visibleConversation"));
    assert.ok(mainToolReq && sideReq);
    assert.equal(prompts.length, 1);
    assert.match(prompts[0], /Continue\?/);
    assert.match(JSON.stringify(mainToolReq.messages), /Review advice/);
    assert.match(JSON.stringify(sideReq.messages), /First answer/);
    assert.doesNotMatch(JSON.stringify(sideReq.messages), /file contents|Review advice/);
    assert.ok((sideReq.tools?.length ?? 0) === 3, "side request should expose read-only workspace tools");
    const chat = (await client.callRpc({ type: "get_messages" })).data.messages;
    assert.doesNotMatch(JSON.stringify(chat), /Side result|Generated title/);
    const entries = (await client.callRpc({type:"get_entries"})).data.entries;
    assert.equal(entries.reduce((n,e) => n + (e.usage?.totalTokens ?? e.message?.usage?.totalTokens ?? 0), 0), 65);
    assert.equal(readFileSync(join(cwd, "created.txt"), "utf8"), "file contents");
    const checkpoint = entries.find(e => e.customType === "harness.checkpoint");
    assert.match((await panel("history:revert", checkpoint.id)).text, /Reverted/);
    assert.throws(() => readFileSync(join(cwd, "created.txt")), { code: "ENOENT" });
  } finally { await client.close(); }
});

test("live Pi fork synchronizes file checkpoints only after user confirmation", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-fork-rpc-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const cwd = join(dir, "project");
  const agent = join(dir, "agent");
  const file = join(cwd, "demo.txt");
  const session = join(cwd, "source.jsonl");
  const key = "df799067-ef8f-48d8-93c7-c09e3ad4ffb7";
  const image = text => ({ bytes: Buffer.from(text).toString("base64"), mode: process.platform === "win32" ? 0o666 : 0o600 });
  mkdirSync(cwd); mkdirSync(join(agent, "pi-harness-history"), { recursive: true });
  writeFileSync(file, "after", { mode: 0o600 });
  writeFileSync(join(agent, "pi-harness.json"), JSON.stringify({ history: true, memory: { enabled:true } }));
  writeFileSync(join(agent, "pi-harness-history", key), JSON.stringify({cwd, changes:[{file,before:image("before"),after:image("after")}]}));
  const timestamp = new Date().toISOString();
  const rows = [
    { type:"session", version:3, id:"source", cwd },
    { type:"message", id:"00000001", parentId:null, message:{role:"user", content:"first",timestamp:1} },
    { type:"message", id:"00000002", parentId:"00000001", message:{role:"assistant", content:[{type:"text",text:"ok"}],stopReason:"stop",timestamp:2} },
    { type:"message", id:"00000003", parentId:"00000002", message:{role:"user", content:"second",timestamp:3} },
    { type:"custom", id:"00000004", parentId:"00000003", customType:"harness.checkpoint", data:{key,count:1} },
    { type:"custom", id:"00000005", parentId:"00000004", customType:"harness.memory", data:{text:"second note"} },
  ];
  writeFileSync(session, rows.map(r => JSON.stringify({...r,timestamp})).join("\n") + "\n");
  const approvals = [];
  const client = createRpcClient(agent, cwd, session, r => { approvals.push(r.message); return r.message.includes("demo.txt"); });
  try {
    const notes = async () => (await client.callBridge("workbench", {action:"memory:list", input:""})).data.rows.map(r=>r.label);
    assert.deepEqual(await notes(), ["second note"]);
    const jump = targetId => client.callBridge("navigate-tree", {targetId});
    const previous = await jump("00000002");
    assert.equal(previous.ok, true, JSON.stringify(previous));
    assert.equal(readFileSync(file, "utf8"), "before");
    assert.deepEqual(await notes(), []);
    assert.equal((await jump("00000005")).ok, true);
    assert.equal(readFileSync(file, "utf8"), "after");
    assert.deepEqual(await notes(), ["second note"]);
    const result = await client.callRpc({type:"fork", entryId:"00000003"});
    assert.equal(result.success, true, JSON.stringify(result));
    assert.equal(result.data.cancelled, false);
    assert.deepEqual(await notes(), []);
    assert.equal(approvals.length, 3);
    assert.equal(readFileSync(file, "utf8"), "before");
  } finally { await client.close(); }
});

test("live pi RPC integration with pi-desktop-bridge", async () => {
  const agentDir = mkdtempSync(join(tmpdir(), "pi-desktop-rpc-test-"));
  const projDir = join(agentDir, "project");
  const sessionDir = join(agentDir, "sessions", "--tmp-project--");
  mkdirSync(projDir, { recursive: true });
  mkdirSync(sessionDir, { recursive: true });
  mkdirSync(join(projDir, ".git"), { recursive: true });
  writeFileSync(join(projDir, ".git", "HEAD"), "ref: refs/heads/feature/demo\n");
  writeFileSync(
    join(agentDir, "settings.json"),
    JSON.stringify({
      deviceId: "keep-me-123",
      defaultThinkingLevel: "medium",
      hideThinkingBlock: true,
    }),
  );

  const nowMs = Date.now();
  const iso = new Date(nowMs).toISOString();
  writeFileSync(
    join(sessionDir, "2026-12-26T00-00-00-000Z_test-sess.jsonl"),
    [
      { type: "session", version: 3, id: "test-sess", timestamp: iso, cwd: projDir },
      { type: "message", id: "u1", parentId: null, timestamp: iso, message: { role: "user", content: "Hello desktop", timestamp: nowMs } },
      {
        type: "message",
        id: "a1",
        parentId: "u1",
        timestamp: iso,
        message: {
          role: "assistant",
          provider: "anthropic",
          model: "claude-sonnet-4",
          content: [{ type: "text", text: "Hi!" }],
          usage: {
            input: 200,
            output: 50,
            cacheRead: 800,
            cacheWrite: 0,
            totalTokens: 1050,
            cost: { input: 0.001, output: 0.002, cacheRead: 0.0001, cacheWrite: 0, total: 0.0031 },
          },
          timestamp: nowMs,
        },
      },
    ]
      .map((l) => JSON.stringify(l))
      .join("\n") + "\n",
  );

  const client = createRpcClient(agentDir, projDir);
  try {
    const ping = await client.callBridge("ping");
    assert.equal(ping.ok, true, JSON.stringify(ping));
    assert.equal(ping.data.pong, true);
    assert.equal(ping.data.telemetry.gitBranch, "feature/demo");

    const panel = (action, input = "") => client.callBridge("workbench", { action, input });
    assert.equal((await panel("files")).ok, false);
    assert.equal((await panel("settings")).ok, false);
    assert.equal((await panel("toggle", "tools.ask")).ok, false);
    const save = async patch => {
      const res = await client.callBridge("config-set", {target:"harness", patch, cwd:projDir});
      assert.equal(res.ok,true);
      assert.equal((await client.callBridge("reload")).ok,true);
    };
    await save({tools:{ask:true}});
    assert.ok((await client.callBridge("ping")).data.telemetry.allTools.some(t => t.name === "ask"));
    await save({tools:{ask:false}, memory:{enabled:true},workspace:{files:true}});
    assert.ok(!(await client.callBridge("ping")).data.telemetry.allTools.some(t => t.name === "ask"));
    assert.equal((await panel("memory:save", "建议先验证离线分支")).ok, true);
    assert.match((await panel("memory:search", "验证")).data.rows[0].label, /建议先验证/);
    assert.ok((await panel("files")).data.rows.every(r => r.label !== ".git/"));
    assert.equal((await panel("files", "../settings.json")).ok, false);

    const sessions = await client.callBridge("sessions");
    assert.equal(sessions.ok, true, JSON.stringify(sessions));
    assert.ok(sessions.data.sessions.length >= 1, "expected seeded session");
    assert.equal(sessions.data.sessions[0].gitBranch, "feature/demo");
    assert.equal(sessions.data.sessions[0].lastPromptMs, nowMs);
    assert.equal(sessions.data.sessions[0].lastResponseMs, nowMs);

    const analytics = await client.callBridge("analytics", { range: "30d" });
    assert.equal(analytics.ok, true, JSON.stringify(analytics));
    assert.equal(analytics.data.totals.sessions, 1);
    assert.equal(analytics.data.totals.totalTokens, 1050);

    const cfg = await client.callBridge("config-get", { cwd: projDir });
    assert.equal(cfg.ok, true, JSON.stringify(cfg));
    assert.equal(cfg.data.globalSettings.deviceId, "keep-me-123");
    assert.equal(cfg.data.desktop.statusBar.showContext, true);
    assert.equal(cfg.data.desktop.statusBar.showExtensionStatuses, undefined);
    assert.equal(cfg.data.desktop.statusBar.contextStyle, "percent");
    assert.equal("footerJson" in cfg.data, false);

    const member = join(agentDir, "member");
    const projects = { [projDir]: { pinned: true, collapsed: false }, [member]: { parent: projDir } };
    const grouped = await client.callBridge("config-set", {
      target: "desktop", patch: { projects, workspaceSort: "response" },
    });
    assert.equal(grouped.ok, true);
    assert.deepEqual(grouped.data.desktop.projects, projects);
    await client.callBridge("config-set", {
      target: "desktop", patch: { projects: { [member]: { parent: null }, [projDir]: { archived: true } } },
    });
    const restored = await client.callBridge("config-get");
    assert.equal(restored.data.desktop.workspaceSort, "response");
    assert.equal(restored.data.desktop.projects[member].parent, undefined);
    assert.deepEqual(restored.data.desktop.projects[projDir], { pinned: true, collapsed: false, archived: true });

    const updated = await client.callBridge("config-set", {
      target: "globalSettings",
      patch: { defaultThinkingLevel: "high" },
      cwd: projDir,
    });
    assert.equal(updated.ok, true, JSON.stringify(updated));
    assert.equal(updated.data.globalSettings.deviceId, "keep-me-123");
    assert.equal(updated.data.globalSettings.defaultThinkingLevel, "high");

    const catalog = await client.callBridge("models-catalog");
    assert.equal(catalog.ok, true, JSON.stringify(catalog));
    assert.ok(Array.isArray(catalog.data.providers));

    const mutated = await client.callBridge("models-mutate", {
      action: "upsertProvider",
      provider: {
        id: "demo-custom",
        name: "Demo Custom",
        api: "openai-completions",
        baseUrl: "http://127.0.0.1:11434/v1",
        apiKey: "demo-key",
        authHeader: true,
      },
      cwd: projDir,
    });
    assert.equal(mutated.ok, true, JSON.stringify(mutated));
    assert.ok(mutated.data.catalog.providers.some((p) => p.id === "demo-custom"));
  } finally {
    await client.close();
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("analytics supports 24h hourly bucketing and custom [fromMs, toMs] bounds", async () => {
  const { aggregateFiles } = await import("../src/analytics-core.ts");
  const dir = mkdtempSync(join(tmpdir(), "pi-analytics-win-"));
  try {
    const file = join(dir, "s.jsonl");
    const now = Date.UTC(2026, 5, 10, 12, 0, 0);
    const h2 = now - 2 * 3600 * 1000;
    const h20 = now - 20 * 3600 * 1000;
    const d5 = now - 5 * 24 * 3600 * 1000;
    const mk = (ts, tok) => JSON.stringify({
      type: "message",
      timestamp: new Date(ts).toISOString(),
      message: {
        role: "assistant",
        provider: "p",
        model: "m",
        timestamp: ts,
        content: [{ type: "text", text: "ok" }],
        usage: { input: tok, output: 1, totalTokens: tok + 1, cost: { input: 0, output: 0, total: 0.01 } },
      },
    });
    writeFileSync(file, [
      JSON.stringify({ type: "session", id: "s1", cwd: dir }),
      mk(d5, 100),
      mk(h20, 200),
      mk(h2, 300),
    ].join("\n"));

    const r24 = aggregateFiles([{ path: file, cwd: dir }], { range: "24h", nowMs: now });
    assert.equal(r24.totals.assistantMessages, 2);
    assert.equal(r24.daily.length, 2);
    assert.ok(r24.daily[0].day.includes(":00"));

    const custom = aggregateFiles([{ path: file, cwd: dir }], {
      range: "custom",
      nowMs: now,
      fromMs: d5 - 1000,
      toMs: h20 + 1000,
    });
    assert.equal(custom.totals.assistantMessages, 2);
    assert.equal(custom.totals.inputTokens, 300);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("live Pi multi-step side question invokes read_file and replays reasoning cleanly", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-side-tool-rpc-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const cwd = join(dir, "project"), agent = join(dir, "agent");
  mkdirSync(cwd); mkdirSync(agent);
  writeFileSync(join(cwd, "secret_note.txt"), "LIVE_SIDE_MARKER_77");
  const requests = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    const request = JSON.parse(body);
    requests.push(request);
    const hasToolResult = request.messages?.some(m => m.role === "tool");
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    const chunk = (delta, finish_reason) => res.write(`data: ${JSON.stringify({
      id: "fixture-side", object: "chat.completion.chunk", model: request.model,
      choices: [{ index: 0, delta, finish_reason }],
      usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 },
    })}\n\n`);
    if (!hasToolResult) {
      chunk({ role: "assistant", reasoning_content: "Let me read secret_note.txt first." }, null);
      chunk({
        tool_calls: [{
          index: 0, id: "call_side_read", type: "function",
          function: { name: "read_file", arguments: JSON.stringify({ path: "secret_note.txt" }) },
        }],
      }, null);
      chunk({}, "tool_calls");
    } else {
      const toolMsg = request.messages.find(m => m.role === "tool");
      const content = String(toolMsg?.content ?? "");
      chunk({ role: "assistant", content: content.includes("LIVE_SIDE_MARKER_77") ? "Found LIVE_SIDE_MARKER_77" : "Missing marker" }, null);
      chunk({}, "stop");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());

  writeFileSync(join(agent, "models.json"), JSON.stringify({
    providers: {
      fixture: {
        baseUrl: `http://127.0.0.1:${server.address().port}/v1`,
        api: "openai-completions",
        apiKey: "fixture-only",
        models: [{ id: "reasoner", name: "Reasoner", reasoning: true, contextWindow: 64000, maxTokens: 4096 }],
      },
    },
  }));
  writeFileSync(join(agent, "settings.json"), JSON.stringify({
    defaultProvider: "fixture", defaultModel: "reasoner", enabledModels: ["fixture/reasoner"],
  }));
  writeFileSync(join(agent, "pi-harness.json"), JSON.stringify({
    models: { mode: "off", side: true, title: false, roles: { side: "fixture/reasoner" } },
  }));

  const client = createRpcClient(agent, cwd, undefined, () => true, () => "Allow once");
  try {
    const res = (await client.callBridge("workbench", { action: "side", input: "read secret_note.txt" })).data;
    assert.equal(res.side.length, 1);
    assert.match(res.side[0].answer, /LIVE_SIDE_MARKER_77/);
    assert.equal(res.side[0].steps.length, 1);
    assert.equal(res.side[0].steps[0].toolCalls.length, 1);
    assert.equal(res.side[0].steps[0].toolCalls[0].name, "read_file");
    assert.equal(res.side[0].steps[0].toolCalls[0].isError, false);
    assert.equal(requests.length, 2);
  } finally {
    await client.close();
  }
});

test("live Pi permission prompt persists project allowlist and applies without replaying", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-permission-rpc-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const cwd = join(dir, "project"), agent = join(dir, "agent");
  mkdirSync(cwd); mkdirSync(agent);
  const requests = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    const request = JSON.parse(body);
    requests.push(request);
    const isToolTurn = requests.length % 2 === 1;
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    const chunk = (delta, finish_reason) => res.write(`data: ${JSON.stringify({
      id: "fixture", object: "chat.completion.chunk", model: request.model,
      choices: [{ index: 0, delta, finish_reason }],
    })}\n\n`);
    if (isToolTurn) {
      chunk({ role: "assistant", tool_calls: [{
        index: 0, id: `call_write_${requests.length}`, type: "function",
        function: {
          name: "write",
          arguments: JSON.stringify({ path: "../outside-real.txt", content: `persisted ${requests.length}` }),
        },
      }] }, null);
      chunk({}, "tool_calls");
    } else {
      chunk({ role: "assistant", content: "done" }, null);
      chunk({}, "stop");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  writeFileSync(join(agent, "models.json"), JSON.stringify({ providers: { fixture: {
    baseUrl: `http://127.0.0.1:${server.address().port}/v1`, api: "openai-completions", apiKey: "fixture-only",
    models: [{ id: "main", name: "main", contextWindow: 64000, maxTokens: 4096 }],
  } } }));
  writeFileSync(join(agent, "settings.json"), JSON.stringify({ defaultProvider: "fixture", defaultModel: "main", enabledModels: ["fixture/main"] }));
  const prompts = [];
  const client = createRpcClient(agent, cwd, undefined, () => true, record => {
    prompts.push(record.options ?? []);
    return record.options?.[3] ?? record.options?.[0];
  });
  try {
    const state = async () => (await client.callRpc({ type: "get_state" })).data;
    const prompt = async message => {
      const before = requests.length;
      assert.equal((await client.callRpc({ type: "prompt", message })).success, true);
      for (let i = 0; i < 200 && ((await state()).isStreaming || requests.length < before + 2); i += 1) await delay(20);
    };
    await prompt("first write");
    assert.equal(prompts.length, 1);
    assert.equal(prompts[0].length, 7);
    assert.equal(readFileSync(join(dir, "outside-real.txt"), "utf8"), "persisted 1");
    const raw = JSON.parse(readFileSync(join(agent, "pi-harness.json"), "utf8"));
    assert.ok(raw.projects[resolve(cwd)].permissions.allow.includes("write:../outside-real.txt"));
    await prompt("second write");
    assert.equal(prompts.length, 1);
    assert.equal(readFileSync(join(dir, "outside-real.txt"), "utf8"), "persisted 3");
  } finally {
    await client.close();
  }
});
