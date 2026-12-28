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

test("live Orchestrator projects each physical identity into provider requests", async t => {
  const dir = mkdtempSync(join(tmpdir(), "pi-role-rpc-"));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const agent = join(dir,"agent");
  mkdirSync(agent);
  const requests = [];
  const server = createServer(async (req,res) => {
    let body = "";
    for await (const part of req) body += part;
    const request = JSON.parse(body);
    requests.push(request);
    const to = ["executor","review"][requests.length - 1];
    const delta = to ? {tool_calls:[{index:0,id:"call_"+to,type:"function",function:{
      name:"harness_handoff",arguments:JSON.stringify({to,evidence:"observed",next:"check"})
    }}]} : {content:"done"};
    res.writeHead(200, {"Content-Type":"text/event-stream"});
    for (const [data, finish_reason] of [[{role:"assistant",...delta},null],[{},to?"tool_calls":"stop"]]) {
      res.write("data: "+JSON.stringify({id:"fixture",object:"chat.completion.chunk",model:request.model,choices:[{index:0,delta:data,finish_reason}]})+"\n\n");
    }
    res.end("data: [DONE]\n\n");
  });
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  t.after(() => server.close());
  const models = ["a","b","c"].map(id => ({id,name:id,reasoning:true,contextWindow:64000,maxTokens:4096}));
  writeFileSync(join(agent,"models.json"),JSON.stringify({providers:{fixture:{
    baseUrl:"http://127.0.0.1:"+server.address().port+"/v1",api:"openai-completions",apiKey:"fixture-only",models
  }}}));
  writeFileSync(join(agent,"settings.json"),JSON.stringify({defaultProvider:"fixture",defaultModel:"b"}));
  writeFileSync(join(agent,"pi-harness.json"),JSON.stringify({models:{mode:"roles",roles:{plan:"fixture/a",review:"fixture/c"},efforts:{plan:"high"}}}));
  const client = createRpcClient(agent,dir);
  try {
    assert.equal((await client.callRpc({type:"set_model",provider:"pi-harness",modelId:"orchestrator"})).success,true);
    const preview = (await client.callBridge("ping")).data.telemetry.orchestration;
    assert.equal(preview.thinkingLevel,"high");
    assert.equal(preview.model,"fixture/a");
    await client.callRpc({type:"prompt",message:"test team"});
    for (let i=0;i<100 && (await client.callRpc({type:"get_state"})).data.isStreaming;i++) await delay(30);
    assert.deepEqual(requests.map(r=>r.model),["a","b","c"]);
    for (const [i,r] of requests.entries()) {
      const system = JSON.stringify(r.messages.filter(m=>["system","developer"].includes(m.role)));
      assert.ok(system.includes("fixture/"+r.model+". Current role: "+["plan","executor","review"][i]),system);
      assert.ok(r.tools.some(t=>t.function.name==="harness_handoff"));
    }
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
    const content = [null, "Review advice", "First answer", "Generated title", "Side result"][requests.length - 1];
    res.writeHead(200, { "Content-Type": "text/event-stream", "X-Codex-Primary-Used-Percent": "25", "X-Codex-Primary-Window-Minutes": "300", "X-Codex-Primary-Reset-At": "1700000000" });
    const chunk = (delta, finish_reason) => res.write(`data: ${JSON.stringify({
      id: "fixture", object: "chat.completion.chunk", model: request.model,
      choices: [{ index: 0, delta, finish_reason }],
      usage: { prompt_tokens: 10, completion_tokens: 3, total_tokens: 13 },
    })}\n\n`);
    if (requests.length === 1) {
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
    const quota = (await client.callBridge("ping")).data.telemetry.quotas;
    assert.deepEqual(quota.map(q => [q.provider, q.window, q.remaining, q.source, q.resetAt]), [["fixture", "5h", .75, "HTTP", 1700000000000]]);
    const panel = async (action, input = "") => (await client.callBridge("workbench", {action, input})).data;
    const side = await panel("side", "clarify");
    assert.match(side.side[0].answer, /Side result/);
    assert.deepEqual((await panel("side")).side, side.side);
    assert.deepEqual((await panel("side:clear")).side, []);
    assert.deepEqual(requests.map(r => r.model), ["main", "small", "main", "small", "small"]);
    assert.equal(prompts.length, 3);
    for (const pattern of [/Continue\?/, /write.*\ncreated.txt/, /subagent/]) assert.ok(prompts.some(p => pattern.test(p)));
    assert.match(JSON.stringify(requests[2].messages), /Review advice/);
    assert.match(JSON.stringify(requests[4].messages), /First answer/);
    assert.doesNotMatch(JSON.stringify(requests[4].messages), /file contents|Review advice/);
    for (const req of requests.filter(r => r.model === "small")) assert.equal(req.tools?.length ?? 0, 0);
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
