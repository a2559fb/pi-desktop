import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import type { TSchema } from "typebox";
import { envTranslator, readHarness } from "./config.ts";

export interface ToolOptions { ask: boolean; todo: boolean }
export type TodoStatus = "pending" | "in_progress" | "completed";
type Todo = { id: number; text: string; status: TodoStatus; done: boolean };
const textResult = (text: string) => [{ type: "text" as const, text }];

export function installTools(pi: ExtensionAPI, options: ToolOptions) {
  if (options.ask) pi.registerTool({
    name: "ask", label: "Ask", exposure: "model-only", executionMode: "sequential",
    description: "Ask the user for clarification or a choice. Never request secrets or use as permission approval.",
    parameters: {
      type: "object",
      properties: {
        question: { type: "string", minLength: 1, maxLength: 512 },
        choices: { type: "array", items: { type: "string", minLength: 1, maxLength: 96 }, maxItems: 12, uniqueItems: true },
      },
      required: ["question"],
      additionalProperties: false,
    } as unknown as TSchema,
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
  const statusMark = (status: TodoStatus) => status === "completed" ? "[x]" : status === "in_progress" ? "[~]" : "[ ]";
  const list = () => todos.map(t => `${statusMark(t.status)} #${t.id} ${t.text}`).join("\n") || envTranslator()("No tasks", "暂无任务");
  const progress = (ctx: ExtensionContext) => { if (ctx.hasUI) ctx.ui.notify(`todo-progress:${JSON.stringify(todos)}`); };
  function restore(ctx: ExtensionContext) {
    todos = [];
    for (const entry of ctx.sessionManager.getBranch()) {
      if (entry.type !== "message" || entry.message.role !== "toolResult" || entry.message.toolName !== "todo") continue;
      const items = (entry.message.details as { todos?: Array<Partial<Todo>> } | undefined)?.todos;
      if (
        Array.isArray(items)
        && items.length <= 64
        && items.every(t => t && Number.isSafeInteger(t.id) && typeof t.text === "string" && t.text.length <= 160 && typeof t.done === "boolean")
      ) {
        todos = items.map(t => {
          const status: TodoStatus = t.status === "pending" || t.status === "in_progress" || t.status === "completed"
            ? t.status
            : (t.done ? "completed" : "pending");
          return { id: t.id!, text: t.text!, status, done: status === "completed" };
        });
      }
    }
  }
  pi.on("session_start", (_e, ctx) => { restore(ctx); progress(ctx); });
  pi.on("session_tree", (_e, ctx) => { restore(ctx); progress(ctx); });
  pi.on("before_agent_start", (event) => {
    const opts = event?.systemPromptOptions;
    if (!opts) return;
    const guidelines = Array.isArray(opts.promptGuidelines) ? opts.promptGuidelines : [];
    const note = "For multi-step tasks (3+ distinct steps), call todo early with the full task list (pending/in_progress/completed, one active item at a time) and update it as steps finish. Skip todo for quick single-step questions or trivial edits.";
    if (!guidelines.includes(note)) {
      opts.promptGuidelines = [...guidelines, note];
    }
  });
  pi.registerCommand("todos", { description: "Show current branch tasks", handler: async (_, ctx) => ctx.ui.notify(list()) });
  pi.registerTool({
    name: "todo", label: "Todo", executionMode: "sequential",
    description: "Publish or update the full task checklist for multi-step work (3+ steps). Replaces the current list atomically; pass an empty array to clear. Keep at most one item in_progress and mark items completed as soon as finished.",
    parameters: {
      type: "object",
      properties: {
        todos: {
          type: "array",
          maxItems: 32,
          items: {
            type: "object",
            properties: {
              content: { type: "string", minLength: 1, maxLength: 160 },
              status: { type: "string", enum: ["pending", "in_progress", "completed"] },
            },
            required: ["content", "status"],
            additionalProperties: false,
          },
        },
      },
      required: ["todos"],
      additionalProperties: false,
    } as unknown as TSchema,
    async execute(_id, p, _signal, _update, ctx) {
      todos = p.todos.map((item, idx) => ({
        id: idx + 1,
        text: item.content.trim(),
        status: item.status,
        done: item.status === "completed",
      })).filter(item => item.text.length > 0);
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
