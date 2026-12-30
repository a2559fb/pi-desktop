import type { ExtensionAPI, ExtensionCommandContext } from "@earendil-works/pi-coding-agent";
import { constants, existsSync } from "node:fs";
import { copyFile, lstat, mkdir, open, opendir, realpath, rename, rm, writeFile } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import { agentDir, envTranslator, readHarness, type HarnessOptions } from "./config.ts";
import { readJsonFile } from "../config-core.ts";

export interface Row { label: string; action: string; value: string; detail?: string; depth?: number; meta?: string }
export interface GitRef { label: string; kind: "head" | "local" | "remote" | "tag" }
export interface GitCommit { hash: string; short: string; subject: string; author: string; date: string; refs: GitRef[] }
export interface GitInfo { repo: string; branch: string; staged: number; changes: number; commits: GitCommit[] }
export interface SideToolCall { id: string; name: string; argsJson: string; argsSummary: string; output: string; isError: boolean; durationMs: number }
export interface SideStep { thinking: string; thinkingSummary?: string; text?: string; toolCalls: SideToolCall[]; timestampMs?: number; endTimestampMs?: number }
export interface Panel { text: string; rows?: Row[]; actions?: Row[]; root?: string; side?: {question:string; answer:string; thinking?:string; model?:string; steps?:SideStep[]; timestampMs?:number; endTimestampMs?:number; errorMessage?:string}[]; git?: GitInfo }
export type Translator = (en: string, zh: string) => string;
const denied = /^(?:\.{1,2}|\.git|\.pi|\.ssh|\.gnupg|\.env(?:\..*)?|auth\.json|credentials?(?:\..*)?|id_(?:rsa|ed25519)|.*\.(?:p12|pem|key))$/i;
function allowed(name: string) {
  return name && !denied.test(name) && !/[\\/:\x00-\x1f\x7f]/.test(name) && !/[. ]$/.test(name);
}
const pathOf = (root: string, path: string) => [root, path].filter(Boolean).join("/");

// Keep this in sync with workspace_path in src/workspace.rs. A symlink to a
// registered but unrelated project is not a member of this workspace.
export function workspaceSuffix(root: string) {
  let hash = 0xcbf29ce484222325n;
  for (const byte of Buffer.from(root)) hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x100000001b3n);
  return `-${hash.toString(16).padStart(16, "0")}`;
}

export async function workspaceRoots(cwd: string): Promise<Map<string, string>> {
  const t = envTranslator();
  const base = await realpath(cwd);
  if (dirname(base) !== resolve(agentDir(), "pi-desktop-workspaces")) return new Map([["", base]]);
  const projects = (readJsonFile(join(agentDir(), "pi-desktop.json")).projects ?? {}) as Record<string, {parent?: string}>;
  const primary = Object.keys(projects).find(path => !projects[path]?.parent && basename(base).endsWith(workspaceSuffix(path)));
  if (!primary) throw new Error(t("Unregistered workspace", "未注册的工作区"));
  const members = new Set<string>();
  for (const path of Object.keys(projects)) {
    if (path !== primary && projects[path]?.parent !== primary) continue;
    const target = await realpath(path).catch(() => undefined);
    if (target) members.add(target);
  }
  const roots = new Map<string, string>();
  for await (const dirent of await opendir(base)) {
    if (!dirent.isSymbolicLink() || !allowed(dirent.name)) continue;
    const target = await realpath(join(base, dirent.name)).catch(() => "");
    if (members.has(target) && (await lstat(target)).isDirectory()) roots.set(dirent.name, target);
  }
  if (!roots.size) throw new Error(t("No registered project folders in this workspace", "此工作区中没有已注册的项目文件夹"));
  return roots;
}

export async function checkedPath(base: string, path: string, missing = false) {
  const t = envTranslator();
  let file = base;
  const parts = path ? path.split("/") : [];
  for (const [i, part] of parts.entries()) {
    if (!allowed(part)) throw new Error(t("Protected or invalid path", "受保护或无效的路径"));
    file = join(file, part);
    try {
      const stat = await lstat(file);
      if (stat.isSymbolicLink() || (!stat.isFile() && !stat.isDirectory()) || (stat.isFile() && stat.nlink > 1)) throw new Error(t("Links and special files are excluded", "不支持符号链接和特殊文件"));
    } catch (err) {
      if (!(missing && i === parts.length - 1 && (err as NodeJS.ErrnoException).code === "ENOENT")) throw err;
    }
  }
  return file;
}

