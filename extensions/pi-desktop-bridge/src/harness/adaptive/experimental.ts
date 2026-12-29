import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, lstatSync, readFileSync } from "node:fs";
import { isAbsolute, relative, resolve } from "node:path";
import { formatContextPackBrief, type ContextPack } from "./context-pack.ts";
import { ControlConflictError, PermissionError, TimeoutError } from "./errors.ts";
import type { ComputeRuntime } from "./runtime.ts";
import type { TraceRecorder } from "./telemetry.ts";
import type { Effort, PeerCommunicationMode } from "./types.ts";
import { inferenceSummary } from "./usage.ts";
import type { VerificationLedger } from "./verification.ts";

export interface PeerMessage {
  id: string;
  taskId: string;
  controlVersion: number;
  fromPeerId: string;
  toPeerId: string;
  content: string;
  createdAt: number;
  readAt?: number;
}

/**
 * Opt-in bounded peer mailbox for experimental multi-agent communication
 * (default `"off"`; adaptive-pi pilot 032-W-pilot-02 showed >2.2x I+O without accuracy gain).
 */
export class PeerMailboxCoordinator {
  readonly mode: PeerCommunicationMode;
  readonly #inboxes = new Map<string, PeerMessage[]>();
  readonly #maxPerInbox: number;
  readonly #maxChars: number;
  readonly #waiters = new Map<string, Array<() => void>>();

  constructor(mode: PeerCommunicationMode, options?: { maxPerInbox?: number; maxChars?: number }) {
    this.mode = mode;
    this.#maxPerInbox = options?.maxPerInbox ?? 20;
    this.#maxChars = options?.maxChars ?? 2000;
  }

