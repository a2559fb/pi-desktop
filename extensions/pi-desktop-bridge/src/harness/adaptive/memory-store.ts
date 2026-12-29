import { createHash, randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { MemoryAuthorityError } from "./errors.ts";
import type { Evaluation } from "./telemetry.ts";

export type MemoryKind =
  | "observation"
  | "evaluation"
  | "fact"
  | "decision"
  | "procedure"
  | "preference"
  | "hypothesis";

export type MemorySourceType =
  | "runtime_observation"
  | "runtime_evaluation"
  | "user_explicit"
  | "agent_inferred"
  | "tool_output"
  | "import";

export type EpistemicStatus =
  | "observed"
  | "verified"
  | "reported"
  | "hypothesis"
  | "superseded"
  | "unknown";

export type MemoryVisibility = "project" | "session" | "private";

export interface MemoryRecord {
  id: string;
  projectId: string;
  sessionId?: string;
  kind: MemoryKind;
  title: string;
  body: string;
  tags: string[];
  entities: string[];
  sourceType: MemorySourceType;
  sourceActor: string;
  epistemicStatus: EpistemicStatus;
  confidence?: number;
  visibility: MemoryVisibility;
  allowedProviders?: string[];
  evidenceRefs: string[];
  supersedesId?: string;
  supersededById?: string;
  validFrom?: number;
  validUntil?: number;
  revision: number;
  createdAt: number;
  updatedAt: number;
  metadata?: Record<string, unknown>;
}

export interface MemoryAccessContext {
  projectId: string;
  actor: string;
  actorRole: "runtime" | "root" | "child" | "user";
  provider?: string;
  sessionId?: string;
  now?: number;
}

const RUNTIME_ONLY_KINDS = new Set<MemoryKind>(["observation", "evaluation"]);

const SECRET_PATTERNS: readonly RegExp[] = [
  /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/gi,
  /\bBearer\s+[A-Za-z0-9._~+/=-]{12,}/gi,
  /\b(?:sk-[A-Za-z0-9_-]{16,}|sk-ant-[A-Za-z0-9_-]{16,}|AIza[0-9A-Za-z_-]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{16,}|AKIA[0-9A-Z]{16})\b/g,
  /([?&](?:api_?key|token|access_?token|secret|password|auth)=)[^&\s"'`]+/gi,
  /((?:authorization|x-api-key|api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|password|secret)\s*[:=]\s*["']?)[^\s"',;}\]]{6,}/gi,
  /(https?:\/\/[^:\s/@]+:)([^@\s/]+)(@)/gi,
];

/** Redacts credentials, tokens, private keys, and URL passwords before storage or indexing. */
export function redactSensitiveText(input: string): string {
  if (!input) return input;
  let out = input;
  out = out.replace(SECRET_PATTERNS[0]!, "[REDACTED_PRIVATE_KEY]");
  out = out.replace(SECRET_PATTERNS[1]!, "Bearer [REDACTED]");
  out = out.replace(SECRET_PATTERNS[2]!, "[REDACTED_SECRET]");
  out = out.replace(SECRET_PATTERNS[3]!, "$1[REDACTED]");
  out = out.replace(SECRET_PATTERNS[4]!, "$1[REDACTED]");
  out = out.replace(SECRET_PATTERNS[5]!, "$1[REDACTED]$3");
  return out;
}

export function assertCanWriteKind(kind: MemoryKind, ctx: MemoryAccessContext): void {
  if (RUNTIME_ONLY_KINDS.has(kind) && ctx.actorRole !== "runtime") {
    throw new MemoryAuthorityError(
      `Only the trusted runtime may write '${kind}' records; actor role '${ctx.actorRole}' is denied`,
    );
  }
}

export function enforceWriteMetadata(
  input: {
    kind: MemoryKind;
    sourceType?: MemorySourceType;
    epistemicStatus?: EpistemicStatus;
    allowedProviders?: string[];
  },
  ctx: MemoryAccessContext,
): {
  sourceType: MemorySourceType;
  epistemicStatus: EpistemicStatus;
  allowedProviders?: string[];
} {
  assertCanWriteKind(input.kind, ctx);
  if (ctx.actorRole === "runtime") {
    return {
      sourceType:
        input.sourceType ?? (input.kind === "evaluation" ? "runtime_evaluation" : "runtime_observation"),
      epistemicStatus: input.epistemicStatus ?? (input.kind === "evaluation" ? "verified" : "observed"),
      ...(input.allowedProviders ? { allowedProviders: [...input.allowedProviders] } : {}),
    };
  }
  const sourceType: MemorySourceType =
    ctx.actorRole === "user" ? "user_explicit" : input.sourceType === "user_explicit" ? "agent_inferred" : input.sourceType ?? "agent_inferred";
  let epistemicStatus: EpistemicStatus = input.epistemicStatus ?? "reported";
  if (ctx.actorRole !== "user" && (epistemicStatus === "observed" || epistemicStatus === "verified")) {
    epistemicStatus = "reported";
  }
  const allowedProviders = input.allowedProviders ? [...input.allowedProviders] : undefined;
  return {
    sourceType,
    epistemicStatus,
    ...(allowedProviders ? { allowedProviders } : {}),
  };
}

export function assertCanReviseRecord(existing: MemoryRecord, ctx: MemoryAccessContext): void {
  if (existing.projectId !== ctx.projectId) {
    throw new MemoryAuthorityError("Cross-project memory revision denied");
  }
  if (RUNTIME_ONLY_KINDS.has(existing.kind) && ctx.actorRole !== "runtime") {
    throw new MemoryAuthorityError(`Only runtime may revise '${existing.kind}' record '${existing.id}'`);
  }
  if (ctx.actorRole === "child" && existing.sourceActor !== ctx.actor) {
    throw new MemoryAuthorityError("Child agent cannot revise memory created by another actor");
  }
}

export function assertCanDeleteRecord(existing: MemoryRecord, ctx: MemoryAccessContext): void {
  if (existing.projectId !== ctx.projectId) {
    throw new MemoryAuthorityError("Cross-project memory deletion denied");
  }
  if (RUNTIME_ONLY_KINDS.has(existing.kind) && ctx.actorRole !== "runtime") {
    throw new MemoryAuthorityError(`Only runtime may delete '${existing.kind}' record '${existing.id}'`);
  }
  if (ctx.actorRole === "child") {
    throw new MemoryAuthorityError("Child agent cannot delete memory records");
  }
}

export function isWithinApplicabilityWindow(record: MemoryRecord, now = Date.now()): boolean {
  if (record.validFrom !== undefined && now < record.validFrom) return false;
  if (record.validUntil !== undefined && now > record.validUntil) return false;
  return true;
}

export function canReadRecord(record: MemoryRecord, ctx: MemoryAccessContext): boolean {
  if (record.projectId !== ctx.projectId) return false;
  if (record.visibility === "private" && ctx.actorRole !== "runtime" && record.sourceActor !== ctx.actor) {
    return false;
  }
  if (record.visibility === "session" && ctx.actorRole !== "runtime" && record.sessionId && record.sessionId !== ctx.sessionId) {
    return false;
  }
  if (record.allowedProviders && record.allowedProviders.length > 0 && ctx.actorRole !== "runtime") {
    if (!ctx.provider || !record.allowedProviders.includes(ctx.provider)) return false;
  }
  return true;
}

export function assertCanReadRecord(record: MemoryRecord, ctx: MemoryAccessContext): void {
  if (!canReadRecord(record, ctx)) {
    throw new MemoryAuthorityError(`Access denied to memory record '${record.id}'`);
  }
}

const CJK_RUN_RE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]+/gu;
const ASCII_TOKEN_RE = /[A-Za-z0-9_.:/-]{2,}/g;

/**
 * Extracts ASCII identifiers/words and CJK 2-char overlapping bigrams
 * so SQLite FTS5 handles mixed English/Chinese queries accurately.
 */
export function extractSearchTokens(text: string): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (token: string): void => {
    const norm = token.toLowerCase().trim();
    if (!norm || seen.has(norm)) return;
    seen.add(norm);
    out.push(norm);
  };
  for (const match of text.matchAll(ASCII_TOKEN_RE)) {
    const raw = match[0]!;
    push(raw);
    for (const part of raw.split(/[._:/-]+/)) {
      if (part.length >= 2) push(part);
    }
  }
  for (const match of text.matchAll(CJK_RUN_RE)) {
    const run = match[0]!;
    if (run.length === 1) {
      push(run);
    } else {
      for (let i = 0; i < run.length - 1; i += 1) {
        push(run.slice(i, i + 2));
      }
    }
  }
  return out;
}

export function indexableFtsText(text: string): string {
  const tokens = extractSearchTokens(text);
  return tokens.join(" ");
}

export function buildSafeFtsQuery(query: string, mode: "AND" | "OR" = "AND"): string {
  const tokens = extractSearchTokens(query).slice(0, 24);
  if (tokens.length === 0) return "";
  const escaped = tokens.map((tok) => `"${tok.replace(/"/g, '""')}"`);
  return escaped.join(` ${mode} `);
}

export interface MemoryWriteInput {
  id?: string;
  projectId: string;
  sessionId?: string;
  kind: MemoryKind;
  title: string;
  body: string;
  tags?: string[];
  entities?: string[];
  sourceType?: MemorySourceType;
  epistemicStatus?: EpistemicStatus;
  confidence?: number;
  visibility?: MemoryVisibility;
  allowedProviders?: string[];
  evidenceRefs?: string[];
  supersedesId?: string;
  validFrom?: number;
  validUntil?: number;
  metadata?: Record<string, unknown>;
}

export interface MemoryRevisionEntry {
  revisionId: string;
  recordId: string;
  revision: number;
  supersedesId?: string;
  title: string;
  body: string;
  epistemicStatus: EpistemicStatus;
  sourceActor: string;
  createdAt: number;
  reason?: string;
}

export interface EventIndexRow {
  spanId: string;
  traceId: string;
  projectId: string;
  taskId: string;
  resourceId?: string;
  agentId?: string;
  type: string;
  status: string;
  startedAt: number;
  endedAt: number;
  durationMs: number;
  totalTokens?: number;
  nonCachedTokens?: number;
  costUsd?: number;
  failureCategory?: string;
  usageAccounting?: string;
  metadataJson?: string;
}

export interface ArtifactIndexRow {
  id: string;
  projectId: string;
  taskId?: string;
  sessionId?: string;
  kind: string;
  path: string;
  hash?: string;
  revision?: string;
  byteLength?: number;
  allowedProviders?: string[];
  createdAt: number;
}

export interface JournalEntry {
  id: string;
  projectId: string;
  sessionId: string;
  sourceActor: string;
  role: string;
  content: string;
  contentHash: string;
  allowedProviders?: string[];
  createdAt: number;
  metadata?: Record<string, unknown>;
}

function toJsonOrNull(value: unknown): string | null {
  return value === undefined ? null : JSON.stringify(value);
}

function parseJson<T>(value: unknown, fallback: T): T {
  if (typeof value !== "string" || value.length === 0) return fallback;
  try {
    return JSON.parse(value) as T;
  } catch {
    return fallback;
  }
}

function rowToRecord(row: Record<string, unknown>): MemoryRecord {
  const record: MemoryRecord = {
    id: String(row.id),
    projectId: String(row.project_id),
    kind: String(row.kind) as MemoryKind,
    title: String(row.title),
    body: String(row.body),
    tags: parseJson<string[]>(row.tags_json, []),
    entities: parseJson<string[]>(row.entities_json, []),
    sourceType: String(row.source_type) as MemorySourceType,
    sourceActor: String(row.source_actor),
    epistemicStatus: String(row.epistemic_status) as EpistemicStatus,
    visibility: String(row.visibility) as MemoryVisibility,
    evidenceRefs: parseJson<string[]>(row.evidence_refs_json, []),
    revision: Number(row.revision),
    createdAt: Number(row.created_at),
    updatedAt: Number(row.updated_at),
  };
  if (typeof row.session_id === "string") record.sessionId = row.session_id;
  if (typeof row.confidence === "number") record.confidence = row.confidence;
  if (typeof row.allowed_providers_json === "string") {
    record.allowedProviders = parseJson<string[]>(row.allowed_providers_json, []);
  }
  if (typeof row.supersedes_id === "string") record.supersedesId = row.supersedes_id;
  if (typeof row.superseded_by_id === "string") record.supersededById = row.superseded_by_id;
  if (typeof row.valid_from === "number") record.validFrom = row.valid_from;
  if (typeof row.valid_until === "number") record.validUntil = row.valid_until;
  if (typeof row.metadata_json === "string") record.metadata = parseJson<Record<string, unknown>>(row.metadata_json, {});
  return record;
}

export class MemoryStore {
  readonly dbPath: string;
  readonly db: DatabaseSync;
  #closed = false;

  constructor(dbPath = ":memory:") {
    this.dbPath = dbPath;
    if (dbPath !== ":memory:") {
      mkdirSync(dirname(dbPath), { recursive: true, mode: 0o700 });
    }
    this.db = new DatabaseSync(dbPath);
    this.db.exec("PRAGMA journal_mode = WAL;");
    this.db.exec("PRAGMA foreign_keys = ON;");
    this.db.exec("PRAGMA busy_timeout = 50;");
    this.#migrate();
  }

  #migrate(): void {
    this.db.exec(`
      CREATE TABLE IF NOT EXISTS schema_migrations (
        version INTEGER PRIMARY KEY,
        applied_at INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS store_meta (
        key TEXT PRIMARY KEY,
        value INTEGER NOT NULL
      );
      INSERT OR IGNORE INTO store_meta(key, value) VALUES ('index_revision', 0);
      INSERT OR IGNORE INTO store_meta(key, value) VALUES ('deletion_revision', 0);

      CREATE TABLE IF NOT EXISTS memory_records (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        session_id TEXT,
        kind TEXT NOT NULL,
        title TEXT NOT NULL,
        body TEXT NOT NULL,
        tags_json TEXT NOT NULL,
        entities_json TEXT NOT NULL,
        source_type TEXT NOT NULL,
        source_actor TEXT NOT NULL,
        epistemic_status TEXT NOT NULL,
        confidence REAL,
        visibility TEXT NOT NULL,
        allowed_providers_json TEXT,
        evidence_refs_json TEXT NOT NULL,
        supersedes_id TEXT,
        superseded_by_id TEXT,
        valid_from INTEGER,
        valid_until INTEGER,
        revision INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        metadata_json TEXT
      );
      CREATE INDEX IF NOT EXISTS idx_memory_project_kind ON memory_records(project_id, kind, updated_at DESC);

      CREATE VIRTUAL TABLE IF NOT EXISTS memory_records_fts USING fts5(
        record_id UNINDEXED,
        project_id UNINDEXED,
        title,
        body,
        tags_text,
        entities_text,
        search_text
      );

      CREATE TABLE IF NOT EXISTS memory_links (
        from_id TEXT NOT NULL,
        to_id TEXT NOT NULL,
        relation TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (from_id, to_id, relation),
        FOREIGN KEY (from_id) REFERENCES memory_records(id) ON DELETE CASCADE,
        FOREIGN KEY (to_id) REFERENCES memory_records(id) ON DELETE CASCADE
      );

      CREATE TABLE IF NOT EXISTS memory_revisions (
        revision_id TEXT PRIMARY KEY,
        record_id TEXT NOT NULL,
        revision INTEGER NOT NULL,
        supersedes_id TEXT,
        title TEXT NOT NULL,
        body TEXT NOT NULL,
        epistemic_status TEXT NOT NULL,
        source_actor TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        reason TEXT,
        FOREIGN KEY (record_id) REFERENCES memory_records(id) ON DELETE CASCADE
      );

      CREATE TABLE IF NOT EXISTS event_index (
        span_id TEXT PRIMARY KEY,
        trace_id TEXT NOT NULL,
        project_id TEXT NOT NULL,
        task_id TEXT NOT NULL,
        resource_id TEXT,
        agent_id TEXT,
        type TEXT NOT NULL,
        status TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        ended_at INTEGER NOT NULL,
        duration_ms INTEGER NOT NULL,
        total_tokens INTEGER,
        non_cached_tokens INTEGER,
        cost_usd REAL,
        failure_category TEXT,
        usage_accounting TEXT,
        metadata_json TEXT
      );
      CREATE INDEX IF NOT EXISTS idx_event_project_resource ON event_index(project_id, resource_id, type);

      CREATE TABLE IF NOT EXISTS artifact_index (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        task_id TEXT,
        session_id TEXT,
        kind TEXT NOT NULL,
        path TEXT NOT NULL,
        hash TEXT,
        revision TEXT,
        byte_length INTEGER,
        allowed_providers_json TEXT,
        created_at INTEGER NOT NULL
      );

      CREATE TABLE IF NOT EXISTS evaluations (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        task_id TEXT NOT NULL,
        target_type TEXT NOT NULL,
        target_id TEXT NOT NULL,
        resource_id TEXT,
        outcome TEXT NOT NULL,
        criterion TEXT NOT NULL,
        evidence_refs_json TEXT NOT NULL,
        failure_category TEXT,
        notes TEXT,
        created_at INTEGER NOT NULL,
        metadata_json TEXT
      );
      CREATE INDEX IF NOT EXISTS idx_eval_project_outcome ON evaluations(project_id, outcome, created_at DESC);

      CREATE TABLE IF NOT EXISTS journal_entries (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        source_actor TEXT NOT NULL,
        role TEXT NOT NULL,
        content TEXT NOT NULL,
        content_hash TEXT NOT NULL,
        allowed_providers_json TEXT,
        created_at INTEGER NOT NULL,
        metadata_json TEXT,
        UNIQUE(project_id, session_id, source_actor, content_hash)
      );

      CREATE VIRTUAL TABLE IF NOT EXISTS journal_entries_fts USING fts5(
        entry_id UNINDEXED,
        project_id UNINDEXED,
        content,
        search_text
      );

      INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (1, ${Date.now()});
    `);
  }

  get indexRevision(): number {
    const row = this.db.prepare("SELECT value FROM store_meta WHERE key = 'index_revision'").get() as { value?: number } | undefined;
    return Number(row?.value ?? 0);
  }

  get deletionRevision(): number {
    const row = this.db.prepare("SELECT value FROM store_meta WHERE key = 'deletion_revision'").get() as { value?: number } | undefined;
    return Number(row?.value ?? 0);
  }

  #bumpMeta(key: "index_revision" | "deletion_revision"): void {
    this.db.prepare("UPDATE store_meta SET value = value + 1 WHERE key = ?").run(key);
  }

  #upsertRecordFts(record: MemoryRecord): void {
    this.db.prepare("DELETE FROM memory_records_fts WHERE record_id = ?").run(record.id);
    const tagsText = record.tags.join(" ");
    const entitiesText = record.entities.join(" ");
    const searchText = indexableFtsText(`${record.title} ${record.body} ${tagsText} ${entitiesText}`);
    this.db
      .prepare(
        "INSERT INTO memory_records_fts(record_id, project_id, title, body, tags_text, entities_text, search_text) VALUES (?, ?, ?, ?, ?, ?, ?)",
      )
      .run(record.id, record.projectId, record.title, record.body, tagsText, entitiesText, searchText);
  }

  write(input: MemoryWriteInput, ctx: MemoryAccessContext): MemoryRecord {
    const enforced = enforceWriteMetadata(input, ctx);
    const now = ctx.now ?? Date.now();
    const id = input.id ?? `mem:${randomUUID()}`;
    const title = redactSensitiveText(input.title.trim());
    const body = redactSensitiveText(input.body);
    const tags = (input.tags ?? []).map((t) => t.trim()).filter(Boolean);
    const entities = (input.entities ?? []).map((e) => e.trim()).filter(Boolean);
    const evidenceRefs = (input.evidenceRefs ?? []).map((r) => redactSensitiveText(r));
    const visibility: MemoryVisibility = input.visibility ?? "project";

    if (input.supersedesId) {
      const prev = this.getRaw(input.supersedesId);
      if (prev) {
        assertCanReviseRecord(prev, ctx);
      }
    }

    const record: MemoryRecord = {
      id,
      projectId: input.projectId,
      ...(input.sessionId === undefined ? (ctx.sessionId ? { sessionId: ctx.sessionId } : {}) : { sessionId: input.sessionId }),
      kind: input.kind,
      title,
      body,
      tags,
      entities,
      sourceType: enforced.sourceType,
      sourceActor: ctx.actor,
      epistemicStatus: enforced.epistemicStatus,
      ...(input.confidence === undefined ? {} : { confidence: input.confidence }),
      visibility,
      ...(enforced.allowedProviders === undefined ? {} : { allowedProviders: enforced.allowedProviders }),
      evidenceRefs,
      ...(input.supersedesId === undefined ? {} : { supersedesId: input.supersedesId }),
      ...(input.validFrom === undefined ? {} : { validFrom: input.validFrom }),
      ...(input.validUntil === undefined ? {} : { validUntil: input.validUntil }),
      revision: 1,
      createdAt: now,
      updatedAt: now,
      ...(input.metadata === undefined ? {} : { metadata: structuredClone(input.metadata) }),
    };

    this.db
      .prepare(`
        INSERT INTO memory_records(
          id, project_id, session_id, kind, title, body, tags_json, entities_json,
          source_type, source_actor, epistemic_status, confidence, visibility,
          allowed_providers_json, evidence_refs_json, supersedes_id, superseded_by_id,
          valid_from, valid_until, revision, created_at, updated_at, metadata_json
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `)
      .run(
        record.id,
        record.projectId,
        record.sessionId ?? null,
        record.kind,
        record.title,
        record.body,
        JSON.stringify(record.tags),
        JSON.stringify(record.entities),
        record.sourceType,
        record.sourceActor,
        record.epistemicStatus,
        record.confidence ?? null,
        record.visibility,
        toJsonOrNull(record.allowedProviders),
        JSON.stringify(record.evidenceRefs),
        record.supersedesId ?? null,
        null,
        record.validFrom ?? null,
        record.validUntil ?? null,
        record.revision,
        record.createdAt,
        record.updatedAt,
        toJsonOrNull(record.metadata),
      );

    this.db
      .prepare(`
        INSERT INTO memory_revisions(
          revision_id, record_id, revision, supersedes_id, title, body,
          epistemic_status, source_actor, created_at, reason
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `)
      .run(
        `rev:${randomUUID()}`,
        record.id,
        record.revision,
        record.supersedesId ?? null,
        record.title,
        record.body,
        record.epistemicStatus,
        record.sourceActor,
        now,
        "initial",
      );

    if (input.supersedesId) {
      this.db
        .prepare("UPDATE memory_records SET superseded_by_id = ?, epistemic_status = 'superseded', updated_at = ? WHERE id = ? AND project_id = ?")
        .run(record.id, now, input.supersedesId, input.projectId);
      const prev = this.getRaw(input.supersedesId);
      if (prev) {
        this.db
          .prepare("INSERT OR IGNORE INTO memory_links(from_id, to_id, relation, created_at) VALUES (?, ?, 'supersedes', ?)")
          .run(record.id, prev.id, now);
      }
    }

    this.#upsertRecordFts(record);
    this.#bumpMeta("index_revision");
    return structuredClone(record);
  }

  getRaw(id: string): MemoryRecord | undefined {
    const row = this.db.prepare("SELECT * FROM memory_records WHERE id = ?").get(id) as Record<string, unknown> | undefined;
    return row ? rowToRecord(row) : undefined;
  }

  get(id: string, ctx: MemoryAccessContext): MemoryRecord | undefined {
    const record = this.getRaw(id);
    if (!record) return undefined;
    assertCanReadRecord(record, ctx);
    return structuredClone(record);
  }

  revise(
    id: string,
    patch: {
      title?: string;
      body?: string;
      tags?: string[];
      entities?: string[];
      epistemicStatus?: EpistemicStatus;
      evidenceRefs?: string[];
      reason?: string;
      validUntil?: number;
    },
    ctx: MemoryAccessContext,
  ): MemoryRecord {
    const existing = this.getRaw(id);
    if (!existing) throw new MemoryAuthorityError(`Memory record not found: ${id}`);
    assertCanReviseRecord(existing, ctx);
    const now = ctx.now ?? Date.now();
    const nextEpistemic =
      patch.epistemicStatus !== undefined
        ? enforceWriteMetadata({ kind: existing.kind, epistemicStatus: patch.epistemicStatus }, ctx).epistemicStatus
        : existing.epistemicStatus;
    const updated: MemoryRecord = {
      ...existing,
      title: patch.title !== undefined ? redactSensitiveText(patch.title.trim()) : existing.title,
      body: patch.body !== undefined ? redactSensitiveText(patch.body) : existing.body,
      tags: patch.tags !== undefined ? patch.tags.map((t) => t.trim()).filter(Boolean) : existing.tags,
      entities: patch.entities !== undefined ? patch.entities.map((e) => e.trim()).filter(Boolean) : existing.entities,
      epistemicStatus: nextEpistemic,
      evidenceRefs:
        patch.evidenceRefs !== undefined
          ? patch.evidenceRefs.map((r) => redactSensitiveText(r))
          : existing.evidenceRefs,
      ...(patch.validUntil !== undefined ? { validUntil: patch.validUntil } : {}),
      revision: existing.revision + 1,
      updatedAt: now,
    };

    this.db
      .prepare(`
        UPDATE memory_records
        SET title = ?, body = ?, tags_json = ?, entities_json = ?,
            epistemic_status = ?, evidence_refs_json = ?, valid_until = ?,
            revision = ?, updated_at = ?
        WHERE id = ?
      `)
      .run(
        updated.title,
        updated.body,
        JSON.stringify(updated.tags),
        JSON.stringify(updated.entities),
        updated.epistemicStatus,
        JSON.stringify(updated.evidenceRefs),
        updated.validUntil ?? null,
        updated.revision,
        updated.updatedAt,
        updated.id,
      );

    this.db
      .prepare(`
        INSERT INTO memory_revisions(
          revision_id, record_id, revision, supersedes_id, title, body,
          epistemic_status, source_actor, created_at, reason
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `)
      .run(
        `rev:${randomUUID()}`,
        updated.id,
        updated.revision,
        updated.supersedesId ?? null,
        updated.title,
        updated.body,
        updated.epistemicStatus,
        ctx.actor,
        now,
        patch.reason ? redactSensitiveText(patch.reason) : "revise",
      );

    this.#upsertRecordFts(updated);
    this.#bumpMeta("index_revision");
    return structuredClone(updated);
  }

  /**
   * Hard-deletes a memory record and propagates cleanup across FTS, links,
   * revisions, and supersession pointers, bumping both indexRevision and deletionRevision.
   */
  delete(id: string, ctx: MemoryAccessContext): boolean {
    const existing = this.getRaw(id);
    if (!existing) return false;
    assertCanDeleteRecord(existing, ctx);
    this.db.prepare("DELETE FROM memory_records_fts WHERE record_id = ?").run(id);
    this.db.prepare("DELETE FROM memory_links WHERE from_id = ? OR to_id = ?").run(id, id);
    this.db.prepare("DELETE FROM memory_revisions WHERE record_id = ?").run(id);
    this.db.prepare("UPDATE memory_records SET superseded_by_id = NULL WHERE superseded_by_id = ?").run(id);
    this.db.prepare("UPDATE memory_records SET supersedes_id = NULL WHERE supersedes_id = ?").run(id);
    this.db.prepare("DELETE FROM memory_records WHERE id = ?").run(id);
    this.#bumpMeta("index_revision");
    this.#bumpMeta("deletion_revision");
    return true;
  }

  listRevisions(recordId: string): MemoryRevisionEntry[] {
    const rows = this.db
      .prepare("SELECT * FROM memory_revisions WHERE record_id = ? ORDER BY revision ASC")
      .all(recordId) as Array<Record<string, unknown>>;
    return rows.map((row) => ({
      revisionId: String(row.revision_id),
      recordId: String(row.record_id),
      revision: Number(row.revision),
      ...(typeof row.supersedes_id === "string" ? { supersedesId: row.supersedes_id } : {}),
      title: String(row.title),
      body: String(row.body),
      epistemicStatus: String(row.epistemic_status) as EpistemicStatus,
      sourceActor: String(row.source_actor),
      createdAt: Number(row.created_at),
      ...(typeof row.reason === "string" ? { reason: row.reason } : {}),
    }));
  }

  listAuthorizedRecords(
    ctx: MemoryAccessContext,
    options?: {
      kinds?: readonly MemoryKind[];
      includeSuperseded?: boolean;
      includeExpired?: boolean;
      limit?: number;
    },
  ): MemoryRecord[] {
    const now = ctx.now ?? Date.now();
    const limit = Math.max(1, Math.min(500, options?.limit ?? 200));
    const rows = this.db
      .prepare("SELECT * FROM memory_records WHERE project_id = ? ORDER BY updated_at DESC LIMIT ?")
      .all(ctx.projectId, Math.max(limit * 3, 200)) as Array<Record<string, unknown>>;
    const out: MemoryRecord[] = [];
    for (const row of rows) {
      const record = rowToRecord(row);
      if (!canReadRecord(record, ctx)) continue;
      if (options?.kinds && options.kinds.length > 0 && !options.kinds.includes(record.kind)) continue;
      if (!options?.includeSuperseded && record.epistemicStatus === "superseded") continue;
      if (!options?.includeExpired && !isWithinApplicabilityWindow(record, now)) continue;
      out.push(record);
      if (out.length >= limit) break;
    }
    return out;
  }

  searchFts(
    query: string,
    ctx: MemoryAccessContext,
    options?: {
      kinds?: readonly MemoryKind[];
      limit?: number;
      includeSuperseded?: boolean;
      includeExpired?: boolean;
    },
  ): Array<{ record: MemoryRecord; rank: number }> {
    const ftsQuery = buildSafeFtsQuery(query, "OR");
    if (!ftsQuery) return [];
    const now = ctx.now ?? Date.now();
    const limit = Math.max(1, Math.min(100, options?.limit ?? 20));
    const rows = this.db
      .prepare(`
        SELECT r.*, bm25(memory_records_fts) AS fts_rank
        FROM memory_records_fts
        JOIN memory_records r ON r.id = memory_records_fts.record_id
        WHERE memory_records_fts MATCH ? AND memory_records_fts.project_id = ?
        ORDER BY fts_rank ASC, r.updated_at DESC
        LIMIT ?
      `)
      .all(ftsQuery, ctx.projectId, Math.max(limit * 4, 40)) as Array<Record<string, unknown>>;
    const out: Array<{ record: MemoryRecord; rank: number }> = [];
    for (const row of rows) {
      const record = rowToRecord(row);
      if (!canReadRecord(record, ctx)) continue;
      if (options?.kinds && options.kinds.length > 0 && !options.kinds.includes(record.kind)) continue;
      if (!options?.includeSuperseded && record.epistemicStatus === "superseded") continue;
      if (!options?.includeExpired && !isWithinApplicabilityWindow(record, now)) continue;
      out.push({ record, rank: Number(row.fts_rank ?? 0) });
      if (out.length >= limit) break;
    }
    return out;
  }

  upsertEventIndex(row: EventIndexRow): void {
    this.db
      .prepare(`
        INSERT OR REPLACE INTO event_index(
          span_id, trace_id, project_id, task_id, resource_id, agent_id, type, status,
          started_at, ended_at, duration_ms, total_tokens, non_cached_tokens, cost_usd,
          failure_category, usage_accounting, metadata_json
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `)
      .run(
        row.spanId,
        row.traceId,
        row.projectId,
        row.taskId,
        row.resourceId ?? null,
        row.agentId ?? null,
        row.type,
        row.status,
        row.startedAt,
        row.endedAt,
        row.durationMs,
        row.totalTokens ?? null,
        row.nonCachedTokens ?? null,
        row.costUsd ?? null,
        row.failureCategory ?? null,
        row.usageAccounting ?? null,
        row.metadataJson ?? null,
      );
  }

  upsertArtifactIndex(row: ArtifactIndexRow): void {
    this.db
      .prepare(`
        INSERT OR REPLACE INTO artifact_index(
          id, project_id, task_id, session_id, kind, path, hash, revision, byte_length,
          allowed_providers_json, created_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `)
      .run(
        row.id,
        row.projectId,
        row.taskId ?? null,
        row.sessionId ?? null,
        row.kind,
        row.path,
        row.hash ?? null,
        row.revision ?? null,
        row.byteLength ?? null,
        toJsonOrNull(row.allowedProviders),
        row.createdAt,
      );
  }

  upsertEvaluation(projectId: string, evalRow: Evaluation): void {
    this.db
      .prepare(`
        INSERT OR REPLACE INTO evaluations(
          id, project_id, task_id, target_type, target_id, resource_id, outcome,
          criterion, evidence_refs_json, failure_category, notes, created_at, metadata_json
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `)
      .run(
        evalRow.id,
        projectId,
        evalRow.taskId,
        evalRow.targetType,
        evalRow.targetId,
        evalRow.resourceId ?? null,
        evalRow.outcome,
        evalRow.criterion,
        JSON.stringify(evalRow.evidenceRefs),
        evalRow.failureCategory ?? null,
        evalRow.notes ? redactSensitiveText(evalRow.notes) : null,
        evalRow.createdAt,
        toJsonOrNull(evalRow.metadata),
      );
  }

  listEvaluations(projectId: string, limit = 100): Evaluation[] {
    const rows = this.db
      .prepare("SELECT * FROM evaluations WHERE project_id = ? ORDER BY created_at DESC LIMIT ?")
      .all(projectId, limit) as Array<Record<string, unknown>>;
    return rows.map((row) => ({
      id: String(row.id),
      taskId: String(row.task_id),
      targetType: String(row.target_type) as Evaluation["targetType"],
      targetId: String(row.target_id),
      outcome: String(row.outcome) as Evaluation["outcome"],
      criterion: String(row.criterion),
      evidenceRefs: parseJson<string[]>(row.evidence_refs_json, []),
      createdAt: Number(row.created_at),
      ...(typeof row.resource_id === "string" ? { resourceId: row.resource_id } : {}),
      ...(typeof row.failure_category === "string"
        ? { failureCategory: row.failure_category as Evaluation["failureCategory"] }
        : {}),
      ...(typeof row.notes === "string" ? { notes: row.notes } : {}),
      ...(typeof row.metadata_json === "string" ? { metadata: parseJson<Record<string, unknown>>(row.metadata_json, {}) } : {}),
    }));
  }

  appendJournalEntry(input: Omit<JournalEntry, "id" | "contentHash" | "createdAt"> & { id?: string; createdAt?: number }): JournalEntry | undefined {
    const sanitized = redactSensitiveText(input.content.trim());
    if (!sanitized) return undefined;
    const contentHash = createHash("sha256").update(sanitized).digest("hex");
    const id = input.id ?? `jrn:${contentHash.slice(0, 16)}`;
    const createdAt = input.createdAt ?? Date.now();
    const res = this.db
      .prepare(`
        INSERT OR IGNORE INTO journal_entries(
          id, project_id, session_id, source_actor, role, content, content_hash,
          allowed_providers_json, created_at, metadata_json
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
      `)
      .run(
        id,
        input.projectId,
        input.sessionId,
        input.sourceActor,
        input.role,
        sanitized,
        contentHash,
        toJsonOrNull(input.allowedProviders),
        createdAt,
        toJsonOrNull(input.metadata),
      );
    if (Number(res.changes ?? 0) === 0) return undefined;
    this.db
      .prepare("INSERT INTO journal_entries_fts(entry_id, project_id, content, search_text) VALUES (?, ?, ?, ?)")
      .run(id, input.projectId, sanitized, indexableFtsText(sanitized));
    this.#bumpMeta("index_revision");
    return {
      id,
      projectId: input.projectId,
      sessionId: input.sessionId,
      sourceActor: input.sourceActor,
      role: input.role,
      content: sanitized,
      contentHash,
      ...(input.allowedProviders ? { allowedProviders: [...input.allowedProviders] } : {}),
      createdAt,
      ...(input.metadata ? { metadata: structuredClone(input.metadata) } : {}),
    };
  }

  searchJournalFts(
    query: string,
    ctx: MemoryAccessContext,
    limit = 10,
  ): Array<{ entry: JournalEntry; rank: number }> {
    const ftsQuery = buildSafeFtsQuery(query, "OR");
    if (!ftsQuery) return [];
    const rows = this.db
      .prepare(`
        SELECT j.*, bm25(journal_entries_fts) AS fts_rank
        FROM journal_entries_fts
        JOIN journal_entries j ON j.id = journal_entries_fts.entry_id
        WHERE journal_entries_fts MATCH ? AND journal_entries_fts.project_id = ?
        ORDER BY fts_rank ASC, j.created_at DESC
        LIMIT ?
      `)
      .all(ftsQuery, ctx.projectId, Math.max(limit * 3, 30)) as Array<Record<string, unknown>>;
    const out: Array<{ entry: JournalEntry; rank: number }> = [];
    for (const row of rows) {
      const allowedProviders =
        typeof row.allowed_providers_json === "string"
          ? parseJson<string[]>(row.allowed_providers_json, [])
          : undefined;
      if (allowedProviders && allowedProviders.length > 0 && ctx.actorRole !== "runtime") {
        if (!ctx.provider || !allowedProviders.includes(ctx.provider)) continue;
      }
      out.push({
        entry: {
          id: String(row.id),
          projectId: String(row.project_id),
          sessionId: String(row.session_id),
          sourceActor: String(row.source_actor),
          role: String(row.role),
          content: String(row.content),
          contentHash: String(row.content_hash),
          ...(allowedProviders ? { allowedProviders } : {}),
          createdAt: Number(row.created_at),
          ...(typeof row.metadata_json === "string" ? { metadata: parseJson<Record<string, unknown>>(row.metadata_json, {}) } : {}),
        },
        rank: Number(row.fts_rank ?? 0),
      });
      if (out.length >= limit) break;
    }
    return out;
  }

  stats(projectId: string): {
    recordCount: number;
    observationCount: number;
    evaluationCount: number;
    journalCount: number;
  } {
    const rec = this.db
      .prepare("SELECT COUNT(*) AS n FROM memory_records WHERE project_id = ?")
      .get(projectId) as { n?: number };
    const obs = this.db
      .prepare("SELECT COUNT(*) AS n FROM memory_records WHERE project_id = ? AND kind = 'observation'")
      .get(projectId) as { n?: number };
    const ev = this.db
      .prepare("SELECT COUNT(*) AS n FROM evaluations WHERE project_id = ?")
      .get(projectId) as { n?: number };
    const jrn = this.db
      .prepare("SELECT COUNT(*) AS n FROM journal_entries WHERE project_id = ?")
      .get(projectId) as { n?: number };
    return {
      recordCount: Number(rec?.n ?? 0),
      observationCount: Number(obs?.n ?? 0),
      evaluationCount: Number(ev?.n ?? 0),
      journalCount: Number(jrn?.n ?? 0),
    };
  }

  close(): void {
    if (this.#closed) return;
    this.#closed = true;
    this.db.close();
  }
}