async function preview(path: string): Promise<string> {
  const t = envTranslator();
  const file = await open(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0));
  try {
    if (!(await file.stat()).isFile()) throw new Error(t("Not a regular file", "不是普通文件"));
    const buffer = Buffer.alloc(32769);
    const { bytesRead } = await file.read(buffer);
    const data = buffer.subarray(0, bytesRead);
    if (data.includes(0)) throw new Error(t("Binary preview disabled", "不支持预览二进制文件"));
    return data.toString("utf8", 0, 32768) + (bytesRead > 32768 ? "\n… [32 KiB]" : "");
  } finally { await file.close(); }
}
async function confirm(ctx: ExtensionCommandContext, title: string, detail: string, t: Translator) {
  if (!ctx.hasUI || !(await ctx.ui.confirm(title, detail, { timeout: 90000 }))) throw new Error(t("Cancelled", "已取消"));
}
async function copyTree(source: string, target: string) {
  const t = envTranslator();
  const stat = await lstat(source);
  if (stat.isSymbolicLink() || (!stat.isFile() && !stat.isDirectory())) throw new Error(t("Links and special files are excluded", "不支持符号链接和特殊文件"));
  if (stat.isFile()) return copyFile(source, target, constants.COPYFILE_EXCL);
  await mkdir(target);
  for await (const item of await opendir(source)) {
    if (!allowed(item.name)) continue;
    await copyTree(join(source, item.name), join(target, item.name));
  }
}

