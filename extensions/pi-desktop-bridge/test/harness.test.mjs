import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { parseHarness, patchHarness, readHarness, harnessLayers, patchProject } from "../src/harness/config.ts";
import { installCustomize } from "../src/harness/customize.ts";
import { installHistory } from "../src/harness/history.ts";
import { installMemory } from "../src/harness/memory.ts";
import { installModels } from "../src/harness/models.ts";
import { installPermissions } from "../src/harness/permissions.ts";
import { budgetWindows, responseWindows, parseProviderQuotaEvent, PROVIDER_QUOTA_EVENT, installQuota } from "../src/harness/quota.ts";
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
    exec: async (exe, args, options) => ({ code: 0, stdout: execFileSync(exe, args, { cwd: options.cwd, encoding: "utf8" }), stderr: "" }),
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
  patchHarness({ future: 42, tools: { extra: "keep" } });
  patchHarness({ tools: { ask: true } });
  assert.deepEqual(readHarness().tools, {ask: true, todo: false, extra: "keep"});
  assert.equal(readHarness().future, 42);
  for (const invalid of [{ tools: { ask: "true" } }, { models: { maxCalls: -1 } }, { permissions: { default: "sometimes" } }]) assert.throws(() => patchHarness(invalid));
  writeFileSync(join(agent, "pi-harness.json"), "broken");
  assert.throws(() => patchHarness({ quota: true }));
  assert.equal(readFileSync(join(agent, "pi-harness.json"), "utf8"), "broken");
});

