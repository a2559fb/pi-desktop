import { readFileSync, statSync } from "node:fs";

export type AnalyticsRange = "24h" | "today" | "7d" | "30d" | "all" | "custom";

interface UsageNumbers {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  reasoning: number;
  totalTokens: number;
  costInput: number;
  costOutput: number;
  costCacheRead: number;
  costCacheWrite: number;
  costTotal: number;
}

interface RecordSummary {
  day: string;
  tsMs: number;
  kind: "assistant" | "user" | "toolResult" | "usage" | "compaction" | "branch_summary";
  modelKey?: string;
  provider?: string;
  model?: string;
  toolNames?: string[];
  usage?: UsageNumbers;
}

interface CachedFileSummary {
  mtimeMs: number;
  size: number;
  cwd: string;
  sessionId: string;
  records: RecordSummary[];
}

const fileCache = new Map<string, CachedFileSummary>();

function emptyUsage(): UsageNumbers {
  return {
    input: 0,
    output: 0,
    cacheRead: 0,
    cacheWrite: 0,
    reasoning: 0,
    totalTokens: 0,
    costInput: 0,
    costOutput: 0,
    costCacheRead: 0,
    costCacheWrite: 0,
    costTotal: 0,
  };
}

function addUsage(target: UsageNumbers, src: UsageNumbers): void {
  target.input += src.input;
  target.output += src.output;
  target.cacheRead += src.cacheRead;
  target.cacheWrite += src.cacheWrite;
  target.reasoning += src.reasoning;
  target.totalTokens += src.totalTokens;
  target.costInput += src.costInput;
  target.costOutput += src.costOutput;
  target.costCacheRead += src.costCacheRead;
  target.costCacheWrite += src.costCacheWrite;
  target.costTotal += src.costTotal;
}

function num(v: unknown): number {
  return typeof v === "number" && Number.isFinite(v) ? v : 0;
}

function extractUsage(raw: unknown): UsageNumbers | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const u = raw as Record<string, unknown>;
  const input = num(u.input);
  const output = num(u.output);
  const cacheRead = num(u.cacheRead);
  const cacheWrite = num(u.cacheWrite);
  const reasoning = num(u.reasoning);
  const totalTokens = num(u.totalTokens) || input + output + cacheRead + cacheWrite;
  const c = (u.cost && typeof u.cost === "object" ? u.cost : {}) as Record<string, unknown>;
  const costInput = num(c.input);
  const costOutput = num(c.output);
  const costCacheRead = num(c.cacheRead);
  const costCacheWrite = num(c.cacheWrite);
  const costTotal = num(c.total) || costInput + costOutput + costCacheRead + costCacheWrite;
  if (totalTokens === 0 && costTotal === 0 && input === 0 && output === 0 && cacheRead === 0 && cacheWrite === 0) {
    return undefined;
  }
  return {
    input,
    output,
    cacheRead,
    cacheWrite,
    reasoning,
    totalTokens,
    costInput,
    costOutput,
    costCacheRead,
    costCacheWrite,
    costTotal,
  };
}