export function gitPanel(pi: ExtensionAPI, config: HarnessOptions["workspace"]) {
  let root = "";
  return async (ctx: ExtensionCommandContext, action: string, input: string, t: Translator): Promise<Panel> => {
    if (!config.git || !ctx.isProjectTrusted()) throw new Error(t("Enable Git and trust the project", "请先启用 Git 并信任此项目"));
    const roots = await workspaceRoots(ctx.cwd);
    const multi = roots.size > 1;
    const folderRows = (): Row[] => [...roots.entries()].map(([label, folderPath]) => ({
      label,
      action: "git:select",
      value: label,
      detail: existsSync(join(folderPath, ".git")) ? "Git" : t("Not a Git repo", "非 Git 仓库"),
    }));
    if (action === "git:back") {
      root = "";
      if (multi) return {text:t("Choose a repository folder", "选择仓库文件夹"),root:"",rows:folderRows()};
    }
    if (action === "git:select") {
      if (!roots.has(input)) throw new Error(t("Unknown workspace folder", "未知的项目文件夹"));
      root = input;
    }
    if (multi && !root) return {text:t("Choose a repository folder", "选择仓库文件夹"), root:"", rows:folderRows()};
    if (!roots.has(root)) root = roots.keys().next().value!;
    const panelRoot = multi ? root : "";
    const cwd = roots.get(root)!;
    const row = (label:string, op:string, value="", detail=""):Row => ({label,action:`git:${op}`,value,detail});
    const git = async (...args: string[]) => {
      const result = await pi.exec("git", ["--no-pager", "--literal-pathspecs", "-c", "core.fsmonitor=false", ...args], {cwd,signal:ctx.signal,maxBuffer:262144,timeout:15000});
      if (result.truncated || result.killed) throw new Error(t("Git output exceeded 256 KiB or 15 s", "Git 输出超过 256 KiB 或超时 15 秒"));
      if (result.code !== 0) throw new Error(t(`Git ${args[0]} failed (${result.code})`, `Git ${args[0]} 执行失败（退出码 ${result.code}）`));
      return result.stdout;
    };
    let prefix = "";
    try {
      prefix = (await git("rev-parse","--show-prefix")).trim();
    } catch {
      return {
        text: t("This folder is not a Git repository", "当前目录不是 Git 仓库"),
        root: panelRoot,
        rows: [],
        actions: [],
      };
    }
    if (prefix) {
      return {
        text: t("Open the Git repository root folder to manage changes", "请打开 Git 仓库根目录以管理更改"),
        root: panelRoot,
        rows: [],
        actions: [],
      };
    }
    const relative = (value:string) => root && value.startsWith(`${root}/`) ? value.slice(root.length+1) : value;
    const [area, op="list"] = action.split(":");
    if (area === "git" && (op === "diff" || op === "index")) {
      const rel = relative(input);
      const file = await checkedPath(cwd,rel,true);
      const diff = (...opts:string[]) => git("diff","--no-ext-diff","--no-textconv","--no-color",...opts,"--",rel);
      const patch = op === "index" ? await diff("--cached") : await diff();
      const actions = [row(t("Back","返回"),"back-diff"),row(op === "index" ? t("Unstage","取消暂存") : t("Stage","暂存"),op === "index" ? "unstage":"stage",rel),...(op === "diff" ? [row(t("Discard changes","放弃更改"),"discard",rel)] : [])];
      if (patch) {
        const allLines = patch.split("\n");
        const rows = allLines.slice(0,1000).map(label=>({label,action:"line",value:""}));
        if (allLines.length > 1000) rows.push({label:t("… [truncated at 1000 lines]","… [仅显示前 1000 行]"),action:"text",value:""});
        return {text:rel,root:panelRoot,actions,rows};
      }
      try {
        const content = await preview(file);
        const allLines = content.split("\n");
        const rows = allLines.slice(0,1000).map(label=>({label,action:"text",value:""}));
        if (allLines.length > 1000) rows.push({label:t("… [truncated at 1000 lines]","… [仅显示前 1000 行]"),action:"text",value:""});
        return {text:rel,root:panelRoot,actions,rows};
      } catch {
        return {text:rel,root:panelRoot,actions,rows:[{label:t("Binary or non-text file preview is not available","无法预览二进制或非文本文件"),action:"text",value:""}]};
      }
    }
    if (area === "git" && (op === "commit-view" || op === "show")) {
      const hash = input.trim();
      if (!/^[0-9a-f]{7,40}$/i.test(hash)) throw new Error(t("Invalid commit", "无效的提交哈希"));
      const show = await git("show","--no-ext-diff","--no-textconv","--no-color","--format=fuller","--stat","--patch",hash,"--");
      const subject = (await git("log","-1","--pretty=%s",hash)).trim();
      const allLines = show.split("\n");
      const rows = allLines.slice(0,1000).map(label=>({label,action:"line",value:""}));
      if (allLines.length > 1000) rows.push({label:t("… [truncated at 1000 lines]","… [仅显示前 1000 行]"),action:"text",value:""});
      return {text:`${hash.slice(0,8)} · ${subject}`,root:panelRoot,actions:[row(t("Back","返回"),"back-diff")],rows};
    }
    if (area === "git" && op === "back-diff") return {...await list(t),root:panelRoot};
    const target = relative(input);
    if (area === "git" && ["stage","unstage","discard","stage-all","unstage-all","discard-all"].includes(op)) {
      if (op === "stage" || op === "unstage" || op === "discard") await checkedPath(cwd,target,true);
      if (op === "stage") await git("add","--",target);
      else if (op === "unstage") await git("reset","-q","--",target);
      else if (op === "stage-all") await git("add","-A","--",".");
      else if (op === "unstage-all") await git("reset","-q","--",".");
      else {
        await confirm(ctx,t("Discard changes?","放弃更改？"),op === "discard" ? target : t("Discard all unstaged changes and delete untracked files in this repository? This cannot be undone.","将放弃此仓库中的全部未暂存更改并删除未跟踪文件，此操作无法撤销。"),t);
        if (op === "discard") {
          const state = await git("status","--porcelain=v1","--no-renames","-z","--",target);
          if (state.startsWith("?? ")) {
            const item = await checkedPath(cwd,target,true);
            await rm(item,{recursive:true});
          } else {
            await git("checkout","--",target);
          }
        } else {
          await git("checkout","--",".");
        }
        if (op === "discard-all") {
          const paths = (await git("ls-files","--others","--exclude-standard","-z")).split("\0").filter(Boolean);
          for (const path of paths) {
            if (!path.split("/").every(allowed)) continue;
            const file = await checkedPath(cwd,path,true);
            const stat = await lstat(file).catch(()=>undefined);
            if (stat?.isFile()) await rm(file);
          }
        }
      }
      return list(t);
    }
    if (area === "git" && op === "commit") {
      const message = input.trim();
      if (!message || message.length > 8000) throw new Error(t("Enter a commit message","请输入提交说明"));
      await confirm(ctx,t("Commit staged changes?","提交已暂存的更改？"),message,t);
      await git("commit","-m",message,"--");
      return list(t);
    }
    return list(t);

    async function list(t:Translator):Promise<Panel> {
      const files = (await git("status","--porcelain=v1","--no-renames","-z","--untracked-files=all")).split("\0");
      const rows:Row[] = [];
      let staged = 0, changes = 0;
      for (const isStaged of [true,false]) {
        const group:Row[] = [];
        let count = 0;
        for (const item of files) {
          const name = item.slice(3), status = item[isStaged?0:1];
          if (!name || status === " " || (isStaged && status === "?") || !name.split("/").every(allowed)) continue;
          count += 1;
          if (group.length >= 150) continue;
          group.push(row(name,isStaged?"index":"diff",name,status === "?" ? "U" : status));
        }
        if (isStaged) staged = count; else changes = count;
        if (group.length) rows.push({label:isStaged?t("Staged Changes","已暂存的更改"):t("Changes","更改"),action:"group",value:isStaged?"index":"diff",detail:String(count)},...group);
      }
      const branch = (await git("branch","--show-current")).trim() || (await git("rev-parse","--short","--verify","--quiet","HEAD").catch(()=>"HEAD")).trim() || "HEAD";
      const commits:GitCommit[] = [];
      try {
        await git("rev-parse","--verify","--quiet","HEAD");
        const log = await git("log","-n","40","--date=short","--pretty=format:%H%x1f%h%x1f%s%x1f%an%x1f%ad%x1f%D%x1e");
        for (const entry of log.split("\x1e")) {
          const line = entry.replace(/^[\r\n]+|[\r\n]+$/g, "");
          if (!line) continue;
          const [hash, short, subject, author, date, decoration = ""] = line.split("\x1f");
          if (!hash || !short || subject === undefined) continue;
          const refs:GitRef[] = [];
          for (const raw of decoration.split(",").map(value => value.trim()).filter(Boolean)) {
            if (raw.startsWith("HEAD -> ")) refs.push({label:raw.slice(8),kind:"head"});
            else if (raw === "HEAD") refs.push({label:"HEAD",kind:"head"});
            else if (raw.startsWith("tag: ")) refs.push({label:raw.slice(5),kind:"tag"});
            else {
              const name = raw.includes(" -> ") ? raw.split(" -> ").pop()! : raw;
              refs.push({label:name,kind:name.includes("/") ? "remote" : "local"});
            }
          }
          commits.push({hash, short, subject, author: author ?? "", date: date ?? "", refs});
        }
      } catch { /* An initialized repository may not have a first commit yet. */ }
      const repo = basename(cwd);
      return {text:`${repo} · ${branch}`,root:panelRoot,rows,git:{repo,branch,staged,changes,commits},actions:[
        row(t("Stage all","全部暂存"),"stage-all"),row(t("Unstage all","全部取消暂存"),"unstage-all"),row(t("Discard all","全部放弃"),"discard-all"),row(staged?t("Commit staged","提交暂存"):t("Nothing staged","暂无已暂存更改"),"commit"),
      ]};
    }
  };
}

