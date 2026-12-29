import { createHash, randomUUID } from "node:crypto";
import { existsSync, lstatSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { redactSensitiveText, type MemoryStore } from "./memory-store.ts";
import { classifyInvocation } from "./workspace-guard.ts";
import { getGitRepoInfo } from "./worktree.ts";

export interface WorkspaceIdentity {
  revision: string;
  digest: string;
  digestComplete: boolean;
  fileCount: number;
  byteCount: number;
  scanMs: number;
}

const IGNORED_DIRS = new Set([
  ".git",
  ".adaptive-pi",
  "node_modules",
  "target",
  "__pycache__",
  ".pytest_cache",
  ".mypy_cache",
  ".ruff_cache",
  ".venv",
  "venv",
  "dist",
  ".pi-agent",
]);

const MAX_SCAN_FILES = 2000;
const MAX_SCAN_BYTES = 2 * 1024 * 1024;

export function computeWorkspaceIdentity(cwd: string): WorkspaceIdentity {
  const startedAt = Date.now();
  const root = resolve(cwd);
  const git = getGitRepoInfo(root);
  const revision = git?.revision ?? "no-git";
  const hasher = createHash("sha256");
  hasher.update(`rev:${revision}\n`);
  let fileCount = 0;
  let byteCount = 0;
  let digestComplete = true;

  const walk = (dir: string): void => {
    if (!digestComplete) return;
    let entries: string[];
    try {
      entries = readdirSync(dir).sort();
    } catch {
      digestComplete = false;
      return;
    }
    for (const name of entries) {
      if (IGNORED_DIRS.has(name)) continue;
      const full = join(dir, name);
      let stat;
      try {
        stat = lstatSync(full);
      } catch {
        digestComplete = false;
        return;
      }
      if (stat.isSymbolicLink()) continue;
      if (stat.isDirectory()) {
        walk(full);
        if (!digestComplete) return;
        continue;
      }
      if (!stat.isFile()) continue;
      if (fileCount >= MAX_SCAN_FILES) {
        digestComplete = false;
        return;
      }
      fileCount += 1;
      const rel = relative(root, full);
      if (byteCount + stat.size > MAX_SCAN_BYTES) {
        hasher.update(`meta:${rel}:${stat.size}:${stat.mtimeMs}\n`);
        digestComplete = false;
        return;
      }
      try {
        const buf = readFileSync(full);
        byteCount += buf.byteLength;
        hasher.update(`file:${rel}:${buf.byteLength}\n`);
        hasher.update(buf);
      } catch {
        digestComplete = false;
        return;
      }
    }
  };

  walk(root);
  return {
    revision,
    digest: hasher.digest("hex"),
    digestComplete,
    fileCount,
    byteCount,
    scanMs: Math.max(0, Date.now() - startedAt),
  };
}

export interface DeclaredProjectCheck {
  name: string;
  command: string;
  kind?: "public" | "smoke" | "private";
}

function readCheckFile(filePath: string): DeclaredProjectCheck[] {
  if (!existsSync(filePath)) return [];
  try {
    const stat = lstatSync(filePath);
    if (stat.isSymbolicLink() || !stat.isFile() || stat.size > 128 * 1024) return [];
    const parsed = JSON.parse(readFileSync(filePath, "utf8")) as unknown;
    const list = Array.isArray(parsed)
      ? parsed
      : parsed && typeof parsed === "object" && Array.isArray((parsed as { checks?: unknown }).checks)
        ? (parsed as { checks: unknown[] }).checks
        : [];
    const out: DeclaredProjectCheck[] = [];
    for (const item of list) {
      if (!item || typeof item !== "object") continue;
      const obj = item as Record<string, unknown>;
      if (typeof obj.command !== "string" || !obj.command.trim()) continue;
      const kind = obj.kind === "smoke" || obj.kind === "private" ? obj.kind : "public";
      out.push({
        name: typeof obj.name === "string" && obj.name.trim() ? obj.name.trim() : obj.command.trim().slice(0, 64),
        command: obj.command.trim(),
        kind,
      });
    }
    return out;
  } catch {
    return [];
  }
}

export function loadDeclaredProjectChecks(cwd: string, externalChecksPath?: string): DeclaredProjectCheck[] {
  const candidates = [
    ...(externalChecksPath ? [externalChecksPath] : []),
    join(resolve(cwd), ".adaptive-pi-checks.json"),
    join(resolve(cwd), "adaptive-pi-checks.json"),
  ];
  const out: DeclaredProjectCheck[] = [];
  const seen = new Set<string>();
  for (const path of candidates) {
    for (const check of readCheckFile(path)) {
      if (seen.has(check.command)) continue;
      seen.add(check.command);
      out.push(check);
    }
  }
  return out;
}

export function matchDeclaredProjectCheck(
  command: string,
  checks: readonly DeclaredProjectCheck[],
): DeclaredProjectCheck | undefined {
  const norm = command.trim().replace(/\s+/g, " ");
  return checks.find((check) => check.command.trim().replace(/\s+/g, " ") === norm);
}

export type VerificationSource = "declared_public_check" | "declared_smoke_check" | "declared_private_check" | "inferred_check" | "unknown";

export function classifyVerificationSource(
  command: string,
  declaredChecks: readonly DeclaredProjectCheck[],
): VerificationSource {
  const matched = matchDeclaredProjectCheck(command, declaredChecks);
  if (matched) {
    if (matched.kind === "smoke") return "declared_smoke_check";
    if (matched.kind === "private") return "declared_private_check";
    return "declared_public_check";
  }
  const classified = classifyInvocation(command);
  if (classified.classification === "verification") return "inferred_check";
  return "unknown";
}

export function sanitizeVerificationCommand(command: string, maxChars = 200): string {
  const clean = redactSensitiveText(command).replace(/\s+/g, " ").trim();
  return clean.length <= maxChars ? clean : `${clean.slice(0, maxChars)}...`;
}

export function extractExitCode(
  output: string,
  options?: { aborted?: boolean; timedOut?: boolean },
): number | null {
  if (options?.aborted || options?.timedOut) return null;
  const patterns = [
    /command exited with code (\d+)/gi,
    /exit(?:ed)?(?:\s+with)?\s+(?:code|status)[:=\s]+(\d+)/gi,
    /process exited with status (\d+)/gi,
  ];
  let last: number | null = null;
  for (const re of patterns) {
    for (const match of output.matchAll(re)) {
      const n = Number(match[1]);
      if (Number.isInteger(n)) last = n;
    }
  }
  return last;
}

export interface VerificationCounts {
  passed?: number;
  failed?: number;
  skipped?: number;
}

export function parseVerificationCounts(output: string): VerificationCounts {
  const counts: VerificationCounts = {};
  const nodePass = /#\s*pass\s+(\d+)/i.exec(output);
  const nodeFail = /#\s*fail\s+(\d+)/i.exec(output);
  const nodeSkip = /#\s*skipped\s+(\d+)/i.exec(output);
  if (nodePass || nodeFail) {
    if (nodePass) counts.passed = Number(nodePass[1]);
    if (nodeFail) counts.failed = Number(nodeFail[1]);
    if (nodeSkip) counts.skipped = Number(nodeSkip[1]);
    return counts;
  }
  const cargo = /test result:\s+\w+\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored/i.exec(output);
  if (cargo) {
    counts.passed = Number(cargo[1]);
    counts.failed = Number(cargo[2]);
    counts.skipped = Number(cargo[3]);
    return counts;
  }
  const pytestPass = /(\d+)\s+passed/i.exec(output);
  const pytestFail = /(\d+)\s+failed/i.exec(output);
  const pytestSkip = /(\d+)\s+skipped/i.exec(output);
  if (pytestPass || pytestFail) {
    if (pytestPass) counts.passed = Number(pytestPass[1]);
    if (pytestFail) counts.failed = Number(pytestFail[1]);
    if (pytestSkip) counts.skipped = Number(pytestSkip[1]);
  }
  return counts;
}

export type VerificationFailureBucket =
  | "assertion_failure"
  | "syntax_or_type_error"
  | "timeout_or_abort"
  | "environment_or_infra";

export function classifyVerificationFailure(output: string): VerificationFailureBucket {
  const lower = output.toLowerCase();
  if (lower.includes("timed out") || lower.includes("timeout") || lower.includes("aborted") || lower.includes("sigterm")) {
    return "timeout_or_abort";
  }
  if (
    lower.includes("syntaxerror") ||
    lower.includes("typeerror") ||
    lower.includes("referenceerror") ||
    lower.includes("error[e") ||
    lower.includes("error ts") ||
    lower.includes("cannot find module") ||
    lower.includes("compilation failed")
  ) {
    return "syntax_or_type_error";
  }
  if (
    lower.includes("enoent") ||
    lower.includes("eacces") ||
    lower.includes("command not found") ||
    lower.includes("no such file") ||
    lower.includes("econnrefused") ||
    lower.includes("offline")
  ) {
    return "environment_or_infra";
  }
  return "assertion_failure";
}

export type VerificationOutcome = "pass" | "fail" | "unknown";
export type VerificationValidity = "current" | "stale_after_edit" | "unverified_digest";

export interface VerificationRecord {
  id: string;
  taskId: string;
  command: string;
  source: VerificationSource;
  outcome: VerificationOutcome;
  exitCode: number | null;
  counts: VerificationCounts;
  failureBucket?: VerificationFailureBucket;
  workspaceDigest: string;
  digestComplete: boolean;
  timestamp: number;
}

export interface VerificationAssessment {
  validity: VerificationValidity;
  latest?: VerificationRecord;
  editsSinceLatest: number;
  hasCurrentPublicPass: boolean;
}

export class VerificationLedger {
  readonly #records: VerificationRecord[] = [];
  readonly #preDeliveryReviewed = new Map<string, string>();
  #currentDigest: string;
  #digestComplete: boolean;
  #editsSinceLatest = 0;

  constructor(initialDigest = "", digestComplete = true) {
    this.#currentDigest = initialDigest;
    this.#digestComplete = digestComplete;
  }

  noteEdit(): void {
    this.#editsSinceLatest += 1;
  }

  updateWorkspaceIdentity(identity: WorkspaceIdentity): void {
    if (this.#currentDigest && identity.digest !== this.#currentDigest) {
      this.#editsSinceLatest += 1;
    }
    this.#currentDigest = identity.digest;
    this.#digestComplete = identity.digestComplete;
  }

  record(input: {
    taskId: string;
    command: string;
    output: string;
    isError: boolean;
    declaredChecks?: readonly DeclaredProjectCheck[];
    aborted?: boolean;
    timedOut?: boolean;
    identity?: WorkspaceIdentity;
  }): VerificationRecord {
    const idn = input.identity;
    if (idn) {
      this.#currentDigest = idn.digest;
      this.#digestComplete = idn.digestComplete;
    }
    const exitCode = extractExitCode(input.output, { aborted: input.aborted, timedOut: input.timedOut });
    const outcome: VerificationOutcome =
      input.aborted || input.timedOut
        ? "unknown"
        : exitCode !== null
          ? exitCode === 0 && !input.isError
            ? "pass"
            : "fail"
          : input.isError
            ? "fail"
            : "pass";
    const rec: VerificationRecord = {
      id: `ver:${randomUUID()}`,
      taskId: input.taskId,
      command: sanitizeVerificationCommand(input.command),
      source: classifyVerificationSource(input.command, input.declaredChecks ?? []),
      outcome,
      exitCode,
      counts: parseVerificationCounts(input.output),
      ...(outcome === "fail" ? { failureBucket: classifyVerificationFailure(input.output) } : {}),
      workspaceDigest: this.#currentDigest,
      digestComplete: this.#digestComplete,
      timestamp: Date.now(),
    };
    this.#records.push(rec);
    this.#editsSinceLatest = 0;
    return structuredClone(rec);
  }

  listAll(): VerificationRecord[] {
    return this.#records.map((r) => structuredClone(r));
  }

  latest(): VerificationRecord | undefined {
    const last = this.#records[this.#records.length - 1];
    return last ? structuredClone(last) : undefined;
  }

  latestPassingPublicCheck(): VerificationRecord | undefined {
    for (let i = this.#records.length - 1; i >= 0; i -= 1) {
      const rec = this.#records[i]!;
      if (rec.outcome === "pass" && (rec.source === "declared_public_check" || rec.source === "inferred_check")) {
        return structuredClone(rec);
      }
    }
    return undefined;
  }

  hasCurrentPublicCheckPass(currentDigest = this.#currentDigest): boolean {
    const pass = this.latestPassingPublicCheck();
    if (!pass) return false;
    return pass.digestComplete && pass.workspaceDigest === currentDigest && this.#editsSinceLatest === 0;
  }

  markPreDeliveryReview(taskId: string, digest = this.#currentDigest): void {
    this.#preDeliveryReviewed.set(taskId, digest);
  }

  hasPreDeliveryReview(taskId: string, digest = this.#currentDigest): boolean {
    return this.#preDeliveryReviewed.get(taskId) === digest;
  }

  assess(currentDigest = this.#currentDigest): VerificationAssessment {
    const latest = this.latest();
    if (!latest) {
      return { validity: "unverified_digest", editsSinceLatest: this.#editsSinceLatest, hasCurrentPublicPass: false };
    }
    const stale = this.#editsSinceLatest > 0 || (Boolean(currentDigest) && latest.workspaceDigest !== currentDigest);
    const validity: VerificationValidity = !latest.digestComplete
      ? "unverified_digest"
      : stale
        ? "stale_after_edit"
        : "current";
    return {
      validity,
      latest,
      editsSinceLatest: this.#editsSinceLatest,
      hasCurrentPublicPass: this.hasCurrentPublicCheckPass(currentDigest),
    };
  }

  latestSummary(currentDigest = this.#currentDigest): {
    totalChecks: number;
    latestOutcome?: string;
    latestValidity?: string;
    latestCriterion?: string;
  } {
    const assessment = this.assess(currentDigest);
    return {
      totalChecks: this.#records.length,
      ...(assessment.latest ? { latestOutcome: assessment.latest.outcome, latestCriterion: assessment.latest.command } : {}),
      ...(assessment.latest ? { latestValidity: assessment.validity } : {}),
    };
  }

  formatFactualSummary(currentDigest = this.#currentDigest): string {
    const assessment = this.assess(currentDigest);
    if (!assessment.latest) return "No verification command has been observed in this session.";
    const rec = assessment.latest;
    const parts = [
      `Latest verification: \`${rec.command}\``,
      `outcome=${rec.outcome}`,
      `validity=${assessment.validity}`,
      `source=${rec.source}`,
    ];
    if (rec.exitCode !== null) parts.push(`exitCode=${rec.exitCode}`);
    if (rec.counts.passed !== undefined || rec.counts.failed !== undefined) {
      parts.push(`counts=${rec.counts.passed ?? 0}p/${rec.counts.failed ?? 0}f`);
    }
    if (rec.failureBucket) parts.push(`bucket=${rec.failureBucket}`);
    if (assessment.editsSinceLatest > 0) parts.push(`editsSince=${assessment.editsSinceLatest}`);
    return `[Verification status] ${parts.join(", ")}`;
  }
}

export type StateRef =
  | { kind: "memory"; id: string; revision?: number }
  | { kind: "check"; id: string; digest?: string };

export interface EvidenceAssessment {
  ref: StateRef;
  status: "valid" | "stale" | "missing" | "unverified";
  detail: string;
}

/** Host-only evidence checker validating memory revisions and check freshness. */
export function assessEvidence(
  refs: readonly StateRef[],
  ctx: {
    memoryStore?: MemoryStore;
    ledger?: VerificationLedger;
    currentDigest?: string;
  },
): EvidenceAssessment[] {
  return refs.map((ref) => {
    if (ref.kind === "memory") {
      if (!ctx.memoryStore) return { ref, status: "unverified", detail: "memory_store_unavailable" };
      const rec = ctx.memoryStore.getRaw(ref.id);
      if (!rec) return { ref, status: "missing", detail: "memory_record_deleted_or_missing" };
      if (ref.revision !== undefined && rec.revision !== ref.revision) {
        return { ref, status: "stale", detail: `expected_rev_${ref.revision}_actual_${rec.revision}` };
      }
      if (rec.epistemicStatus === "superseded") {
        return { ref, status: "stale", detail: `superseded_by_${rec.supersededById ?? "unknown"}` };
      }
      return { ref, status: "valid", detail: `rev_${rec.revision}` };
    }
    if (!ctx.ledger) return { ref, status: "unverified", detail: "verification_ledger_unavailable" };
    const found = ctx.ledger.listAll().find((r) => r.id === ref.id);
    if (!found) return { ref, status: "missing", detail: "verification_record_missing" };
    if (!found.digestComplete) return { ref, status: "unverified", detail: "incomplete_workspace_digest" };
    const targetDigest = ref.digest ?? ctx.currentDigest ?? found.workspaceDigest;
    if (found.workspaceDigest !== targetDigest) {
      return { ref, status: "stale", detail: "workspace_digest_changed" };
    }
    return { ref, status: found.outcome === "pass" ? "valid" : "stale", detail: `outcome_${found.outcome}` };
  });
}

export function workspaceDigestForCheck(cwd: string): string {
  try {
    if (!existsSync(cwd) || !statSync(cwd).isDirectory()) return "";
    return computeWorkspaceIdentity(cwd).digest;
  } catch {
    return "";
  }
}