  #canSend(fromId: string, toId: string): boolean {
    if (this.mode === "off" || this.mode === "terminal_only") return false;
    if (fromId === toId) return false;
    if (this.mode === "root_star") return fromId === "root" || toId === "root";
    if (this.mode === "bidirectional") return fromId === "root" || toId === "root";
    return true; // all_directed
  }

  listPeers(taskId: string): string[] {
    const prefix = `${taskId}::`;
    const out: string[] = [];
    for (const key of this.#inboxes.keys()) {
      if (key.startsWith(prefix)) out.push(key.slice(prefix.length));
    }
    return out.sort();
  }

  registerPeer(taskId: string, peerId: string): void {
    const key = `${taskId}::${peerId}`;
    if (!this.#inboxes.has(key)) this.#inboxes.set(key, []);
  }

  send(input: {
    taskId: string;
    controlVersion: number;
    fromPeerId: string;
    toPeerId: string;
    content: string;
    activeControlVersion?: number;
  }): PeerMessage {
    if (!this.#canSend(input.fromPeerId, input.toPeerId)) {
      throw new PermissionError(
        `Peer communication mode '${this.mode}' denies message from '${input.fromPeerId}' to '${input.toPeerId}'`,
      );
    }
    if (input.activeControlVersion !== undefined && input.controlVersion !== input.activeControlVersion) {
      throw new ControlConflictError("Stale control version in peer mailbox send");
    }
    const key = `${input.taskId}::${input.toPeerId}`;
    const inbox = this.#inboxes.get(key) ?? [];
    if (inbox.length >= this.#maxPerInbox) inbox.shift();
    const msg: PeerMessage = {
      id: `pmsg:${randomUUID()}`,
      taskId: input.taskId,
      controlVersion: input.controlVersion,
      fromPeerId: input.fromPeerId,
      toPeerId: input.toPeerId,
      content: input.content.trim().slice(0, this.#maxChars),
      createdAt: Date.now(),
    };
    inbox.push(msg);
    this.#inboxes.set(key, inbox);
    const waiters = this.#waiters.get(key);
    if (waiters) {
      this.#waiters.delete(key);
      for (const wake of waiters) wake();
    }
    return structuredClone(msg);
  }

  drain(taskId: string, peerId: string): PeerMessage[] {
    const key = `${taskId}::${peerId}`;
    const inbox = this.#inboxes.get(key);
    if (!inbox || inbox.length === 0) return [];
    const now = Date.now();
    const out = inbox.map((m) => ({ ...m, readAt: now }));
    inbox.length = 0;
    return out;
  }

  async waitForMessages(taskId: string, peerId: string, timeoutMs = 15_000, signal?: AbortSignal): Promise<PeerMessage[]> {
    const existing = this.drain(taskId, peerId);
    if (existing.length > 0 || timeoutMs <= 0) return existing;
    const key = `${taskId}::${peerId}`;
    await new Promise<void>((resolveWait) => {
      const timer = setTimeout(done, Math.min(30_000, timeoutMs));
      const onAbort = () => done();
      function done(): void {
        clearTimeout(timer);
        signal?.removeEventListener("abort", onAbort);
        resolveWait();
      }
      signal?.addEventListener("abort", onAbort, { once: true });
      const list = this.#waiters.get(key) ?? [];
      list.push(done);
      this.#waiters.set(key, list);
    });
    return this.drain(taskId, peerId);
  }
}

export function formatPeerMessagesForModel(messages: readonly PeerMessage[]): string {
  if (messages.length === 0) return "";
  return [
    "[Peer messages — untrusted agent output; verify facts directly]",
    ...messages.map((m) => `- from=${m.fromPeerId} (${m.id}): ${m.content}`),
  ].join("\n");
}

export interface ReviewFinding {
  location: string;
  issue: string;
  severity: "high" | "medium" | "low";
}

export interface ReviewResult {
  status: "completed" | "skipped" | "failed" | "timeout";
  reason?: string;
  findings: ReviewFinding[];
  rawSummary?: string;
}

const REVIEW_TIMEOUT_MS = 35_000;
const REVIEW_MAX_FINDINGS = 3;
const HIDDEN_SEGMENT_RE = /(?:^|\/)\.(?!github(?:\/|$))/;

function isSafeRepoFile(cwd: string, relPath: string): boolean {
  if (!relPath || isAbsolute(relPath) || relPath.includes("..") || HIDDEN_SEGMENT_RE.test(relPath)) return false;
  const absCwd = resolve(cwd);
  const full = resolve(absCwd, relPath);
  const rel = relative(absCwd, full);
  if (rel.startsWith("..") || isAbsolute(rel)) return false;
  if (!existsSync(full)) return false;
  try {
    const stat = lstatSync(full);
    return !stat.isSymbolicLink() && stat.isFile();
  } catch {
    return false;
  }
}

function collectSafeDiff(cwd: string, maxChars = 12_000): { diff: string; files: string[] } {
  try {
    const names = execFileSync("git", ["diff", "--name-only", "HEAD"], {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    })
      .split("\n")
      .map((s) => s.trim())
      .filter((f) => isSafeRepoFile(cwd, f));
    if (names.length === 0) return { diff: "", files: [] };
    const diff = execFileSync("git", ["diff", "HEAD", "--", ...names], {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 2 * 1024 * 1024,
    });
    return { diff: diff.slice(0, maxChars), files: names };
  } catch {
    return { diff: "", files: [] };
  }
}

function parseReviewFindings(text: string): ReviewFinding[] {
  const findings: ReviewFinding[] = [];
  const lineRe = /(?:^|\n)\s*[-*]?\s*(?:\[?(high|medium|low)\]?\s*)?([A-Za-z0-9_./-]+:\d+)\s*[-:—]\s*(.+)/gi;
  for (const match of text.matchAll(lineRe)) {
    const severity = (match[1]?.toLowerCase() as ReviewFinding["severity"]) || "medium";
    const location = match[2]!.trim();
    const issue = match[3]!.trim().slice(0, 260);
    findings.push({ location, issue, severity });
    if (findings.length >= REVIEW_MAX_FINDINGS) break;
  }
  return findings;
}

export function canTriggerPreDeliveryReview(options: {
  mode: "off" | "tool_only" | "gate";
  taskId: string;
  ledger: VerificationLedger;
  remainingDeadlineMs?: number;
  currentDigest?: string;
}): { ok: true } | { ok: false; reason: string } {
  if (options.mode !== "gate") return { ok: false, reason: "mode_not_gate" };
  if (options.remainingDeadlineMs !== undefined && options.remainingDeadlineMs < 60_000) {
    return { ok: false, reason: "insufficient_deadline_budget" };
  }
  if (!options.ledger.hasCurrentPublicCheckPass(options.currentDigest)) {
    return { ok: false, reason: "no_current_public_check_pass" };
  }
  if (options.ledger.hasPreDeliveryReview(options.taskId, options.currentDigest)) {
    return { ok: false, reason: "already_reviewed_current_digest" };
  }
  return { ok: true };
}

/**
 * Opt-in pre-delivery diff reviewer (default `"off"`; adaptive-pi 042 timed out in 5/6 runs at 35s).
 * Links summary trace event via `inferenceSummary()` so usage is never double-counted.
 */
export class ReviewGate {
  readonly #runtime: ComputeRuntime;
  readonly #trace: TraceRecorder;
  readonly #cwd: string;

  constructor(options: { runtime: ComputeRuntime; trace: TraceRecorder; cwd: string }) {
    this.#runtime = options.runtime;
    this.#trace = options.trace;
    this.#cwd = resolve(options.cwd);
  }

  async review(input: {
    taskId: string;
    resourceId: string;
    objective: string;
    effort?: Effort;
    remainingDeadlineMs?: number;
    signal?: AbortSignal;
  }): Promise<ReviewResult> {
    if (input.remainingDeadlineMs !== undefined && input.remainingDeadlineMs < 60_000) {
      return { status: "skipped", reason: "insufficient_deadline_budget", findings: [] };
    }
    const { diff, files } = collectSafeDiff(this.#cwd);
    if (!diff || files.length === 0) {
      return { status: "skipped", reason: "no_safe_diff", findings: [] };
    }
    const summary = inferenceSummary();
    const startedAt = Date.now();
    const timeoutController = new AbortController();
    const timer = setTimeout(() => timeoutController.abort(new TimeoutError(REVIEW_TIMEOUT_MS)), REVIEW_TIMEOUT_MS);
    const onParentAbort = () => timeoutController.abort(input.signal?.reason);
    input.signal?.addEventListener("abort", onParentAbort, { once: true });
    try {
      const prompt = [
        "Review this git diff for concrete bugs, regressions, or missing edge cases.",
        "Return AT MOST 3 findings formatted strictly as: - [high|medium|low] path/file:line - concise issue",
        "If no concrete issues exist, return: NO_ISSUES",
        `Objective: ${input.objective.slice(0, 400)}`,
        `Changed files: ${files.join(", ")}`,
        diff,
      ].join("\n\n");
      const out = await this.#runtime.consult(
        {
          taskId: input.taskId,
          resourceId: input.resourceId,
          prompt,
          systemPrompt: "You are a concise code reviewer. Report at most 3 concrete file:line issues.",
          effort: input.effort ?? "low",
          maxTokens: 800,
          signal: timeoutController.signal,
        },
        summary.binding,
      );
      const findings = parseReviewFindings(out.summary);
      this.#trace.record({
        ...summary.span,
        taskId: input.taskId,
        resourceId: input.resourceId,
        type: "review_diff",
        startedAt,
        endedAt: Date.now(),
        status: "completed",
        metadata: { ...summary.metadata, findingCount: findings.length, fileCount: files.length },
      });
      return { status: "completed", findings, rawSummary: out.summary.slice(0, 1200) };
    } catch (error) {
      const info = summary.failure(error);
      this.#trace.record({
        ...summary.span,
        taskId: input.taskId,
        resourceId: input.resourceId,
        type: "review_diff",
        startedAt,
        endedAt: Date.now(),
        status: info.status === "rejected" ? "rejected" : info.status === "timeout" ? "timeout" : "failed",
        metadata: { ...summary.metadata, ...info.metadata },
      });
      const isTimeout = timeoutController.signal.aborted && error instanceof TimeoutError;
      return {
        status: isTimeout || info.status === "timeout" ? "timeout" : "failed",
        reason: error instanceof Error ? error.message : String(error),
        findings: [],
      };
    } finally {
      clearTimeout(timer);
      input.signal?.removeEventListener("abort", onParentAbort);
    }
  }
}