export function explorer(pi: ExtensionAPI, config: HarnessOptions["workspace"]) {
  const expanded = new Set<string>();
  let selected = "", clipboard:{path:string;cut:boolean}|undefined;
  return async (ctx:ExtensionCommandContext, action:string, input:string, t:Translator):Promise<Panel> => {
    if (!config.files || !ctx.isProjectTrusted()) throw new Error(t("Enable files and trust the project","请先启用文件管理并信任此项目"));
    const roots = await workspaceRoots(ctx.cwd);
    if (!selected) selected = roots.keys().next().value!;
    const [area,op="list"] = action.split(":");
    if (area !== "files") throw new Error(t("Unknown file action", "未知的文件操作"));
    if (action === "files" && input) throw new Error(t("Choose a file from the tree", "请从文件树中选择文件"));
    if (action === "files:select") {
      selected = input;
      const root = roots.has("") ? "" : input.split("/")[0];
      const cwd = roots.get(root);
      if (!cwd) throw new Error(t("Unknown workspace folder", "未知的项目文件夹"));
      await checkedPath(cwd,root ? input.slice(root.length+1) : input);
    }
    if (action === "files:open") {
      const root = roots.has("") ? "" : input.split("/")[0];
      const cwd = roots.get(root);
      if (!cwd) throw new Error(t("Unknown workspace folder", "未知的项目文件夹"));
      const relative = root ? input.slice(root.length+1) : input;
      return {text:await checkedPath(cwd,relative), rows:[], actions:[]};
    }
    if (action === "files:expand") {
      selected = input;
      if (expanded.has(input)) expanded.delete(input); else expanded.add(input);
    }
    if (["new","mkdir","rename","delete","copy","cut","paste"].includes(op)) {
      const root = roots.has("") ? "" : input.split("/")[0];
      const cwd = roots.get(root);
      if (!cwd) throw new Error(t("Unknown workspace folder", "未知的项目文件夹"));
      const relative = root ? input.slice(root.length+1) : input;
      if (!relative && ["rename","delete","copy","cut"].includes(op)) {
        throw new Error(t("Cannot modify a workspace root folder", "无法直接修改项目根目录"));
      }
      if (op === "paste") {
        if (!clipboard) throw new Error(t("Copy or cut a file first","请先复制或剪切文件"));
        const sourceRoot = roots.has("") ? "" : clipboard.path.split("/")[0];
        const sourceBase = roots.get(sourceRoot);
        if (!sourceBase) throw new Error(t("Clipboard source left the workspace", "剪贴板中的源路径已不在当前工作区"));
        const sourceRel = sourceRoot ? clipboard.path.slice(sourceRoot.length+1) : clipboard.path;
        const source = await checkedPath(sourceBase,sourceRel);
        const destination = await checkedPath(cwd,relative);
        if (!(await lstat(destination)).isDirectory() || source === destination || destination.startsWith(`${source}/`)) throw new Error(t("Invalid paste destination", "无效的粘贴目标位置"));
        const target = await checkedPath(cwd,pathOf(relative,basename(source)),true);
        if (clipboard.cut) { await rename(source,target); clipboard = undefined; }
        else await copyTree(source,target);
      } else if (op === "copy" || op === "cut") {
        await checkedPath(cwd,relative); clipboard = {path:input,cut:op === "cut"};
      } else {
        const file = await checkedPath(cwd,relative,op === "new" || op === "mkdir");
        if (op === "delete") { await confirm(ctx,t("Delete this item?","确定删除此项？"),relative,t); await rm(file,{recursive:true}); }
        if (op === "rename") {
          const name = ctx.hasUI && await ctx.ui.input(t("New name","新名称"),basename(file));
          if (name) { if (!allowed(name)) throw new Error(t("Invalid name", "名称无效")); await rename(file,await checkedPath(cwd,pathOf(dirname(relative) === "." ? "" : dirname(relative),name),true)); }
        }
        if (op === "new" || op === "mkdir") {
          const name = ctx.hasUI && await ctx.ui.input(op === "new" ? t("New file name","新文件名") : t("New folder name","新文件夹名"));
          if (name) {
            if (!allowed(name)) throw new Error(t("Invalid name", "名称无效"));
            try {
              if (op === "mkdir") await mkdir(join(file,name)); else await writeFile(join(file,name),"",{flag:"wx"});
            } catch (err) {
              if ((err as NodeJS.ErrnoException).code === "EEXIST") throw new Error(t("An item with that name already exists", "同名文件或文件夹已存在"));
              throw err;
            }
          }
        }
      }
    }
    const rows:Row[] = [];
    const visit = async (base:string, relativePath:string, path:string, depth:number) => {
      if (rows.length >= 300 || depth > 16) return;
      const items:Row[] = [];
      for await (const entry of await opendir(await checkedPath(base,relativePath))) {
        if (!allowed(entry.name) || !(entry.isFile() || entry.isDirectory())) continue;
        const value = pathOf(path,entry.name);
        items.push({label:entry.name,value,action:entry.isDirectory()?"files:expand":"files:select",detail:(entry.isDirectory()&&expanded.has(value)?"open":"")+(value===selected?" selected":"")});
        if (items.length === 300) break;
      }
      items.sort((a,b)=>Number(b.action==="files:expand")-Number(a.action==="files:expand")||a.label.localeCompare(b.label));
      for (const item of items) {
        if (rows.length >= 300) break;
        rows.push({...item,depth});
        if (item.action === "files:expand" && expanded.has(item.value)) await visit(base,pathOf(relativePath,item.label),item.value,depth+1);
      }
    };
    for (const [alias,base] of roots) {
      if (alias) rows.push({label:alias,action:"files:expand",value:alias,detail:(expanded.has(alias)?"open":"")+(selected===alias?" selected":"")});
      if (!alias || expanded.has(alias)) await visit(base,"",alias,alias?1:0);
    }
    if (selected && !rows.some(r=>r.value===selected)) selected = "";
    const selectedRoot = selected.split("/")[0];
    const selectedBase = roots.get(roots.has("")?"":selectedRoot);
    let previewText = "";
    let selectedIsDirectory = false;
    if (selectedBase) {
      const rel = roots.has("")?selected:selected.slice(selectedRoot.length+1);
      const stat = await lstat(await checkedPath(selectedBase,rel,true)).catch(()=>undefined);
      selectedIsDirectory = !!stat?.isDirectory();
      if (stat?.isFile()) previewText = await preview(await checkedPath(selectedBase,rel));
    }
    const actions: Row[] = [];
    if (selected) {
      if (selectedIsDirectory) actions.push(
        {label:t("New file","新建文件"),action:"files:new",value:selected},
        {label:t("New folder","新建文件夹"),action:"files:mkdir",value:selected},
      );
      actions.push(
        {label:t("Open","打开"),action:"files:open",value:selected},{label:t("Rename","重命名"),action:"files:rename",value:selected},
        {label:t("Copy","复制"),action:"files:copy",value:selected},{label:t("Cut","剪切"),action:"files:cut",value:selected},
      );
      if (selectedIsDirectory) actions.push({label:t("Paste","粘贴"),action:"files:paste",value:selected});
      actions.push({label:t("Delete","删除"),action:"files:delete",value:selected});
    } else if (roots.has("")) {
      actions.push(
        {label:t("New file","新建文件"),action:"files:new",value:""},
        {label:t("New folder","新建文件夹"),action:"files:mkdir",value:""},
      );
    }
    return {text:previewText,rows,actions};
  };
}

