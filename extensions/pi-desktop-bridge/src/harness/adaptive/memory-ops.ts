import type { ArtifactRef } from "./context-pack.ts";
import {
  buildSafeFtsQuery,
  canReadRecord,
  isWithinApplicabilityWindow,
  type JournalEntry,
  type MemoryAccessContext,
  type MemoryKind,
  type MemoryRecord,
  type MemoryStore,
} from "./memory-store.ts";
import type { Evaluation, TraceEvent } from "./telemetry.ts";
import type { DisclosureMode, InplaceSupersessionMode } from "./types.ts";
import { nonCachedTokens } from "./usage.ts";

export const SNIPPET_MAX_CHARS = 520;

function makeSnippet(text: string, maxChars = SNIPPET_MAX_CHARS): string {
  const clean = text.replace(/\s+/g, " ").trim();
  return clean.length <= maxChars ? clean : `${clean.slice(0, maxChars)}...`;
}

export interface SearchDiagnosticEntry {
  queryHash: string;
  query: string;
  hitCount: number;
  repeated: boolean;
  cached: boolean;
  noMatch: boolean;
  indexRevision: number;
  deletionRevision: number;
  checkedAt: number;
}

/**
 * Decouples result-cache validity (`indexRevision` + `revalidateAt`) from
 * repeat/no-match diagnostics (`deletionRevision`) so hard deletes invalidate
 * session diagnostics immediately without stale phantom hints.
 */
export class SearchDiagnosticsTracker {
  readonly #cache = new Map<
    string,
    { indexRevision: number; revalidateAt: number; hits: number; payload: unknown }
  >();
  readonly #history = new Map<string, { count: number; lastHits: number; deletionRevision: number; checkedAt: number }>();
  readonly #ttlMs: number;
  readonly #now: () => number;

  constructor(options?: { ttlMs?: number; now?: () => number }) {
    this.#ttlMs = options?.ttlMs ?? 30_000;
    this.#now = options?.now ?? Date.now;
  }

  getCached<T>(key: string, indexRevision: number): T | undefined {
    const entry = this.#cache.get(key);
    if (!entry) return undefined;
    if (entry.indexRevision !== indexRevision || this.#now() >= entry.revalidateAt) {
      this.#cache.delete(key);
      return undefined;
    }
    return structuredClone(entry.payload) as T;
  }

  setCached<T>(key: string, indexRevision: number, hits: number, payload: T): void {
    this.#cache.set(key, {
      indexRevision,
      revalidateAt: this.#now() + this.#ttlMs,
      hits,
      payload: structuredClone(payload),
    });
    if (this.#cache.size > 256) {
      const oldest = this.#cache.keys().next().value;
      if (oldest) this.#cache.delete(oldest);
    }
  }

  recordQuery(
    sessionKey: string,
    query: string,
    hitCount: number,
    indexRevision: number,
    deletionRevision: number,
    cached: boolean,
  ): SearchDiagnosticEntry {
    const norm = query.trim().toLowerCase().replace(/\s+/g, " ");
    const diagKey = `${sessionKey}::${norm}`;
    const prev = this.#history.get(diagKey);
    const sameEpoch = prev && prev.deletionRevision === deletionRevision;
    const nextCount = sameEpoch ? prev.count + 1 : 1;
    const entry: SearchDiagnosticEntry = {
      queryHash: diagKey,
      query: norm.slice(0, 120),
      hitCount,
      repeated: nextCount > 1,
      cached,
      noMatch: hitCount === 0,
      indexRevision,
      deletionRevision,
      checkedAt: this.#now(),
    };
    this.#history.set(diagKey, {
      count: nextCount,
      lastHits: hitCount,
      deletionRevision,
      checkedAt: entry.checkedAt,
    });
    if (this.#history.size > 512) {
      const oldest = this.#history.keys().next().value;
      if (oldest) this.#history.delete(oldest);
    }
    return entry;
  }

  clearForDeletion(): void {
    this.#cache.clear();
    this.#history.clear();
  }
}

export interface MemorySearchHit {
  source: "memory" | "journal";
  id: string;
  kind?: MemoryKind;
  title?: string;
  snippet: string;
  revision?: number;
  epistemicStatus?: string;
  updatedAt: number;
  rank: number;
}

