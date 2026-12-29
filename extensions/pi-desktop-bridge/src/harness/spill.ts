import { randomUUID } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { agentDir } from "./config.ts";

export const SPILL_THRESHOLD_BYTES = 32_768;
const HEAD_BYTES = 4096;
const TAIL_BYTES = 2048;
const MAX_AGE_MS = 7 * 86_400 * 1000;
const SPILL_ID_RE = /^spill:([a-f0-9-]+)$/i;
const SENSITIVE_RE = /auth\.json|-----BEGIN [^\n]*PRIVATE KEY|bearer\s+\S+|sk-[a-z0-9_-]{12,}|["']?(?:password|passwd|token|api[_-]?key|secret|credential|authorization)["']?\s*[:=]\s*["']?\S+/i;

function isInsideDir(candidate: string, parent: string): boolean {
  const c = resolve(candidate);
  const p = resolve(parent);
  return c === p || c.startsWith(p.endsWith("/") ? p : `${p}/`);
}

function safeSpillDir(baseDir: string, workspaceCwd?: string): string | undefined {
  const target = resolve(baseDir);
  if (workspaceCwd) {
    try {
      const wsReal = realpathSync(workspaceCwd);
      if (isInsideDir(target, wsReal)) return undefined;
    } catch {
      if (isInsideDir(target, workspaceCwd)) return undefined;
    }
  }
  try {
    if (existsSync(target)) {
      if (lstatSync(target).isSymbolicLink()) return undefined;
    } else {
      mkdirSync(target, { recursive: true });
    }
    return target;
  } catch {
    return undefined;
  }
}

export interface SpillWriteResult {
  id: string;
  bytes: number;
  lines: number;
  preview: string;
}

export interface SpillReadResult {
  text: string;
  details: Record<string, unknown>;
}

/**
 * External bounded tool-output spill store.
 * Offloads oversized non-sensitive tool outputs outside the workspace so the
 * active context window stays compact while full content remains readable in chunks.
 */
export class SpillStore {
  readonly dir?: string;

  constructor(options?: { baseDir?: string; workspaceCwd?: string }) {
    const rawDir = options?.baseDir ?? join(agentDir(), "pi-harness-spill");
    const safe = safeSpillDir(rawDir, options?.workspaceCwd);
    if (safe) {
      this.dir = safe;
      this.#sweepOld();
    }
  }

  get enabled(): boolean {
    return Boolean(this.dir);
  }

  #sweepOld(): void {
    if (!this.dir) return;
    const cutoff = Date.now() - MAX_AGE_MS;
    try {
      for (const name of readdirSync(this.dir)) {
        if (!name.endsWith(".txt")) continue;
        const full = join(this.dir, name);
        const st = statSync(full);
        if (st.mtimeMs < cutoff) rmSync(full, { force: true });
      }
    } catch {
      // Non-fatal cleanup error.
    }
  }

  write(toolName: string, text: string, readToolName = "branch_read"): SpillWriteResult | undefined {
    if (!this.dir) return undefined;
    const buf = Buffer.from(text, "utf8");
    if (buf.length <= SPILL_THRESHOLD_BYTES) return undefined;
    if (SENSITIVE_RE.test(text)) return undefined;
    const rawId = randomUUID();
    const id = `spill:${rawId}`;
    const finalPath = join(this.dir, `${rawId}.txt`);
    const tmpPath = `${finalPath}.${process.pid}.tmp`;
    try {
      writeFileSync(tmpPath, buf, { mode: 0o600 });
      renameSync(tmpPath, finalPath);
    } catch {
      rmSync(tmpPath, { force: true });
      return undefined;
    }
    const lines = text.split("\n").length;
    const head = buf.subarray(0, HEAD_BYTES).toString("utf8");
    const tail = buf.subarray(Math.max(HEAD_BYTES, buf.length - TAIL_BYTES)).toString("utf8");
    const omitted = Math.max(0, buf.length - HEAD_BYTES - TAIL_BYTES);
    const preview = [
      head,
      `\n… [omitted ${omitted} bytes from ${toolName}] …\n`,
      tail,
      `\n[Full output spilled to ${id} (${buf.length} bytes, ${lines} lines). Use ${readToolName}({ id: "${id}", offset, limit }) to read chunks.]`,
    ].join("");
    return { id, bytes: buf.length, lines, preview };
  }

  read(spillId: string, offset = 0, limit = 12000): SpillReadResult {
    if (!this.dir) throw new Error("Spill store is unavailable");
    const match = SPILL_ID_RE.exec(spillId.trim());
    if (!match) throw new Error("Invalid spill ID");
    if (!Number.isInteger(offset) || offset < 0) throw new Error("Expected a non-negative integer offset");
    if (!Number.isInteger(limit) || limit < 1 || limit > 50000) throw new Error("Expected limit between 1 and 50000");
    const filePath = join(this.dir, `${match[1]}.txt`);
    if (!existsSync(filePath)) throw new Error(`Spill record not found: ${spillId}`);
    const text = readFileSync(filePath, "utf8");
    if (offset >= text.length) {
      return {
        text: `End of ${spillId} (${text.length} chars).`,
        details: { id: spillId, offset, end: text.length, total: text.length },
      };
    }
    const end = Math.min(text.length, offset + limit);
    const header = `[${spillId}] characters ${offset}-${end} of ${text.length}`;
    const suffix = end < text.length ? `\n… Continue with offset ${end}` : "";
    return {
      text: `${header}\n${text.slice(offset, end)}${suffix}`,
      details: { id: spillId, offset, end, total: text.length },
    };
  }
}

export function installSpillStore(
  pi: ExtensionAPI,
  store: SpillStore,
  readToolName: "branch_read" | "memory_read",
): void {
  if (!store.enabled) return;
  pi.on("tool_result", (event) => {
    const ev = event as { toolName?: string; content?: Array<{ type?: string; text?: string }> };
    if (!ev || ev.toolName === readToolName) return;
    if (!Array.isArray(ev.content)) return;
    let changed = false;
    const nextContent = ev.content.map((block) => {
      if (!block || block.type !== "text" || typeof block.text !== "string") return block;
      if (Buffer.byteLength(block.text, "utf8") <= SPILL_THRESHOLD_BYTES) return block;
      const spilled = store.write(ev.toolName || "tool", block.text, readToolName);
      if (!spilled) return block;
      changed = true;
      return { ...block, text: spilled.preview };
    });
    if (changed) {
      return { content: nextContent };
    }
  });
}