export class SessionJournalStore {
  readonly #store: MemoryStore;

  constructor(store: MemoryStore) {
    this.#store = store;
  }

  append(
    input: {
      projectId: string;
      sessionId: string;
      role: string;
      content: string;
      allowedProviders?: string[];
      metadata?: Record<string, unknown>;
    },
    ctx: MemoryAccessContext,
  ): JournalEntry | undefined {
    if (ctx.actorRole !== "runtime") {
      throw new MemoryAuthorityError("Only the trusted runtime may append session journal entries");
    }
    return this.#store.appendJournalEntry({
      ...input,
      sourceActor: ctx.actor,
    });
  }

  search(query: string, ctx: MemoryAccessContext, limit = 10) {
    return this.#store.searchJournalFts(query, ctx, limit);
  }
}

/** Extracts text parts from a message object while excluding thinking/reasoning blocks. */
function extractVisibleText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  const parts: string[] = [];
  for (const block of content) {
    if (!block || typeof block !== "object") continue;
    const b = block as Record<string, unknown>;
    if (b.type === "thinking" || b.type === "reasoning" || b.type === "redacted_thinking") continue;
    if (b.type === "text" && typeof b.text === "string" && b.text.trim()) {
      parts.push(b.text.trim());
    }
  }
  return parts.join("\n");
}

