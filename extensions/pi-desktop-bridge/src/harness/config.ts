import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { mergePreservingUnknown, writeJsonAtomic } from "../config-core.ts";
import type { ModelOptions } from "./models.ts";
import type { PermissionOptions } from "./permissions.ts";
import type { CustomOptions } from "./customize.ts";
import { validateQuotaApis, type QuotaApiConfig } from "./quota.ts";
import {
  adaptiveDefaults,
  intersectAllowedResources,
  narrowAdaptiveProjectOverrides,
  parseAdaptiveOptions,
} from "./adaptive/types.ts";

export interface HarnessOptions {
  tools: { ask: boolean; todo: boolean };
  workspace: { files: boolean; git: boolean; terminal: boolean };
  history: boolean;
  quota: boolean;
  quotaProviders: Record<string, boolean>;
  quotaApis: QuotaApiConfig[];
  memory: { enabled: boolean; autoRecall: boolean };
  models: ModelOptions;
  permissions: PermissionOptions;
  customize: CustomOptions;
}

export const defaults: HarnessOptions = {
  tools: { ask: false, todo: false },
  workspace: { files: false, git: false, terminal: false },
  history: false,
  quota: false,
  quotaProviders: {},
  quotaApis: [],
  memory: { enabled: false, autoRecall: false },
  models: { mode: "off", efforts: {}, roles: { plan: "", executor: "", review: "", explorer: "", side: "", title: "" }, side: false, title: false, maxCalls: 4, adaptive: structuredClone(adaptiveDefaults) },
  permissions: {
    enabled: true,
    preset: "balanced",
    ask: [],
    allow: [],
    deny: [],
    directories: [],
  },
  customize: { enabled: false, prompt: "", skillPaths: [], promptPaths: [], disabledSkills: [], compaction: "native" },
};

// Only the user owns the policy. Never merge a checkout's .pi settings into it.
export const agentDir = () => process.env.PI_CODING_AGENT_DIR || join(homedir(), ".pi", "agent");
export const isChineseEnv = () => process.env.PI_DESKTOP_LANGUAGE?.toLowerCase().startsWith("zh") === true;
export const envTranslator = () => (en: string, zh: string) => isChineseEnv() ? zh : en;
const path = () => join(agentDir(), "pi-harness.json");
type Dict = Record<string, unknown>;
function object(value: unknown): value is Dict {
  return !!value && typeof value === "object" && !Array.isArray(value);
}
function invalid(key: string): never { throw new Error(`Invalid pi-harness.json: ${key}`); }

function check(value: unknown, shape: unknown, key: string): void {
  if (Array.isArray(shape)) {
    if (!Array.isArray(value)) invalid(key);
  } else if (object(shape)) {
    if (!object(value)) invalid(key);
    for (const [k, v] of Object.entries(shape)) check(value[k], v, `${key}.${k}`);
  } else if (typeof value !== typeof shape) invalid(key);
}