export interface MemorySearchResult {
  hits: MemorySearchHit[];
  totalReturned: number;
  diagnostics: SearchDiagnosticEntry;
}

export class MemoryRetrieval {
  readonly #store: MemoryStore;
  readonly #diagnostics: SearchDiagnosticsTracker;

  constructor(store: MemoryStore, diagnostics = new SearchDiagnosticsTracker()) {
    this.#store = store;
    this.#diagnostics = diagnostics;
  }

  search(
    query: string,
    ctx: MemoryAccessContext,
    options?: {
      kinds?: readonly MemoryKind[];
      includeJournal?: boolean;
      limit?: number;
    },
  ): MemorySearchResult {
    const limit = Math.max(1, Math.min(50, options?.limit ?? 10));
    const idxRev = this.#store.indexRevision;
    const delRev = this.#store.deletionRevision;
    const kindsKey = options?.kinds?.slice().sort().join(",") ?? "*";
    const includeJournal = options?.includeJournal === true;
    const cacheKey = `${ctx.projectId}|${ctx.actor}|${ctx.actorRole}|${ctx.provider ?? ""}|${ctx.sessionId ?? ""}|${kindsKey}|${includeJournal ? 1 : 0}|${limit}|${query.trim().toLowerCase()}`;
    const sessionKey = ctx.sessionId ?? ctx.actor;

    const cached = this.#diagnostics.getCached<MemorySearchHit[]>(cacheKey, idxRev);
    if (cached) {
      const diag = this.#diagnostics.recordQuery(sessionKey, query, cached.length, idxRev, delRev, true);
      return { hits: cached, totalReturned: cached.length, diagnostics: diag };
    }

    const memoryHits = this.#store.searchFts(query, ctx, {
      ...(options?.kinds ? { kinds: options.kinds } : {}),
      limit: limit * 3,
    });

    const untyped = !options?.kinds || options.kinds.length === 0;
    const obsCap = untyped ? Math.min(2, Math.max(1, Math.floor(limit / 3))) : limit;
    let obsCount = 0;
    const combined: MemorySearchHit[] = [];

    for (const item of memoryHits) {
      if (item.record.kind === "observation") {
        if (obsCount >= obsCap) continue;
        obsCount += 1;
      }
      combined.push({
        source: "memory",
        id: item.record.id,
        kind: item.record.kind,
        title: item.record.title,
        snippet: makeSnippet(item.record.body),
        revision: item.record.revision,
        epistemicStatus: item.record.epistemicStatus,
        updatedAt: item.record.updatedAt,
        rank: item.rank,
      });
      if (combined.length >= limit) break;
    }

    if (includeJournal && combined.length < limit) {
      const jHits = this.#store.searchJournalFts(query, ctx, limit - combined.length);
      for (const item of jHits) {
        combined.push({
          source: "journal",
          id: item.entry.id,
          snippet: makeSnippet(item.entry.content),
          updatedAt: item.entry.createdAt,
          rank: item.rank,
        });
      }
    }

    this.#diagnostics.setCached(cacheKey, idxRev, combined.length, combined);
    const diag = this.#diagnostics.recordQuery(sessionKey, query, combined.length, idxRev, delRev, false);
    return { hits: combined, totalReturned: combined.length, diagnostics: diag };
  }

  read(id: string, ctx: MemoryAccessContext): MemoryRecord | undefined {
    const rec = this.#store.get(id, ctx);
    if (!rec) return undefined;
    if (!isWithinApplicabilityWindow(rec, ctx.now ?? Date.now())) return undefined;
    return rec;
  }

  listByKinds(
    ctx: MemoryAccessContext,
    kinds?: readonly MemoryKind[],
    limit = 20,
  ): MemoryRecord[] {
    return this.#store.listAuthorizedRecords(ctx, { kinds, limit });
  }
}

type IndexTask = () => void;

/**
 * Zero-LLM deterministic indexer for events, evaluations, artifacts, and runtime observations.
 * Passive writes go through a bounded queue with retry outside SQLite transactions.
 */
