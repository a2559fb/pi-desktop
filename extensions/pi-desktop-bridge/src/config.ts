import { join } from "node:path";
import { harnessLayers, patchHarness, patchProject } from "./harness/config.ts";
import { CONFIG_DIR_NAME, getAgentDir, ProjectTrustStore } from "@earendil-works/pi-coding-agent";
import { mergePreservingUnknown, readJsonFile, writeJsonAtomic } from "./config-core.ts";

export { mergePreservingUnknown, readJsonFile, writeJsonAtomic };

export interface StatusBarConfig {
  showProject: boolean;
  showBranch: boolean;
  showContext: boolean;
  contextStyle: "percent" | "tokens" | "remaining";
  contextWarnAt: number;
  contextCritAt: number;
  showCacheHit: boolean;
  showTps: boolean;
  showTokens: boolean;
  showCost: boolean;
  showCostToday: boolean;
  showTools: boolean;
  showWorkers: boolean;
}

export function defaultStatusBarConfig(): StatusBarConfig {
  return {
    showProject: true,
    showBranch: true,
    showContext: true,
    contextStyle: "percent",
    contextWarnAt: 70,
    contextCritAt: 90,
    showCacheHit: true,
    showTps: true,
    showTokens: true,
    showCost: true,
    showCostToday: true,
    showTools: true,
    showWorkers: false,
  };
}

export function defaultDesktopConfig(): Record<string, unknown> {
  return {
    theme: "system",
    modelNameStyle: "name",
    fontScale: 1.0,
    maxIdleWorkers: 6,
    pinnedProjects: [],
    piPath: "",
    statusBar: defaultStatusBarConfig(),
  };
}

export interface BridgeConfigPayload {
  agentDir: string;
  cwd?: string;
  globalSettings: Record<string, unknown>;
  projectSettings: Record<string, unknown>;
  models: Record<string, unknown>;
  globalMcp: Record<string, unknown>;
  projectMcp: Record<string, unknown>;
  desktop: Record<string, unknown>;
  trustDecision?: string;
  harness?: ReturnType<typeof harnessLayers>;
  harnessError?: boolean;
}

export function getAllConfigs(cwd?: string): BridgeConfigPayload {
  const agentDir = getAgentDir();
  const globalSettings = readJsonFile(join(agentDir, "settings.json"));
  const projectSettings = cwd ? readJsonFile(join(cwd, CONFIG_DIR_NAME, "settings.json")) : {};
  const models = readJsonFile(join(agentDir, "models.json"));
  const globalMcp = readJsonFile(join(agentDir, "mcp.json"));
  const projectMcp = cwd ? readJsonFile(join(cwd, CONFIG_DIR_NAME, "mcp.json")) : {};
  const desktopPath = join(agentDir, "pi-desktop.json");
  const desktopRaw = readJsonFile(desktopPath);
  const desktop = mergePreservingUnknown(defaultDesktopConfig(), desktopRaw);

  let trustDecision: string | undefined;
  if (cwd) {
    try {
      const store = new ProjectTrustStore(agentDir);
      const entry: unknown = store.get(cwd);
      if (entry === true) {
        trustDecision = "trusted";
      } else if (entry === false) {
        trustDecision = "untrusted";
      } else if (typeof entry === "string" && entry) {
        trustDecision = entry;
      }
    } catch {
      // Ignore trust read errors
    }
  }

  let harness;
  try { harness = harnessLayers(cwd); } catch { /* Leave other settings accessible. */ }
  return {
    harness, harnessError: !harness,
    agentDir,
    cwd,
    globalSettings,
    projectSettings,
    models,
    globalMcp,
    projectMcp,
    desktop,
    trustDecision,
  };
}

export type ConfigTarget =
  | "globalSettings"
  | "projectSettings"
  | "models"
  | "globalMcp"
  | "projectMcp"
  | "harness" | "projectHarness"
  | "desktop";

export function setConfig(payload: {
  target: ConfigTarget;
  patch: Record<string, unknown>;
  replace?: boolean;
  cwd?: string;
}): BridgeConfigPayload {
  const agentDir = getAgentDir();
  const { target, patch, replace, cwd } = payload;
  if (!patch || typeof patch !== "object" || Array.isArray(patch)) {
    throw new Error("Config patch must be a JSON object");
  }

  let filePath: string;
  switch (target) {
    case "harness":
      patchHarness(patch);
      return getAllConfigs(cwd);
    case "projectHarness":
      if (!cwd) throw new Error("Project required");
      patchProject(cwd, patch);
      return getAllConfigs(cwd);
    case "globalSettings":
      filePath = join(agentDir, "settings.json");
      break;
    case "projectSettings":
      if (!cwd) throw new Error("cwd is required for projectSettings");
      filePath = join(cwd, CONFIG_DIR_NAME, "settings.json");
      break;
    case "models":
      filePath = join(agentDir, "models.json");
      break;
    case "globalMcp":
      filePath = join(agentDir, "mcp.json");
      break;
    case "projectMcp":
      if (!cwd) throw new Error("cwd is required for projectMcp");
      filePath = join(cwd, CONFIG_DIR_NAME, "mcp.json");
      break;
    case "desktop":
      filePath = join(agentDir, "pi-desktop.json");
      break;
    default:
      throw new Error(`Unknown config target: ${String(target)}`);
  }

  const next = replace ? patch : mergePreservingUnknown(readJsonFile(filePath), patch);
  writeJsonAtomic(filePath, next);
  return getAllConfigs(cwd);
}

export function setProjectTrust(
  cwd: string,
  decision: "trusted" | "untrusted" | "ask" | "always" | "never",
): string {
  if (!cwd) throw new Error("cwd is required");
  const store = new ProjectTrustStore(getAgentDir());
  if (decision === "trusted" || decision === "always") {
    store.set(cwd, true);
    return "trusted";
  }
  if (decision === "untrusted" || decision === "never") {
    store.set(cwd, false);
    return "untrusted";
  }
  store.set(cwd, null);
  return "ask";
}
