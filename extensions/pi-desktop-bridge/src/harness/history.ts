import { createHash, randomUUID } from "node:crypto";
import { constants } from "node:fs";
import { mkdir, open, rename, unlink } from "node:fs/promises";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import type { ExtensionAPI, ExtensionContext, SessionEntry } from "@earendil-works/pi-coding-agent";
import { agentDir, envTranslator } from "./config.ts";
import {
  ProjectHistoryStore,
  readLegacyCheckpointRaw,
  type FileHistoryChange,
  type FileHistoryChangeRecord,
  type HistoryImage,
  type StoredHistoryImage,
} from "./project-history.ts";
import { checkedPath, workspaceRoots, type Translator } from "./workspace.ts";

export const CHECKPOINT = "harness.checkpoint";
export const MAX_FILE = 2 * 1024 * 1024;
export const MAX_TURN_BYTES = 8 * 1024 * 1024;
type Image = HistoryImage;
type Baseline = { image: StoredHistoryImage | null };
type ExclusionReason = "too-large" | "links" | "binary" | "protected" | "outside" | "file-limit" | "turn-budget" | "unreadable";
class ExcludedError extends Error {
  readonly reason: ExclusionReason;
  readonly detail?: string;
  constructor(reason: ExclusionReason, detail?: string) {
    super(reasonText(envTranslator(), reason, detail));
    this.name = "ExcludedError";
    this.reason = reason;
    this.detail = detail;
  }
}
const reasonText = (t: Translator, reason: ExclusionReason, detail?: string) => {
  if (reason === "too-large") return t(`exceeds ${MAX_FILE} bytes`, `超过 ${MAX_FILE} 字节`);
  if (reason === "links") return t("links and special files are excluded", "链接和特殊文件不支持");
  if (reason === "binary") return t("binary or protected content", "二进制或受保护内容");
  if (reason === "protected") return t("protected or invalid path", "受保护或无效路径");
  if (reason === "outside") return t("outside workspace", "不在工作区内");
  if (reason === "file-limit") return t("more than 16 files in one turn", "单轮超过 16 个文件");
  if (reason === "turn-budget") return t(`turn capture exceeds ${MAX_TURN_BYTES} bytes`, `单轮捕获超过 ${MAX_TURN_BYTES} 字节`);
  return detail ? t(`unreadable: ${detail}`, `无法读取：${detail}`) : t("unreadable", "无法读取");
};
type Ref = { id: string; key: string };

const KEY_BEGIN = Buffer.from("-----begin ");
const KEY_PREFIX = Buffer.from("sk-");
function asciiIncludes(buffer: Buffer, needle: Buffer): boolean {
  outer: for (let i = 0; i <= buffer.length - needle.length; i++) {
    for (let j = 0; j < needle.length; j++) {
      const byte = buffer[i + j]!;
      const lowered = byte >= 65 && byte <= 90 ? byte + 32 : byte;
      if (lowered !== needle[j]) continue outer;
    }
    return true;
  }
  return false;
}
const containsProtected = (content: Buffer) =>
  content.includes(0) || (
    (asciiIncludes(content, KEY_BEGIN) || asciiIncludes(content, KEY_PREFIX)) &&
    /-----BEGIN [^\n]*PRIVATE KEY|\bsk-[a-z0-9_-]{16,}/i.test(content.toString("latin1"))
  );

const hash = (image: Image | StoredHistoryImage) => "hash" in image ? image.hash : createHash("sha256").update(image.content).digest("hex");
const same = (a: Image | StoredHistoryImage | null, b: Image | StoredHistoryImage | null) =>
  a === null ? b === null : b !== null && a.mode === b.mode && hash(a) === hash(b);
const reverse = ({ file, before, after }: FileHistoryChange): FileHistoryChange => ({ file, before: after, after: before });

// Paths come only from local snapshots, never from a session's serialized file list.
async function localPath(cwd: string, path: string) {
  const target = resolve(cwd, path);
  const roots = await workspaceRoots(cwd);
  for (const [alias, root] of roots) {
    for (const base of [root, resolve(cwd, alias)]) {
      const rel = relative(base, target);
      if (!rel || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) continue;
      const file = await checkedPath(root, rel.split(sep).join("/"), true);
      const fromAgent = relative(resolve(agentDir()), file);
      if (!fromAgent.startsWith(`..${sep}`) && !isAbsolute(fromAgent)) throw new Error("Protected agent storage");
      return file;
    }
  }
  throw new Error("Outside workspace");
}