export class DeterministicIndexer {
  readonly #store: MemoryStore;
  readonly #projectId: string;
  readonly #indexObservations: boolean;
  readonly #queue: IndexTask[] = [];
  readonly #queueMax: number;
  readonly #batchLimit: number;
  #draining = false;

  constructor(
    store: MemoryStore,
    projectId: string,
    options?: { indexObservations?: boolean; queueMax?: number; batchLimit?: number },
  ) {
    this.#store = store;
    this.#projectId = projectId;
    this.#indexObservations = options?.indexObservations !== false;
    this.#queueMax = options?.queueMax ?? 1024;
    this.#batchLimit = options?.batchLimit ?? 32;
  }

  get pendingCount(): number {
    return this.#queue.length;
  }

  #enqueue(task: IndexTask): void {
    if (this.#queue.length >= this.#queueMax) {
      this.#queue.shift();
    }
    this.#queue.push(task);
  }

  indexTraceEvent(event: TraceEvent, passive = true): void {
    const run = () => {
      const nc = nonCachedTokens(event.usage);
      const durationMs = event.usage?.durationMs ?? Math.max(0, event.endedAt - event.startedAt);
      const failureCategory =
        typeof event.metadata?.failureCategory === "string" ? event.metadata.failureCategory : undefined;
      const usageAccounting =
        typeof event.metadata?.usageAccounting === "string" ? event.metadata.usageAccounting : undefined;
      this.#store.upsertEventIndex({
        spanId: event.spanId,
        traceId: event.traceId,
        projectId: this.#projectId,
        taskId: event.taskId,
        ...(event.resourceId ? { resourceId: event.resourceId } : {}),
        ...(event.agentId ? { agentId: event.agentId } : {}),
        type: event.type,
        status: event.status,
        startedAt: event.startedAt,
        endedAt: event.endedAt,
        durationMs: Math.round(durationMs),
        ...(event.usage?.totalTokens === undefined ? {} : { totalTokens: event.usage.totalTokens }),
        ...(nc === undefined ? {} : { nonCachedTokens: nc }),
        ...(event.usage?.costUsd === undefined ? {} : { costUsd: event.usage.costUsd }),
        ...(failureCategory ? { failureCategory } : {}),
        ...(usageAccounting ? { usageAccounting } : {}),
        ...(event.metadata ? { metadataJson: JSON.stringify(event.metadata) } : {}),
      });

      if (
        this.#indexObservations &&
        usageAccounting !== "summary" &&
        (event.type === "consult" || event.type === "spawn_agent" || event.type === "handoff" || event.type === "handoff_return")
      ) {
        const title = `${event.type} ${event.resourceId ?? ""} (${event.status})`.trim();
        const bodyParts = [
          `type=${event.type}`,
          `status=${event.status}`,
          `durationMs=${Math.round(durationMs)}`,
        ];
        if (event.resourceId) bodyParts.push(`resource=${event.resourceId}`);
        if (nc !== undefined) bodyParts.push(`nonCachedTokens=${nc}`);
        if (failureCategory) bodyParts.push(`failureCategory=${failureCategory}`);
        this.#store.write(
          {
            id: `obs:${event.spanId}`,
            projectId: this.#projectId,
            sessionId: event.taskId,
            kind: "observation",
            title,
            body: bodyParts.join(" "),
            tags: ["runtime", event.type, event.status],
            entities: event.resourceId ? [event.resourceId] : [],
            evidenceRefs: [`trace:${event.traceId}:${event.spanId}`],
          },
          { projectId: this.#projectId, actor: "runtime:indexer", actorRole: "runtime", sessionId: event.taskId },
        );
      }
    };

    if (passive) {
      this.#enqueue(run);
    } else {
      run();
    }
  }

  indexEvaluation(evaluation: Evaluation, passive = true): void {
    const run = () => {
      this.#store.upsertEvaluation(this.#projectId, evaluation);
      if (this.#indexObservations) {
        this.#store.write(
          {
            id: `obs:eval:${evaluation.id}`,
            projectId: this.#projectId,
            sessionId: evaluation.taskId,
            kind: "observation",
            title: `evaluation ${evaluation.targetType} (${evaluation.outcome})`,
            body: `evaluation target=${evaluation.targetId} outcome=${evaluation.outcome} criterion=${evaluation.criterion}${evaluation.resourceId ? ` resource=${evaluation.resourceId}` : ""}${evaluation.failureCategory ? ` failureCategory=${evaluation.failureCategory}` : ""}`,
            tags: ["evaluation", evaluation.outcome, evaluation.targetType],
            entities: [evaluation.targetId, ...(evaluation.resourceId ? [evaluation.resourceId] : [])],
            evidenceRefs: [...evaluation.evidenceRefs, evaluation.id],
          },
          { projectId: this.#projectId, actor: "runtime:indexer", actorRole: "runtime", sessionId: evaluation.taskId },
        );
      }
    };
    if (passive) this.#enqueue(run);
    else run();
  }

  indexArtifact(artifact: ArtifactRef, passive = true): void {
    const run = () => {
      this.#store.upsertArtifactIndex({
        id: artifact.id,
        projectId: this.#projectId,
        ...(artifact.taskId ? { taskId: artifact.taskId } : {}),
        ...(artifact.sessionId ? { sessionId: artifact.sessionId } : {}),
        kind: artifact.kind,
        path: artifact.path,
        ...(artifact.hash ? { hash: artifact.hash } : {}),
        ...(artifact.revision ? { revision: artifact.revision } : {}),
        ...(artifact.byteLength === undefined ? {} : { byteLength: artifact.byteLength }),
        ...(artifact.allowedProviders ? { allowedProviders: artifact.allowedProviders } : {}),
        createdAt: artifact.createdAt,
      });
    };
    if (passive) this.#enqueue(run);
    else run();
  }

  async drainPassive(): Promise<{ processed: number; failed: number }> {
    if (this.#draining || this.#queue.length === 0) return { processed: 0, failed: 0 };
    this.#draining = true;
    let processed = 0;
    let failed = 0;
    const retryDelays = [50, 150, 450];
    try {
      const batch = this.#queue.splice(0, this.#batchLimit);
      for (const task of batch) {
        let ok = false;
        for (let attempt = 0; attempt <= retryDelays.length; attempt += 1) {
          try {
            task();
            ok = true;
            break;
          } catch (error) {
            const msg = error instanceof Error ? error.message : String(error);
            // Ignore duplicate observation IDs idempotently.
            if (msg.includes("UNIQUE constraint failed")) {
              ok = true;
              break;
            }
            const delay = retryDelays[attempt];
            if (delay !== undefined) {
              await new Promise((resolve) => setTimeout(resolve, delay));
            }
          }
        }
        if (ok) processed += 1;
        else failed += 1;
      }
    } finally {
      this.#draining = false;
    }
    return { processed, failed };
  }
}

