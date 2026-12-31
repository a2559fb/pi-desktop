import { homedir } from "node:os";
import { basename, isAbsolute, normalize, resolve } from "node:path";

/**
 * Best-effort command-content classification for Pi tool calls.
 *
 * This is deliberately not a shell sandbox. It parses common shell syntax so
 * readable commands (lists, pipes, redirects, wrappers and simple nested
 * shells) can be classified by content instead of treating every bash call as
 * one opaque operation. Dynamic, unparseable or broad destructive commands
 * escalate instead of being silently auto-approved.
 */
export interface ShellAnalysis {
  reads: string[];
  writes: string[];
  highRisk: boolean;
  readOnly: boolean;
  reasons: string[];
  parseError: boolean;
}

interface Word {
  value: string;
  dynamic: boolean;
}

type Token =
  | { kind: "word"; word: Word }
  | { kind: "op"; value: string }
  | { kind: "redir"; value: string };

interface Redirect {
  op: string;
  target: Word;
}

interface Segment {
  words: Word[];
  redirects: Redirect[];
  pipeFromPrev: boolean;
}

const DEVICE_SINKS = new Set(["/dev/null", "/dev/stdout", "/dev/stderr"]);
const SYSTEM_BROAD = new Set(["/", "/*", "~", "~/", "~/*", ".", "./", "./*", "..", "../", "../*", "*", ".*"]);
const SAFE_NO_FS = new Set([
  "echo", "printf", "true", "false", ":", "sleep", "date", "pwd", "whoami", "id",
  "uname", "which", "whereis", "type", "test", "[", "[[", "basename", "dirname",
  "expr", "seq", "yes", "clear", "tput",
]);
const READ_ONLY_COMMANDS = new Set([
  "cat", "tac", "head", "tail", "less", "more", "nl", "wc", "sort", "uniq", "cut",
  "tr", "grep", "egrep", "fgrep", "rg", "ag", "tree", "ls", "stat", "file", "du",
  "df", "md5sum", "sha1sum", "sha256sum", "sha512sum", "diff", "comm", "cmp", "jq",
  "yq", "xxd", "hexdump", "strings", "readlink", "realpath", "find", "fd",
]);
const SHELLS = new Set(["sh", "bash", "zsh", "dash", "ksh", "fish", "pwsh", "powershell", "cmd"]);
const PRIVILEGE_COMMANDS = new Set(["sudo", "doas", "su", "pkexec"]);
const SYSTEM_COMMANDS = new Set([
  "fdisk", "sfdisk", "parted", "gdisk", "wipefs", "shred", "shutdown", "reboot",
  "poweroff", "halt", "init", "telinit", "mount", "umount", "insmod", "rmmod",
  "modprobe",
]);
const PACKAGE_MANAGERS = new Set(["npm", "pnpm", "yarn", "bun", "pip", "pip3", "uv", "poetry", "cargo", "go", "gem", "composer"]);
const NETWORK_COMMANDS = new Set(["curl", "wget", "http", "https"]);
const ARCHIVE_COMMANDS = new Set(["tar", "unzip", "zip", "7z", "gzip", "gunzip", "bzip2", "xz"]);
const INTERPRETERS = new Set(["node", "deno", "bun", "python", "python3", "perl", "ruby", "php", "lua"]);
const SELF_HANDLED_PATHS = new Set([
  "rm", "rmdir", "touch", "mkdir", "mkfifo", "truncate", "tee", "cp", "install",
  "mv", "ln", "chmod", "chown", "chgrp", "dd", "sed", "grep", "egrep", "fgrep",
  "rg", "ag", "find", "fd", "git", "curl", "wget", "http", "https", "tar", "unzip",
  "zip", "7z", "gzip", "gunzip", "bzip2", "xz",
]);

function expandHome(value: string, home: string): string {
  if (value === "~") return home;
  if (value.startsWith("~/") || value.startsWith("~\\")) return resolve(home, value.slice(2));
  return value;
}

function pathFromWord(value: string, cwd: string, home: string): string {
  const expanded = expandHome(value, home);
  return normalize(isAbsolute(expanded) ? expanded : resolve(cwd, expanded));
}

function commandBase(value: string): string {
  return basename(value.replace(/\\/g, "/")).toLowerCase();
}

function isAssignment(value: string): boolean {
  return /^[A-Za-z_][A-Za-z0-9_]*=/.test(value);
}