// Kept for standalone Pi /workspace command and backwards-compatible imports.
const standaloneGit = new WeakMap<ExtensionAPI, ReturnType<typeof gitPanel>>();
const standaloneFiles = new WeakMap<ExtensionAPI, ReturnType<typeof explorer>>();
export async function workspacePanel(pi:ExtensionAPI,ctx:ExtensionCommandContext,config:HarnessOptions["workspace"],action:string,input:string,t:Translator):Promise<Panel> {
  if (action.startsWith("git")) {
    if (!standaloneGit.has(pi)) standaloneGit.set(pi,gitPanel(pi,config));
    return standaloneGit.get(pi)!(ctx,action,input,t);
  }
  if (!standaloneFiles.has(pi)) standaloneFiles.set(pi,explorer(pi,config));
  return standaloneFiles.get(pi)!(ctx,action,input,t);
}
export default function workspace(pi:ExtensionAPI) {
  const options = readHarness().workspace;
  const files = explorer(pi,options), git = gitPanel(pi,options);
  pi.registerCommand("workspace",{description:"Browse files or Git",handler:async(args,ctx)=>{
    if (!ctx.hasUI) throw new Error("Workspace requires UI");
    let action=args.trim()||await ctx.ui.select("Workspace",(["files","git"] as const).filter(k=>options[k]));
    let input="";
    while(action&&input!==undefined){const panel=action.startsWith("git")?await git(ctx,action,input,en=>en):await files(ctx,action,input,en=>en);if(!panel.rows?.length){ctx.ui.notify(panel.text);break;}const labels=panel.rows.filter(r=>r.action!=="group").map(r=>r.label);const selected=await ctx.ui.select(panel.text,labels);if(!selected)break;const next=panel.rows.find(r=>r.label===selected);action=next!.action;input=next!.value;}
  }});
}