export class SessionJournalCapture {
  readonly #journal: SessionJournalStore;
  readonly #projectId: string;

  constructor(journal: SessionJournalStore, projectId: string) {
    this.#journal = journal;
    this.#projectId = projectId;
  }

  captureMessage(
    message: { role?: string; content?: unknown } | undefined,
    options: { sessionId: string; allowedProviders?: string[]; provider?: string },
  ): JournalEntry | undefined {
    if (!message || (message.role !== "user" && message.role !== "assistant")) return undefined;
    const text = extractVisibleText(message.content);
    if (!text) return undefined;
    return this.#journal.append(
      {
        projectId: this.#projectId,
        sessionId: options.sessionId,
        role: message.role,
        content: text,
        ...(options.allowedProviders ? { allowedProviders: options.allowedProviders } : {}),
        ...(options.provider ? { metadata: { provider: options.provider } } : {}),
      },
      {
        projectId: this.#projectId,
        actor: "runtime:journal",
        actorRole: "runtime",
        sessionId: options.sessionId,
      },
    );
  }
}

/**
 * Resolves a unique linear supersession chain of authorized records.
 * Returns undefined when any record is missing/unauthorized or the chain forks.
 */
export function authorizedChain(
  store: MemoryStore,
  headId: string,
  ctx: MemoryAccessContext,
): MemoryRecord[] | undefined {
  const chain: MemoryRecord[] = [];
  const visited = new Set<string>();
  let currentId: string | undefined = headId;
  while (currentId) {
    if (visited.has(currentId)) return undefined;
    visited.add(currentId);
    const rec = store.getRaw(currentId);
    if (!rec || !canReadRecord(rec, ctx)) return undefined;
    const children = store.db
      .prepare("SELECT id FROM memory_records WHERE project_id = ? AND supersedes_id = ?")
      .all(ctx.projectId, rec.id) as Array<{ id: string }>;
    if (children.length > 1) return undefined;
    chain.push(rec);
    currentId = rec.supersedesId;
  }
  return chain;
}

export function readRevisionSnapshot(
  store: MemoryStore,
  recordId: string,
  revision: number,
  ctx: MemoryAccessContext,
): MemoryRevisionEntry | undefined {
  const record = store.getRaw(recordId);
  if (!record || !canReadRecord(record, ctx)) return undefined;
  const revisions = store.listRevisions(recordId);
  return revisions.find((r) => r.revision === revision);
}