function isPathLike(value: string): boolean {
  if (!value || value.startsWith("-")) return false;
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(value) || /^[^/@\s]+@[^:/\s]+:/.test(value)) return false;
  return value.startsWith("/") || value.startsWith("./") || value.startsWith("../")
    || value.startsWith("~") || /^[A-Za-z]:[\\/]/.test(value) || value.includes("/") || value.includes("\\");
}

function nonOptionArgs(words: Word[], optionsWithValue: Set<string> = new Set()): Word[] {
  const out: Word[] = [];
  let endOptions = false;
  for (let i = 0; i < words.length; i += 1) {
    const word = words[i]!;
    if (!endOptions && word.value === "--") {
      endOptions = true;
      continue;
    }
    if (!endOptions && word.value.startsWith("-") && word.value !== "-") {
      if (optionsWithValue.has(word.value) && i + 1 < words.length) i += 1;
      continue;
    }
    out.push(word);
  }
  return out;
}

function optionValue(words: Word[], names: Set<string>): Word | undefined {
  for (let i = 0; i < words.length; i += 1) {
    const value = words[i]!.value;
    if (names.has(value)) return words[i + 1];
    for (const name of names) {
      if (value.startsWith(`${name}=`)) return { value: value.slice(name.length + 1), dynamic: words[i]!.dynamic };
    }
  }
  return undefined;
}

function hasFlag(words: Word[], matcher: (value: string) => boolean): boolean {
  return words.some((word) => word.value.startsWith("-") && matcher(word.value));
}

function hasShortFlag(words: Word[], flag: string): boolean {
  return words.some((word) => word.value.startsWith("-") && !word.value.startsWith("--") && word.value.slice(1).includes(flag));
}

function readUntilBalanced(src: string, start: number, open: string, close: string): { inner: string; end: number; closed: boolean } {
  let depth = 1;
  let quote: "'" | '"' | "`" | undefined;
  let escaped = false;
  for (let i = start; i < src.length; i += 1) {
    const ch = src[i]!;
    if (escaped) {
      escaped = false;
      continue;
    }
    if (quote) {
      if (ch === "\\" && quote !== "'") escaped = true;
      else if (ch === quote) quote = undefined;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === "`") {
      quote = ch;
      continue;
    }
    if (ch === "\\") {
      escaped = true;
      continue;
    }
    if (ch === open) depth += 1;
    else if (ch === close) {
      depth -= 1;
      if (depth === 0) return { inner: src.slice(start, i), end: i + 1, closed: true };
    }
  }
  return { inner: src.slice(start), end: src.length, closed: false };
}