test("user memory is append-only; abandoned branches, tool output and thinking do not leak", async t => {
  const {ctx, pi, events, entries, append} = harness(t);
  const run = installMemory(pi, true);
  append({type: "message", message: {role: "assistant", content: [{type:"text", text:"分支搜索"}, {type:"thinking",thinking:"hidden"}]}});
  append({type: "message", message: {role: "toolResult", content: "hidden"}});
  append({type: "compaction", summary: "旧会话摘要"});
  await run(ctx, "save", "本项目使用分支记忆");
  assert.match(await run(ctx, "search", "搜索"), /分支搜索/);
  assert.match(await run(ctx, "search", "摘要"), /旧会话摘要/);
  assert.equal(await run(ctx, "search", "hidden"), "—");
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
  await assert.rejects(run(ctx,"capture","2 hidden"));
  ctx.sessionManager.buildSessionProjection = () => ({entries: [{sourceEntry: entries[0], messages: []}]});
  await assert.rejects(run(ctx,"capture","1 removed"));
  assert.equal(await run(ctx, "search", "搜索"), "—");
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
  await assert.rejects(run(ctx, "revert"), /conflict/);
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

test("permissions check nested calls, exact grants, deny and protected paths", async t => {
  const {ctx, pi, events, cwd, dir} = harness(t);
  installPermissions(pi, parseHarness({permissions:{enabled:true, rules:{bash:"deny"}}}).permissions);
  let asks = 0;
  ctx.ui.select = async (_, options) => { asks++; return options[2]; };
  const request = (toolName, input) => events.tool_call({toolName, input, parentToolCallId:"parent"},ctx);
  assert.ok((await request("bash", {command:"echo no"})).block);
  assert.ok((await request("read", {path:"../outside"})).block);
  assert.ok((await request("read", {path:".env"})).block);
  if (process.platform !== "win32") {
    symlinkSync(dir, join(cwd, "escape"));
    assert.ok((await request("read", {path:"escape/whatever"})).block);
  }
  for (const text of ["one", "one", "two"]) assert.equal(await request("write", {path:"out",content:text}),undefined);
  assert.equal(asks, 2);
  events.session_tree(); ctx.hasUI = false;
  assert.ok((await request("write", {path:"out", content:"one"})).block);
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
  await assert.rejects(run("git:commit",""), /commit message/i);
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

test("adaptive delegation, side context, title and unlimited subagent", async t => {
  const {ctx, pi, events, append, entries, tools} = harness(t);
  const models = ["main", "helper"].map(id => ({id, provider:"fixture",api:"openai",contextWindow:8192,cost:{input:1,output:1}}));
  const inputs = [];
  ctx.model = models[0]; ctx.scopedModels = [];
  ctx.modelRegistry = {getAvailable: () => models, complete: async (model, prompt, opts) => {
    inputs.push([model.id, prompt, opts]);
    return { provider:model.provider, model:model.id, usage:{input:1,output:2,totalTokens:3}, content:[{type:"text", text:"Title"}],stopReason:"stop" };
  }};
  const run = installModels(pi, parseHarness({models:{mode:"adaptive", maxCalls:1, title:true, side:true, roles:{executor:"fixture/helper", review:"fixture/helper", title:"fixture/helper"}}}).models);
  assert.ok(tools.subagent && tools.harness_consult && tools.harness_resources);
  append({type:"message", message:{role:"user",content:"hello"}});
  const longReply = "START-" + "x".repeat(3000) + "-END";
  append({type:"message", message:{role:"assistant",stopReason:"stop",content:[{type:"text",text:longReply},{type:"thinking",thinking:"hidden"}]}});
  const consult = () => tools.harness_consult.execute("x",{model:"fixture/helper",prompt:"patch"},undefined,undefined,ctx);
  await consult(); await assert.rejects(consult(),/budget/);
  const agent = await tools.subagent.execute("s",{action:"consult",role:"review",prompt:"review"},undefined,undefined,ctx);
  assert.match(agent.content[0].text,/fixture\/helper/);
  const created = await tools.subagent.execute("s",{action:"create",role:"executor",prompt:"start"},undefined,undefined,ctx);
  const id = created.details.agent_id;
  await tools.subagent.execute("s",{action:"send",agent_id:id,prompt:"continue"},undefined,undefined,ctx);
  assert.match((await tools.subagent.execute("s",{action:"list"},undefined,undefined,ctx)).content[0].text,new RegExp(id));
  await run(ctx,"side","clarify");
  await events.agent_settled({},ctx);
  assert.equal(pi.getSessionName(), "Title");
  assert.doesNotMatch(JSON.stringify(inputs),/hidden/);
  assert.equal(entries.filter(e=>e.type==="message").length, 2);
  await run(ctx,"side","next");
  assert.match(JSON.stringify(inputs.at(-1)),/clarify/);
  assert.match(JSON.stringify(inputs.at(-1)),/START-.*-END/);
  assert.equal(JSON.parse(await run(ctx,"transcript","")).length,2);
  // Subagent and adaptive consult have no default maxTokens or timeout options.
  assert.ok(inputs.some(([, , opts]) => opts && !("maxTokens" in opts)));
  events.session_tree();
  assert.deepEqual(JSON.parse(await run(ctx,"transcript","")),[]);
});

test("fixed roles expose explicit handoffs, concrete model prompts, and bounded review", async t => {
  const {ctx, pi, events, tools, virtual} = harness(t);
  const models = ["plan", "exec", "review"].map((id, i) => ({
    id, name: id, provider:"fixture", api:"openai", contextWindow:8192,
    reasoning: i < 2, thinkingLevelMap: i === 1 ? {minimal:null, xhigh:null} : undefined,
    cost:{input:1,output:1},
  }));
  ctx.scopedModels = [];
  ctx.modelRegistry = {getAvailable: () => models, find: (p,id) => models.find(m => m.provider===p && m.id===id)};
  const tracker = new TelemetryTracker();
  installModels(pi, parseHarness({models:{mode:"roles", efforts:{plan:"medium", executor:"xhigh"}, roles:{plan:"fixture/plan", executor:"fixture/exec", review:"fixture/review"}}}).models, {tracker, clampThinkingLevel: (_, level) => level === "xhigh" ? "high" : level});
  assert.equal(tools.harness_consult, undefined);
  assert.equal(tools.harness_handoff.defaultActive, false);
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
  assert.ok(prompt.systemPromptOptions.selectedTools.includes("harness_handoff"));
  assert.match(prompt.systemPromptOptions.sections.model, /fixture\/plan.*role: plan/);
  // The routed prompt replaces the stale section on every continuation without
  // editing historical messages or changing a physical model's tools.
  const system = {role:"system", content:"base", sections:{model:"old"}};
  events.context_with_system({messages:[system,{role:"user",content:"do it"}]}, ctx);
  assert.match(system.sections.model, /fixture\/plan/);
  assert.equal(system.content, "base");

  const transfer = async to => tools.harness_handoff.execute("h", {to, evidence:"observed", next:"implement"}, undefined, undefined, ctx);
  await transfer("executor");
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
  const retry = route("retry", out.state, [], {failed:{model:models[2], thinkingLevel:"off", message:{role:"assistant",stopReason:"error"}}});
  assert.equal(retry.model.id, "review"); assert.equal(retry.thinkingLevel, "off");
  assert.equal(route("direct", undefined).model.id, "exec");
  await assert.rejects(transfer("executor"), /Invalid transfer from executor/);
  await transfer("review");
  out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"executor",to:"review"}}]);
  assert.equal(out.model.id, "review"); assert.equal(out.state.phase, "review"); assert.equal(out.thinkingLevel, "off");
  await transfer("executor"); // one repair cycle
  out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"review",to:"executor"}}]);
  assert.equal(out.state.phase, "executor"); assert.equal(out.state.revision, true);
  out = route("continuation", out.state, [{role:"user"},{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"executor",to:"review"}}]);
  assert.equal(out.state.phase, "review");
  await assert.rejects(transfer("executor"), /Invalid transfer/);
  // Review-only requests end in review and never schedule an edit.
  const directReview = route("continuation", {phase:"plan", plan:"fixture/plan", executor:"fixture/exec", review:"fixture/review", reviewOnly:false},
    [{role:"assistant"},{role:"toolResult",toolName:"harness_handoff",details:{from:"plan",to:"review"}}]);
  assert.equal(directReview.state.phase, "review"); assert.equal(directReview.state.reviewOnly, true);
  // A configured model disabled at runtime fails loudly rather than silently switching.
  models.shift();
  assert.throws(() => route("user", undefined, []), /unavailable or disabled: fixture\/plan/);
  ctx.model = models[0];
  const physicalPrompt = {systemPromptOptions:{selectedTools:["read","harness_handoff"], sections:{model:"unchanged"}}};
  events.before_agent_start(physicalPrompt, ctx);
  assert.deepEqual(physicalPrompt.systemPromptOptions.selectedTools, ["read"]);
  assert.equal(physicalPrompt.systemPromptOptions.sections.model, "unchanged");
  assert.equal(tracker.snapshot(pi, ctx).orchestration, undefined);
});

