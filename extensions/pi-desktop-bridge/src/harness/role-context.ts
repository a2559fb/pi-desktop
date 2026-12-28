type AnyMessage = Record<string, any>;

export type ProjectionRole = "plan" | "review";
type HistoricalPhase = "plan" | "executor" | "review";

export interface RoleProjectionOptions {
  role: ProjectionRole;
  planKey?: string;
  executorKey?: string;
  resultIds?: ReadonlyMap<string, string>;
}

export const MODE_TOOL = "switch_mode";
// Existing branches persist the old tool name and internal executor phase.
export const isModeTool = (name: string) => name === MODE_TOOL || name === "harness_handoff";
export const modeName = (phase: HistoricalPhase) => phase === "executor" ? "execute" : phase;

// Match projected results without copying their payloads. Providers may reuse
// call IDs across requests; never guess when the composite key is ambiguous.
const resultKey = (m: AnyMessage) => JSON.stringify([m.toolCallId, m.timestamp, m.toolName]);
export function resultIndex(entries: readonly AnyMessage[]) {
  const ids = new Map<string, string>();
  for (const entry of entries) {
    if (entry.type !== "message" || entry.message.role !== "toolResult") continue;
    const key = resultKey(entry.message);
    ids.set(key, ids.has(key) ? "" : entry.id);
  }
  return ids;
}
const IMAGE_CHARS = 4800;
const CHECKPOINT_PREFIX = "[Role-scoped context for planning/review; full raw history and tool output remain in the session branch]";

function contentChars(content: unknown): number {
  if (typeof content === "string") return content.length;
  if (!Array.isArray(content)) return 0;
  let chars = 0;
  for (const block of content) {
    if (!block || typeof block !== "object") continue;
    const b = block as AnyMessage;
    if (b.type === "text" && typeof b.text === "string") chars += b.text.length;
    else if (b.type === "image") chars += IMAGE_CHARS;
    else if (b.type === "thinking" && typeof b.thinking === "string") chars += b.thinking.length;
    else if (b.type === "toolCall") chars += String(b.name ?? "").length + JSON.stringify(b.arguments ?? {}).length;
  }
  return chars;
}

export function estimateMessageTokens(message: Record<string, unknown>): number {
  const role = message.role;
  if (role === "system") {
    let chars = 0;
    if (typeof message.content === "string") chars += message.content.length;
    else if (Array.isArray(message.content)) {
      for (const block of message.content as Array<Record<string, unknown>>) {
        if (block?.type === "text" && typeof block.text === "string") chars += block.text.length;
      }
    }
    const sections = message.sections as Record<string, unknown> | undefined;
    if (sections) for (const section of Object.values(sections)) if (typeof section === "string") chars += section.length;
    if (message.toolsAdded) chars += JSON.stringify(message.toolsAdded).length;
    return Math.ceil(chars / 4);
  }
  if (role === "branchSummary" || role === "compactionSummary") {
    return Math.ceil(String(message.summary ?? "").length / 4);
  }
  if (role === "bashExecution") {
    if (message.excludeFromContext) return 0;
    return Math.ceil((String(message.command ?? "").length + String(message.output ?? "").length) / 4);
  }
  return Math.ceil(contentChars(message.content) / 4);
}

export function estimateMessagesTokens(messages: readonly Record<string, unknown>[]): number {
  let total = 0;
  for (const message of messages) total += estimateMessageTokens(message);
  return total;
}

export function isCutPointMessage(message: Record<string, unknown>): boolean {
  return ["user", "assistant", "custom", "bashExecution", "branchSummary", "compactionSummary"].includes(String(message.role));
}

function contentText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter(block => block && block.type === "text" && typeof block.text === "string")
    .map(block => block.text)
    .join("\n");
}

function hasRenderableAssistant(message: AnyMessage): boolean {
  if (typeof message.content === "string") return message.content.trim().length > 0;
  if (!Array.isArray(message.content)) return false;
  return message.content.some(block =>
    (block?.type === "text" && typeof block.text === "string" && block.text.trim().length > 0)
    || (block?.type === "toolCall" && typeof block.id === "string")
    || block?.type === "image"
  );
}

function modelKeyOf(message: AnyMessage): string | undefined {
  return typeof message.provider === "string" && typeof message.model === "string"
    ? `${message.provider}/${message.model}`
    : undefined;
}