export function parseHarness(raw: unknown): HarnessOptions {
  if (!object(raw)) invalid("root");
  const merged = mergePreservingUnknown(structuredClone(defaults) as unknown as Dict, raw);
  check(merged, defaults, "config");
  const config = merged as unknown as HarnessOptions;
  for (const list of [config.customize.skillPaths, config.customize.promptPaths, config.customize.disabledSkills]) {
    if (!list.every(v => typeof v === "string")) invalid("customize");
  }
  if (!object(config.quotaProviders) || Object.entries(config.quotaProviders).some(([key, value]) =>
    !key.trim() || key.length > 128 || /[\u0000-\u001f\u007f]/.test(key) || typeof value !== "boolean")) invalid("quotaProviders");
  config.quotaApis = validateQuotaApis(config.quotaApis);
  // Migrate the former code role name without dropping unknown user fields.
  const legacyRole = (merged.models as unknown as {roles?: Record<string, unknown>}).roles?.code;
  if (typeof legacyRole === "string" && legacyRole && !config.models.roles.executor) config.models.roles.executor = legacyRole;
  if (config.models.roles) delete (config.models.roles as unknown as Record<string, unknown>).code;
  const { models, customize, permissions } = config;
  if (!["off", "roles", "adaptive"].includes(models.mode)) invalid("models.mode");
  if (!Number.isInteger(models.maxCalls) || models.maxCalls < 1 || models.maxCalls > 50) invalid("models.maxCalls");
  models.adaptive = parseAdaptiveOptions(models.adaptive);
  if (Object.values(models.roles).some(v => typeof v !== "string" || (v && !/^[^/\s]+\/\S+$/.test(v)))) invalid("models.roles");
  if (typeof (models.efforts as Record<string, unknown>).code === "string" && !(models.efforts as Record<string, unknown>).executor) {
    (models.efforts as Record<string, string>).executor = (models.efforts as Record<string, string>).code;
  }
  delete (models.efforts as Record<string, unknown>).code;
  if (Object.values(models.efforts).some(v => !["off", "minimal", "low", "medium", "high", "xhigh", "max"].includes(v))) invalid("models.efforts");
  if (!["native", "manual", "confirm"].includes(customize.compaction)) invalid("customize.compaction");
  if (!["strict", "balanced", "permissive"].includes(permissions.preset)) invalid("permissions.preset");
  for (const kind of ["ask", "allow", "deny", "directories"] as const) {
    if (!permissions[kind].every(v => typeof v === "string" && v.length > 0 && v.length <= 4000 && !/[\u0000-\u001f]/.test(v))) {
      invalid(`permissions.${kind}`);
    }
  }
  return config;
}

function rawConfig(): Dict {
  if (!existsSync(path())) return {};
  // Do not silently overwrite a damaged policy or expose a JSON snippet in an error.
  let raw: unknown;
  try { raw = JSON.parse(readFileSync(path(), "utf8")); } catch { invalid("JSON"); }
  if (!object(raw)) invalid("root");
  return raw;
}

// Project overrides belong to the user, not to a possibly untrusted checkout.
// Never accept global capability flags, budgets or policies in this layer.
function overrides(value: unknown): Dict {
  if (!object(value)) return {};
  const result: Dict = {};
  if (object(value.models)) {
    const models: Dict = {};
    for (const key of ["roles", "efforts"]) {
      const source = value.models[key];
      if (object(source)) models[key] = Object.fromEntries(Object.entries(source).filter(([role]) => Object.hasOwn(defaults.models.roles, role) || (key === "roles" && role === "code")));
    }
    if (Object.hasOwn(value.models, "adaptive")) {
      const narrowed = narrowAdaptiveProjectOverrides(value.models.adaptive);
      if (Object.keys(narrowed).length > 0) models.adaptive = narrowed;
    }
    result.models = models;
  }
  const roles = (result.models as {roles?: Record<string, string>} | undefined)?.roles;
  if (roles?.code && !roles.executor) roles.executor = roles.code;
  if (roles) delete roles.code;
  if (object(value.customize)) result.customize = Object.fromEntries(Object.entries(value.customize).filter(([key]) =>
    ["prompt", "skillPaths", "promptPaths", "disabledSkills"].includes(key)));
  if (object(value.permissions)) {
    const source = value.permissions;
    const permissions: Dict = {};
    for (const key of ["preset", "ask", "allow", "deny", "directories"]) {
      if (Object.hasOwn(source, key)) permissions[key] = source[key];
    }
    if (object(source.list)) {
      const list: Dict = {};
      for (const kind of ["ask", "allow", "deny", "directories"]) {
        const action = source.list[kind];
        if (object(action) && ["add", "remove"].includes(action.action as string) && typeof action.entry === "string") {
          list[kind] = { action: action.action, entry: action.entry };
        }
      }
      if (Object.keys(list).length) permissions.list = list;
    }
    if (Object.keys(permissions).length) result.permissions = permissions;
  }
  return result;
}

