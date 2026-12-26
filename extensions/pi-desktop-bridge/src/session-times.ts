import { open, stat, type FileHandle } from "node:fs/promises";

export interface SessionTimes {
  lastPromptMs: number;
  lastResponseMs: number;
}

const cache = new Map<string, { size: number; mtimeMs: number; ctimeMs: number; times: SessionTimes }>();

// Read from the tail, joining split records before decoding UTF-8. Only LF separates records.
async function* reverseLines(file: FileHandle, end: number): AsyncGenerator<string> {
  const fragments: Buffer[] = [];
  while (end > 0) {
    const length = Math.min(end, 32 * 1024);
    end -= length;
    const chunk = Buffer.allocUnsafe(length);
    let offset = 0;
    while (offset < length) {
      const { bytesRead } = await file.read(chunk, offset, length - offset, end + offset);
      if (!bytesRead) throw new Error("Session truncated during read");
      offset += bytesRead;
    }
    let right = length;
    while (right > 0) {
      const lf = chunk.lastIndexOf(0x0a, right - 1);
      const part = chunk.subarray(lf + 1, right);
      if (lf < 0) {
        fragments.push(part);
        break;
      }
      if (fragments.length) {
        fragments.push(part);
        yield Buffer.concat(fragments.reverse()).toString("utf8");
        fragments.length = 0;
      } else if (part.length) {
        yield part.toString("utf8");
      }
      right = lf;
    }
  }
  if (fragments.length) yield Buffer.concat(fragments.reverse()).toString("utf8");
}

async function readTimes(path: string): Promise<SessionTimes> {
  const times = { lastPromptMs: 0, lastResponseMs: 0 };
  try {
    const { size, mtimeMs, ctimeMs } = await stat(path);
    const cached = cache.get(path);
    if (cached && cached.size === size && cached.mtimeMs === mtimeMs && cached.ctimeMs === ctimeMs) {
      return cached.times;
    }
    const file = await open(path, "r");
    try {
      for await (const line of reverseLines(file, size)) {
        let entry;
        try {
          entry = JSON.parse(line);
        } catch {
          continue; // A live session may end with an incomplete record.
        }
        if (entry?.type !== "message") continue;
        const role = entry.message?.role;
        if (role !== "user" && role !== "assistant") continue;
        const key = role === "user" ? "lastPromptMs" : "lastResponseMs";
        if (times[key]) continue;
        const ms = entry.message.timestamp;
        const fallback = entry.timestamp;
        const timestamp = Number.isSafeInteger(ms) && ms > 0 ? ms
          : typeof fallback === "string" ? Date.parse(fallback) : fallback;
        if (Number.isSafeInteger(timestamp) && timestamp > 0) times[key] = timestamp;
        if (times.lastPromptMs && times.lastResponseMs) break;
      }
    } finally {
      await file.close();
    }
    cache.set(path, { size, mtimeMs, ctimeMs, times });
  } catch {
    // A missing or unreadable session must not break the entire sidebar.
    cache.delete(path);
  }
  return times;
}

export async function sessionTimes(paths: string[]): Promise<SessionTimes[]> {
  const active = new Set(paths);
  for (const path of cache.keys()) if (!active.has(path)) cache.delete(path);
  const result: SessionTimes[] = [];
  let next = 0;
  async function worker() {
    while (next < paths.length) {
      const index = next++;
      result[index] = await readTimes(paths[index]);
    }
  }
  await Promise.all(Array.from({ length: Math.min(8, paths.length) }, worker));
  return result;
}
