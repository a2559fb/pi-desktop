import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, realpathSync, unlinkSync } from "node:fs";
import { isAbsolute, join, resolve } from "node:path";
import {
  CONFIG_DIR_NAME,
  getAgentDir,
  SessionManager,
  type ExtensionCommandContext,
} from "@earendil-works/pi-coding-agent";
import { sessionTimes } from "./session-times.ts";
import { detectGitBranch, parseGitHeadContent } from "./git.ts";

export { detectGitBranch, parseGitHeadContent };

export interface BridgeSessionSummary {
  id: string;
  path: string;
  cwd: string;
  name?: string;
  parentSessionPath?: string;
  created: string;
  modified: string;
  modifiedMs: number;
  lastPromptMs: number;
  lastResponseMs: number;
  messageCount: number;
  firstMessage: string;
  gitBranch?: string;
}

function readConfiguredSessionDir(cwd?: string): string | undefined {
  if (process.env.PI_CODING_AGENT_SESSION_DIR) {
    return resolve(process.env.PI_CODING_AGENT_SESSION_DIR);
  }
  if (cwd) {
    const projectSettings = join(cwd, CONFIG_DIR_NAME, "settings.json");
    if (existsSync(projectSettings)) {
      try {
        const parsed = JSON.parse(readFileSync(projectSettings, "utf8")) as {
          sessionDir?: string;
        };
        if (typeof parsed.sessionDir === "string" && parsed.sessionDir.trim()) {
          return isAbsolute(parsed.sessionDir)
            ? parsed.sessionDir
            : resolve(cwd, parsed.sessionDir);
        }
      } catch {
        // Ignore malformed settings
      }
    }
  }
  const globalSettings = join(getAgentDir(), "settings.json");
  if (existsSync(globalSettings)) {
    try {
      const parsed = JSON.parse(readFileSync(globalSettings, "utf8")) as {
        sessionDir?: string;
      };
      if (typeof parsed.sessionDir === "string" && parsed.sessionDir.trim()) {
        return isAbsolute(parsed.sessionDir)
          ? parsed.sessionDir
          : resolve(getAgentDir(), parsed.sessionDir);
      }
    } catch {
      // Ignore malformed settings
    }
  }
  return undefined;
}

export function getAllowedSessionRoots(extraSessionDir?: string): string[] {
  const roots = new Set<string>();
  const defaultSessions = join(getAgentDir(), "sessions");
  roots.add(resolve(defaultSessions));
  const configured = readConfiguredSessionDir();
  if (configured) roots.add(resolve(configured));
  if (extraSessionDir) roots.add(resolve(extraSessionDir));
  const expanded: string[] = [];
  for (const r of roots) {
    expanded.push(r);
    try {
      if (existsSync(r)) expanded.push(realpathSync(r));
    } catch {
      // Ignore
    }
  }
  return [...new Set(expanded)];
}

export async function listAllSessions(): Promise<{
  sessions: BridgeSessionSummary[];
  branches: Record<string, string>;
}> {
  const rawSessions = await SessionManager.listAll();
  const branchCache = new Map<string, string | undefined>();
  const branches: Record<string, string> = {};

  const getBranch = (cwd: string): string | undefined => {
    if (!cwd) return undefined;
    if (branchCache.has(cwd)) return branchCache.get(cwd);
    const branch = detectGitBranch(cwd);
    branchCache.set(cwd, branch);
    if (branch) branches[cwd] = branch;
    return branch;
  };

  const times = await sessionTimes(rawSessions.map((s) => s.path));
  const sessions: BridgeSessionSummary[] = rawSessions.map((s, index) => {
    const createdDate = s.created instanceof Date ? s.created : new Date(s.created);
    const modifiedDate = s.modified instanceof Date ? s.modified : new Date(s.modified);
    return {
      ...times[index],
      id: s.id,
      path: s.path,
      cwd: s.cwd || "",
      name: s.name || undefined,
      parentSessionPath: s.parentSessionPath || undefined,
      created: Number.isNaN(createdDate.getTime()) ? new Date(0).toISOString() : createdDate.toISOString(),
      modified: Number.isNaN(modifiedDate.getTime()) ? new Date(0).toISOString() : modifiedDate.toISOString(),
      modifiedMs: Number.isNaN(modifiedDate.getTime()) ? 0 : modifiedDate.getTime(),
      messageCount: typeof s.messageCount === "number" ? s.messageCount : 0,
      firstMessage: typeof s.firstMessage === "string" ? s.firstMessage : "",
      gitBranch: getBranch(s.cwd || ""),
    };
  });

  sessions.sort((a, b) => b.modifiedMs - a.modifiedMs);
  return { sessions, branches };
}

function isInsideRoot(target: string, root: string): boolean {
  const normRoot = root.endsWith("/") || root.endsWith("\\") ? root : `${root}${process.platform === "win32" ? "\\" : "/"}`;
  return target.startsWith(normRoot);
}

export function deleteSessionFile(sessionPath: string, currentSessionDir?: string): {
  deleted: boolean;
  method: "trash" | "unlink";
  path: string;
} {
  if (!sessionPath || typeof sessionPath !== "string") {
    throw new Error("Missing sessionPath");
  }
  const resolved = resolve(sessionPath);
  if (!resolved.endsWith(".jsonl")) {
    throw new Error("Refusing to delete non-jsonl file");
  }
  if (!existsSync(resolved)) {
    throw new Error(`Session file not found: ${resolved}`);
  }
  const realTarget = realpathSync(resolved);
  const roots = getAllowedSessionRoots(currentSessionDir);
  if (!roots.some((root) => isInsideRoot(realTarget, root) || isInsideRoot(resolved, root))) {
    throw new Error("Refusing to delete file outside Pi sessions directory");
  }
  try {
    execFileSync("trash", [realTarget], { stdio: "ignore" });
    return { deleted: true, method: "trash", path: realTarget };
  } catch {
    unlinkSync(realTarget);
    return { deleted: true, method: "unlink", path: realTarget };
  }
}

export async function navigateSessionTree(
  ctx: ExtensionCommandContext,
  payload: {
    targetId: string;
    summarize?: boolean;
    customInstructions?: string;
    replaceInstructions?: boolean;
    label?: string;
  },
): Promise<{ cancelled: boolean; aborted?: boolean }> {
  if (!payload?.targetId) {
    throw new Error("Missing targetId");
  }
  await ctx.waitForIdle();
  const res = await ctx.navigateTree(payload.targetId, {
    summarize: Boolean(payload.summarize),
    customInstructions: payload.customInstructions,
    replaceInstructions: payload.replaceInstructions,
    label: payload.label,
  });
  return {
    cancelled: Boolean(res?.cancelled),
    aborted: (res as { aborted?: boolean } | undefined)?.aborted,
  };
}