function lex(src: string, cwd: string, home: string, onSub: (inner: string) => void): { tokens: Token[]; parseError: boolean } {
  const tokens: Token[] = [];
  let current: Word | undefined;
  let parseError = false;
  let i = 0;

  const start = (): Word => {
    if (!current) current = { value: "", dynamic: false };
    return current;
  };
  const pushWord = () => {
    if (current) {
      tokens.push({ kind: "word", word: current });
      current = undefined;
    }
  };
  const appendVariable = (cur: Word) => {
    if (src.startsWith("${", i)) {
      const end = src.indexOf("}", i + 2);
      if (end < 0) {
        cur.dynamic = true;
        i = src.length;
        return;
      }
      const name = src.slice(i + 2, end);
      if (name === "HOME") cur.value += home;
      else if (name === "PWD") cur.value += cwd;
      else cur.dynamic = true;
      i = end + 1;
      return;
    }
    if (src[i + 1] === "(") {
      if (src[i + 2] === "(") {
        const end = src.indexOf("))", i + 3);
        cur.dynamic = true;
        i = end < 0 ? src.length : end + 2;
        return;
      }
      const parsed = readUntilBalanced(src, i + 2, "(", ")");
      if (!parsed.closed) parseError = true;
      else onSub(parsed.inner);
      cur.dynamic = true;
      i = parsed.end;
      return;
    }
    const match = /^([A-Za-z_][A-Za-z0-9_]*|[0-9?$#@*!-])/.exec(src.slice(i + 1));
    if (!match) {
      cur.value += "$";
      i += 1;
      return;
    }
    const name = match[1]!;
    if (name === "HOME") cur.value += home;
    else if (name === "PWD") cur.value += cwd;
    else cur.dynamic = true;
    i += 1 + name.length;
  };

  while (i < src.length) {
    const ch = src[i]!;
    if (ch === "\\" && src[i + 1] === "\n") {
      i += 2;
      continue;
    }
    if (ch === " " || ch === "\t" || ch === "\r") {
      pushWord();
      i += 1;
      continue;
    }
    if (ch === "\n") {
      pushWord();
      tokens.push({ kind: "op", value: "\n" });
      i += 1;
      continue;
    }
    if (ch === "#" && !current) {
      while (i < src.length && src[i] !== "\n") i += 1;
      continue;
    }

    if (current && /^\d+$/.test(current.value) && (ch === ">" || ch === "<")) {
      current = undefined;
    }

    // Process substitution is part of a word, not a plain redirection.
    if ((ch === "<" || ch === ">") && src[i + 1] === "(") {
      const parsed = readUntilBalanced(src, i + 2, "(", ")");
      if (!parsed.closed) parseError = true;
      else onSub(parsed.inner);
      start().dynamic = true;
      i = parsed.end;
      continue;
    }

    if (ch === ">" || ch === "<" || (ch === "&" && src[i + 1] === ">")) {
      pushWord();
      let op = ch;
      if (ch === "&") {
        op = "&>";
        i += 2;
      } else {
        const rest = src.slice(i);
        const three = rest.slice(0, 3);
        const two = rest.slice(0, 2);
        if (three === "<<<") {
          op = "<<<";
          i += 3;
        } else if (["<<", ">>", ">&", "<&", "<>", ">|"].includes(two)) {
          op = two;
          i += 2;
        } else {
          i += 1;
        }
      }
      tokens.push({ kind: "redir", value: op });
      continue;
    }

    if (ch === ";" || ch === "|" || ch === "&" || ch === "(" || ch === ")") {
      pushWord();
      const two = src.slice(i, i + 2);
      if (["||", "&&", ";;", "|&"].includes(two)) {
        tokens.push({ kind: "op", value: two });
        i += 2;
      } else {
        tokens.push({ kind: "op", value: ch });
        i += 1;
      }
      continue;
    }
    if (!current && ch === "{" && (i + 1 >= src.length || /\s|[;|&]/.test(src[i + 1]!))) {
      tokens.push({ kind: "op", value: "{" });
      i += 1;
      continue;
    }
    if (!current && ch === "}") {
      tokens.push({ kind: "op", value: "}" });
      i += 1;
      continue;
    }

    if (ch === "'") {
      const cur = start();
      i += 1;
      let closed = false;
      while (i < src.length) {
        if (src[i] === "'") {
          i += 1;
          closed = true;
          break;
        }
        cur.value += src[i];
        i += 1;
      }
      if (!closed) parseError = true;
      continue;
    }
    if (ch === '"') {
      const cur = start();
      i += 1;
      let closed = false;
      while (i < src.length) {
        const c = src[i]!;
        if (c === '"') {
          i += 1;
          closed = true;
          break;
        }
        if (c === "\\") {
          const next = src[i + 1];
          if (next === "\n") {
            i += 2;
            continue;
          }
          if (next === "$" || next === "`" || next === '"' || next === "\\") {
            cur.value += next;
            i += 2;
            continue;
          }
          cur.value += c;
          i += 1;
          continue;
        }
        if (c === "`") {
          const end = src.indexOf("`", i + 1);
          if (end < 0) {
            parseError = true;
            i = src.length;
          } else {
            onSub(src.slice(i + 1, end));
            cur.dynamic = true;
            i = end + 1;
          }
          continue;
        }
        if (c === "$") {
          appendVariable(cur);
          continue;
        }
        cur.value += c;
        i += 1;
      }
      if (!closed) parseError = true;
      continue;
    }
    if (ch === "`") {
      const cur = start();
      const end = src.indexOf("`", i + 1);
      if (end < 0) {
        parseError = true;
        i = src.length;
      } else {
        onSub(src.slice(i + 1, end));
        cur.dynamic = true;
        i = end + 1;
      }
      continue;
    }
    if (ch === "$") {
      appendVariable(start());
      continue;
    }
    if (ch === "\\") {
      const cur = start();
      if (i + 1 < src.length) cur.value += src[i + 1];
      else parseError = true;
      i += 2;
      continue;
    }
    start().value += ch;
    i += 1;
  }
  pushWord();
  return { tokens, parseError };
}

function analyzeOne(src: string, startCwd: string, home: string, depth: number): ShellAnalysis {
  const reads = new Set<string>();
  const writes = new Set<string>();
  const reasons: string[] = [];
  let highRisk = false;
  let parseError = false;
  let readOnly = true;
  let sawCommand = false;

  const addHigh = (reason: string) => {
    highRisk = true;
    if (!reasons.includes(reason)) reasons.push(reason);
  };
  const addRead = (path: string) => {
    if (!DEVICE_SINKS.has(path)) reads.add(path);
  };
  const addWrite = (path: string) => {
    if (DEVICE_SINKS.has(path)) return;
    readOnly = false;
    writes.add(path);
  };
  const addPath = (word: Word, access: "read" | "write", baseCwd: string, reason = "dynamic path") => {
    if (word.dynamic) {
      addHigh(reason);
      if (access === "write") readOnly = false;
      return;
    }
    if (!word.value || word.value === "-") return;
    const resolved = pathFromWord(word.value, baseCwd, home);
    if (access === "read") addRead(resolved);
    else addWrite(resolved);
  };
  const addImplicitWrite = (baseCwd: string) => addWrite(normalize(baseCwd));
  const merge = (result: ShellAnalysis) => {
    for (const path of result.reads) addRead(path);
    for (const path of result.writes) addWrite(path);
    if (result.highRisk) highRisk = true;
    for (const reason of result.reasons) if (!reasons.includes(reason)) reasons.push(reason);
    if (result.parseError) parseError = true;
    if (!result.readOnly) readOnly = false;
  };
  const analyzeNested = (inner: string, nestedCwd: string) => {
    if (depth >= 6) {
      addHigh("nested shell depth limit");
      return;
    }
    merge(analyzeOne(inner, nestedCwd, home, depth + 1));
  };

  const analyzeWords = (words: Word[], baseCwd: string): string => {
    const localArgs = [...words];
    while (localArgs.length && isAssignment(localArgs[0]!.value)) localArgs.shift();
    if (!localArgs.length) return baseCwd;

    let cmdWord = localArgs[0]!;
    let args = localArgs.slice(1);
    let cmd = commandBase(cmdWord.value);

    const unwrap = (): boolean => {
      if (cmd === "env") {
        const rest = [...args];
        while (rest.length) {
          const v = rest[0]!.value;
          if (v === "--") {
            rest.shift();
            break;
          }
          if (v.startsWith("-") && v !== "-") {
            rest.shift();
            if (["-u", "-C", "--unset", "--chdir"].includes(v) && rest.length) rest.shift();
            continue;
          }
          if (isAssignment(v)) {
            rest.shift();
            continue;
          }
          break;
        }
        if (!rest.length) return false;
        cmdWord = rest[0]!;
        args = rest.slice(1);
        cmd = commandBase(cmdWord.value);
        return true;
      }
      if (["command", "exec", "nohup", "time"].includes(cmd)) {
        const rest = [...args];
        while (rest.length && rest[0]!.value.startsWith("-") && rest[0]!.value !== "-") {
          const flag = rest.shift()!.value;
          if (flag === "-a" && rest.length) rest.shift();
        }
        if (!rest.length) return false;
        cmdWord = rest[0]!;
        args = rest.slice(1);
        cmd = commandBase(cmdWord.value);
        return true;
      }
      if (cmd === "nice") {
        const rest = [...args];
        while (rest.length && rest[0]!.value.startsWith("-")) rest.shift();
        if (!rest.length) return false;
        cmdWord = rest[0]!;
        args = rest.slice(1);
        cmd = commandBase(cmdWord.value);
        return true;
      }
      if (cmd === "timeout") {
        const rest = [...args];
        while (rest.length && rest[0]!.value.startsWith("-")) {
          const flag = rest.shift()!.value;
          if (["-s", "-k", "--signal", "--kill-after"].includes(flag) && rest.length) rest.shift();
        }
        if (rest.length) rest.shift();
        if (!rest.length) return false;
        cmdWord = rest[0]!;
        args = rest.slice(1);
        cmd = commandBase(cmdWord.value);
        return true;
      }
      if (cmd === "xargs") {
        const rest = [...args];
        while (rest.length && rest[0]!.value.startsWith("-")) {
          const flag = rest.shift()!.value;
          if (["-I", "-n", "-P", "-L", "-s", "-d", "-E", "-a"].includes(flag) && rest.length) rest.shift();
        }
        if (!rest.length) return false;
        cmdWord = rest[0]!;
        args = rest.slice(1);
        cmd = commandBase(cmdWord.value);
        return true;
      }
      return false;
    };
    for (let guard = 0; guard < 8 && unwrap(); guard += 1) { /* unwrap */ }
    if (!cmdWord || cmdWord.dynamic) {
      addHigh("dynamic command executable");
      addImplicitWrite(baseCwd);
      return baseCwd;
    }

    sawCommand = true;
    if (PRIVILEGE_COMMANDS.has(cmd)) addHigh("privilege escalation");
    if (SYSTEM_COMMANDS.has(cmd) || cmd.startsWith("mkfs")) addHigh("system or disk operation");
    if (cmd === "eval") addHigh("dynamic shell evaluation");

    if (!SELF_HANDLED_PATHS.has(cmd)) {
      for (const arg of args) {
        if (!arg.dynamic && isPathLike(arg.value)) addPath(arg, "read", baseCwd);
      }
    }

    if (cmd === "cd" || cmd === "pushd") {
      const target = nonOptionArgs(args)[0];
      if (!target) {
        addRead(home);
        return home;
      }
      if (target.dynamic) {
        addHigh("dynamic directory change");
        addImplicitWrite(baseCwd);
        return baseCwd;
      }
      const resolved = pathFromWord(target.value, baseCwd, home);
      addRead(resolved);
      return resolved;
    }
    if (cmd === "popd") {
      addHigh("unresolved directory stack change");
      addImplicitWrite(baseCwd);
      return baseCwd;
    }

    if (SHELLS.has(cmd)) {
      const flagIndex = args.findIndex((arg) => ["-c", "-Command", "/C", "-command"].includes(arg.value));
      if (flagIndex >= 0) {
        const inner = args[flagIndex + 1];
        if (!inner || inner.dynamic) addHigh("dynamic nested shell command");
        else analyzeNested(inner.value, baseCwd);
        return baseCwd;
      }
      const script = nonOptionArgs(args)[0];
      if (script) {
        addPath(script, "read", baseCwd);
        addImplicitWrite(baseCwd);
      } else {
        readOnly = false;
      }
      return baseCwd;
    }

    if (cmd === "rm") {
      readOnly = false;
      for (const target of nonOptionArgs(args)) {
        if (target.dynamic) {
          addHigh("dynamic delete target");
          continue;
        }
        const value = target.value.trim();
        if (SYSTEM_BROAD.has(value) || value === "*" || value === "./*" || value === "../*") {
          addHigh("broad or destructive delete");
        }
        addPath(target, "write", baseCwd, "dynamic delete target");
      }
      if (!nonOptionArgs(args).length) addHigh("delete without target");
      return baseCwd;
    }
    if (["rmdir", "touch", "mkdir", "mkfifo", "truncate"].includes(cmd)) {
      readOnly = false;
      const targets = nonOptionArgs(args, new Set(["-m", "-d", "-r", "-s", "--mode", "--reference", "--size"]));
      for (const target of targets) addPath(target, "write", baseCwd);
      return baseCwd;
    }
    if (cmd === "tee") {
      readOnly = false;
      for (const target of nonOptionArgs(args)) addPath(target, "write", baseCwd);
      return baseCwd;
    }
    if (cmd === "cp" || cmd === "install") {
      readOnly = false;
      const targetDir = optionValue(args, new Set(["-t", "--target-directory"]));
      if (targetDir) {
        addPath(targetDir, "write", baseCwd);
        for (const source of nonOptionArgs(args, new Set(["-t", "--target-directory", "--backup", "-m", "-o", "-g"]))) addPath(source, "read", baseCwd);
        return baseCwd;
      }
      const targets = nonOptionArgs(args, new Set(["--backup", "-m", "-o", "-g"]));
      if (targets.length >= 2) {
        for (const source of targets.slice(0, -1)) addPath(source, "read", baseCwd);
        addPath(targets.at(-1)!, "write", baseCwd);
      } else if (targets.length === 1) {
        addPath(targets[0]!, "write", baseCwd);
      }
      return baseCwd;
    }
    if (cmd === "mv") {
      readOnly = false;
      const targetDir = optionValue(args, new Set(["-t", "--target-directory"]));
      if (targetDir) {
        addPath(targetDir, "write", baseCwd);
        for (const source of nonOptionArgs(args, new Set(["-t", "--target-directory", "--backup"]))) {
          addPath(source, "write", baseCwd);
          addPath(source, "read", baseCwd);
        }
        return baseCwd;
      }
      const targets = nonOptionArgs(args, new Set(["--backup"]));
      if (targets.length >= 2) {
        for (const source of targets.slice(0, -1)) {
          addPath(source, "write", baseCwd);
          addPath(source, "read", baseCwd);
        }
        addPath(targets.at(-1)!, "write", baseCwd);
      }
      return baseCwd;
    }
    if (cmd === "ln") {
      readOnly = false;
      const targets = nonOptionArgs(args, new Set(["-t", "--target-directory"]));
      if (targets.length >= 2) {
        for (const source of targets.slice(0, -1)) addPath(source, "read", baseCwd);
        addPath(targets.at(-1)!, "write", baseCwd);
      }
      return baseCwd;
    }
    if (["chmod", "chown", "chgrp"].includes(cmd)) {
      readOnly = false;
      const targets = nonOptionArgs(args, new Set(["--reference"]));
      const operands = targets.length > 1 ? targets.slice(1) : [];
      for (const target of operands) {
        if (!target.dynamic) {
          const value = target.value.trim();
          if (SYSTEM_BROAD.has(value) || value.startsWith("~/") || value.startsWith("/usr") || value.startsWith("/etc") || value.startsWith("/var")) {
            addHigh("broad permission or ownership change");
          }
        }
        addPath(target, "write", baseCwd);
      }
      return baseCwd;
    }
    if (cmd === "dd") {
      readOnly = false;
      for (const arg of args) {
        if (arg.dynamic) {
          addHigh("dynamic dd path");
          continue;
        }
        for (const part of arg.value.split(/\s+/)) {
          if (part.startsWith("if=")) addPath({ value: part.slice(3), dynamic: false }, "read", baseCwd);
          if (part.startsWith("of=")) {
            if (part.slice(3).startsWith("/dev/")) addHigh("raw device write");
            addPath({ value: part.slice(3), dynamic: false }, "write", baseCwd);
          }
        }
      }
      return baseCwd;
    }
    if (cmd === "sed") {
      const inPlace = args.some((arg) => arg.value === "-i" || arg.value.startsWith("-i") || arg.value === "--in-place" || arg.value.startsWith("--in-place="));
      const hasExplicitScript = !!optionValue(args, new Set(["-e", "--expression", "-f", "--file"]));
      const positional = nonOptionArgs(args, new Set(["-e", "--expression", "-f", "--file", "-l"]));
      const files = hasExplicitScript ? positional : positional.slice(1);
      for (const file of files) addPath(file, inPlace ? "write" : "read", baseCwd);
      if (inPlace) readOnly = false;
      return baseCwd;
    }
    if (["grep", "egrep", "fgrep", "rg", "ag"].includes(cmd)) {
      const positional = nonOptionArgs(args, new Set(["-e", "--regexp", "-f", "--file", "-A", "-B", "-C", "--after-context", "--before-context", "--context", "-g", "--glob", "--include", "-t", "--type"]));
      const explicitPattern = optionValue(args, new Set(["-e", "--regexp", "-f", "--file"]));
      const files = explicitPattern ? positional : positional.slice(1);
      for (const file of files) addPath(file, "read", baseCwd);
      return baseCwd;
    }
    if (cmd === "find" || cmd === "fd") {
      const positional = nonOptionArgs(args);
      const root = positional[0] ?? { value: baseCwd, dynamic: false };
      addPath(root, "read", baseCwd);
      const writeExpr = args.some((arg) => ["-delete", "-fprint", "-fprint0", "-fprintf", "-fls"].includes(arg.value));
      if (writeExpr) {
        readOnly = false;
        addPath(root, "write", baseCwd);
        if (!root.dynamic && SYSTEM_BROAD.has(root.value.trim())) addHigh("broad recursive delete or write");
      }
      const execIndex = args.findIndex((arg) => ["-exec", "-execdir", "-ok"].includes(arg.value));
      if (execIndex >= 0) {
        const rest = args.slice(execIndex + 1);
        const end = rest.findIndex((arg) => arg.value === ";" || arg.value === "+");
        const inner = end >= 0 ? rest.slice(0, end) : rest;
        if (inner.length) {
          const beforeWrites = writes.size;
          const beforeReadOnly = readOnly;
          analyzeWords(inner, baseCwd);
          if (writes.size > beforeWrites || (beforeReadOnly && !readOnly)) {
            addPath(root, "write", baseCwd);
            if (!root.dynamic && SYSTEM_BROAD.has(root.value.trim())) addHigh("broad find -exec write");
          }
        } else {
          addHigh("unresolved find -exec command");
        }
      }
      return baseCwd;
    }
    if (cmd === "git") return runGit(args, baseCwd);

    if (PACKAGE_MANAGERS.has(cmd)) {
      const first = nonOptionArgs(args)[0]?.value ?? "";
      const readActions = new Set(["test", "t", "lint", "run", "run-script", "build", "check", "typecheck", "start", "list", "ls", "view", "show", "info", "why", "outdated", "audit", "version", "--version", "-v", "help"]);
      const mutating = !readActions.has(first);
      const publish = ["publish", "unpublish"].includes(first);
      const globalInstall = hasShortFlag(args, "g") || args.some((arg) => arg.value === "--global");
      if (publish || globalInstall) addHigh("global or published package operation");
      if (mutating) addImplicitWrite(baseCwd);
      return baseCwd;
    }
    if (NETWORK_COMMANDS.has(cmd)) {
      const out = optionValue(args, new Set(["-o", "--output", "-O", "--output-document"]));
      if (out) addPath(out, "write", baseCwd);
      if (args.some((arg) => arg.value === "-O" || arg.value === "--remote-name" || arg.value === "--output-document")) addImplicitWrite(baseCwd);
      return baseCwd;
    }
    if (ARCHIVE_COMMANDS.has(cmd)) {
      const dir = optionValue(args, new Set(["-C", "-d", "--directory"]));
      if (dir) addPath(dir, "write", baseCwd);
      if (cmd === "tar") {
        for (const arg of args) {
          if (arg.value.startsWith("--file=")) addPath({ value: arg.value.slice(7), dynamic: arg.dynamic }, "read", baseCwd);
        }
        const f = optionValue(args, new Set(["-f", "--file"]));
        if (f && !f.value.startsWith("-")) addPath(f, "read", baseCwd);
      }
      if (args.some((arg) => ["-x", "--extract", "x", "xf"].includes(arg.value))) addImplicitWrite(baseCwd);
      return baseCwd;
    }
    if (INTERPRETERS.has(cmd) || /^python3(?:\.[0-9]+)?$/.test(cmd)) {
      const inline = hasShortFlag(args, "c") || args.some((arg) => ["-e", "-m"].includes(arg.value));
      if (!inline) {
        const script = nonOptionArgs(args, new Set(["-m"]))[0];
        if (script) addPath(script, "read", baseCwd);
      }
      addImplicitWrite(baseCwd);
      return baseCwd;
    }
    if (["make", "cmake", "ninja", "gradle", "gradlew", "mvn", "mvnw", "dotnet"].includes(cmd)) {
      addImplicitWrite(baseCwd);
      return baseCwd;
    }
    if (["ls", "stat", "cat", "head", "tail", "wc"].includes(cmd)) {
      for (const arg of nonOptionArgs(args, new Set(["-n", "-c"]))) addPath(arg, "read", baseCwd);
      return baseCwd;
    }
    if (READ_ONLY_COMMANDS.has(cmd)) {
      const positional = nonOptionArgs(args, new Set(["-n", "-c", "-m", "--max-count", "-A", "-B", "-C"]));
      for (const arg of positional) {
        if (!arg.dynamic && isPathLike(arg.value)) addPath(arg, "read", baseCwd);
      }
      return baseCwd;
    }
    if (SAFE_NO_FS.has(cmd)) return baseCwd;

    addImplicitWrite(baseCwd);
    return baseCwd;
  };

  const runGit = (args: Word[], baseCwd: string): string => {
    let cwd = baseCwd;
    const rest = [...args];
    while (rest.length && rest[0]!.value.startsWith("-")) {
      const flag = rest.shift()!.value;
      if (["-C", "--git-dir", "--work-tree"].includes(flag) && rest.length) {
        const target = rest.shift()!;
        if (flag === "-C") {
          if (target.dynamic) addHigh("dynamic git working directory");
          else cwd = pathFromWord(target.value, cwd, home);
          addPath(target, "read", baseCwd);
        } else {
          addPath(target, "write", cwd);
        }
      } else if (flag.startsWith("-C") && flag.length > 2) {
        const target = { value: flag.slice(2), dynamic: false };
        cwd = pathFromWord(target.value, cwd, home);
        addPath(target, "read", baseCwd);
      }
    }
    const sub = rest.shift()?.value ?? "";
    const subArgs = rest;
    const mutating = new Set([
      "push", "commit", "merge", "rebase", "cherry-pick", "revert", "stash", "pull",
      "fetch", "tag", "branch", "checkout", "switch", "restore", "reset", "clean",
      "add", "apply", "am", "init", "clone", "rm", "mv",
    ]);
    if (sub === "push" && subArgs.some((arg) => ["--force", "-f"].includes(arg.value) || arg.value.startsWith("--force-with-lease"))) {
      addHigh("force push");
    }
    if (sub === "reset" && subArgs.some((arg) => arg.value === "--hard")) addHigh("hard reset");
    if (sub === "clean" && hasShortFlag(subArgs, "f")) addHigh("forced Git clean");
    if (["filter-branch", "filter-repo"].includes(sub)) addHigh("history rewrite");
    if (sub === "reflog" && subArgs.some((arg) => ["expire", "delete"].includes(arg.value))) addHigh("history deletion");
    if (sub === "branch" && (subArgs.some((arg) => ["-D", "--delete"].includes(arg.value)) || hasShortFlag(subArgs, "d"))) {
      addHigh("branch deletion");
    }
    if (sub === "checkout" && subArgs.some((arg) => arg.value === "." || arg.value === "--")) addHigh("destructive checkout");
    if (sub === "restore" && subArgs.some((arg) => arg.value === "." || arg.value === ":/")) addHigh("destructive restore");
    if (mutating.has(sub)) {
      readOnly = false;
      addImplicitWrite(cwd);
    }
    if (sub === "clone" && subArgs.length) addPath(subArgs.at(-1)!, "write", cwd);
    if (sub === "rm" || sub === "mv") {
      const targets = nonOptionArgs(subArgs);
      for (const arg of targets) addPath(arg, "write", cwd);
    }
    if (sub === "apply" || sub === "am") {
      for (const arg of nonOptionArgs(subArgs)) addPath(arg, "read", cwd);
    }
    return cwd;
  };

  const lexed = lex(src, startCwd, home, (inner) => analyzeNested(inner, startCwd));
  if (lexed.parseError) {
    parseError = true;
    addHigh("unparseable shell syntax");
  }
  const segments: Segment[] = [];
  let words: Word[] = [];
  let redirects: Redirect[] = [];
  let pendingRedir: string | undefined;
  let nextPipeFromPrev = false;
  const flush = () => {
    if (words.length || redirects.length) {
      segments.push({ words, redirects, pipeFromPrev: nextPipeFromPrev });
    }
    words = [];
    redirects = [];
    pendingRedir = undefined;
  };
  for (const token of lexed.tokens) {
    if (token.kind === "redir") {
      pendingRedir = token.value;
      continue;
    }
    if (token.kind === "op") {
      flush();
      nextPipeFromPrev = token.value === "|" || token.value === "|&";
      continue;
    }
    if (pendingRedir) {
      redirects.push({ op: pendingRedir, target: token.word });
      pendingRedir = undefined;
    } else {
      words.push(token.word);
    }
  }
  flush();

  let segCwd = startCwd;
  let pipelineHasNetwork = false;
  for (const segment of segments) {
    if (!segment.pipeFromPrev) pipelineHasNetwork = false;
    for (const redirect of segment.redirects) {
      const op = redirect.op;
      const isFdDuplicate = (op === ">&" || op === "<&") && (/^\d+$/.test(redirect.target.value) || redirect.target.value === "-");
      if (isFdDuplicate || op === "<<" || op === "<<<") continue;
      const access = op === "<" ? "read" : "write";
      if (redirect.target.dynamic) {
        addHigh("dynamic redirection target");
        if (access === "write") readOnly = false;
        continue;
      }
      addPath(redirect.target, access, segCwd, "dynamic redirection target");
    }
    if (!segment.words.length) continue;
    const unwrapped = [...segment.words];
    while (unwrapped.length && isAssignment(unwrapped[0]!.value)) unwrapped.shift();
    if (!unwrapped.length) continue;
    const firstNonWrapper = unwrapped.find((w) => !["sudo", "doas", "su", "pkexec", "env", "command", "exec", "nohup", "time", "nice", "timeout", "xargs"].includes(commandBase(w.value))) ?? unwrapped[0]!;
    const segmentCmd = commandBase(firstNonWrapper.value);
    const nextCwd = analyzeWords(segment.words, segCwd);
    if (pipelineHasNetwork && SHELLS.has(segmentCmd)) addHigh("downloaded content piped to a shell");
    if (NETWORK_COMMANDS.has(segmentCmd)) pipelineHasNetwork = true;
    segCwd = nextCwd;
  }

  if (/\b(?:curl|wget)\b[^|\n]*\|\s*(?:sudo\s+|doas\s+)?(?:sh|bash|zsh|dash|pwsh|powershell|cmd)\b/i.test(src)) {
    addHigh("downloaded content piped to a shell");
  }
  if (/:\s*\(\s*\)\s*\{\s*:\s*\|\s*:\s*&\s*\}\s*;\s*:/.test(src)) addHigh("fork bomb");
  if (!sawCommand && !writes.size && !parseError) readOnly = true;
  return {
    reads: [...reads],
    writes: [...writes],
    highRisk,
    readOnly: readOnly && writes.size === 0 && !parseError,
    reasons,
    parseError,
  };
}

export function analyzeShellCommand(command: string, cwd: string, home = homedir()): ShellAnalysis {
  return analyzeOne(command, cwd, home, 0);
}