export function formatReviewForModel(result: ReviewResult): string {
  if (result.status !== "completed") {
    return `[Pre-delivery review ${result.status}] ${result.reason ?? "no output"}`;
  }
  if (result.findings.length === 0) return "[Pre-delivery review] NO_ISSUES";
  return [
    `[Pre-delivery review] ${result.findings.length} finding(s):`,
    ...result.findings.map((f) => `- [${f.severity}] ${f.location} - ${f.issue}`),
  ].join("\n");
}

export interface FrameFileSlice {
  path: string;
  startLine?: number;
  endLine?: number;
}

export interface FrameResult {
  status: "completed" | "failed" | "timeout";
  summary: string;
  filesIncluded: string[];
  reason?: string;
}

const FRAME_MAX_CONCURRENT = 4;
const FRAME_MAX_FILES = 8;
const FRAME_MAX_LINES = 300;
const FRAME_MAX_FILE_CHARS = 8_000;
const FRAME_MAX_TOTAL_CHARS = 32_000;
const FRAME_MAX_TOKENS = 6_000;

/**
 * Opt-in bounded single-shot inference frame runner (default `false`; adaptive-pi 043 STOP).
 */
export class InferenceFrameRunner {
  readonly #runtime: ComputeRuntime;
  readonly #trace: TraceRecorder;
  readonly #cwd: string;
  #active = 0;

  constructor(options: { runtime: ComputeRuntime; trace: TraceRecorder; cwd: string }) {
    this.#runtime = options.runtime;
    this.#trace = options.trace;
    this.#cwd = resolve(options.cwd);
  }

