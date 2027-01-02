/**
 * Line-oriented diff primitives shared by file checkpoints and memory revision
 * history. Patches are generated only for bounded UTF-8 text; callers retain
 * their own binary/size/secret filters before storing content.
 */

export interface DiffOp {
  op: "equal" | "delete" | "insert";
  lines: string[];
}

export interface DiffStats {
  additions: number;
  deletions: number;
}

export interface DiffResult {
  ops: DiffOp[];
  patch: string;
  stats: DiffStats;
}

/** Splits text into exact lines, preserving line endings and a missing final newline. */
export function splitTextLines(text: string): string[] {
  if (!text) return [];
  const lines = text.match(/[^\n]*\n|[^\n]+$/g);
  return lines ?? [];
}

function pushOp(ops: DiffOp[], op: DiffOp["op"], line: string): void {
  const last = ops.at(-1);
  if (last && last.op === op) last.lines.push(line);
  else ops.push({ op, lines: [line] });
}

/**
 * Computes a compact line edit script. Small/medium edits use LCS for a
 * minimal diff; very large products fall back to a bounded common-prefix/suffix
 * replacement so capture never becomes quadratic or unbounded.
 */
export function diffLineOps(beforeText: string, afterText: string): DiffOp[] {
  if (beforeText === afterText) {
    const lines = splitTextLines(beforeText);
    return lines.length ? [{ op: "equal", lines }] : [];
  }
  const a = splitTextLines(beforeText);
  const b = splitTextLines(afterText);
  if (a.length === 0) return b.length ? [{ op: "insert", lines: b }] : [];
  if (b.length === 0) return a.length ? [{ op: "delete", lines: a }] : [];

  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) prefix++;
  let suffix = 0;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) suffix++;

  const prefixOps: DiffOp[] = prefix ? [{ op: "equal", lines: a.slice(0, prefix) }] : [];
  const suffixOps: DiffOp[] = suffix ? [{ op: "equal", lines: a.slice(a.length - suffix) }] : [];
  const midA = a.slice(prefix, a.length - suffix);
  const midB = b.slice(prefix, b.length - suffix);
  const ops: DiffOp[] = [...prefixOps];

  if (midA.length === 0) {
    if (midB.length) ops.push({ op: "insert", lines: midB });
  } else if (midB.length === 0) {
    ops.push({ op: "delete", lines: midA });
  } else if (midA.length * midB.length > 4_000_000) {
    ops.push({ op: "delete", lines: midA }, { op: "insert", lines: midB });
  } else {
    const n = midA.length;
    const m = midB.length;
    const width = m + 1;
    // Cell count alone does not bound LCS values. Use the smaller table only
    // when the longest possible common subsequence also fits in 16 bits.
    const table = Math.min(n, m) <= 0xffff
      ? new Uint16Array((n + 1) * width)
      : new Uint32Array((n + 1) * width);
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        table[i * width + j] =
          midA[i] === midB[j]
            ? table[(i + 1) * width + j + 1] + 1
            : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    while (i < n && j < m) {
      if (midA[i] === midB[j]) {
        pushOp(ops, "equal", midA[i]!);
        i++;
        j++;
      } else if (table[(i + 1) * width + j] >= table[i * width + j + 1]) {
        pushOp(ops, "delete", midA[i]!);
        i++;
      } else {
        pushOp(ops, "insert", midB[j]!);
        j++;
      }
    }
    while (i < n) pushOp(ops, "delete", midA[i++]!);
    while (j < m) pushOp(ops, "insert", midB[j++]!);
  }

  for (const part of suffixOps) {
    for (const line of part.lines) pushOp(ops, part.op, line);
  }
  return ops;
}

/** Reconstructs exact text from the edit script produced by diffLineOps. */
export function applyLineOps(beforeText: string, ops: readonly DiffOp[]): string {
  const base = splitTextLines(beforeText);
  const out: string[] = [];
  let cursor = 0;
  for (const part of ops) {
    if (part.op === "equal") {
      for (const line of part.lines) {
        if (base[cursor] !== line) throw new Error("Diff context does not match base content");
        out.push(base[cursor]!);
        cursor++;
      }
    } else if (part.op === "delete") {
      for (const line of part.lines) {
        if (base[cursor] !== line) throw new Error("Diff deletion does not match base content");
        cursor++;
      }
    } else {
      for (const line of part.lines) out.push(line);
    }
  }
  if (cursor !== base.length) throw new Error("Diff does not consume base content");
  return out.join("");
}

export function diffStats(ops: readonly DiffOp[]): DiffStats {
  let additions = 0;
  let deletions = 0;
  for (const part of ops) {
    if (part.op === "insert") additions += part.lines.length;
    else if (part.op === "delete") deletions += part.lines.length;
  }
  return { additions, deletions };
}

function patchLine(line: string): string {
  return line.endsWith("\n") ? line.slice(0, -1) : line;
}

export function renderUnifiedPatch(
  beforeText: string,
  afterText: string,
  file: string,
  ops: readonly DiffOp[] = diffLineOps(beforeText, afterText),
  maxLength = Number.POSITIVE_INFINITY,
): string {
  let oldCount = 0;
  let newCount = 0;
  for (const part of ops) {
    if (part.op !== "insert") oldCount += part.lines.length;
    if (part.op !== "delete") newCount += part.lines.length;
  }
  if (oldCount === 0 && newCount === 0) return "";
  const header = [
    `--- a/${file}`,
    `+++ b/${file}`,
    `@@ -1,${oldCount} +1,${newCount} @@`,
  ];
  const body: string[] = [];
  let length = header.reduce((total, line) => total + line.length + 1, -1);
  let truncated = false;
  for (const part of ops) {
    const prefix = part.op === "equal" ? " " : part.op === "delete" ? "-" : "+";
    for (const line of part.lines) {
      const rendered = `${prefix}${patchLine(line)}`;
      if (length + 1 + rendered.length > maxLength) {
        truncated = true;
        break;
      }
      body.push(rendered);
      length += 1 + rendered.length;
    }
    if (truncated) break;
  }
  if (truncated) body.push("… [patch truncated]");
  if (body.length === 0) return "";
  return [...header, ...body].join("\n");
}

export function computeDiff(beforeText: string, afterText: string, file = "content"): DiffResult {
  const ops = diffLineOps(beforeText, afterText);
  return { ops, patch: renderUnifiedPatch(beforeText, afterText, file, ops), stats: diffStats(ops) };
}
