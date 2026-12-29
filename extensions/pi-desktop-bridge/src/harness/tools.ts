import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import { envTranslator, readHarness } from "./config.ts";

export interface ToolOptions { ask: boolean; todo: boolean }
type Todo = { id: number; text: string; done: boolean };
const textResult = (text: string) => [{ type: "text" as const, text }];

export function installTools(pi: ExtensionAPI, options: ToolOptions) {
  if (options.ask) pi.registerTool({
    name: "ask", label: "Ask", exposure: "model-only", executionMode: "sequential",
    description: "Ask the user for clarification or a choice. Never request secrets or use as permission approval.",
    parameters: Type.Object({
      question: Type.String({ minLength: 1, maxLength: 512 }),
      choices: Type.Optional(Type.Array(Type.String({ minLength: 1, maxLength: 96 }), { maxItems: 12, uniqueItems: true })),
    }),
    async execute(_id, p, signal, _update, ctx) {
      const title = `Question · ${p.question}`;
      let answer: string | undefined;
      if (ctx.hasUI && !signal?.aborted) {
        answer = p.choices?.length ? await ctx.ui.select(title, p.choices, { signal }) : await ctx.ui.input(title, "", { signal });
      }
      return { content: textResult(answer ?? "Cancelled or no interactive UI"), details: { cancelled: answer === undefined } };
    },
  });
  if (!options.todo) return async () => { throw new Error(envTranslator()("Todo is disabled", "任务清单未启用")); };
  let todos: Todo[] = [];
  const list = () => todos.map(t => `${t.done ? "[x]" : "[ ]"} #${t.id} ${t.text}`).join("\n") || envTranslator()("No tasks", "暂无任务");
  const progress = (ctx: ExtensionContext) => { if (ctx.hasUI) ctx.ui.notify(`todo-progress:${JSON.stringify(todos)}`); };
  function restore(ctx: ExtensionContext) {
    todos = [];
    for (const entry of ctx.sessionManager.getBranch()) {
      if (entry.type !== "message" || entry.message.role !== "toolResult" || entry.message.toolName !== "todo") continue;
      const items = (entry.message.details as { todos?: Todo[] } | undefined)?.todos;
      if (Array.isArray(items) && items.length <= 64 && items.every(t => t && Number.isSafeInteger(t.id) && typeof t.text === "string" && t.text.length <= 160 && typeof t.done === "boolean")) todos = structuredClone(items);
    }
  }
  pi.on("session_start", (_e, ctx) => { restore(ctx); progress(ctx); });
  pi.on("session_tree", (_e, ctx) => { restore(ctx); progress(ctx); });
  pi.registerCommand("todos", { description: "Show current branch tasks", handler: async (_, ctx) => ctx.ui.notify(list()) });
  pi.registerTool({
    name: "todo", label: "Todo", executionMode: "sequential", description: "Manage up to 64 tasks on this conversation branch.",
    parameters: Type.Object({
      action: Type.Union(["list", "add", "toggle", "remove", "clear"].map(v => Type.Literal(v))),
      text: Type.Optional(Type.String({ maxLength: 160 })), id: Type.Optional(Type.Integer({ minimum: 1 })),
    }),
    async execute(_id, p, _signal, _update, ctx) {
      if (p.action === "clear") { todos = []; progress(ctx); return {content:textResult("Tasks cleared"),details:{todos:[]}}; }
      if (p.action === "add") {
        if (!p.text?.trim() || todos.length >= 64) throw new Error("Missing task or list full");
        todos.push({ id: Math.max(0, ...todos.map(t => t.id)) + 1, text: p.text.trim(), done: false });
      } else if (p.action === "toggle" || p.action === "remove") {
        const i = todos.findIndex(t => t.id === p.id);
        if (i < 0) throw new Error("Task not found");
        if (p.action === "remove") todos.splice(i, 1);
        else todos[i].done = !todos[i].done;
      }
      progress(ctx);
      return { content: textResult(list()), details: { todos: structuredClone(todos) } };
    },
  });
  return async (ctx: ExtensionContext, action: string) => {
    if (action !== "clear") throw new Error(envTranslator()("Unknown todo action", "未知的任务操作"));
    todos = [];
    progress(ctx);
  };
}
export default function tools(pi: ExtensionAPI) { installTools(pi, readHarness().tools); }