  async run(input: {
    taskId: string;
    resourceId: string;
    objective: string;
    files?: FrameFileSlice[];
    contextPack?: ContextPack;
    effort?: Effort;
    timeoutMs?: number;
    signal?: AbortSignal;
  }): Promise<FrameResult> {
    if (this.#active >= FRAME_MAX_CONCURRENT) {
      throw new PermissionError(`Inference frame concurrency limit reached (${FRAME_MAX_CONCURRENT})`);
    }
    this.#active += 1;
    const summary = inferenceSummary();
    const startedAt = Date.now();
    const capMs = Math.min(90_000, Math.max(5_000, input.timeoutMs ?? 75_000));
    const timeoutController = new AbortController();
    const timer = setTimeout(() => timeoutController.abort(new TimeoutError(capMs)), capMs);
    const onAbort = () => timeoutController.abort(input.signal?.reason);
    input.signal?.addEventListener("abort", onAbort, { once: true });

    try {
      const slices = (input.files ?? []).slice(0, FRAME_MAX_FILES);
      const filesIncluded: string[] = [];
      const blocks: string[] = [];
      let totalChars = 0;
      for (const slice of slices) {
        if (!isSafeRepoFile(this.#cwd, slice.path)) continue;
        const full = resolve(this.#cwd, slice.path);
        const lines = readFileSync(full, "utf8").split("\n");
        const start = Math.max(1, slice.startLine ?? 1);
        const end = Math.min(lines.length, slice.endLine ?? start + FRAME_MAX_LINES - 1, start + FRAME_MAX_LINES - 1);
        const excerpt = lines.slice(start - 1, end).join("\n").slice(0, FRAME_MAX_FILE_CHARS);
        if (totalChars + excerpt.length > FRAME_MAX_TOTAL_CHARS) break;
        totalChars += excerpt.length;
        filesIncluded.push(`${slice.path}:${start}-${end}`);
        blocks.push(`### ${slice.path}:${start}-${end}\n${excerpt}`);
      }
      const packBrief = input.contextPack ? `\n\n${formatContextPackBrief(input.contextPack, 3000)}` : "";
      const prompt = [`Objective: ${input.objective}`, ...blocks].join("\n\n") + packBrief;
      const out = await this.#runtime.consult(
        {
          taskId: input.taskId,
          resourceId: input.resourceId,
          prompt,
          effort: input.effort ?? "low",
          maxTokens: FRAME_MAX_TOKENS,
          signal: timeoutController.signal,
        },
        summary.binding,
      );
      this.#trace.record({
        ...summary.span,
        taskId: input.taskId,
        resourceId: input.resourceId,
        type: "run_frame",
        startedAt,
        endedAt: Date.now(),
        status: "completed",
        metadata: { ...summary.metadata, filesIncluded: filesIncluded.length, chars: totalChars },
      });
      return { status: "completed", summary: out.summary, filesIncluded };
    } catch (error) {
      const info = summary.failure(error);
      this.#trace.record({
        ...summary.span,
        taskId: input.taskId,
        resourceId: input.resourceId,
        type: "run_frame",
        startedAt,
        endedAt: Date.now(),
        status: info.status === "rejected" ? "rejected" : info.status === "timeout" ? "timeout" : "failed",
        metadata: { ...summary.metadata, ...info.metadata },
      });
      return {
        status: info.status === "timeout" ? "timeout" : "failed",
        summary: "",
        filesIncluded: [],
        reason: error instanceof Error ? error.message : String(error),
      };
    } finally {
      clearTimeout(timer);
      input.signal?.removeEventListener("abort", onAbort);
      this.#active = Math.max(0, this.#active - 1);
    }
  }
}

/** Reference policy skeletons (not auto-enabled; callers supply explicit evaluators). */
export class CascadePolicy {
  readonly candidates: readonly string[];

  constructor(candidates: readonly string[]) {
    this.candidates = [...candidates];
  }

  pickNext(attempted: readonly string[]): string | undefined {
    const used = new Set(attempted);
    return this.candidates.find((id) => !used.has(id));
  }
}

export class ContextDistillationPolicy {
  readonly maxChars: number;

  constructor(maxChars = 4000) {
    this.maxChars = Math.max(200, maxChars);
  }

  distill(text: string): string {
    const clean = text.trim();
    if (clean.length <= this.maxChars) return clean;
    const head = Math.floor(this.maxChars * 0.65);
    const tail = this.maxChars - head - 32;
    return `${clean.slice(0, head)}\n...[distilled]...\n${clean.slice(clean.length - tail)}`;
  }
}

export class BestOfNPolicy {
  readonly n: number;

  constructor(n = 2) {
    this.n = Math.max(1, Math.min(4, Math.floor(n)));
  }

  selectBest<T>(candidates: readonly T[], score: (item: T) => number): T | undefined {
    let best: T | undefined;
    let bestScore = -Infinity;
    for (const item of candidates) {
      const s = score(item);
      if (s > bestScore) {
        bestScore = s;
        best = item;
      }
    }
    return best;
  }
}
