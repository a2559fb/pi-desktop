import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import {
  buildSafeFtsQuery,
  indexableFtsText,
  redactSensitiveText,
  type MemoryAccessContext,
  type MemoryStore,
} from "./memory-store.ts";

export type HistorySource = "observation" | "knowledge" | "git" | "markdown" | "session";

const MAX_SEGMENT_CP = 1200;
const OVERLAP_CP = 160;
const POLICY_REVISION = "v1-no-rerank-balanced";

function sha(text: string, len = 16): string {
  return createHash("sha256").update(text).digest("hex").slice(0, len);
}

function splitCodepoints(text: string): string[] {
  return Array.from(text);
}

function chunkWithOverlap(text: string, maxCp = MAX_SEGMENT_CP, overlapCp = OVERLAP_CP): string[] {
  const clean = text.trim();
  if (!clean) return [];
  const cps = splitCodepoints(clean);
  if (cps.length <= maxCp) return [clean];
  const chunks: string[] = [];
  let start = 0;
  while (start < cps.length) {
    let end = Math.min(cps.length, start + maxCp);
    if (end < cps.length) {
      // Snap back to a natural boundary if one exists inside the trailing 25% of the chunk.
      const floor = start + Math.floor(maxCp * 0.75);
      for (let i = end; i > floor; i -= 1) {
        const ch = cps[i - 1]!;
        if (ch === "\n" || ch === "。" || ch === "." || ch === ";" || ch === " ") {
          end = i;
          break;
        }
      }
    }
    const piece = cps.slice(start, end).join("").trim();
    if (piece) chunks.push(piece);
    if (end >= cps.length) break;
    start = Math.max(start + 1, end - overlapCp);
  }
  return chunks;
}

function runGitSafe(cwd: string, args: string[]): string {
  try {
    return execFileSync("git", args, {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 8 * 1024 * 1024,
    });
  } catch {
    return "";
  }
}

export interface HistorySegment {
  segmentId: string;
  source: HistorySource;
  sourceKey: string;
  seq: number;
  title: string;
  text: string;
  sourceRevision: string;
  policyRevision: string;
  allowedProviders?: string[];
  createdAt: number;
}

export interface HistorySearchResult {
  status: "ok" | "unavailable";
  rerank: "none";
  hits: Array<{
    segmentId: string;
    source: HistorySource;
    sourceKey: string;
    seq: number;
    title: string;
    snippet: string;
    rank: number;
  }>;
}

export interface HistoryReadResult {
  status: "ok" | "unavailable";
  segment?: HistorySegment;
  neighbors?: HistorySegment[];
}

function segmentIdFor(source: HistorySource, sourceKey: string, seq: number, sourceRevision: string): string {
  return `hseg:${sha(`${source}|${sourceKey}|${seq}|${sourceRevision}|${POLICY_REVISION}`, 20)}`;
}

