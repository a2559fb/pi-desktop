import { createHash, randomUUID } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { agentDir } from "../config.ts";
import { getGitRepoInfo } from "./worktree.ts";

export interface ResolvedAdaptivePaths {
  cwd: string;
  projectRoot: string;
  storageKey: string;
  projectId: string;
  runId: string;
  baseDir: string;
  projectData: string;
  runDir: string;
  tracePath: string;
  memoryDbPath: string;
  artifactsDir: string;
  worktreesRoot: string;
  historyIndexPath: string;
  externalChecksPath: string;
  safe: boolean;
  persistRuntime: boolean;
  disableIsolated: boolean;
  conflicts: string[];
  warnings: string[];
}

function sha(value: string, length: number): string {
  return createHash("sha256").update(value).digest("hex").slice(0, length);
}

function canonical(path: string): string {
  try {
    return realpathSync(path);
  } catch {
    return resolve(path);
  }
}

function within(parent: string, child: string): boolean {
  const rel = relative(parent, child);
  return rel === "" || (!rel.startsWith("..") && !rel.startsWith(sep) && !isAbsolute(rel));
}

function inspectExisting(path: string, conflicts: string[], warnings: string[], label: string): boolean {
  try {
    const stat = lstatSync(path);
    if (stat.isSymbolicLink()) {
      conflicts.push(`symlink:${label}`);
      return false;
    }
    if (!stat.isDirectory()) {
      conflicts.push(`not_directory:${label}`);
      return false;
    }
    if ((stat.mode & 0o022) !== 0) {
      warnings.push(`permissions_loose:${label}`);
    }
    return true;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return true;
    conflicts.push(`unreadable:${label}`);
    return false;
  }
}

function ensurePrivateDirectory(path: string, baseDir: string): { ok: boolean; reason?: string } {
  try {
    const abs = resolve(path);
    let probe = abs;
    while (!existsSync(probe) && probe !== dirname(probe)) probe = dirname(probe);
    if (existsSync(probe) && within(baseDir, probe)) {
      const stat = lstatSync(probe);
      if (stat.isSymbolicLink() || !stat.isDirectory()) return { ok: false, reason: "unsafe_parent" };
    }
    if (!existsSync(abs)) mkdirSync(abs, { recursive: true, mode: 0o700 });
    const stat = lstatSync(abs);
    if (stat.isSymbolicLink() || !stat.isDirectory()) return { ok: false, reason: "unsafe_directory" };
    return { ok: true };
  } catch (error) {
    return { ok: false, reason: error instanceof Error ? error.name : "unknown" };
  }
}

/**
 * Resolves all adaptive runtime paths strictly outside the user's business repo,
 * anchored under `<agentDir>/pi-adaptive/projects/<storageKey>`.
 * If any path is inside the workspace, symlinked, or unwritable, fails safe to
 * in-memory SQLite, disabled artifacts/traces, and disabled isolated worktrees.
 */
export function resolveAdaptivePaths(options: {
  cwd: string;
  baseDir?: string;
  runId?: string;
  createDirs?: boolean;
}): ResolvedAdaptivePaths {
  const cwd = resolve(options.cwd);
  const git = getGitRepoInfo(cwd);
  const projectRoot = canonical(git?.repoRoot ?? cwd);
  const storageKey = `project-${sha(projectRoot, 16)}`;
  const projectId = `${basename(projectRoot) || "workspace"}-${sha(projectRoot, 12)}`;
  const runId = options.runId?.trim() || `run:${randomUUID()}`;
  const safeRunDirName = runId.replace(/[^a-zA-Z0-9._-]/g, "_");
  const baseDir = resolve(options.baseDir ?? join(agentDir(), "pi-adaptive"));
  const projectData = join(baseDir, "projects", storageKey);
  const runDir = join(projectData, "runs", safeRunDirName);
  const tracePath = join(runDir, "trace.jsonl");
  const memoryDbPath = join(projectData, "memory.sqlite");
  const artifactsDir = join(projectData, "artifacts");
  const worktreesRoot = join(projectData, "worktrees");
  const historyIndexPath = join(projectData, "history-index.sqlite");
  const externalChecksPath = join(projectData, "checks.json");

  const conflicts: string[] = [];
  const warnings: string[] = [];

  const checkEntries: Array<[string, string, boolean]> = [
    ["baseDir", baseDir, true],
    ["projectData", projectData, true],
    ["runDir", runDir, true],
    ["artifactsDir", artifactsDir, true],
    ["worktreesRoot", worktreesRoot, true],
    ["tracePath", tracePath, false],
    ["memoryDbPath", memoryDbPath, false],
    ["historyIndexPath", historyIndexPath, false],
    ["externalChecksPath", externalChecksPath, false],
  ];

  for (const [label, target, isDir] of checkEntries) {
    const abs = resolve(target);
    if (within(projectRoot, abs) || within(abs, projectRoot)) {
      conflicts.push(`runtime_path_inside_workspace:${label}`);
      continue;
    }
    // Check canonicalized parent chain so a symlinked directory pointing inside the repo cannot bypass.
    if (isDir) {
      let existing = abs;
      while (!existsSync(existing) && existing !== dirname(existing)) existing = dirname(existing);
      if (existsSync(existing)) {
        const realTarget = resolve(canonical(existing), relative(existing, abs));
        if (within(projectRoot, realTarget) || within(realTarget, projectRoot)) {
          conflicts.push(`runtime_path_inside_workspace:${label}`);
          continue;
        }
        if (within(baseDir, existing)) {
          if (existing === abs) {
            inspectExisting(abs, conflicts, warnings, label);
          } else {
            inspectExisting(existing, conflicts, warnings, `${label}_parent`);
          }
        }
      }
    } else {
      try {
        if (existsSync(abs) && lstatSync(abs).isSymbolicLink()) {
          conflicts.push(`symlink:${label}`);
          continue;
        }
      } catch {
        conflicts.push(`unreadable:${label}`);
        continue;
      }
      let parent = dirname(abs);
      while (!existsSync(parent) && parent !== dirname(parent)) parent = dirname(parent);
      if (existsSync(parent)) {
        const realTarget = resolve(canonical(parent), relative(parent, abs));
        if (within(projectRoot, realTarget) || within(realTarget, projectRoot)) {
          conflicts.push(`runtime_path_inside_workspace:${label}`);
          continue;
        }
        if (within(baseDir, parent)) {
          inspectExisting(parent, conflicts, warnings, `${label}_parent`);
        }
      }
    }
  }

  let safe = conflicts.length === 0;
  if (safe && options.createDirs !== false) {
    for (const [label, dir] of [
      ["baseDir", baseDir],
      ["projectData", projectData],
      ["runDir", runDir],
      ["artifactsDir", artifactsDir],
      ["worktreesRoot", worktreesRoot],
    ] as const) {
      const created = ensurePrivateDirectory(dir, baseDir);
      if (!created.ok) {
        conflicts.push(`dir_unavailable:${label}:${created.reason ?? "unknown"}`);
        safe = false;
        break;
      }
    }
  }

  return {
    cwd,
    projectRoot,
    storageKey,
    projectId,
    runId,
    baseDir,
    projectData,
    runDir,
    tracePath: safe ? tracePath : "",
    memoryDbPath: safe ? memoryDbPath : ":memory:",
    artifactsDir: safe ? artifactsDir : "",
    worktreesRoot: safe ? worktreesRoot : "",
    historyIndexPath: safe ? historyIndexPath : "",
    externalChecksPath: safe ? externalChecksPath : "",
    safe,
    persistRuntime: safe,
    disableIsolated: !safe,
    conflicts,
    warnings,
  };
}
