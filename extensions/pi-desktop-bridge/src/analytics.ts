import { SessionManager } from "@earendil-works/pi-coding-agent";
import { aggregateFiles, type AnalyticsOptions, type AnalyticsResult } from "./analytics-core.ts";

export { aggregateFiles, localDayKey, localHourKey, parseSessionFileRecords, type AnalyticsOptions, type AnalyticsRange, type AnalyticsResult } from "./analytics-core.ts";

const CACHE_TTL_MS = 15_000;

let cachedFiles: Array<{ path: string; cwd: string }> | null = null;
let cachedFilesAtMs = 0;
const resultCache = new Map<string, { atMs: number; result: AnalyticsResult }>();

export interface ComputeAnalyticsOptions extends AnalyticsOptions {
  force?: boolean;
}

export async function computeAnalytics(options: ComputeAnalyticsOptions = {}): Promise<AnalyticsResult> {
  const now = Date.now();
  const force = options.force === true;
  const range = options.range ?? "30d";
  const cwd = options.cwd?.trim() || "";
  const cacheKey = `${range}:${cwd}:${options.fromMs ?? ""}:${options.toMs ?? ""}`;

  if (force) {
    cachedFiles = null;
    cachedFilesAtMs = 0;
    resultCache.clear();
  } else {
    const cachedResult = resultCache.get(cacheKey);
    if (cachedResult && now - cachedResult.atMs < CACHE_TTL_MS) {
      return cachedResult.result;
    }
  }

  let files = cachedFiles;
  if (!files || now - cachedFilesAtMs >= CACHE_TTL_MS) {
    const sessions = await SessionManager.listAll();
    files = sessions.map((s) => ({ path: s.path, cwd: s.cwd || "" }));
    cachedFiles = files;
    cachedFilesAtMs = now;
  }

  const result = aggregateFiles(files, options);
  resultCache.set(cacheKey, { atMs: now, result });
  if (resultCache.size > 32) {
    const oldestKey = resultCache.keys().next().value;
    if (oldestKey !== undefined) {
      resultCache.delete(oldestKey);
    }
  }
  return result;
}