function clipSummary(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  const marker = `\n… [${text.length} chars; full content remains on the branch] …\n`;
  const remaining = Math.max(0, maxChars - marker.length);
  const head = Math.floor(remaining * 0.7);
  const tail = Math.max(0, remaining - head);
  return `${text.slice(0, head)}${marker}${tail > 0 ? text.slice(-tail) : ""}`;
}

function toolCallLine(name: string, args: unknown): string {
  let target = "";
  if (args && typeof args === "object" && !Array.isArray(args)) {
    const a = args as Record<string, unknown>;
    for (const field of ["path", "file_path", "file", "filename", "target"]) {
      if (typeof a[field] === "string" && a[field]) {
        target = a[field] as string;
        break;
      }
    }
    if (!target && typeof a.command === "string") target = a.command.trim().split("\n")[0];
    if (!target) {
      for (const field of ["pattern", "query", "url", "question", "prompt"]) {
        if (typeof a[field] === "string" && a[field]) {
          target = a[field] as string;
          break;
        }
      }
    }
  }
  if (!target) target = typeof args === "string" ? args : JSON.stringify(args ?? {});
  return `${name}: ${target}`;
}

function resultSuffix(message: AnyMessage): string {
  const text = contentText(message.content).trim();
  if (message.isError) return ` (error: ${clipSummary(text || "failed", 500)})`;
  if (message.toolName !== "bash") return "";
  const lines = text.split("\n").map(line => line.trim()).filter(Boolean);
  const last = lines.at(-1);
  return last ? ` → ${clipSummary(last, 300)}` : "";
}

function createCheckpoint(transition: string, ledger: {id?: string; line: string}[], notes: string[]): AnyMessage {
  const parts = [CHECKPOINT_PREFIX];
  if (transition) parts.push(transition);
  if (ledger.length) {
    parts.push("Files and commands:", ...ledger.map(item => `- ${item.line}`));
  }
  if (notes.length) {
    parts.push("Execution notes:", ...notes.map(note => `- ${note}`));
  }
  parts.push("When available, use branch_read with the ID after result: or branch_search for details. Verify current state independently.");
  return {
    role: "user",
    content: [{type: "text", text: parts.join("\n")}],
    timestamp: Date.now(),
  };
}