async function image(file: string): Promise<Image | null> {
  const handle = await open(file, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0)).catch(error => {
    if (error.code === "ENOENT") return null;
    const reason: ExclusionReason = error.code === "ELOOP" ? "links" : error.code === "EACCES" || error.code === "EPERM" ? "protected" : "unreadable";
    throw new ExcludedError(reason, error.code);
  });
  if (!handle) return null;
  try {
    const stat = await handle.stat();
    if (!stat.isFile() || stat.nlink > 1) throw new ExcludedError("links");
    if (stat.size > MAX_FILE) throw new ExcludedError("too-large");
    const data = Buffer.allocUnsafe(stat.size + 1);
    let bytesRead = 0;
    while (bytesRead < data.length) {
      const result = await handle.read(data, bytesRead, data.length - bytesRead, bytesRead);
      if (result.bytesRead === 0) break;
      bytesRead += result.bytesRead;
    }
    if (bytesRead !== stat.size) throw new Error("File changed during capture");
    const content = data.subarray(0, bytesRead);
    if (containsProtected(content)) throw new ExcludedError("binary");
    return { content, mode: stat.mode & 0o777 };
  } finally { await handle.close(); }
}

function classify(error: unknown): { reason: ExclusionReason; detail?: string } {
  if (error instanceof ExcludedError) return { reason: error.reason, ...(error.detail ? { detail: error.detail } : {}) };
  const message = error instanceof Error ? error.message : String(error);
  if (/Protected agent storage|Protected or invalid path|受保护或无效|受保护/.test(message)) return { reason: "protected" };
  if (/Outside workspace|不在工作区/.test(message)) return { reason: "outside" };
  if (/Links and special files|链接和特殊文件/.test(message)) return { reason: "links" };
  if (/Binary|protected file|二进制或受保护/.test(message)) return { reason: "binary" };
  return { reason: "unreadable", detail: message.slice(0, 120) };
}

function refs(entries: SessionEntry[]): Ref[] {
  return entries.flatMap(entry => {
    if (entry.type !== "custom" || entry.customType !== CHECKPOINT) return [];
    const key = (entry.data as {key?: string})?.key;
    if (typeof key !== "string" || !/^[a-f0-9-]{36}$/.test(key)) throw new Error("Invalid checkpoint");
    return [{ id: entry.id, key }];
  });
}

async function load(cwd: string, ref: Ref, store: ProjectHistoryStore): Promise<FileHistoryChange[]> {
  if (store.hasCommit(ref.key)) return store.loadChanges(ref.key, cwd);
  const data = readLegacyCheckpointRaw(ref.key) as {
    cwd?: string;
    changes?: Array<{ file?: string; before?: { bytes?: string; mode?: number } | null; after?: { bytes?: string; mode?: number } | null }>;
  } | undefined;
  if (!data || !Array.isArray(data.changes)) throw new Error(`Checkpoint not found: ${ref.key}`);
  if (typeof data.cwd !== "string" || resolve(data.cwd) !== resolve(cwd)) throw new Error("Wrong workspace");
  const imported = store.importLegacyCheckpoint(ref.key, data);
  if (!imported) throw new Error("Invalid checkpoint");
  return store.loadChanges(ref.key, cwd);
}

async function store(cwd: string, context: {
  store: ProjectHistoryStore;
  sessionKey?: string;
  reason?: string;
  metadata?: Record<string, unknown>;
}, changes: FileHistoryChange[]) {
  const commit = context.store.createCommit({
    workspace: cwd,
    ...(context.sessionKey ? { sessionKey: context.sessionKey } : {}),
    ...(context.reason ? { reason: context.reason } : {}),
    ...(context.metadata ? { metadata: context.metadata } : {}),
    changes,
  });
  return { key: commit.id, count: changes.length };
}