export function localDayKey(tsMs: number): string {
  const d = new Date(tsMs);
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

export function localHourKey(tsMs: number): string {
  const d = new Date(tsMs);
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  const h = String(d.getHours()).padStart(2, "0");
  return `${m}-${day} ${h}:00`;
}

function parseTimestamp(entryTs: unknown, msgTs: unknown): number {
  if (typeof msgTs === "number" && Number.isFinite(msgTs) && msgTs > 0) return msgTs;
  if (typeof entryTs === "string") {
    const parsed = Date.parse(entryTs);
    if (Number.isFinite(parsed)) return parsed;
  }
  return 0;
}

export function parseSessionFileRecords(content: string, fallbackCwd = ""): {
  cwd: string;
  sessionId: string;
  records: RecordSummary[];
} {
  let cwd = fallbackCwd;
  let sessionId = "";
  const records: RecordSummary[] = [];

  const lines = content.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trim();
    if (!line) continue;
    let entry: Record<string, unknown>;
    try {
      entry = JSON.parse(line) as Record<string, unknown>;
    } catch {
      continue;
    }
    if (!entry || typeof entry !== "object") continue;

    const type = entry.type;
    if (type === "session") {
      if (typeof entry.cwd === "string" && entry.cwd) cwd = entry.cwd;
      if (typeof entry.id === "string") sessionId = entry.id;
      continue;
    }

    if (type === "message") {
      const msg = entry.message as Record<string, unknown> | undefined;
      if (!msg || typeof msg !== "object") continue;
      const role = msg.role;
      const tsMs = parseTimestamp(entry.timestamp, msg.timestamp);
      const day = tsMs > 0 ? localDayKey(tsMs) : "unknown";

      if (role === "user") {
        records.push({ day, tsMs, kind: "user" });
      } else if (role === "assistant") {
        const provider = typeof msg.provider === "string" ? msg.provider : "unknown";
        const model = typeof msg.model === "string" ? msg.model : "unknown";
        const modelKey = `${provider}/${model}`;
        const usage = extractUsage(msg.usage);
        const toolNames: string[] = [];
        if (Array.isArray(msg.content)) {
          for (const block of msg.content) {
            if (block && typeof block === "object" && (block as Record<string, unknown>).type === "toolCall") {
              const name = (block as Record<string, unknown>).name;
              if (typeof name === "string" && name) toolNames.push(name);
            }
          }
        }
        records.push({ day, tsMs, kind: "assistant", provider, model, modelKey, usage, toolNames });
      } else if (role === "toolResult") {
        const usage = extractUsage(msg.usage);
        if (usage) {
          records.push({ day, tsMs, kind: "toolResult", usage });
        }
      }
    } else if (type === "usage") {
      const usage = extractUsage(entry.usage);
      if (usage) {
        const tsMs = parseTimestamp(entry.timestamp, undefined);
        const day = tsMs > 0 ? localDayKey(tsMs) : "unknown";
        const provider = typeof entry.provider === "string" ? entry.provider : "unknown";
        const model = typeof entry.model === "string" ? entry.model : "unknown";
        records.push({ day, tsMs, kind: "usage", provider, model, modelKey: `${provider}/${model}`, usage });
      }
    } else if (type === "compaction" || type === "branch_summary") {
      const usage = extractUsage(entry.usage);
      if (usage) {
        const tsMs = parseTimestamp(entry.timestamp, undefined);
        const day = tsMs > 0 ? localDayKey(tsMs) : "unknown";
        records.push({ day, tsMs, kind: type, usage });
      }
    }
  }

  return { cwd, sessionId, records };
}

function loadCachedFile(filePath: string, fallbackCwd: string): CachedFileSummary | undefined {
  let st;
  try {
    st = statSync(filePath);
  } catch {
    fileCache.delete(filePath);
    return undefined;
  }
  const existing = fileCache.get(filePath);
  if (existing && existing.mtimeMs === st.mtimeMs && existing.size === st.size) {
    return existing;
  }
  try {
    const content = readFileSync(filePath, "utf8");
    const parsed = parseSessionFileRecords(content, fallbackCwd);
    const summary: CachedFileSummary = {
      mtimeMs: st.mtimeMs,
      size: st.size,
      cwd: parsed.cwd,
      sessionId: parsed.sessionId,
      records: parsed.records,
    };
    fileCache.set(filePath, summary);
    return summary;
  } catch {
    return undefined;
  }
}

export interface AnalyticsOptions {
  range?: AnalyticsRange;
  cwd?: string;
  nowMs?: number;
  fromMs?: number;
  toMs?: number;
}

