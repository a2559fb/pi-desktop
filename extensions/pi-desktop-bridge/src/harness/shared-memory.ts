import { join } from "node:path";
import { agentDir } from "./config.ts";
import { ProjectHistoryIndex, type HistorySearchResult } from "./adaptive/history-index.ts";
import { MemoryStore, type MemoryAccessContext } from "./adaptive/memory-store.ts";
import { resolveAdaptivePaths, type ResolvedAdaptivePaths } from "./adaptive/paths.ts";
import { ProjectHistoryStore } from "./project-history.ts";

/**
 * Shared external SQLite FTS5 memory & project history retrieval layer used by
 * both fixed-role (`roles` / `off`) branch memory and `adaptive` mode.
 */
export class SharedProjectMemory {
  readonly paths: ResolvedAdaptivePaths;
  readonly #store?: MemoryStore;
  readonly #fileHistory?: ProjectHistoryStore;
  readonly #history?: ProjectHistoryIndex;
  #indexBuilt = false;
  #indexToken = "";
  #disposed = false;

  constructor(options: { cwd: string; baseDir?: string; sessionsDir?: string }) {
    this.paths = resolveAdaptivePaths({
      cwd: options.cwd,
      ...(options.baseDir ? { baseDir: options.baseDir } : {}),
    });
    try {
      this.#store = new MemoryStore(this.paths.memoryDbPath);
      try {
        this.#fileHistory = new ProjectHistoryStore({ cwd: this.paths.cwd, paths: this.paths });
      } catch {
        this.#store.close();
        this.#store = undefined;
      }
      if (this.paths.historyIndexPath) {
        this.#history = new ProjectHistoryIndex({
          indexPath: this.paths.historyIndexPath,
          cwd: this.paths.cwd,
          projectId: this.paths.projectId,
          memoryStore: this.#store,
          ...(this.#fileHistory ? { fileHistory: this.#fileHistory } : {}),
          sessionsDir: options.sessionsDir ?? join(agentDir(), "sessions"),
        });
      }
    } catch {
      // Degrade cleanly if SQLite is unavailable.
    }
  }

  #ctx(sessionId?: string): MemoryAccessContext {
    return {
      projectId: this.paths.projectId,
      actor: "branch-memory",
      actorRole: "root",
      ...(sessionId ? { sessionId } : {}),
    };
  }

  mirrorBranchNote(input: {
    entryId: string;
    text: string;
    source?: string;
    sessionId?: string;
  }): void {
    if (this.#disposed || !this.#store || !input.text.trim()) return;
    try {
      const title = input.text.trim().split("\n")[0].slice(0, 80);
      this.#store.write(
        {
          projectId: this.paths.projectId,
          kind: "decision",
          title,
          body: input.text.trim(),
          sourceRefs: [{ kind: "branch", id: input.entryId }],
          ...(input.source ? { entities: [input.source] } : {}),
        },
        this.#ctx(input.sessionId),
      );
      this.#indexBuilt = false;
      this.#indexToken = "";
    } catch {
      // Mirroring is best-effort; never fail a native branch note write.
    }
  }

  #refreshIndex(): void {
    if (this.#disposed || !this.#history) return;
    const token = `${this.#store?.indexRevision ?? 0}|${this.#fileHistory?.revision() ?? ""}`;
    if (this.#indexBuilt && token === this.#indexToken) return;
    this.#history.rebuild();
    this.#indexBuilt = true;
    this.#indexToken = token;
  }

  searchProject(query: string, limit = 8): HistorySearchResult {
    if (this.#disposed || !this.#history) {
      return { status: "unavailable", rerank: "none", hits: [] };
    }
    try {
      this.#refreshIndex();
      return this.#history.search(query, this.#ctx(), { limit });
    } catch {
      return { status: "unavailable", rerank: "none", hits: [] };
    }
  }

  readProjectSegment(segmentId: string, neighborRadius = 1): string {
    if (this.#disposed || !this.#history) {
      throw new Error("Project history index is unavailable");
    }
    this.#refreshIndex();
    const res = this.#history.readSegment(segmentId, this.#ctx(), neighborRadius);
    if (res.status !== "ok" || !res.segment) {
      throw new Error(`Project segment not found: ${segmentId}`);
    }
    const parts = [
      `[project:${res.segment.source} project:${res.segment.segmentId}] ${res.segment.title}\n${res.segment.text}`,
    ];
    for (const n of res.neighbors) {
      parts.push(`[neighbor:${n.seq} project:${n.segmentId}] ${n.text}`);
    }
    return parts.join("\n\n---\n\n");
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#history?.close();
    this.#fileHistory?.close();
    this.#store?.close();
  }
}