async function plan(cwd: string, from: Ref[], to: Ref[], history: ProjectHistoryStore) {
  let common = 0;
  while (common < from.length && common < to.length && from[common].key === to[common].key) common++;
  const changes = new Map<string, FileHistoryChange>();
  const merge = (piece: FileHistoryChange) => {
    const prior = changes.get(piece.file);
    if (prior && !same(prior.after, piece.before)) throw new Error("Unrecorded edits between checkpoints");
    changes.set(piece.file, prior ? { ...prior, after: piece.after } : piece);
  };
  for (const ref of from.slice(common).reverse()) for (const c of await load(cwd, ref, history)) merge(reverse(c));
  for (const ref of to.slice(common)) for (const c of await load(cwd, ref, history)) merge(c);
  return [...changes.values()].filter(c => !same(c.before, c.after));
}

async function verify(cwd: string, c: FileHistoryChange, t: Translator = envTranslator()) {
  if (await localPath(cwd, c.file) !== c.file || !same(await image(c.file), c.before)) throw new Error(t(`File conflict: ${c.file}`, `文件冲突：${c.file}`));
}

async function replace(cwd: string, c: FileHistoryChange, t: Translator = envTranslator()) {
  await verify(cwd, c, t);
  if (!c.after) return unlink(c.file);
  if (!("content" in c.after)) throw new Error(t("Checkpoint content is not loaded", "检查点内容尚未加载"));
  const temp = join(dirname(c.file), `.pi-restore-${randomUUID()}`);
  const handle = await open(temp, "wx", 0o600);
  try {
    try {
      await handle.writeFile(c.after.content);
      await handle.chmod(c.after.mode);
    } finally { await handle.close(); }
    await verify(cwd, c, t);
    await rename(temp, c.file);
  } finally { await unlink(temp).catch(() => {}); }
}

async function apply(ctx: ExtensionContext, changes: FileHistoryChange[], t: Translator = envTranslator()) {
  if (!changes.length || !ctx.hasUI || !ctx.isProjectTrusted()) return false;
  for (const c of changes) await verify(ctx.cwd, c, t);
  const preview = changes.map(c => `${!c.after ? "−" : !c.before ? "+" : "~"} ${c.file}`).join("\n");
  if (preview.length > 4096) throw new Error(t("Too many files for safe confirmation", "涉及文件过多，无法安全确认"));
  if (!await ctx.ui.confirm(t("Restore checkpoint files?", "恢复检查点文件？"), preview, { timeout: 90000 })) return false;
  if (!ctx.isIdle()) throw new Error(t("Pi is busy", "Pi 正忙，请稍后重试"));
  const done: FileHistoryChange[] = [];
  try {
    for (const c of changes) { await replace(ctx.cwd, c, t); done.unshift(reverse(c)); }
  } catch (error) {
    const failed = [];
    for (const c of done) try { await replace(ctx.cwd, c, t); } catch { failed.push(c.file); }
    if (failed.length) throw new Error(t(`Manual recovery required: ${failed.join(", ")}`, `需要手动恢复：${failed.join("、")}`));
    throw error;
  }
  return true;
}

// Pi replaces the extension runtime on fork. Transfer only immutable IDs within
// this worker; the new runtime checks both paths and reads its actual new branch.
const transfer = globalThis as typeof globalThis & { __piHarnessFork?: { source?: string; destination?: string; refs: Ref[] } };