export interface AnalyticsResult {
  range: AnalyticsRange;
  generatedAt: string;
  cwdFilter?: string;
  fromMs?: number;
  toMs?: number;
  totals: {
    sessions: number;
    userMessages: number;
    assistantMessages: number;
    toolCalls: number;
    inputTokens: number;
    outputTokens: number;
    cacheReadTokens: number;
    cacheWriteTokens: number;
    reasoningTokens: number;
    totalTokens: number;
    costInput: number;
    costOutput: number;
    costCacheRead: number;
    costCacheWrite: number;
    costTotal: number;
    cacheHitRate: number;
    estimatedCacheSavings: number;
  };
  today: {
    costTotal: number;
    totalTokens: number;
    sessions: number;
    assistantMessages: number;
    toolCalls: number;
  };
  daily: Array<{
    day: string;
    costTotal: number;
    totalTokens: number;
    inputTokens: number;
    outputTokens: number;
    cacheReadTokens: number;
    cacheWriteTokens: number;
    sessions: number;
    toolCalls: number;
  }>;
  byModel: Array<{
    modelKey: string;
    provider: string;
    model: string;
    messages: number;
    inputTokens: number;
    outputTokens: number;
    cacheReadTokens: number;
    cacheWriteTokens: number;
    totalTokens: number;
    costTotal: number;
    cacheHitRate: number;
  }>;
  byProject: Array<{
    cwd: string;
    sessions: number;
    messages: number;
    toolCalls: number;
    totalTokens: number;
    costTotal: number;
  }>;
  topTools: Array<{
    name: string;
    count: number;
  }>;
}

function boundsForRange(
  range: AnalyticsRange,
  nowMs: number,
  fromMs?: number,
  toMs?: number,
): { startMs: number; endMs: number; byHour: boolean } {
  const now = new Date(nowMs);
  if (range === "24h") {
    return { startMs: nowMs - 24 * 3600 * 1000, endMs: nowMs, byHour: true };
  }
  if (range === "today") {
    return {
      startMs: new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime(),
      endMs: nowMs,
      byHour: true,
    };
  }
  if (range === "7d") {
    const start = new Date(now.getFullYear(), now.getMonth(), now.getDate());
    start.setDate(start.getDate() - 6);
    return { startMs: start.getTime(), endMs: nowMs, byHour: false };
  }
  if (range === "30d") {
    const start = new Date(now.getFullYear(), now.getMonth(), now.getDate());
    start.setDate(start.getDate() - 29);
    return { startMs: start.getTime(), endMs: nowMs, byHour: false };
  }
  if (range === "custom") {
    let startMs = typeof fromMs === "number" && Number.isFinite(fromMs) ? fromMs : 0;
    let endMs = typeof toMs === "number" && Number.isFinite(toMs) ? toMs : nowMs;
    if (startMs > endMs) [startMs, endMs] = [endMs, startMs];
    const span = endMs - startMs;
    return { startMs, endMs, byHour: span > 0 && span <= 48 * 3600 * 1000 };
  }
  return { startMs: 0, endMs: 0, byHour: false };
}