test("project settings cannot grant capabilities and reset to global model and effort", t => {
  const {cwd,dir}=harness(t);
  patchHarness({models:{mode:"roles",roles:{executor:"test/global"},efforts:{executor:"high"}}, customize:{enabled:true,prompt:"global"}});
  patchProject(cwd,{models:{roles:{executor:null},efforts:{executor:null}},customize:{prompt:null}});
  assert.equal(harnessLayers(cwd).effective.models.roles.executor,"test/global");
  patchProject(cwd,{workspace:{terminal:true},permissions:{default:"allow"},models:{mode:"adaptive",side:true,roles:{executor:"test/local"},efforts:{executor:"low"}},customize:{enabled:false,prompt:"project"}});
  const {effective}=harnessLayers(cwd);
  assert.equal(effective.models.mode,"roles"); assert.equal(effective.models.side,false);
  assert.equal(effective.models.efforts.executor,"low"); assert.equal(effective.models.roles.executor,"test/local");
  assert.equal(effective.workspace.terminal,false); assert.equal(effective.permissions.default,"ask");
  assert.equal(effective.customize.prompt,"project"); assert.ok(effective.customize.enabled);
  assert.equal(harnessLayers(dir).effective.customize.prompt,"global");
  patchProject(cwd,{models:{roles:{executor:null},efforts:{executor:null}}});
  assert.equal(harnessLayers(cwd).effective.models.efforts.executor,"high");
  assert.equal(harnessLayers(cwd).effective.models.roles.executor,"test/global");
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
  installQuota(pi, (_ctx, rows, mode) => published.push([rows, mode]));
  await events.session_start({}, ctx);
  const payload = { provider:"fixture", timestamp:1234, windows:[{window:"5h", remaining:0.75, source:"Key", resetAt:1700000200}, {window:"7d", remaining:1.2, source:"Bad"}, {window:"", remaining:0.5}] };
  const parsed = parseProviderQuotaEvent(payload);
  assert.deepEqual(parsed.rows.map(r=>[r.window,r.remaining,r.source,r.timestamp,r.resetAt]), [["5h",0.75,"Key",1234,1700000200000]]);
  assert.equal(parseProviderQuotaEvent({provider:"", windows:[]}), undefined);
  pi.events.emit(PROVIDER_QUOTA_EVENT, payload);
  assert.deepEqual(published.at(-1)[0].map(r=>[r.provider,r.window,r.remaining,r.source]), [["fixture","5h",0.75,"Key"]]);
  assert.equal(published.at(-1)[1], "provider");
  pi.events.emit(PROVIDER_QUOTA_EVENT, {provider:"other", windows:[{window:"5h", remaining:0.2}]});
  assert.equal(published.at(-1)[0][0].provider, "fixture");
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
  installQuota(pi,(_ctx,rows,mode)=>tracker.mergeQuotas(rows,mode));
  ctx.model={provider:"test",id:"fixture",api:"openai"};
  await events.session_start({},ctx);
  assert.deepEqual(tracker.quotas,[]);
  pi.events.emit(PROVIDER_QUOTA_EVENT,{provider:"test",timestamp:1,windows:[{window:"5h",remaining:0.4,source:"Key"}]});
  assert.deepEqual(tracker.quotas.map(q=>[q.provider,q.window,q.remaining]),[["test","5h",0.4]]);
  pi.events.emit(PROVIDER_QUOTA_EVENT,{provider:"test",timestamp:2,windows:[]});
  assert.deepEqual(tracker.quotas,[]);
});

test("TPS uses provider output, not extension statuses, resets on next stream", t => {
  const {ctx,pi} = harness(t);
  const tracker = new TelemetryTracker();
  t.mock.timers.enable({apis:["Date"],now:100});
  tracker.onMessageStart("assistant"); t.mock.timers.tick(1000);
  tracker.onMessageUpdate({output:32});
  assert.equal(tracker.snapshot(pi,ctx).tps,32);
  tracker.onMessageStart("assistant");
  assert.equal(tracker.snapshot(pi,ctx).tps,undefined);
});