function percentile(values: readonly number[], p: number): number | undefined {
  if (values.length === 0) return undefined;
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil(sorted.length * p) - 1));
  return sorted[idx];
}

export interface ResourceAggregationRow {
  resourceId: string;
  sampleSize: number;
  completedCount: number;
  failedCount: number;
  passRate: number;
  failureRate: number;
  latencyP50Ms?: number;
  latencyP90Ms?: number;
  latencyP95Ms?: number;
  medianNonCachedTokens?: number;
  unknownTokenCount: number;
  smallSampleWarning: boolean;
}

export interface AggregationReport {
  groupBy: "resource" | "failure_category" | "evaluation_outcome";
  totalSamples: number;
  smallSampleWarning: boolean;
  rows: Array<Record<string, unknown>>;
}

export class MemoryAggregation {
  readonly #store: MemoryStore;
  readonly #projectId: string;

  constructor(store: MemoryStore, projectId: string) {
    this.#store = store;
    this.#projectId = projectId;
  }

  resourceLatencySamples(limitPerResource = 200): Map<string, number[]> {
    const rows = this.#store.db
      .prepare(`
        SELECT resource_id, duration_ms
        FROM event_index
        WHERE project_id = ?
          AND resource_id IS NOT NULL
          AND (usage_accounting IS NULL OR usage_accounting != 'summary')
          AND type IN ('consult', 'spawn_agent', 'root_inference')
        ORDER BY ended_at DESC
        LIMIT 2000
      `)
      .all(this.#projectId) as Array<{ resource_id: string; duration_ms: number }>;
    const map = new Map<string, number[]>();
    for (const row of rows) {
      if (!Number.isFinite(row.duration_ms) || row.duration_ms < 0) continue;
      let list = map.get(row.resource_id);
      if (!list) {
        list = [];
        map.set(row.resource_id, list);
      }
      if (list.length < limitPerResource) list.push(Math.round(row.duration_ms));
    }
    return map;
  }

  aggregateResources(resourceId?: string): ResourceAggregationRow[] {
    const rows = (
      resourceId
        ? this.#store.db
            .prepare(`
              SELECT resource_id, status, duration_ms, non_cached_tokens
              FROM event_index
              WHERE project_id = ? AND resource_id = ?
                AND (usage_accounting IS NULL OR usage_accounting != 'summary')
                AND type IN ('consult', 'spawn_agent', 'root_inference')
            `)
            .all(this.#projectId, resourceId)
        : this.#store.db
            .prepare(`
              SELECT resource_id, status, duration_ms, non_cached_tokens
              FROM event_index
              WHERE project_id = ? AND resource_id IS NOT NULL
                AND (usage_accounting IS NULL OR usage_accounting != 'summary')
                AND type IN ('consult', 'spawn_agent', 'root_inference')
            `)
            .all(this.#projectId)
    ) as Array<{
      resource_id: string;
      status: string;
      duration_ms: number;
      non_cached_tokens: number | null;
    }>;

    const groups = new Map<
      string,
      { completed: number; failed: number; durations: number[]; ncTokens: number[]; unknownTokens: number }
    >();
    for (const row of rows) {
      let g = groups.get(row.resource_id);
      if (!g) {
        g = { completed: 0, failed: 0, durations: [], ncTokens: [], unknownTokens: 0 };
        groups.set(row.resource_id, g);
      }
      if (row.status === "completed") g.completed += 1;
      else g.failed += 1;
      if (Number.isFinite(row.duration_ms) && row.duration_ms >= 0) g.durations.push(row.duration_ms);
      if (typeof row.non_cached_tokens === "number" && Number.isFinite(row.non_cached_tokens)) {
        g.ncTokens.push(row.non_cached_tokens);
      } else {
        g.unknownTokens += 1;
      }
    }

    const out: ResourceAggregationRow[] = [];
    for (const [id, g] of groups.entries()) {
      const total = g.completed + g.failed;
      const p50 = percentile(g.durations, 0.5);
      const p90 = percentile(g.durations, 0.9);
      const p95 = percentile(g.durations, 0.95);
      const medNc = percentile(g.ncTokens, 0.5);
      out.push({
        resourceId: id,
        sampleSize: total,
        completedCount: g.completed,
        failedCount: g.failed,
        passRate: total > 0 ? Number((g.completed / total).toFixed(4)) : 0,
        failureRate: total > 0 ? Number((g.failed / total).toFixed(4)) : 0,
        ...(p50 === undefined ? {} : { latencyP50Ms: Math.round(p50) }),
        ...(p90 === undefined ? {} : { latencyP90Ms: Math.round(p90) }),
        ...(p95 === undefined ? {} : { latencyP95Ms: Math.round(p95) }),
        ...(medNc === undefined ? {} : { medianNonCachedTokens: Math.round(medNc) }),
        unknownTokenCount: g.unknownTokens,
        smallSampleWarning: total < 5,
      });
    }
    return out.sort((a, b) => b.sampleSize - a.sampleSize);
  }

  aggregate(
    groupBy: "resource" | "failure_category" | "evaluation_outcome",
    options?: { resourceId?: string },
  ): AggregationReport {
    if (groupBy === "resource") {
      const rows = this.aggregateResources(options?.resourceId);
      const totalSamples = rows.reduce((sum, r) => sum + r.sampleSize, 0);
      return {
        groupBy,
        totalSamples,
        smallSampleWarning: totalSamples < 5,
        rows: rows as unknown as Array<Record<string, unknown>>,
      };
    }
    if (groupBy === "failure_category") {
      const rows = this.#store.db
        .prepare(`
          SELECT COALESCE(failure_category, 'uncategorized') AS category, COUNT(*) AS count
          FROM event_index
          WHERE project_id = ?
            AND status != 'completed'
            AND (usage_accounting IS NULL OR usage_accounting != 'summary')
          GROUP BY COALESCE(failure_category, 'uncategorized')
          ORDER BY count DESC
        `)
        .all(this.#projectId) as Array<{ category: string; count: number }>;
      const totalSamples = rows.reduce((sum, r) => sum + Number(r.count), 0);
      return {
        groupBy,
        totalSamples,
        smallSampleWarning: totalSamples < 5,
        rows: rows.map((r) => ({ category: r.category, count: Number(r.count) })),
      };
    }
    const rows = this.#store.db
      .prepare(`
        SELECT outcome, COUNT(*) AS count
        FROM evaluations
        WHERE project_id = ?
        GROUP BY outcome
        ORDER BY count DESC
      `)
      .all(this.#projectId) as Array<{ outcome: string; count: number }>;
    const totalSamples = rows.reduce((sum, r) => sum + Number(r.count), 0);
    return {
      groupBy,
      totalSamples,
      smallSampleWarning: totalSamples < 5,
      rows: rows.map((r) => ({ outcome: r.outcome, count: Number(r.count) })),
    };
  }
}

function normalizeObsKey(record: MemoryRecord): string {
  const m = /evaluation target=([^\s]+)/i.exec(record.body);
  if (m) return `eval:${m[1]}`;
  return `${record.kind}:${record.title.trim().toLowerCase()}`;
}

/**
 * Opt-in provenance-aware recall with anti-starvation balancing across kinds
 * and newest-first observation deduplication.
 */
export class MemoryRecall {
  readonly #store: MemoryStore;

  constructor(store: MemoryStore) {
    this.#store = store;
  }

  recall(query: string, ctx: MemoryAccessContext, maxItems = 6): MemoryRecord[] {
    const fts = query.trim() ? this.#store.searchFts(query, ctx, { limit: maxItems * 4 }).map((x) => x.record) : [];
    const fallback = fts.length < maxItems ? this.#store.listAuthorizedRecords(ctx, { limit: maxItems * 4 }) : [];
    const seenIds = new Set<string>();
    const seenObs = new Set<string>();
    const byKind = new Map<MemoryKind, MemoryRecord[]>();
    for (const rec of [...fts, ...fallback]) {
      if (seenIds.has(rec.id)) continue;
      seenIds.add(rec.id);
      if (rec.kind === "observation") {
        const key = normalizeObsKey(rec);
        if (seenObs.has(key)) continue;
        seenObs.add(key);
      }
      const list = byKind.get(rec.kind) ?? [];
      list.push(rec);
      byKind.set(rec.kind, list);
    }
    const kindOrder: MemoryKind[] = ["decision", "fact", "procedure", "preference", "hypothesis", "observation", "evaluation"];
    const picked: MemoryRecord[] = [];
    let round = 0;
    while (picked.length < maxItems && round < maxItems) {
      let added = false;
      for (const kind of kindOrder) {
        const bucket = byKind.get(kind);
        if (bucket && bucket[round]) {
          picked.push(bucket[round]!);
          added = true;
          if (picked.length >= maxItems) break;
        }
      }
      if (!added) break;
      round += 1;
    }
    return picked;
  }

  formatBrief(records: readonly MemoryRecord[], maxChars = 1600): string {
    if (records.length === 0) return "";
    const lines = ["[Adaptive Memory Recall — verify critical facts against current code/tests]"];
    for (const rec of records) {
      lines.push(`- [${rec.kind}/${rec.epistemicStatus}] ${rec.id} (rev ${rec.revision}): ${rec.title} — ${makeSnippet(rec.body, 220)}`);
    }
    const text = lines.join("\n");
    return text.length <= maxChars ? text : `${text.slice(0, maxChars)}\n...[truncated]`;
  }
}

export class MemoryDisclosure {
  readonly #store: MemoryStore;
  readonly #recall: MemoryRecall;

  constructor(store: MemoryStore) {
    this.#store = store;
    this.#recall = new MemoryRecall(store);
  }

  render(mode: DisclosureMode, query: string, ctx: MemoryAccessContext): string {
    if (mode === "off") return "";
    if (mode === "counts") {
      const stats = this.#store.stats(ctx.projectId);
      return `[Memory available] records=${stats.recordCount}, observations=${stats.observationCount}, evaluations=${stats.evaluationCount}, journal=${stats.journalCount}. Use memory_search/memory_read when relevant.`;
    }
    if (mode === "entity_counts") {
      const records = this.#store.listAuthorizedRecords(ctx, { limit: 200 });
      const counts = new Map<string, number>();
      for (const rec of records) {
        for (const entity of rec.entities) counts.set(entity, (counts.get(entity) ?? 0) + 1);
      }
      const top = [...counts.entries()]
        .sort((a, b) => b[1] - a[1])
        .slice(0, 8)
        .map(([k, v]) => `${k}(${v})`);
      return top.length > 0
        ? `[Memory entities] ${top.join(", ")}. Use memory_search/memory_read to inspect.`
        : "";
    }
    const items = this.#recall.recall(query, ctx, 5);
    return this.#recall.formatBrief(items, 1200);
  }
}

/**
 * Opt-in outbound context rewriter (never mutates SQLite) that annotates or replaces
 * stale `memory_read` tool results and drops hard-deleted `memory_read` pairs.
 */
export class InplaceSupersessionTracker {
  readonly #mode: InplaceSupersessionMode;
  readonly #store: MemoryStore;
  readonly #readsByCallId = new Map<string, { recordId: string; revision: number }>();

  constructor(mode: InplaceSupersessionMode, store: MemoryStore) {
    this.#mode = mode;
    this.#store = store;
  }

  noteRead(callId: string, recordId: string, revision: number): void {
    if (this.#mode === "off") return;
    this.#readsByCallId.set(callId, { recordId, revision });
  }

  rewriteMessages(messages: unknown[], ctx: MemoryAccessContext): unknown[] {
    if (this.#mode === "off" || this.#readsByCallId.size === 0) return messages;
    const deletedCallIds = new Set<string>();
    const out: unknown[] = [];

    for (const msg of messages) {
      if (!msg || typeof msg !== "object") {
        out.push(msg);
        continue;
      }
      const m = msg as Record<string, unknown>;
      if (m.role === "toolResult" && typeof m.toolCallId === "string" && this.#readsByCallId.has(m.toolCallId)) {
        const tracked = this.#readsByCallId.get(m.toolCallId)!;
        const current = this.#store.getRaw(tracked.recordId);
        if (!current || !canReadRecord(current, ctx)) {
          deletedCallIds.add(m.toolCallId);
          continue;
        }
        if (current.revision !== tracked.revision || current.epistemicStatus === "superseded") {
          const clone = structuredClone(m);
          const note = current.supersededById
            ? `[SUPERSEDED by ${current.supersededById}]`
            : `[UPDATED to revision ${current.revision}]`;
          if (this.#mode === "replace_value") {
            clone.content = [
              {
                type: "text",
                text: `${note}\n${JSON.stringify({ id: current.id, revision: current.revision, title: current.title, body: current.body, epistemicStatus: current.epistemicStatus })}`,
              },
            ];
          } else {
            const existing = Array.isArray(clone.content) ? clone.content : [];
            clone.content = [{ type: "text", text: `${note} Call memory_read(${current.id}) for current value.` }, ...existing];
          }
          out.push(clone);
          continue;
        }
      }
      out.push(msg);
    }

    if (deletedCallIds.size === 0) return out;
    return out.map((msg) => {
      if (!msg || typeof msg !== "object") return msg;
      const m = msg as Record<string, unknown>;
      if (m.role !== "assistant" || !Array.isArray(m.content)) return msg;
      const filtered = m.content.filter((part) => {
        if (!part || typeof part !== "object") return true;
        const p = part as Record<string, unknown>;
        return !(p.type === "toolCall" && typeof p.id === "string" && deletedCallIds.has(p.id));
      });
      return filtered.length === m.content.length ? msg : { ...m, content: filtered };
    });
  }
}

export function buildMemoryFtsHelperCheck(query: string): string {
  return buildSafeFtsQuery(query, "OR");
}

export type { JournalEntry };
