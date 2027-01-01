import { createHash, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { gunzipSync, gzipSync } from "node:zlib";
import { DatabaseSync } from "node:sqlite";
import { agentDir } from "./config.ts";
import { applyLineOps, diffLineOps, diffStats, renderUnifiedPatch } from "./diff.ts";
import { resolveAdaptivePaths, type ResolvedAdaptivePaths } from "./adaptive/paths.ts";

export interface HistoryImage {
  content: Buffer;
  mode: number;
}

export interface FileHistoryChange {
  file: string;
  before: HistoryImage | null;
  after: HistoryImage | null;
}

export interface FileHistoryChangeRecord {
  file: string;
  beforeHash: string | null;
  afterHash: string | null;
  beforeMode: number | null;
  afterMode: number | null;
  patch: string;
  additions: number;
  deletions: number;
}

export interface FileHistoryCommit {
  id: string;
  projectId: string;
  workspace: string;
  sessionKey?: string;
  parentId?: string;
  reason: string;
  createdAt: number;
  metadata?: Record<string, unknown>;
  changes: FileHistoryChangeRecord[];
}

interface ObjectRow {
  hash: string;
  format: "full" | "diff";
  base_hash: string | null;
  payload: Uint8Array;
  raw_size: number;
  line_count: number;
}

const MAX_DELTA_DEPTH = 32;

function sha256(buffer: Buffer): string {
  return createHash("sha256").update(buffer).digest("hex");
}

function contentText(buffer: Buffer): string | undefined {
  if (buffer.includes(0)) return undefined;
  const text = buffer.toString("utf8");
  return Buffer.from(text, "utf8").equals(buffer) ? text : undefined;
}

function parseJson<T>(value: unknown, fallback: T): T {
  if (typeof value !== "string" || !value) return fallback;
  try {
    return JSON.parse(value) as T;
  } catch {
    return fallback;
  }
}

/**
 * Project-local, diff-backed file history repository.
 *
 * The SQLite file is the same external per-project database used by unified
 * memory, so file versions, session checkpoints and memory revisions share one
 * storage boundary without turning any one source into another's authority.
 * Each changed file version is stored as a compressed line delta against its
 * predecessor when that is smaller (bounded depth), otherwise as a full blob.
 * Checkpoint rows reference immutable content hashes and retain a unified patch
 * for review/search. Legacy full-image JSON checkpoints are imported lazily on
 * first read and are never deleted by this migration.
 */
export class ProjectHistoryStore {
  readonly db: DatabaseSync;
  readonly paths: ResolvedAdaptivePaths;
  readonly projectId: string;
  readonly workspace: string;
  readonly dbPath: string;
  #closed = false;

  constructor(options: { cwd: string; baseDir?: string; dbPath?: string; paths?: ResolvedAdaptivePaths }) {
    this.paths = options.paths ?? resolveAdaptivePaths({
      cwd: options.cwd,
      ...(options.baseDir ? { baseDir: options.baseDir } : {}),
    });
    this.projectId = this.paths.projectId;
    this.workspace = resolve(options.cwd);
    this.dbPath = options.dbPath ?? this.paths.memoryDbPath;
    if (this.dbPath !== ":memory:") {
      mkdirSync(dirname(this.dbPath), { recursive: true, mode: 0o700 });
    }
    this.db = new DatabaseSync(this.dbPath);
    this.db.exec("PRAGMA journal_mode = WAL;");
    this.db.exec("PRAGMA foreign_keys = ON;");
    this.db.exec("PRAGMA busy_timeout = 50;");
    this.#migrate();
  }

  #migrate(): void {
    this.db.exec(`
      CREATE TABLE IF NOT EXISTS history_file_objects (
        hash TEXT PRIMARY KEY,
        format TEXT NOT NULL,
        base_hash TEXT,
        payload BLOB NOT NULL,
        raw_size INTEGER NOT NULL,
        line_count INTEGER NOT NULL,
        created_at INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS history_file_commits (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        workspace TEXT NOT NULL,
        session_key TEXT,
        parent_id TEXT,
        reason TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        metadata_json TEXT
      );
      CREATE INDEX IF NOT EXISTS idx_history_file_commits_project
        ON history_file_commits(project_id, created_at DESC);
      CREATE TABLE IF NOT EXISTS history_file_changes (
        commit_id TEXT NOT NULL,
        path TEXT NOT NULL,
        before_hash TEXT,
        after_hash TEXT,
        before_mode INTEGER,
        after_mode INTEGER,
        patch TEXT NOT NULL,
        additions INTEGER NOT NULL DEFAULT 0,
        deletions INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(commit_id, path),
        FOREIGN KEY(commit_id) REFERENCES history_file_commits(id) ON DELETE CASCADE
      );
      CREATE INDEX IF NOT EXISTS idx_history_file_changes_path
        ON history_file_changes(path, commit_id);
    `);
  }

  #transaction<T>(fn: () => T): T {
    this.db.exec("BEGIN IMMEDIATE");
    try {
      const result = fn();
      this.db.exec("COMMIT");
      return result;
    } catch (error) {
      try {
        this.db.exec("ROLLBACK");
      } catch {
        // Preserve the original error.
      }
      throw error;
    }
  }

  getObjectRow(hash: string): ObjectRow | undefined {
    const row = this.db
      .prepare("SELECT hash, format, base_hash, payload, raw_size, line_count FROM history_file_objects WHERE hash = ?")
      .get(hash) as ObjectRow | undefined;
    return row;
  }

  #deltaDepth(hash: string): number {
    let depth = 0;
    let cursor: string | null = hash;
    const seen = new Set<string>();
    while (cursor && depth <= MAX_DELTA_DEPTH) {
      if (seen.has(cursor)) throw new Error("Cyclic history object chain");
      seen.add(cursor);
      const row = this.db
        .prepare("SELECT format, base_hash FROM history_file_objects WHERE hash = ?")
        .get(cursor) as { format: string; base_hash: string | null } | undefined;
      if (!row || row.format === "full") return depth;
      cursor = row.base_hash;
      depth++;
    }
    return depth;
  }

  getContent(hash: string): Buffer {
    const cache = new Map<string, Buffer>();
    const resolving = new Set<string>();
    const load = (id: string): Buffer => {
      const cached = cache.get(id);
      if (cached) return cached;
      if (resolving.has(id)) throw new Error("Cyclic history object chain");
      resolving.add(id);
      const row = this.getObjectRow(id);
      if (!row) throw new Error(`History object not found: ${id}`);
      const payload = Buffer.from(row.payload);
      let content: Buffer;
      if (row.format === "full") {
        content = gunzipSync(payload);
      } else {
        if (!row.base_hash) throw new Error("Diff object missing base");
        const baseText = load(row.base_hash).toString("utf8");
        const ops = JSON.parse(gunzipSync(payload).toString("utf8"));
        if (!Array.isArray(ops)) throw new Error("Invalid history diff");
        content = Buffer.from(applyLineOps(baseText, ops), "utf8");
      }
      if (sha256(content) !== id) throw new Error("History object integrity check failed");
      resolving.delete(id);
      cache.set(id, content);
      return content;
    };
    return load(hash);
  }

  #putObject(content: Buffer, baseHash?: string): string {
    const hash = sha256(content);
    if (this.getObjectRow(hash)) return hash;
    const full = gzipSync(content);
    let format: "full" | "diff" = "full";
    let base: string | null = null;
    let payload = full;
    const text = contentText(content);
    if (baseHash && baseHash !== hash && text !== undefined) {
      const baseRow = this.getObjectRow(baseHash);
      if (baseRow && this.#deltaDepth(baseHash) < MAX_DELTA_DEPTH) {
        const baseBuffer = this.getContent(baseHash);
        const baseText = contentText(baseBuffer);
        if (baseText !== undefined) {
          const ops = diffLineOps(baseText, text);
          // Modified versions are stored as line deltas relative to the prior
          // version; content hashes and commit patches stay independently readable.
          // Very long chains fall back to a standalone full object above.
          format = "diff";
          base = baseHash;
          payload = gzipSync(Buffer.from(JSON.stringify(ops), "utf8"));
        }
      }
    }
    const lineCount = text === undefined ? 0 : text.split("\n").length;
    this.db
      .prepare(`
        INSERT OR IGNORE INTO history_file_objects(hash, format, base_hash, payload, raw_size, line_count, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
      `)
      .run(hash, format, base, payload, content.length, lineCount, Date.now());
    return hash;
  }

  /** Stores either a full base or a bounded line delta and returns its content hash. */
  storeObject(image: HistoryImage, base?: HistoryImage | null): string {
    if (image.content.includes(0)) {
      // Binary content should normally be excluded by history capture; keep a
      // standalone full object for callers that already validated it.
      return this.#putObject(image.content);
    }
    const baseHash = base ? sha256(base.content) : undefined;
    if (base && baseHash && !this.getObjectRow(baseHash)) this.#putObject(base.content);
    return this.#putObject(image.content, baseHash);
  }

  createCommit(input: {
    id?: string;
    workspace?: string;
    sessionKey?: string;
    parentId?: string;
    reason?: string;
    createdAt?: number;
    metadata?: Record<string, unknown>;
    changes: FileHistoryChange[];
  }): FileHistoryCommit {
    const id = input.id ?? randomUUID();
    const workspace = resolve(input.workspace ?? this.workspace);
    const createdAt = input.createdAt ?? Date.now();
    const reason = input.reason ?? "checkpoint";
    const existing = this.getCommit(id);
    if (existing) return existing;
    const records: FileHistoryChangeRecord[] = [];
    for (const change of input.changes) {
      if (!change.before && !change.after) continue;
      const beforeHash = change.before ? this.storeObject(change.before) : null;
      const afterHash = change.after ? this.storeObject(change.after, change.before) : null;
      const beforeText = change.before ? contentText(change.before.content) : "";
      const afterText = change.after ? contentText(change.after.content) : "";
      let patch = "";
      let additions = 0;
      let deletions = 0;
      if (beforeText !== undefined && afterText !== undefined) {
        const ops = diffLineOps(beforeText, afterText);
        const stats = diffStats(ops);
        additions = stats.additions;
        deletions = stats.deletions;
        patch = renderUnifiedPatch(beforeText, afterText, change.file, ops);
      } else {
        patch = `--- a/${change.file}\n+++ b/${change.file}\n[binary change]`;
      }
      records.push({
        file: change.file,
        beforeHash,
        afterHash,
        beforeMode: change.before?.mode ?? null,
        afterMode: change.after?.mode ?? null,
        patch,
        additions,
        deletions,
      });
    }
    this.#transaction(() => {
      this.db
        .prepare(`
          INSERT OR IGNORE INTO history_file_commits(
            id, project_id, workspace, session_key, parent_id, reason, created_at, metadata_json
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        `)
        .run(
          id,
          this.projectId,
          workspace,
          input.sessionKey ?? null,
          input.parentId ?? null,
          reason,
          createdAt,
          input.metadata ? JSON.stringify(input.metadata) : null,
        );
      const insert = this.db.prepare(`
        INSERT OR REPLACE INTO history_file_changes(
          commit_id, path, before_hash, after_hash, before_mode, after_mode, patch, additions, deletions
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
      `);
      for (const change of records) {
        insert.run(
          id,
          change.file,
          change.beforeHash,
          change.afterHash,
          change.beforeMode,
          change.afterMode,
          change.patch,
          change.additions,
          change.deletions,
        );
      }
    });
    return this.getCommit(id)!;
  }

  getCommit(id: string): FileHistoryCommit | undefined {
    const row = this.db
      .prepare("SELECT * FROM history_file_commits WHERE id = ? AND project_id = ?")
      .get(id, this.projectId) as Record<string, unknown> | undefined;
    if (!row) return undefined;
    const changes = this.db
      .prepare("SELECT * FROM history_file_changes WHERE commit_id = ? ORDER BY path ASC")
      .all(id) as Array<Record<string, unknown>>;
    return {
      id: String(row.id),
      projectId: String(row.project_id),
      workspace: String(row.workspace),
      ...(typeof row.session_key === "string" ? { sessionKey: row.session_key } : {}),
      ...(typeof row.parent_id === "string" ? { parentId: row.parent_id } : {}),
      reason: String(row.reason),
      createdAt: Number(row.created_at),
      ...(typeof row.metadata_json === "string"
        ? { metadata: parseJson<Record<string, unknown>>(row.metadata_json, {}) }
        : {}),
      changes: changes.map((change) => ({
        file: String(change.path),
        beforeHash: typeof change.before_hash === "string" ? change.before_hash : null,
        afterHash: typeof change.after_hash === "string" ? change.after_hash : null,
        beforeMode: typeof change.before_mode === "number" ? change.before_mode : null,
        afterMode: typeof change.after_mode === "number" ? change.after_mode : null,
        patch: String(change.patch ?? ""),
        additions: Number(change.additions ?? 0),
        deletions: Number(change.deletions ?? 0),
      })),
    };
  }

  /** Reconstructs content for restore/planning; only touched files are loaded. */
  loadChanges(id: string, cwd?: string): FileHistoryChange[] {
    const commit = this.getCommit(id);
    if (!commit) throw new Error(`Checkpoint not found: ${id}`);
    if (cwd !== undefined && resolve(cwd) !== resolve(commit.workspace)) throw new Error("Wrong workspace");
    return commit.changes.map((change) => ({
      file: change.file,
      before:
        change.beforeHash && change.beforeMode !== null
          ? { content: this.getContent(change.beforeHash), mode: change.beforeMode }
          : null,
      after:
        change.afterHash && change.afterMode !== null
          ? { content: this.getContent(change.afterHash), mode: change.afterMode }
          : null,
    }));
  }

  listCommits(limit = 200): FileHistoryCommit[] {
    const ids = this.db
      .prepare("SELECT id FROM history_file_commits WHERE project_id = ? ORDER BY created_at DESC LIMIT ?")
      .all(this.projectId, Math.max(1, Math.min(1000, Math.floor(limit)))) as Array<{ id: string }>;
    return ids
      .map((row) => this.getCommit(row.id))
      .filter((commit): commit is FileHistoryCommit => commit !== undefined);
  }

  hasCommit(id: string): boolean {
    return Boolean(
      this.db
        .prepare("SELECT 1 FROM history_file_commits WHERE id = ? AND project_id = ?")
        .get(id, this.projectId),
    );
  }

  /** Cheap cross-connection change token for refreshing derived history indexes. */
  revision(): string {
    const row = this.db
      .prepare("SELECT COUNT(*) AS n, COALESCE(MAX(rowid), 0) AS m FROM history_file_commits WHERE project_id = ?")
      .get(this.projectId) as { n?: number; m?: number } | undefined;
    return `${Number(row?.n ?? 0)}:${Number(row?.m ?? 0)}`;
  }

  /**
   * Imports a legacy full-image JSON checkpoint without modifying or deleting
   * the original file. The key becomes the commit ID so existing session
   * entries remain valid.
   */
  importLegacyCheckpoint(key: string, data: {
    cwd?: string;
    changes?: Array<{
      file?: string;
      before?: { bytes?: string; mode?: number } | null;
      after?: { bytes?: string; mode?: number } | null;
    }>;
  }): FileHistoryCommit | undefined {
    if (this.hasCommit(key)) return this.getCommit(key);
    if (!data || !Array.isArray(data.changes)) return undefined;
    if (typeof data.cwd !== "string") return undefined;
    if (resolve(data.cwd) !== resolve(this.workspace)) throw new Error("Wrong workspace");
    const changes: FileHistoryChange[] = [];
    for (const change of data.changes) {
      if (!change || typeof change.file !== "string") continue;
      if (!change.before && !change.after) continue;
      const image = (value: { bytes?: string; mode?: number } | null | undefined): HistoryImage | null => {
        if (!value || typeof value.bytes !== "string") return null;
        return {
          content: Buffer.from(value.bytes, "base64"),
          mode: typeof value.mode === "number" ? value.mode : 0o600,
        };
      };
      const before = image(change.before);
      const after = image(change.after);
      if (!before && !after) continue;
      changes.push({ file: change.file, before, after });
    }
    if (changes.length === 0) return undefined;
    const createdAt = Date.now();
    return this.createCommit({
      id: key,
      workspace: data.cwd,
      reason: "legacy-import",
      createdAt,
      metadata: { importedFrom: "pi-harness-history" },
      changes,
    });
  }

  close(): void {
    if (this.#closed) return;
    this.#closed = true;
    this.db.close();
  }
}

/** Reads a legacy full-image checkpoint directly; used only for non-destructive migration. */
export function readLegacyCheckpointRaw(key: string): unknown | undefined {
  if (!/^[a-f0-9-]{36}$/i.test(key)) return undefined;
  const file = join(agentDir(), "pi-harness-history", key);
  if (!existsSync(file)) return undefined;
  try {
    return JSON.parse(readFileSync(file, "utf8"));
  } catch {
    return undefined;
  }
}