export function aggregateFiles(
  files: Array<{ path: string; cwd: string }>,
  options: AnalyticsOptions = {},
): AnalyticsResult {
  const range: AnalyticsRange =
    options.range === "24h"
    || options.range === "today"
    || options.range === "7d"
    || options.range === "30d"
    || options.range === "all"
    || options.range === "custom"
      ? options.range
      : "30d";
  const nowMs = options.nowMs ?? Date.now();
  const todayKey = localDayKey(nowMs);
  const { startMs, endMs, byHour } = boundsForRange(range, nowMs, options.fromMs, options.toMs);
  const cwdFilter = options.cwd && options.cwd.trim() ? options.cwd.trim() : undefined;

  const totalUsage = emptyUsage();
  let sessionsInRange = 0;
  let userMessages = 0;
  let assistantMessages = 0;
  let toolCalls = 0;
  let estimatedCacheSavings = 0;

  let todayCostTotal = 0;
  let todayTotalTokens = 0;
  let todaySessions = 0;
  let todayAssistantMessages = 0;
  let todayToolCalls = 0;

  const dailyMap = new Map<string, { day: string; usage: UsageNumbers; sessions: Set<string>; toolCalls: number }>();
  const modelMap = new Map<
    string,
    { modelKey: string; provider: string; model: string; messages: number; usage: UsageNumbers }
  >();
  const projectMap = new Map<
    string,
    { cwd: string; sessions: number; messages: number; toolCalls: number; totalTokens: number; costTotal: number }
  >();
  const toolCounts = new Map<string, number>();

  for (const file of files) {
    const summary = loadCachedFile(file.path, file.cwd);
    if (!summary) continue;
    const projectCwd = summary.cwd || file.cwd || "unknown";
    if (cwdFilter && projectCwd !== cwdFilter) continue;

    let fileHasRangeActivity = false;
    let fileHasTodayActivity = false;
    let fileRangeMessages = 0;
    let fileRangeTools = 0;
    let fileRangeTokens = 0;
    let fileRangeCost = 0;

    for (const rec of summary.records) {
      if (rec.day === todayKey) {
        fileHasTodayActivity = true;
        if (rec.kind === "assistant") todayAssistantMessages += 1;
        if (rec.toolNames) todayToolCalls += rec.toolNames.length;
        if (rec.usage) {
          todayCostTotal += rec.usage.costTotal;
          todayTotalTokens += rec.usage.totalTokens;
        }
      }

      if (startMs > 0 && rec.tsMs < startMs) continue;
      if (endMs > 0 && rec.tsMs > endMs) continue;
      fileHasRangeActivity = true;

      if (rec.kind === "user") {
        userMessages += 1;
        fileRangeMessages += 1;
      } else if (rec.kind === "assistant") {
        assistantMessages += 1;
        fileRangeMessages += 1;
      }

      if (rec.toolNames && rec.toolNames.length > 0) {
        toolCalls += rec.toolNames.length;
        fileRangeTools += rec.toolNames.length;
        for (const name of rec.toolNames) {
          toolCounts.set(name, (toolCounts.get(name) ?? 0) + 1);
        }
      }

      if (rec.day !== "unknown") {
        const bucketKey = byHour && rec.tsMs > 0 ? localHourKey(rec.tsMs) : rec.day;
        let dBucket = dailyMap.get(bucketKey);
        if (!dBucket) {
          dBucket = { day: bucketKey, usage: emptyUsage(), sessions: new Set(), toolCalls: 0 };
          dailyMap.set(bucketKey, dBucket);
        }
        dBucket.sessions.add(file.path);
        if (rec.toolNames) dBucket.toolCalls += rec.toolNames.length;
        if (rec.usage) addUsage(dBucket.usage, rec.usage);
      }

      if (rec.usage) {
        addUsage(totalUsage, rec.usage);
        fileRangeTokens += rec.usage.totalTokens;
        fileRangeCost += rec.usage.costTotal;

        if (rec.usage.cacheRead > 0 && rec.usage.input > 0 && rec.usage.costInput > 0) {
          const inferredInputRate = rec.usage.costInput / rec.usage.input;
          const fullCacheCost = rec.usage.cacheRead * inferredInputRate;
          if (fullCacheCost > rec.usage.costCacheRead) {
            estimatedCacheSavings += fullCacheCost - rec.usage.costCacheRead;
          }
        }
      }

      if ((rec.kind === "assistant" || rec.kind === "usage") && rec.modelKey) {
        let mBucket = modelMap.get(rec.modelKey);
        if (!mBucket) {
          mBucket = {
            modelKey: rec.modelKey,
            provider: rec.provider || "unknown",
            model: rec.model || "unknown",
            messages: 0,
            usage: emptyUsage(),
          };
          modelMap.set(rec.modelKey, mBucket);
        }
        if (rec.kind === "assistant") mBucket.messages += 1;
        if (rec.usage) addUsage(mBucket.usage, rec.usage);
      }
    }

    if (fileHasTodayActivity) todaySessions += 1;
    if (fileHasRangeActivity) {
      sessionsInRange += 1;
      let pBucket = projectMap.get(projectCwd);
      if (!pBucket) {
        pBucket = { cwd: projectCwd, sessions: 0, messages: 0, toolCalls: 0, totalTokens: 0, costTotal: 0 };
        projectMap.set(projectCwd, pBucket);
      }
      pBucket.sessions += 1;
      pBucket.messages += fileRangeMessages;
      pBucket.toolCalls += fileRangeTools;
      pBucket.totalTokens += fileRangeTokens;
      pBucket.costTotal += fileRangeCost;
    }
  }

  const cacheDenom = totalUsage.input + totalUsage.cacheRead + totalUsage.cacheWrite;
  const cacheHitRate = cacheDenom > 0 ? totalUsage.cacheRead / cacheDenom : 0;

  const daily = [...dailyMap.values()]
    .sort((a, b) => a.day.localeCompare(b.day))
    .map((d) => ({
      day: d.day,
      costTotal: d.usage.costTotal,
      totalTokens: d.usage.totalTokens,
      inputTokens: d.usage.input,
      outputTokens: d.usage.output,
      cacheReadTokens: d.usage.cacheRead,
      cacheWriteTokens: d.usage.cacheWrite,
      sessions: d.sessions.size,
      toolCalls: d.toolCalls,
    }));

  const byModel = [...modelMap.values()]
    .sort((a, b) => b.usage.costTotal - a.usage.costTotal || b.usage.totalTokens - a.usage.totalTokens)
    .map((m) => {
      const denom = m.usage.input + m.usage.cacheRead + m.usage.cacheWrite;
      return {
        modelKey: m.modelKey,
        provider: m.provider,
        model: m.model,
        messages: m.messages,
        inputTokens: m.usage.input,
        outputTokens: m.usage.output,
        cacheReadTokens: m.usage.cacheRead,
        cacheWriteTokens: m.usage.cacheWrite,
        totalTokens: m.usage.totalTokens,
        costTotal: m.usage.costTotal,
        cacheHitRate: denom > 0 ? m.usage.cacheRead / denom : 0,
      };
    });

  const byProject = [...projectMap.values()].sort(
    (a, b) => b.costTotal - a.costTotal || b.totalTokens - a.totalTokens,
  );

  const topTools = [...toolCounts.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 12)
    .map(([name, count]) => ({ name, count }));

  return {
    range,
    generatedAt: new Date(nowMs).toISOString(),
    cwdFilter,
    ...(range === "custom" ? { fromMs: startMs, toMs: endMs } : {}),
    totals: {
      sessions: sessionsInRange,
      userMessages,
      assistantMessages,
      toolCalls,
      inputTokens: totalUsage.input,
      outputTokens: totalUsage.output,
      cacheReadTokens: totalUsage.cacheRead,
      cacheWriteTokens: totalUsage.cacheWrite,
      reasoningTokens: totalUsage.reasoning,
      totalTokens: totalUsage.totalTokens,
      costInput: totalUsage.costInput,
      costOutput: totalUsage.costOutput,
      costCacheRead: totalUsage.costCacheRead,
      costCacheWrite: totalUsage.costCacheWrite,
      costTotal: totalUsage.costTotal,
      cacheHitRate,
      estimatedCacheSavings,
    },
    today: {
      costTotal: todayCostTotal,
      totalTokens: todayTotalTokens,
      sessions: todaySessions,
      assistantMessages: todayAssistantMessages,
      toolCalls: todayToolCalls,
    },
    daily,
    byModel,
    byProject,
    topTools,
  };
}
