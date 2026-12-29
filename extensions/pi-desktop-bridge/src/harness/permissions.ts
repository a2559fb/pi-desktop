import { createHash } from "node:crypto";
import { lstat } from "node:fs/promises";
import { isAbsolute, relative, resolve, sep } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { envTranslator, readHarness } from "./config.ts";
import { workspaceRoots } from "./workspace.ts";

type Decision = "allow" | "ask" | "deny";
export interface PermissionOptions { enabled: boolean; default: Decision; rules: Record<string, Decision> }
const sensitive = /(?:^|[\\/\s'"=])(?:\.env(?:\.[^/\\\s]*)?|\.ssh|\.gnupg|auth\.json|credentials?(?:\.\w+)?|id_rsa|id_ed25519)(?:[\\/\s'"]|$)/i;
const blocked = (reason: string) => ({ block: true as const, reason });

async function inWorkspace(cwd: string, path: string) {
  if (/^@?~|^@|[\x00-\x1f]/.test(path) || sensitive.test(path)) return false;
  const target = resolve(cwd, path);
  const roots = await workspaceRoots(cwd);
  for (const [alias, root] of roots) {
    for (const base of [root, resolve(cwd, alias)]) {
      const rel = relative(base, target);
      if (rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) continue;
      let cursor = root;
      for (const name of rel.split(sep)) {
        cursor = resolve(cursor, name);
        try {
          const stat = await lstat(cursor);
          if (stat.isSymbolicLink() || (stat.isFile() && stat.nlink > 1)) return false;
        } catch (e) { return (e as NodeJS.ErrnoException).code === "ENOENT"; }
      }
      return true;
    }
  }
  return false;
}

export function installPermissions(pi: ExtensionAPI, options: PermissionOptions) {
  if (!options.enabled) return;
  const grants = new Set<string>();
  const reset = () => grants.clear();
  pi.on("session_start", reset);
  pi.on("session_tree", reset);
  pi.on("tool_call", async (event, ctx) => {
    const { toolName, input } = event;
    const rule = Object.hasOwn(options.rules, toolName) ? options.rules[toolName] : options.default;
    if (rule === "deny") return blocked(`Policy denied ${toolName}`);
    const shell = toolName === "bash" || toolName === "powershell";
    const command = "command" in input && typeof input.command === "string" ? input.command : "";
    const path = "path" in input && typeof input.path === "string" ? input.path : "";
    if ((path && !await inWorkspace(ctx.cwd, path).catch(() => false)) || (shell && sensitive.test(command))) return blocked("Protected or external path");
    // This is user consent at Pi's tool boundary, not a shell parser or OS sandbox.
    if (rule === "allow") return;
    const digest = createHash("sha256").update(JSON.stringify([ctx.cwd, toolName, input])).digest("hex");
    if (grants.has(digest)) return;
    if (!ctx.hasUI || ctx.signal?.aborted) return blocked("Approval UI unavailable");
    const subject = command || path || JSON.stringify(input);
    const safe = subject.replace(/\x1b|[\u202a-\u202e\u2066-\u2069]/g, "?").replace(/(token|password|api[_-]?key|bearer)\s*[:= ]\s*\S+/ig, "$1 ***");
    if (safe.length > 2048) return blocked("Operation exceeds approval preview limit");
    const t = envTranslator();
    const choices = [
      t("Deny", "拒绝"),
      t("Allow once", "仅允许此次"),
      t("Allow this exact operation for this session", "本会话允许此操作"),
    ];
    const choice = await ctx.ui.select(`${ctx.cwd}\n${toolName} · ${digest.slice(0, 10)}\n${safe}`, choices, {
      blockedKind: "permission", signal: ctx.signal, timeout: 120000,
    }).catch(() => undefined);
    if (ctx.signal?.aborted || (choice !== choices[1] && choice !== choices[2])) return blocked(t("Permission denied or cancelled", "权限被拒绝或已取消"));
    if (choice === choices[2]) grants.add(digest);
  });
  pi.registerCommand("permissions", {
    description: "List policy and session grant count; /permissions reset clears grants",
    handler: async (args, ctx) => {
      const t = envTranslator();
      if (args.trim() === "reset") reset();
      ctx.ui.notify(t(
        `Default: ${options.default} · Grants: ${grants.size}\n${JSON.stringify(options.rules)}\nTool approval is not a sandbox.`,
        `默认策略：${options.default} · 临时授权：${grants.size}\n${JSON.stringify(options.rules)}\n工具审批仅用于工具调用边界，不是操作系统沙箱。`,
      ));
    },
  });
}
export default function permissions(pi: ExtensionAPI) { installPermissions(pi, readHarness().permissions); }