function projectMessages(messages: readonly AnyMessage[], options: RoleProjectionOptions): AnyMessage[] {
  const units: AnyMessage[][] = [];
  const currentRole = options.role;
  const planKey = options.planKey;
  const executorKey = options.executorKey;
  const lastUserIndex = messages.findLastIndex(message => message.role === "user");
  const hasPriorAssistant = lastUserIndex > 0 && messages.slice(0, lastUserIndex).some(message => message.role === "assistant");

  let phase: HistoricalPhase = "plan";
  let ledger: {id?: string; line: string}[] = [];
  const ledgerIndex = new Map<string, number>();
  let notes: string[] = [];
  let executorTouched = false;

  const resetExecutor = () => {
    ledger = [];
    ledgerIndex.clear();
    notes = [];
    executorTouched = false;
  };

  const flushExecutor = (transition: string) => {
    if (!executorTouched && ledger.length === 0 && notes.length === 0) return;
    units.push([createCheckpoint(transition, ledger, notes)]);
    resetExecutor();
  };

  const addExecutorMessage = (message: AnyMessage) => {
    executorTouched = true;
    const text = contentText(message.content).trim();
    if (text) notes.push(text);
    if (Array.isArray(message.content)) {
      for (const block of message.content) {
        if (!block || block.type !== "toolCall") continue;
        if (isModeTool(block.name)) continue;
        const line = toolCallLine(String(block.name ?? "tool"), block.arguments);
        const idx = ledger.length;
        ledger.push({id: block.id, line});
        if (typeof block.id === "string") ledgerIndex.set(block.id, idx);
      }
    }
  };

  const addExecutorResult = (message: AnyMessage) => {
    executorTouched = true;
    if (typeof message.toolCallId === "string" && ledgerIndex.has(message.toolCallId)) {
      const idx = ledgerIndex.get(message.toolCallId)!;
      if (ledger[idx]) {
        const id = options.resultIds?.get(resultKey(message));
        ledger[idx].line += resultSuffix(message) + (id ? ` [result:${id}]` : "");
      }
    }
  };

  for (let i = 0; i < messages.length; i++) {
    const message = messages[i];
    const role = String(message.role ?? "");
    if (role === "system") {
      units.push([{...message}]);
      continue;
    }
    if (role === "user") {
      if (i === lastUserIndex && hasPriorAssistant && (currentRole === "plan" || currentRole === "review")) {
        flushExecutor("Prior execution activity.");
        phase = currentRole;
      }
      units.push([{...message}]);
      continue;
    }
    if (role === "assistant") {
      const key = modelKeyOf(message);
      let messagePhase = phase;
      // Explicit mode changes define execution/review phases. Matching an executor
      // model id alone is not enough: earlier manual single-model turns may
      // have used that same model and must remain ordinary conversation history.
      if (phase === "executor" && key && planKey && key === planKey && planKey !== executorKey) {
        messagePhase = "plan";
      }
      if (messagePhase === "executor") {
        addExecutorMessage(message);
        // Execution can now finish without review. Close its ledger here so
        // later turns (even on the same physical model) keep their own history.
        if (message.stopReason === "stop") {
          flushExecutor("Execution completed.");
          phase = "plan";
        }
        continue;
      }
      const content = Array.isArray(message.content) ? message.content : [];
      const toolCalls = content.filter(block => block && block.type === "toolCall" && typeof block.id === "string");
      if (toolCalls.length) {
        let j = i + 1;
        const following: AnyMessage[] = [];
        while (j < messages.length && messages[j].role === "toolResult") {
          following.push(messages[j]);
          j++;
        }
        const byId = new Map<string, AnyMessage>();
        for (const result of following) {
          if (typeof result.toolCallId === "string") byId.set(result.toolCallId, result);
        }
        const keptCalls = toolCalls.filter(call => byId.has(call.id));
        if (keptCalls.length) {
          const assistant = {...message};
          if (keptCalls.length !== toolCalls.length) {
            const keptIds = new Set(keptCalls.map(call => call.id));
            assistant.content = content.filter(block => block?.type !== "toolCall" || keptIds.has(block.id));
          }
          const results = following.filter(result => typeof result.toolCallId === "string" && keptCalls.some(call => call.id === result.toolCallId));
          units.push([assistant, ...results.map(result => ({...result}))]);
          for (const result of following) {
            if (!isModeTool(result.toolName) || result.isError) continue;
            const details = result.details as {to?: HistoricalPhase} | undefined;
            if (details?.to && ["plan", "executor", "review"].includes(details.to)) phase = details.to;
          }
          i = j - 1;
          continue;
        }
        const textOnly = {...message, content: content.filter(block => block?.type !== "toolCall")};
        if (hasRenderableAssistant(textOnly)) units.push([textOnly]);
        continue;
      }
      if (hasRenderableAssistant(message)) units.push([{...message}]);
      continue;
    }
    if (role === "toolResult") {
      const isSwitch = isModeTool(message.toolName) && !message.isError;
      const details = isSwitch ? message.details as {from?: HistoricalPhase; to?: HistoricalPhase} | undefined : undefined;
      if (phase === "executor") {
        if (isSwitch && details?.to && ["plan", "executor", "review"].includes(details.to)) {
          flushExecutor(`Mode: execute -> ${modeName(details.to)}.`);
          phase = details.to;
        } else {
          addExecutorResult(message);
        }
        continue;
      }
      if (isSwitch && details?.to && ["plan", "executor", "review"].includes(details.to)) {
        phase = details.to;
      }
      // Orphan tool results are omitted so the projected request never carries
      // a tool result without its matching assistant tool call.
      continue;
    }
    if (role === "branchSummary" || role === "compactionSummary" || role === "custom" || role === "bashExecution") {
      if (role === "bashExecution" && message.excludeFromContext) continue;
      units.push([{...message}]);
      continue;
    }
    if (message.content !== undefined) units.push([{...message}]);
  }
  flushExecutor("Execution activity.");
  return units.flat();
}

export function projectRoleContext(messages: readonly AnyMessage[], options: RoleProjectionOptions): AnyMessage[] {
  return projectMessages(messages, options);
}
