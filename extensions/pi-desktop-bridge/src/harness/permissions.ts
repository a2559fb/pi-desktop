import { createHash } from "node:crypto";
import { lstat, realpath } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, dirname, isAbsolute, relative, resolve, sep } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { addPermissionEntry, envTranslator, readHarness } from "./config.ts";
import { BRIDGE_EVENT_KEY } from "../protocol.ts";
import { analyzeShellCommand, type ShellAnalysis } from "./shell-policy.ts";
import { workspaceRoots } from "./workspace.ts";

export type Decision = "allow" | "ask" | "deny";
export type PermissionPreset = "strict" | "balanced" | "permissive";

export interface PermissionOptions {
  enabled: boolean;
  preset: PermissionPreset;
  ask: string[];
  allow: string[];
  deny: string[];
  directories: string[];
}

export const permissionPresets: PermissionPreset[] = ["strict", "balanced", "permissive"];

const SHELL_TOOLS = new Set(["bash", "powershell"]);
const READ_PATH_TOOLS = new Set(["read", "ls", "find", "grep"]);
const WRITE_PATH_TOOLS = new Set(["write", "edit"]);
const PATH_TOOLS = new Set([...READ_PATH_TOOLS, ...WRITE_PATH_TOOLS]);
const READ_ONLY_OTHER_TOOLS = new Set([
  "ask", "todo", "branch_search", "branch_read", "harness_resources", "harness_consult",
  "list_models", "get_resources", "inspect_agent", "memory_search", "memory_read",
  "history_search", "history_read",
]);
const HARD_CREDENTIAL_SEGMENTS = new Set([".ssh", ".gnupg"]);
const HARD_CREDENTIAL_FILES = /^(?:auth\.json|id_rsa|id_ed25519|credentials?(?:\.[^/]+)?)$/i;
const SENSITIVE_FILES = /^\.env(?:\.[^/]+)?$/i;
const HARD_CREDENTIAL_TEXT = /(?:^|[\\/\s'"=])(?:auth\.json|\.ssh|\.gnupg|id_rsa|id_ed25519)(?:[\\/\s'"]|$)/i;

interface PolicyRule {
  tool?: string;
  pattern?: string;
  pathMode: boolean;
  toolOnly: boolean;
}

interface EvaluationContext {
  cwd: string;
  home: string;
  roots: string[];
}

interface LocatedAccess {
  access: "read" | "write";
  raw: string;
  abs: string;
  real: string;
  relative: string;
  inside: boolean;
  hardLink: boolean;
  device: boolean;
  sensitive: boolean;
  hardCredential: boolean;
}

export interface PermissionEvaluation {
  decision: Decision;
  reason?: string;
  preview: string;
  entry?: string;
  canPersist: boolean;
  ruleMatched?: string;
}

function within(parent: string, child: string): boolean {
  const rel = relative(parent, child);
  return rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
}

function expandHome(path: string, home: string): string {
  if (path === "~") return home;
  if (path.startsWith("~/") || path.startsWith("~\\")) return resolve(home, path.slice(2));
  return path;
}

function posixPath(value: string): string {
  return value.split(sep).join("/");
}

function normalizeRulePath(value: string): string {
  return value.replace(/\\/g, "/");
}

function encodeRuleLiteral(value: string): string {
  let out = "";
  for (const ch of value) {
    if (ch === "\\") out += "\\\\";
    else if (ch === "\n") out += "\\n";
    else if (ch === "\r") out += "\\r";
    else if (ch === "\t") out += "\\t";
    else if ("*?[]".includes(ch)) out += `\\${ch}`;
    else out += ch;
  }
  return out;
}

function globToRegex(pattern: string, pathMode: boolean): RegExp {
  let out = "";
  for (let i = 0; i < pattern.length; i += 1) {
    const ch = pattern[i]!;
    if (ch === "\\") {
      const next = pattern[i + 1];
      if (next === undefined) {
        out += "\\\\";
        continue;
      }
      if (next === "n") out += "\\n";
      else if (next === "r") out += "\\r";
      else if (next === "t") out += "\\t";
      else out += next.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      i += 1;
      continue;
    }
    if (ch === "*") {
      if (pathMode && pattern[i + 1] === "*") {
        out += ".*";
        i += 1;
      } else {
        out += pathMode ? "[^/]*" : ".*";
      }
      continue;
    }
    if (ch === "?") {
      out += pathMode ? "[^/]" : ".";
      continue;
    }
    out += ch.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  }
  return new RegExp(`^${out}$`, "s");
}

export function parsePolicyRule(raw: string): PolicyRule | undefined {
  const text = raw.trim();
  if (!text) return undefined;
  if (text.startsWith("tool:")) {
    const tool = text.slice(5).trim();
    return tool ? { tool, pathMode: false, toolOnly: true } : undefined;
  }
  if (text.startsWith("command:")) {
    return { tool: "command", pattern: text.slice(8), pathMode: false, toolOnly: false };
  }
  if (text.startsWith("path:")) {
    return { tool: "path", pattern: normalizeRulePath(text.slice(5)), pathMode: true, toolOnly: false };
  }
  const colon = text.indexOf(":");
  if (colon > 0) {
    const tool = text.slice(0, colon).trim();
    const pattern = text.slice(colon + 1);
    if (!tool) return undefined;
    const pathMode = PATH_TOOLS.has(tool) || tool === "path";
    return { tool, pattern: pathMode ? normalizeRulePath(pattern) : pattern, pathMode, toolOnly: false };
  }
  return { tool: text, pathMode: false, toolOnly: true };
}

function redactSensitive(text: string): string {
  return text
    .replace(/\x1b|[\u202a-\u202e\u2066-\u2069]/g, "?")
    .replace(/(token|password|api[_-]?key|secret|bearer)\s*[:= ]\s*\S+/gi, "$1 ***");
}

function pathSegments(path: string): string[] {
  return path.replace(/\\/g, "/").split("/").filter(Boolean);
}

function isHardCredential(path: string): boolean {
  const segments = pathSegments(path);
  return segments.some((segment) => HARD_CREDENTIAL_SEGMENTS.has(segment.toLowerCase()))
    || segments.some((segment) => HARD_CREDENTIAL_FILES.test(segment));
}

function isSensitiveFile(path: string): boolean {
  const parts = pathSegments(path);
  return parts.some((part) => SENSITIVE_FILES.test(part));
}

async function locateAccess(ctx: EvaluationContext, raw: string, access: "read" | "write"): Promise<LocatedAccess> {
  const expanded = expandHome(raw, ctx.home);
  const abs = resolve(ctx.cwd, expanded);
  let real = abs;
  let hardLink = false;
  try {
    const stat = await lstat(abs);
    real = await realpath(abs).catch(() => abs);
    hardLink = stat.isFile() && stat.nlink > 1;
  } catch {
    // Resolve the nearest existing parent so symlinked directories cannot
    // escape the workspace when the final target does not exist yet.
    const tail: string[] = [];
    let probe = dirname(abs);
    tail.unshift(basename(abs));
    for (let i = 0; i < 64; i += 1) {
      try {
        await lstat(probe);
        const realParent = await realpath(probe).catch(() => probe);
        real = resolve(realParent, ...tail);
        break;
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "ENOENT") break;
        const parent = dirname(probe);
        if (parent === probe) break;
        tail.unshift(basename(probe));
        probe = parent;
      }
    }
  }
  const insideRoots = ctx.roots.some((root) => within(root, real));
  const rel = relative(ctx.cwd, abs);
  return {
    access,
    raw,
    abs,
    real,
    relative: rel === "" ? "." : posixPath(rel),
    inside: insideRoots && !hardLink,
    hardLink,
    device: ["/dev/null", "/dev/stdout", "/dev/stderr"].includes(abs),
    sensitive: isSensitiveFile(abs) || isSensitiveFile(real),
    hardCredential: isHardCredential(abs) || isHardCredential(real) || isHardCredential(raw),
  };
}

async function resolvedDirectory(path: string): Promise<string> {
  try {
    return await realpath(path);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") return resolve(path);
  }
  const tail: string[] = [];
  let probe = path;
  for (let i = 0; i < 64; i += 1) {
    const parent = dirname(probe);
    if (parent === probe) break;
    tail.unshift(basename(probe));
    probe = parent;
    try {
      await lstat(probe);
      const realParent = await realpath(probe).catch(() => probe);
      return resolve(realParent, ...tail);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") break;
    }
  }
  return resolve(path);
}

async function evaluationContext(cwd: string, directories: string[] = []): Promise<EvaluationContext> {
  const resolvedCwd = resolve(cwd);
  const home = homedir();
  let roots: string[];
  try {
    const map = await workspaceRoots(cwd);
    roots = [...map.values()];
  } catch {
    roots = [await realpath(resolvedCwd).catch(() => resolvedCwd)];
  }
  if (!roots.length) roots = [await realpath(resolvedCwd).catch(() => resolvedCwd)];
  for (const directory of directories) {
    const value = directory.trim();
    if (!value) continue;
    roots.push(await resolvedDirectory(resolve(resolvedCwd, expandHome(value, home))));
  }
  return { cwd: resolvedCwd, home, roots: [...new Set(roots)] };
}

function pathCandidates(access: LocatedAccess): string[] {
  const values = new Set<string>([
    normalizeRulePath(access.raw),
    normalizeRulePath(access.relative),
    normalizeRulePath(access.abs),
    normalizeRulePath(access.real),
  ]);
  return [...values].filter(Boolean);
}

function ruleRegex(rule: PolicyRule): RegExp | undefined {
  return rule.pattern === undefined ? undefined : globToRegex(rule.pattern, rule.pathMode);
}

function matchesRuleAny(
  rule: PolicyRule,
  toolName: string,
  input: Record<string, unknown>,
  command: string,
  accesses: LocatedAccess[],
): boolean {
  if (rule.toolOnly) {
    return rule.tool === "*" || rule.tool === toolName;
  }
  const regex = ruleRegex(rule)!;
  if (SHELL_TOOLS.has(toolName)) {
    if (rule.tool === "path") {
      return accesses.some((access) => pathCandidates(access).some((candidate) => regex.test(candidate)));
    }
    if (!["command", "bash", "powershell"].includes(rule.tool!)) return false;
    return regex.test(command);
  }
  if (PATH_TOOLS.has(toolName)) {
    if (rule.tool !== "path" && rule.tool !== toolName) return false;
    return accesses.some((access) => pathCandidates(access).some((candidate) => regex.test(candidate)));
  }
  if (rule.tool !== toolName) return false;
  try {
    return regex.test(JSON.stringify(input));
  } catch {
    return false;
  }
}

function matchesRuleWhole(
  rule: PolicyRule,
  toolName: string,
  input: Record<string, unknown>,
  command: string,
  accesses: LocatedAccess[],
): boolean {
  if (rule.toolOnly) return rule.tool === "*" || rule.tool === toolName;
  const regex = ruleRegex(rule)!;
  if (SHELL_TOOLS.has(toolName)) {
    if (rule.tool === "path") {
      return accesses.length > 0 && accesses.every((access) => pathCandidates(access).some((candidate) => regex.test(candidate)));
    }
    if (!["command", "bash", "powershell"].includes(rule.tool!)) return false;
    return regex.test(command);
  }
  if (PATH_TOOLS.has(toolName)) {
    if (rule.tool !== "path" && rule.tool !== toolName) return false;
    return accesses.length > 0 && accesses.every((access) => accessCandidatesMatch(regex, access));
  }
  if (rule.tool !== toolName) return false;
  try {
    return regex.test(JSON.stringify(input));
  } catch {
    return false;
  }
}

function accessCandidatesMatch(regex: RegExp, access: LocatedAccess): boolean {
  return pathCandidates(access).some((candidate) => regex.test(candidate));
}

function resolveRiskAction(preset: PermissionPreset): Decision {
  if (preset === "strict") return "deny";
  if (preset === "balanced") return "ask";
  return "allow";
}

function resolveDirectoryAction(preset: PermissionPreset, access: "read" | "write"): Decision {
  if (preset === "permissive") return "allow";
  if (preset === "strict") return access === "write" ? "deny" : "ask";
  return access === "write" ? "ask" : "allow";
}

function permissionEntry(toolName: string, input: Record<string, unknown>): string | undefined {
  if (SHELL_TOOLS.has(toolName)) {
    const command = typeof input.command === "string" ? input.command : "";
    if (!command) return undefined;
    return `${toolName}:${encodeRuleLiteral(command)}`;
  }
  if (PATH_TOOLS.has(toolName)) {
    const value = typeof input.path === "string" && input.path ? input.path : ".";
    return `${toolName}:${encodeRuleLiteral(normalizeRulePath(value))}`;
  }
  return `tool:${toolName}`;
}

function previewFor(toolName: string, input: Record<string, unknown>): string {
  if (SHELL_TOOLS.has(toolName)) {
    return typeof input.command === "string" ? input.command : JSON.stringify(input);
  }
  if (PATH_TOOLS.has(toolName)) {
    const path = typeof input.path === "string" ? input.path : ".";
    if (toolName === "write" && typeof input.content === "string") {
      return `${path} · ${input.content.length} chars`;
    }
    if (toolName === "edit" && Array.isArray(input.edits)) {
      return `${path} · ${input.edits.length} edit(s)`;
    }
    return path;
  }
  return JSON.stringify(input);
}

function sanitizedPreview(toolName: string, input: Record<string, unknown>): { preview: string; redacted: boolean } {
  const raw = previewFor(toolName, input);
  const safe = redactSensitive(raw);
  const preview = safe.length > 2048 ? `${safe.slice(0, 2048)}\n… [truncated]` : safe;
  return { preview, redacted: safe !== raw };
}

function readOnlyOperation(toolName: string, shell?: ShellAnalysis): boolean {
  if (SHELL_TOOLS.has(toolName)) return !!shell && shell.readOnly && !shell.highRisk;
  if (READ_PATH_TOOLS.has(toolName)) return true;
  return READ_ONLY_OTHER_TOOLS.has(toolName);
}

function hardCredentialMentioned(toolName: string, command: string): boolean {
  return SHELL_TOOLS.has(toolName) && HARD_CREDENTIAL_TEXT.test(command);
}

function combineDecision(a: Decision, b: Decision): Decision {
  const rank = { allow: 0, ask: 1, deny: 2 } as const;
  return rank[a] >= rank[b] ? a : b;
}

export async function evaluatePermission(
  options: PermissionOptions,
  cwd: string,
  toolName: string,
  input: Record<string, unknown>,
): Promise<PermissionEvaluation> {
  const { preview, redacted } = sanitizedPreview(toolName, input);
  const entry = permissionEntry(toolName, input);
  const canPersist = !(SHELL_TOOLS.has(toolName) && redacted);
  const result = (
    decision: Decision,
    reason?: string,
    ruleMatched?: string,
    persistable = canPersist,
  ): PermissionEvaluation => ({
    decision, reason, preview, entry, canPersist: persistable, ruleMatched,
  });
  if (!options.enabled) return result("allow", "permissions disabled");

  const ctx = await evaluationContext(cwd, options.directories ?? []);
  const command = SHELL_TOOLS.has(toolName) && typeof input.command === "string" ? input.command : "";
  const accesses: LocatedAccess[] = [];
  let shell: ShellAnalysis | undefined;

  if (SHELL_TOOLS.has(toolName)) {
    shell = analyzeShellCommand(command, ctx.cwd, ctx.home);
    for (const path of shell.reads) accesses.push(await locateAccess(ctx, path, "read"));
    for (const path of shell.writes) accesses.push(await locateAccess(ctx, path, "write"));
  } else if (PATH_TOOLS.has(toolName)) {
    const raw = typeof input.path === "string" && input.path ? input.path : ".";
    accesses.push(await locateAccess(ctx, raw, WRITE_PATH_TOOLS.has(toolName) ? "write" : "read"));
  }

  if (accesses.some((access) => access.hardCredential) || hardCredentialMentioned(toolName, command)) {
    return result("deny", "Protected credential path");
  }

  const denyRule = options.deny.find((line) => {
    const rule = parsePolicyRule(line);
    return rule && matchesRuleAny(rule, toolName, input, command, accesses);
  });
  if (denyRule) return result("deny", `Denylist matched: ${denyRule}`, denyRule);

  const askRule = (options.ask ?? []).find((line) => {
    const rule = parsePolicyRule(line);
    return rule && matchesRuleAny(rule, toolName, input, command, accesses);
  });
  // Explicit ask rules are intentional checkpoints. Do not offer a persistent
  // allow that would appear to work while the ask rule keeps winning; one-time
  // and session approval remain available.
  if (askRule) return result("ask", `Ask rule matched: ${askRule}`, askRule, false);

  const allowRule = options.allow.find((line) => {
    const rule = parsePolicyRule(line);
    return rule && matchesRuleWhole(rule, toolName, input, command, accesses);
  });
  if (allowRule) return result("allow", `Allowlist matched: ${allowRule}`, allowRule);

  let boundary: Decision = "allow";
  let boundaryReason = "";
  for (const access of accesses) {
    if (access.device || access.inside) continue;
    const action = resolveDirectoryAction(options.preset, access.access);
    if (action !== "allow") {
      boundary = combineDecision(boundary, action);
      if (!boundaryReason) {
        boundaryReason = `${access.access === "write" ? "External write" : "External read"}: ${access.raw}`;
      }
    }
  }
  if (boundary === "deny") return result("deny", boundaryReason);

  const sensitive = accesses.some((access) => access.sensitive);
  const highRisk = !!shell?.highRisk || sensitive;
  let risk: Decision = "allow";
  let riskReason = "";
  if (highRisk) {
    risk = resolveRiskAction(options.preset);
    if (shell?.highRisk) {
      riskReason = `High-risk command: ${shell.reasons.join(", ") || "policy"}`;
    } else if (sensitive) {
      riskReason = "Sensitive credential-like file";
    }
  }
  if (risk === "deny") return result("deny", riskReason);

  const pendingAsk = risk === "ask" || boundary === "ask";
  if (pendingAsk) {
    return result("ask", riskReason || boundaryReason || "Approval required");
  }

  if (options.preset === "strict") {
    if (readOnlyOperation(toolName, shell)) return result("allow", "Read-only operation");
    return result("ask", "Strict preset requires approval for modifying operations");
  }
  // Balanced only blocks confirmed high-risk operations; permissive allows
  // everything that is not blocked by explicit policy or protected credentials above.
  return result("allow", options.preset === "permissive" ? "Permissive preset" : "Balanced preset");
}

export function installPermissions(pi: ExtensionAPI, options: PermissionOptions) {
  if (!options.enabled) return;
  const grants = new Set<string>();
  const reset = () => grants.clear();
  pi.on("session_start", reset);
  pi.on("session_tree", reset);
  pi.on("tool_call", async (event, ctx) => {
    const { toolName } = event;
    const input = (event.input ?? {}) as Record<string, unknown>;
    const evaluation = await evaluatePermission(options, ctx.cwd, toolName, input);
    if (evaluation.decision === "deny") {
      return { block: true as const, reason: evaluation.reason ?? `Policy denied ${toolName}` };
    }
    if (evaluation.decision === "allow") return;
    // Session grants follow the access target rather than incidental payload:
    // editing the same external file again does not ask merely because its body
    // changed. Shell calls remain bound to the exact command; unknown tools keep
    // the full input digest.
    const grantTarget = evaluation.entry && (SHELL_TOOLS.has(toolName) || PATH_TOOLS.has(toolName))
      ? evaluation.entry
      : JSON.stringify(input);
    const digest = createHash("sha256").update(JSON.stringify([ctx.cwd, toolName, grantTarget])).digest("hex");
    if (grants.has(digest)) return;
    if (!ctx.hasUI || ctx.signal?.aborted) return { block: true as const, reason: "Approval UI unavailable" };

    const t = envTranslator();
    const choices = [
      t("Deny", "拒绝"),
      t("Allow once", "仅允许此次"),
      t("Allow this operation for this session", "本会话允许此操作"),
      ...(evaluation.canPersist
        ? [
            t("Always allow for this project", "本项目始终允许此操作"),
            t("Always allow globally", "全局始终允许此操作"),
            t("Always deny for this project", "本项目始终拒绝此操作"),
            t("Always deny globally", "全局始终拒绝此操作"),
          ]
        : []),
    ];
    const description = `${t("Permission required", "需要授权")}\n${toolName} · ${digest.slice(0, 10)}\n${t("Reason", "原因")}: ${evaluation.reason ?? t("Approval required", "此操作需要授权")}\n${t("Workspace", "工作目录")}: ${ctx.cwd}\n${t("Operation", "操作内容")}:\n${evaluation.preview}`;
    const choice = await ctx.ui.select(description, choices, {
      blockedKind: "permission", signal: ctx.signal, timeout: 120000,
    }).catch(() => undefined);
    if (ctx.signal?.aborted || choice === undefined || choice === choices[0]) {
      return { block: true as const, reason: t("Permission denied or cancelled", "权限被拒绝或已取消") };
    }
    if (choice === choices[1]) return;
    if (choice === choices[2]) {
      grants.add(digest);
      return;
    }
    if (!evaluation.canPersist || !evaluation.entry) {
      return { block: true as const, reason: t("Operation contains sensitive values; only one-time or session approval is available", "操作包含敏感内容，仅支持单次或本会话允许") };
    }
    const entry = evaluation.entry;
    try {
      if (choice === choices[3] || choice === choices[4]) {
        const scope = choice === choices[3] ? "project" : "global";
        addPermissionEntry(ctx.cwd, scope, "allow", entry);
        if (!options.allow.includes(entry)) options.allow.push(entry);
        notifyPermissionChange(ctx, "allow", scope, entry);
        if (scope === "project") grants.add(digest);
        return;
      }
      if (choice === choices[5] || choice === choices[6]) {
        const scope = choice === choices[5] ? "project" : "global";
        addPermissionEntry(ctx.cwd, scope, "deny", entry);
        if (!options.deny.includes(entry)) options.deny.push(entry);
        notifyPermissionChange(ctx, "deny", scope, entry);
      }
    } catch {
      return { block: true as const, reason: t("Could not save permission list entry", "无法保存权限名单条目") };
    }
    return { block: true as const, reason: t("Permission denied and recorded in denylist", "权限被拒绝并已加入黑名单") };
  });
  pi.registerCommand("permissions", {
    description: "List preset, directory policy, lists and session grants; /permissions reset clears grants",
    handler: async (args, ctx) => {
      const t = envTranslator();
      if (args.trim() === "reset") reset();
      const lines = [
        `Preset: ${options.preset} · Grants: ${grants.size}`,
        `Ask: ${JSON.stringify(options.ask ?? [])}`,
        `Allow: ${JSON.stringify(options.allow)}`,
        `Deny: ${JSON.stringify(options.deny)}`,
        `Directories: ${JSON.stringify(options.directories ?? [])}`,
        t("Tool approval is not an operating-system sandbox.", "工具审批不是操作系统沙箱。"),
      ];
      ctx.ui.notify(lines.join("\n"));
    },
  });
}

function notifyPermissionChange(
  ctx: { cwd?: string; hasUI?: boolean; ui?: { setStatus?: (key: string, text: string) => void } },
  kind: "allow" | "deny",
  scope: "project" | "global",
  entry: string,
) {
  if (!ctx.hasUI || typeof ctx.ui?.setStatus !== "function") return;
  ctx.ui.setStatus(BRIDGE_EVENT_KEY, JSON.stringify({
    type: "permissions_changed",
    cwd: ctx.cwd ?? "",
    kind,
    scope,
    entry,
  }));
}

export default function permissions(pi: ExtensionAPI) { installPermissions(pi, readHarness().permissions); }