export function harnessLayers(cwd?: string, raw = rawConfig()) {
  const { projects, ...global } = raw;
  const rawLocal = overrides(cwd && object(projects) ? projects[resolve(cwd)] : undefined);
  const localRoles = object((rawLocal.models as unknown as {roles?: unknown})?.roles) ? (rawLocal.models as {roles: Record<string, string>}).roles : undefined;
  if (localRoles?.code && !localRoles.executor) localRoles.executor = localRoles.code;
  if (localRoles) delete localRoles.code;
  const local = rawLocal;
  const config = parseHarness(global);
  const effective = parseHarness(mergePreservingUnknown(global, local));
  // Global and project rule lists are additive. Explicit deny always wins
  // during evaluation; project lists never erase a global safety rule.
  for (const kind of ["ask", "allow", "deny", "directories"] as const) {
    effective.permissions[kind] = [...new Set([...config.permissions[kind], ...effective.permissions[kind]])];
  }
  const localAdaptive = (local.models as { adaptive?: { allowedResources?: unknown } } | undefined)?.adaptive;
  if (Array.isArray(localAdaptive?.allowedResources) && config.models.adaptive && effective.models.adaptive) {
    effective.models.adaptive.allowedResources = intersectAllowedResources(
      config.models.adaptive.allowedResources,
      effective.models.adaptive.allowedResources,
    );
  }
  return { config, local, effective };
}

export function readHarness(): HarnessOptions { return harnessLayers(process.cwd()).effective; }

function mergeSettings(prior: Dict, patch: Dict) {
  // Even on first save, null means remove an override, not a literal value.
  const base = mergePreservingUnknown({ models: { roles: {}, efforts: {}, adaptive: {} }, customize: {}, permissions: {} }, prior);
  return mergePreservingUnknown(base, patch);
}

export function patchProject(cwd: string, patch: Dict) {
  if (object(patch.permissions) && object(patch.permissions.list)) {
    for (const [kind, value] of Object.entries(patch.permissions.list)) {
      if (["ask", "allow", "deny", "directories"].includes(kind) && object(value) && ["add", "remove"].includes(value.action as string) && typeof value.entry === "string") {
        updatePermissionEntry(cwd, "project", kind as PermissionListKind, value.entry, value.action === "remove");
      }
    }
    return;
  }
  const raw = rawConfig();
  const projects = object(raw.projects) ? raw.projects : {};
  const key = resolve(cwd);
  const prior = projects[key];
  projects[key] = overrides(mergeSettings(object(prior) ? prior : {}, overrides(patch)));
  raw.projects = projects;
  harnessLayers(cwd, raw);
  writeJsonAtomic(path(), raw);
}

export function patchHarness(patch: Dict): HarnessOptions {
  const action = object(patch.permissions) && object(patch.permissions.list)
    ? Object.entries(patch.permissions.list).find(([kind, value]) => ["ask", "allow", "deny", "directories"].includes(kind) && object(value))
    : undefined;
  if (action) {
    const [kind, value] = action;
    const item = value as Dict;
    if (["add", "remove"].includes(item.action as string) && typeof item.entry === "string") {
      updatePermissionEntry(process.cwd(), "global", kind as PermissionListKind, item.entry, item.action === "remove");
      return parseHarness(rawConfig());
    }
  }
  const merged = mergeSettings(rawConfig(), patch);
  const next = parseHarness(merged);
  writeJsonAtomic(path(), merged);
  return next;
}

export type PermissionListKind = "ask" | "allow" | "deny" | "directories";

export function updatePermissionEntry(
  cwd: string,
  scope: "project" | "global",
  kind: PermissionListKind,
  entry: string,
  remove = false,
): void {
  const value = remove ? entry : entry.trim();
  if (remove && !value) return;
  if (!value || value.length > 4000 || /[\u0000-\u001f]/.test(value)) {
    throw new Error("Invalid permission list entry");
  }
  const raw = rawConfig();
  if (scope === "global") {
    const current = parseHarness(raw).permissions[kind];
    const next = remove ? current.filter(item => item !== value) : current.includes(value) ? current : [...current, value];
    patchHarness({ permissions: { [kind]: next } });
    return;
  }
  const layers = harnessLayers(cwd, raw);
  const localPermissions = object(layers.local.permissions) ? layers.local.permissions : {};
  const current = Array.isArray(localPermissions[kind])
    ? localPermissions[kind].filter((item): item is string => typeof item === "string")
    : [];
  const next = remove ? current.filter(item => item !== value) : current.includes(value) ? current : [...current, value];
  patchProject(cwd, { permissions: { [kind]: next } });
}

export function addPermissionEntry(
  cwd: string,
  scope: "project" | "global",
  kind: "allow" | "deny",
  entry: string,
): void {
  updatePermissionEntry(cwd, scope, kind, entry);
}