export function installHistory(pi: ExtensionAPI) {
  const baselines = new Map<string, Baseline>();
  const calls = new Map<string, string>();
  const changed = new Set<string>();
  const notified = new Set<string>();
  const stores = new Map<string, ProjectHistoryStore>();
  let capturedBytes = 0;
  const clear = () => { baselines.clear(); calls.clear(); changed.clear(); notified.clear(); capturedBytes = 0; };
  const storeFor = (cwd: string) => {
    const key = resolve(cwd);
    let opened = stores.get(key);
    if (!opened) {
      opened = new ProjectHistoryStore({ cwd: key });
      stores.set(key, opened);
    }
    return opened;
  };
  const exclude = (ctx: ExtensionContext, file: string, reason: ExclusionReason, detail?: string) => {
    const key = `${file}\0${reason}`;
    if (!notified.has(key)) {
      notified.add(key);
      const t = envTranslator();
      const display = isAbsolute(file) ? relative(ctx.cwd, file) || file : file;
      ctx.ui.notify(
        t(`File excluded from checkpoint: ${display} (${reasonText(t, reason, detail)})`, `文件已排除在检查点外：${display}（${reasonText(t, reason, detail)}）`),
        "warning",
      );
    }
  };
  pi.on("turn_start", clear);
  pi.on("tool_call", async (event, ctx) => {
    if (!ctx.isProjectTrusted() || !["edit", "write"].includes(event.toolName) || !("path" in event.input) || typeof event.input.path !== "string") return;
    let display = event.input.path;
    try {
      const file = await localPath(ctx.cwd, event.input.path);
      display = file;
      if (!baselines.has(file)) {
        if (baselines.size >= 16) throw new ExcludedError("file-limit");
        const initial = await image(file);
        if (!initial) {
          baselines.set(file, { image: null });
        } else {
          if (capturedBytes + initial.content.length > MAX_TURN_BYTES) throw new ExcludedError("turn-budget");
          capturedBytes += initial.content.length;
          const history = storeFor(ctx.cwd);
          const storedHash = history.storeObject(initial);
          baselines.set(file, { image: { hash: storedHash, mode: initial.mode } });
        }
      }
      calls.set(event.toolCallId, file);
    } catch (error) {
      const { reason, detail } = classify(error);
      exclude(ctx, display, reason, detail);
    }
  });
  pi.on("tool_execution_end", event => {
    const file = calls.get(event.toolCallId);
    if (file && !event.isError) changed.add(file);
  });
  pi.on("turn_end", async (event, ctx) => {
    try {
      if (!changed.size) return;
      const history = storeFor(ctx.cwd);
      const records: FileHistoryChangeRecord[] = [];
      for (const file of changed) {
        try {
          const baseline = baselines.get(file);
          if (!baseline) continue;
          const after = await image(file);
          const afterSize = after?.content.length ?? 0;
          if (capturedBytes + afterSize > MAX_TURN_BYTES) throw new ExcludedError("turn-budget");
          capturedBytes += afterSize;
          if (same(baseline.image, after)) continue;
          const record = history.createChangeRecord(file, baseline.image, after);
          if (record) records.push(record);
        } catch (error) {
          const { reason, detail } = classify(error);
          exclude(ctx, file, reason, detail);
        }
      }
      if (records.length) {
        const leafId = ctx.sessionManager.getLeafId?.();
        const sessionFile = ctx.sessionManager.getSessionFile?.();
        const commit = history.commitRecords({
          workspace: ctx.cwd,
          ...(typeof sessionFile === "string" && sessionFile ? { sessionKey: sessionFile } : {}),
          metadata: {
            ...(typeof leafId === "string" && leafId ? { leafId } : {}),
            ...(typeof sessionFile === "string" && sessionFile ? { sessionFile } : {}),
            fileCount: records.length,
          },
        }, records);
        const data = { key: commit.id, count: records.length };
        return { entries: [...event.entries, { type: "custom" as const, customType: CHECKPOINT, data }] };
      }
    } catch (error) { ctx.ui.notify(envTranslator()(`File checkpoint unavailable for this turn: ${(error as Error).message}`, `本轮未能创建文件检查点：${(error as Error).message}`), "warning"); }
    finally { clear(); }
  });
  async function sync(ctx: ExtensionContext, source: Ref[]) {
    const t = envTranslator();
    try {
      const history = storeFor(ctx.cwd);
      const changes = await plan(ctx.cwd, source, refs(ctx.sessionManager.getBranch()), history);
      if (changes.length && !await apply(ctx, changes, t)) {
        ctx.ui.notify(t("Conversation switched without restoring files", "已切换对话，文件保持原状"), "warning");
      }
    }
    catch (error) {
      const msg = (error as Error).message;
      ctx.ui.notify(t(`Conversation switched; file sync failed: ${msg}`, `已切换对话，但文件同步失败：${msg}`), "error");
    }
  }
  pi.on("session_tree", async (event, ctx) => {
    clear();
    await sync(ctx, event.oldLeafId ? refs(ctx.sessionManager.getBranch(event.oldLeafId)) : []);
  });
  pi.on("session_shutdown", (event, ctx) => {
    clear();
    if (event.reason === "fork") transfer.__piHarnessFork = {
      source: ctx.sessionManager.getSessionFile(), destination: event.targetSessionFile, refs: refs(ctx.sessionManager.getBranch()),
    };
    for (const opened of stores.values()) opened.close();
    stores.clear();
  });
  pi.on("session_start", async (event, ctx) => {
    const previous = transfer.__piHarnessFork;
    delete transfer.__piHarnessFork;
    if (event.reason === "fork" && previous && previous.source === event.previousSessionFile && previous.destination === ctx.sessionManager.getSessionFile()) await sync(ctx, previous.refs);
  });
  async function run(ctx: ExtensionContext, action: string, input = "", t: Translator = envTranslator()) {
    const branch = refs(ctx.sessionManager.getBranch());
    if (!branch.length) return t("No checkpoints", "暂无检查点");
    const history = storeFor(ctx.cwd);
    if (action === "list") {
      const lines = [];
      for (const ref of branch.slice(-30).reverse()) {
        const changes = await load(ctx.cwd, ref, history);
        lines.push(`[${ref.id}]\n${changes.map(c => {
          const commit = history.getCommit(ref.key);
          const recorded = commit?.changes.find(item => item.file === c.file);
          const stat = recorded && (recorded.additions || recorded.deletions)
            ? ` (+${recorded.additions} -${recorded.deletions})`
            : "";
          return `${relative(ctx.cwd, c.file)}${stat}`;
        }).join("\n")}`);
      }
      return lines.join("\n\n").slice(0, 16384);
    }
    if (action === "show" || action === "diff") {
      const [idInput, pathInput] = input.trim().split(/\s+/, 2);
      const ref = idInput ? branch.find(item => item.id === idInput || item.key === idInput) : branch.at(-1);
      if (!ref) throw new Error(t("Checkpoint not on active branch", "检查点不在当前分支上"));
      const changes = await load(ctx.cwd, ref, history);
      const commit = history.getCommit(ref.key);
      const filtered = changes.filter(c => !pathInput || relative(ctx.cwd, c.file) === pathInput || c.file === resolve(ctx.cwd, pathInput));
      if (!filtered.length) return t("No file changes", "文件未变化");
      const parts = filtered.map((c) => {
        const recorded = commit?.changes.find(item => item.file === c.file);
        return recorded?.patch || `${relative(ctx.cwd, c.file)} ${hash(c.before ?? c.after!)}`;
      });
      return parts.join("\n\n").slice(0, 16384);
    }
    if (action !== "revert" || !ctx.isIdle()) throw new Error(t("Expected list, show, diff or revert while idle", "请在空闲时执行 list、show、diff 或 revert"));
    const start = input ? branch.findIndex(ref => ref.id === input || ref.key === input) : branch.length - 1;
    if (start < 0) throw new Error(t("Checkpoint not on active branch", "检查点不在当前分支上"));
    const inverse = await plan(ctx.cwd, branch, branch.slice(0, start), history);
    if (!inverse.length) return t("No file changes", "文件未变化");
    const record = await store(ctx.cwd, { store: history, reason: "revert" }, inverse);
    let applied = false;
    try {
      applied = await apply(ctx, inverse, t);
    } catch (error) {
      history.db.prepare("DELETE FROM history_file_commits WHERE id = ?").run(record.key);
      throw error;
    }
    if (!applied) {
      history.db.prepare("DELETE FROM history_file_commits WHERE id = ?").run(record.key);
      return t("Cancelled", "已取消");
    }
    pi.appendEntry(CHECKPOINT, record);
    return t("Reverted", "已回退");
  }
  pi.registerCommand("file-history", {
    description: "list | show [checkpoint ID] [path] | revert [checkpoint ID] (inclusive)",
    handler: async (args, ctx) => {
      const [action, ...rest] = args.trim().split(/\s+/);
      ctx.ui.notify(await run(ctx, action || "list", rest.join(" ")));
    },
  });
  return run;
}
export default function history(pi: ExtensionAPI) { installHistory(pi); }
