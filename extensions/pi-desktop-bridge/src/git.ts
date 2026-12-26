import { existsSync, readFileSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";

export function parseGitHeadContent(content: string): string | undefined {
  const trimmed = content.trim();
  if (!trimmed) return undefined;
  const refPrefix = "ref: ";
  if (trimmed.startsWith(refPrefix)) {
    const refPath = trimmed.slice(refPrefix.length).trim();
    const headsPrefix = "refs/heads/";
    if (refPath.startsWith(headsPrefix)) {
      return refPath.slice(headsPrefix.length);
    }
    const tagsPrefix = "refs/tags/";
    if (refPath.startsWith(tagsPrefix)) {
      return `tag:${refPath.slice(tagsPrefix.length)}`;
    }
    return refPath;
  }
  if (/^[0-9a-f]{7,40}$/i.test(trimmed)) {
    return trimmed.slice(0, 7);
  }
  return undefined;
}

export function detectGitBranch(startDir: string): string | undefined {
  if (!startDir) return undefined;
  let current = resolve(startDir);
  for (let depth = 0; depth < 32; depth++) {
    const dotGit = join(current, ".git");
    if (existsSync(dotGit)) {
      try {
        const st = statSync(dotGit);
        let gitDir = dotGit;
        if (st.isFile()) {
          const raw = readFileSync(dotGit, "utf8").trim();
          const match = /^gitdir:\s*(.+)$/i.exec(raw);
          if (match) {
            const target = match[1].trim();
            gitDir = isAbsolute(target) ? target : resolve(current, target);
          }
        }
        const headFile = join(gitDir, "HEAD");
        if (existsSync(headFile)) {
          return parseGitHeadContent(readFileSync(headFile, "utf8"));
        }
      } catch {
        return undefined;
      }
      return undefined;
    }
    const parent = dirname(current);
    if (parent === current) break;
    current = parent;
  }
  return undefined;
}