function splitMarkdownByHeadings(content: string): Array<{ heading: string; body: string }> {
  const lines = content.split("\n");
  const sections: Array<{ heading: string; body: string }> = [];
  let heading = "Document";
  let buf: string[] = [];
  for (const line of lines) {
    const match = /^(#{1,4})\s+(.+)$/.exec(line);
    if (match) {
      if (buf.join("\n").trim()) sections.push({ heading, body: buf.join("\n").trim() });
      heading = match[2]!.trim();
      buf = [line];
    } else {
      buf.push(line);
    }
  }
  if (buf.join("\n").trim()) sections.push({ heading, body: buf.join("\n").trim() });
  return sections;
}

/**
 * Walks a Pi session JSONL file strictly along the active `parentId` chain
 * from the last entry (excluding sibling branches, thinking blocks, compaction
 * blobs, and memory-tool echoes) and redacts secrets before indexing.
 */
function parseSessionJsonlChain(filePath: string): Array<{ role: string; text: string; timestamp: number }> {
  let raw = "";
  try {
    const stat = statSync(filePath);
    if (!stat.isFile() || stat.size > 16 * 1024 * 1024) return [];
    raw = readFileSync(filePath, "utf8");
  } catch {
    return [];
  }
  const byId = new Map<string, Record<string, unknown>>();
  let leafId: string | undefined;
  for (const line of raw.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    try {
      const entry = JSON.parse(trimmed) as Record<string, unknown>;
      if (typeof entry.id === "string") {
        byId.set(entry.id, entry);
        leafId = entry.id;
      }
    } catch {
      // Skip malformed line.
    }
  }
  const chain: Record<string, unknown>[] = [];
  const seen = new Set<string>();
  let cursor = leafId;
  while (cursor && !seen.has(cursor)) {
    seen.add(cursor);
    const node = byId.get(cursor);
    if (!node) break;
    chain.push(node);
    cursor = typeof node.parentId === "string" ? node.parentId : undefined;
  }
  chain.reverse();

  const out: Array<{ role: string; text: string; timestamp: number }> = [];
  for (const node of chain) {
    if (node.type !== "message" || !node.message || typeof node.message !== "object") continue;
    const msg = node.message as Record<string, unknown>;
    if (msg.role === "compactionSummary") continue;
    if (msg.role !== "user" && msg.role !== "assistant" && msg.role !== "toolResult") continue;
    if (msg.role === "toolResult" && typeof msg.toolName === "string" && msg.toolName.startsWith("memory_")) continue;
    const content = msg.content;
    const parts: string[] = [];
    if (typeof content === "string") parts.push(content);
    else if (Array.isArray(content)) {
      for (const block of content) {
        if (!block || typeof block !== "object") continue;
        const b = block as Record<string, unknown>;
        if (b.type === "thinking" || b.type === "reasoning" || b.type === "redacted_thinking") continue;
        if (b.type === "text" && typeof b.text === "string" && b.text.trim()) parts.push(b.text.trim());
      }
    }
    const text = redactSensitiveText(parts.join("\n").trim());
    if (!text) continue;
    const ts = typeof node.timestamp === "number" ? node.timestamp : typeof msg.timestamp === "number" ? msg.timestamp : Date.now();
    out.push({ role: String(msg.role), text, timestamp: ts });
  }
  return out;
}

/**
 * Opt-in unified project history index (O+G+J: observations/knowledge + git/markdown + session JSONL).
 * Uses atomic rebuild via `.building.sqlite` rename, fail-closed provider ACLs, uniform `"unavailable"`
 * responses, strictly `rerank: "none"`, source-balanced top-K when untyped to mitigate BM25 corpus
 * crowding (adaptive-pi v1.7 P0-C), and bounded +/-1 authorized neighbor reads (M1-T).
 */
export class ProjectHistoryIndex {
  readonly indexPath: string;
  readonly cwd: string;
  readonly projectId: string;
  readonly #memoryStore?: MemoryStore;
  readonly #sessionsDir?: string;
  #db?: DatabaseSync;
  #lastCount = 0;

  constructor(options: {
    indexPath: string;
    cwd: string;
    projectId: string;
    memoryStore?: MemoryStore;
    sessionsDir?: string;
  }) {
    this.indexPath = resolve(options.indexPath);
    this.cwd = resolve(options.cwd);
    this.projectId = options.projectId;
    if (options.memoryStore) this.#memoryStore = options.memoryStore;
    if (options.sessionsDir) this.#sessionsDir = options.sessionsDir;
  }

  get segmentCount(): number {
    return this.#lastCount;
  }

  #open(): DatabaseSync | undefined {
    if (this.#db) return this.#db;
    if (!this.indexPath || !existsSync(this.indexPath)) return undefined;
    try {
      this.#db = new DatabaseSync(this.indexPath, { readOnly: true });
      const row = this.#db.prepare("SELECT COUNT(*) AS n FROM history_segments").get() as { n?: number };
      this.#lastCount = Number(row?.n ?? 0);
      return this.#db;
    } catch {
      this.#db = undefined;
      return undefined;
    }
  }

  #providerAllowed(allowedProvidersJson: unknown, ctx: MemoryAccessContext): boolean {
    if (typeof allowedProvidersJson !== "string" || !allowedProvidersJson.length) return true;
    try {
      const list = JSON.parse(allowedProvidersJson) as string[];
      if (!Array.isArray(list) || list.length === 0) return true;
      if (ctx.actorRole === "runtime") return true;
      return Boolean(ctx.provider && list.includes(ctx.provider));
    } catch {
      return false; // Fail-closed on corrupt ACL.
    }
  }

  rebuild(options?: { maxCommits?: number; ctx?: MemoryAccessContext }): { ok: boolean; segments: number; error?: string } {
    if (!this.indexPath) return { ok: false, segments: 0, error: "history_index_disabled" };
    const tmpPath = `${this.indexPath}.building.sqlite`;
    try {
      mkdirSync(dirname(this.indexPath), { recursive: true, mode: 0o700 });
      rmSync(tmpPath, { force: true });
      const db = new DatabaseSync(tmpPath);
      db.exec(`
        CREATE TABLE history_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE history_segments (
          segment_id TEXT PRIMARY KEY,
          source TEXT NOT NULL,
          source_key TEXT NOT NULL,
          seq INTEGER NOT NULL,
          title TEXT NOT NULL,
          text TEXT NOT NULL,
          source_revision TEXT NOT NULL,
          policy_revision TEXT NOT NULL,
          allowed_providers_json TEXT,
          created_at INTEGER NOT NULL
        );
        CREATE INDEX idx_hseg_key_seq ON history_segments(source, source_key, seq);
        CREATE VIRTUAL TABLE history_fts USING fts5(
          segment_id UNINDEXED,
          source UNINDEXED,
          title,
          text,
          search_text
        );
      `);

      const insertSeg = db.prepare(`
        INSERT OR REPLACE INTO history_segments(
          segment_id, source, source_key, seq, title, text, source_revision,
          policy_revision, allowed_providers_json, created_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `);
      const insertFts = db.prepare(`
        INSERT INTO history_fts(segment_id, source, title, text, search_text) VALUES (?, ?, ?, ?, ?)
      `);

      let count = 0;
      const hashFeed = createHash("sha256");
      const add = (seg: HistorySegment): void => {
        const cleanText = redactSensitiveText(seg.text);
        const cleanTitle = redactSensitiveText(seg.title);
        insertSeg.run(
          seg.segmentId,
          seg.source,
          seg.sourceKey,
          seg.seq,
          cleanTitle,
          cleanText,
          seg.sourceRevision,
          seg.policyRevision,
          seg.allowedProviders ? JSON.stringify(seg.allowedProviders) : null,
          seg.createdAt,
        );
        insertFts.run(seg.segmentId, seg.source, cleanTitle, cleanText, indexableFtsText(`${cleanTitle} ${cleanText}`));
        hashFeed.update(`${seg.segmentId}\n`);
        count += 1;
      };

      // 1. O: Authorized SQLite memory observations & knowledge.
      if (this.#memoryStore) {
        const readCtx: MemoryAccessContext = options?.ctx ?? {
          projectId: this.projectId,
          actor: "runtime:history-index",
          actorRole: "runtime",
        };
        const records = this.#memoryStore.listAuthorizedRecords(readCtx, {
          includeSuperseded: false,
          limit: 500,
        });
        for (const rec of records) {
          const source: HistorySource = rec.kind === "observation" || rec.kind === "evaluation" ? "observation" : "knowledge";
          const chunks = chunkWithOverlap(`${rec.title}\n${rec.body}`);
          chunks.forEach((chunk, idx) => {
            const rev = `rev:${rec.revision}`;
            add({
              segmentId: segmentIdFor(source, rec.id, idx, rev),
              source,
              sourceKey: rec.id,
              seq: idx,
              title: rec.title,
              text: chunk,
              sourceRevision: rev,
              policyRevision: POLICY_REVISION,
              ...(rec.allowedProviders ? { allowedProviders: rec.allowedProviders } : {}),
              createdAt: rec.updatedAt,
            });
          });
        }
      }

      // 2. G: Git commits split by file & @@ hunk + tracked markdown docs split by heading.
      const maxCommits = options?.maxCommits ?? 40;
      const gitLog = runGitSafe(this.cwd, ["log", `-n`, String(maxCommits), "--pretty=format:__COMMIT__%H|%ct|%s", "-p", "--no-color"]);
      if (gitLog) {
        const commits = gitLog.split("__COMMIT__").filter((s) => s.trim().length > 0);
        for (const block of commits) {
          const firstNl = block.indexOf("\n");
          const header = firstNl >= 0 ? block.slice(0, firstNl) : block;
          const body = firstNl >= 0 ? block.slice(firstNl + 1) : "";
          const [commitHash = "unknown", ctStr = "0", ...subjectParts] = header.split("|");
          const subject = subjectParts.join("|").trim();
          const createdAt = Number(ctStr) > 0 ? Number(ctStr) * 1000 : Date.now();
          let seq = 0;
          add({
            segmentId: segmentIdFor("git", commitHash, seq, commitHash.slice(0, 12)),
            source: "git",
            sourceKey: commitHash,
            seq: seq++,
            title: `commit ${commitHash.slice(0, 8)}: ${subject}`,
            text: `commit ${commitHash}\n${subject}`,
            sourceRevision: commitHash.slice(0, 12),
            policyRevision: POLICY_REVISION,
            createdAt,
          });
          const fileDiffs = body.split(/^diff --git /m).filter((s) => s.trim().length > 0);
          for (const fileDiff of fileDiffs) {
            const hunks = fileDiff.split(/^(?=@@ )/m);
            const fileHeader = hunks[0]?.split("\n")[0]?.trim() ?? "diff";
            for (let i = 1; i < hunks.length; i += 1) {
              for (const piece of chunkWithOverlap(`diff ${fileHeader}\n${hunks[i]!}`)) {
                add({
                  segmentId: segmentIdFor("git", commitHash, seq, commitHash.slice(0, 12)),
                  source: "git",
                  sourceKey: commitHash,
                  seq: seq++,
                  title: `${commitHash.slice(0, 8)} ${fileHeader}`,
                  text: piece,
                  sourceRevision: commitHash.slice(0, 12),
                  policyRevision: POLICY_REVISION,
                  createdAt,
                });
              }
            }
          }
        }
      }

      const trackedMd = runGitSafe(this.cwd, ["ls-files", "*.md", "**/*.md"]);
      if (trackedMd) {
        const files = trackedMd.split("\n").map((f) => f.trim()).filter(Boolean).slice(0, 120);
        for (const rel of files) {
          const full = join(this.cwd, rel);
          if (!existsSync(full)) continue;
          try {
            const stat = statSync(full);
            if (!stat.isFile() || stat.size > 512 * 1024) continue;
            const content = readFileSync(full, "utf8");
            const rev = sha(content, 12);
            let seq = 0;
            for (const sec of splitMarkdownByHeadings(content)) {
              for (const piece of chunkWithOverlap(sec.body)) {
                add({
                  segmentId: segmentIdFor("markdown", rel, seq, rev),
                  source: "markdown",
                  sourceKey: rel,
                  seq: seq++,
                  title: `${rel} — ${sec.heading}`,
                  text: piece,
                  sourceRevision: rev,
                  policyRevision: POLICY_REVISION,
                  createdAt: Math.round(stat.mtimeMs),
                });
              }
            }
          } catch {
            // Skip unreadable file.
          }
        }
      }

      // 3. J: Pi session JSONL files along active parentId chain (recursively traversing per-cwd subdirs).
      if (this.#sessionsDir && existsSync(this.#sessionsDir)) {
        const collected: Array<{ full: string; relKey: string; mtimeMs: number }> = [];
        const walkSessions = (dir: string, relPrefix: string, depth: number): void => {
          if (depth > 3) return;
          let items;
          try {
            items = readdirSync(dir, { withFileTypes: true });
          } catch {
            return;
          }
          for (const item of items) {
            if (item.isSymbolicLink()) continue;
            const full = join(dir, item.name);
            const relKey = relPrefix ? `${relPrefix}/${item.name}` : item.name;
            if (item.isDirectory()) {
              walkSessions(full, relKey, depth + 1);
            } else if (item.isFile() && item.name.endsWith(".jsonl")) {
              try {
                const st = statSync(full);
                collected.push({ full, relKey, mtimeMs: st.mtimeMs });
              } catch {
                // Skip unreadable file.
              }
            }
          }
        };
        walkSessions(this.#sessionsDir, "", 0);
        collected.sort((a, b) => b.mtimeMs - a.mtimeMs || a.relKey.localeCompare(b.relKey));
        for (const item of collected.slice(0, 40)) {
          const messages = parseSessionJsonlChain(item.full);
          if (messages.length === 0) continue;
          const rev = sha(String(messages.length) + item.relKey, 12);
          let seq = 0;
          for (const msg of messages) {
            for (const piece of chunkWithOverlap(msg.text)) {
              add({
                segmentId: segmentIdFor("session", item.relKey, seq, rev),
                source: "session",
                sourceKey: item.relKey,
                seq: seq++,
                title: `session ${item.relKey} (${msg.role})`,
                text: piece,
                sourceRevision: rev,
                policyRevision: POLICY_REVISION,
                createdAt: msg.timestamp,
              });
            }
          }
        }
      }

      const dataViewHash = hashFeed.digest("hex");
      const scopeHash = sha(`${this.projectId}|${this.cwd}|${POLICY_REVISION}`, 20);
      db.prepare("INSERT OR REPLACE INTO history_meta(key, value) VALUES ('data_view_hash', ?)").run(dataViewHash);
      db.prepare("INSERT OR REPLACE INTO history_meta(key, value) VALUES ('scope_hash', ?)").run(scopeHash);
      db.prepare("INSERT OR REPLACE INTO history_meta(key, value) VALUES ('policy_revision', ?)").run(POLICY_REVISION);
      db.close();

      if (this.#db) {
        this.#db.close();
        this.#db = undefined;
      }
      renameSync(tmpPath, this.indexPath);
      this.#lastCount = count;
      return { ok: true, segments: count };
    } catch (error) {
      rmSync(tmpPath, { force: true });
      return { ok: false, segments: 0, error: error instanceof Error ? error.message : String(error) };
    }
  }

  /**
   * Searches the built history index with strictly `rerank: "none"`.
   * When `sources` is omitted, balances hits across available source types so a large
   * git/markdown corpus cannot crowd out smaller session/knowledge hits (v1.7 P0-C).
   */
  search(
    query: string,
    ctx: MemoryAccessContext,
    options?: { sources?: readonly HistorySource[]; limit?: number },
  ): HistorySearchResult {
    const db = this.#open();
    if (!db) return { status: "unavailable", rerank: "none", hits: [] };
    const ftsQuery = buildSafeFtsQuery(query, "OR");
    if (!ftsQuery) return { status: "ok", rerank: "none", hits: [] };
    const limit = Math.max(1, Math.min(30, options?.limit ?? 8));
    const requestedSources = options?.sources && options.sources.length > 0 ? options.sources : undefined;

    try {
      const fetchOneSource = (source: HistorySource, cap: number) => {
        const rows = db
          .prepare(`
            SELECT s.*, bm25(history_fts) AS rank
            FROM history_fts
            JOIN history_segments s ON s.segment_id = history_fts.segment_id
            WHERE history_fts MATCH ? AND history_fts.source = ?
            ORDER BY rank ASC, s.created_at DESC
            LIMIT ?
          `)
          .all(ftsQuery, source, cap * 3) as Array<Record<string, unknown>>;
        const kept: HistorySearchResult["hits"] = [];
        for (const row of rows) {
          if (!this.#providerAllowed(row.allowed_providers_json, ctx)) continue;
          const text = String(row.text);
          kept.push({
            segmentId: String(row.segment_id),
            source: String(row.source) as HistorySource,
            sourceKey: String(row.source_key),
            seq: Number(row.seq),
            title: String(row.title),
            snippet: text.length <= 420 ? text : `${text.slice(0, 420)}...`,
            rank: Number(row.rank ?? 0),
          });
          if (kept.length >= cap) break;
        }
        return kept;
      };

      const targetSources: readonly HistorySource[] =
        requestedSources ?? ["knowledge", "observation", "session", "git", "markdown"];

      if (requestedSources && requestedSources.length === 1) {
        return { status: "ok", rerank: "none", hits: fetchOneSource(requestedSources[0]!, limit) };
      }

      // Source-balanced round-robin merge to prevent corpus crowding.
      const buckets = targetSources.map((src) => fetchOneSource(src, limit));
      const merged: HistorySearchResult["hits"] = [];
      let round = 0;
      while (merged.length < limit && round < limit) {
        let added = false;
        for (const bucket of buckets) {
          if (bucket[round]) {
            merged.push(bucket[round]!);
            added = true;
            if (merged.length >= limit) break;
          }
        }
        if (!added) break;
        round += 1;
      }
      return { status: "ok", rerank: "none", hits: merged };
    } catch {
      return { status: "unavailable", rerank: "none", hits: [] };
    }
  }

  readSegment(segmentId: string, ctx: MemoryAccessContext, neighborRadius = 1): HistoryReadResult {
    const db = this.#open();
    if (!db) return { status: "unavailable" };
    try {
      const row = db
        .prepare("SELECT * FROM history_segments WHERE segment_id = ?")
        .get(segmentId) as Record<string, unknown> | undefined;
      if (!row || !this.#providerAllowed(row.allowed_providers_json, ctx)) {
        return { status: "unavailable" };
      }
      const toSeg = (r: Record<string, unknown>): HistorySegment => ({
        segmentId: String(r.segment_id),
        source: String(r.source) as HistorySource,
        sourceKey: String(r.source_key),
        seq: Number(r.seq),
        title: String(r.title),
        text: String(r.text),
        sourceRevision: String(r.source_revision),
        policyRevision: String(r.policy_revision),
        createdAt: Number(r.created_at),
      });
      const segment = toSeg(row);
      const radius = Math.max(0, Math.min(2, neighborRadius));
      const neighbors: HistorySegment[] = [];
      if (radius > 0 && segment.source === "session") {
        const rows = db
          .prepare(`
            SELECT * FROM history_segments
            WHERE source = ? AND source_key = ? AND seq BETWEEN ? AND ? AND seq != ?
            ORDER BY seq ASC
          `)
          .all(segment.source, segment.sourceKey, segment.seq - radius, segment.seq + radius, segment.seq) as Array<
          Record<string, unknown>
        >;
        for (const nr of rows) {
          if (!this.#providerAllowed(nr.allowed_providers_json, ctx)) continue;
          neighbors.push(toSeg(nr));
        }
      }
      return { status: "ok", segment, neighbors };
    } catch {
      return { status: "unavailable" };
    }
  }

  close(): void {
    if (this.#db) {
      this.#db.close();
      this.#db = undefined;
    }
  }
}
