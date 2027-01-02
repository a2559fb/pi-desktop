import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { applyLineOps, computeDiff, diffLineOps, diffStats, renderUnifiedPatch } from "../src/harness/diff.ts";
import { MAX_STORED_PATCH, ProjectHistoryStore } from "../src/harness/project-history.ts";

function tempDir(t) {
  const root = mkdtempSync(join(tmpdir(), "pi-history-test-"));
  const agent = join(root, "agent");
  const cwd = join(root, "project");
  mkdirSync(agent, { recursive: true });
  mkdirSync(cwd, { recursive: true });
  const previous = process.env.PI_CODING_AGENT_DIR;
  process.env.PI_CODING_AGENT_DIR = agent;
  t.after(() => {
    if (previous === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = previous;
    rmSync(root, { recursive: true, force: true });
  });
  return { root, agent, cwd };
}

test("line diff roundtrips exact content including newlines, CRLF, unicode and large edits", () => {
  const cases = [
    ["", ""],
    ["", "one\ntwo\n"],
    ["one\ntwo\n", ""],
    ["a\nb\nc\n", "a\nB\nc\n"],
    ["a\nb\nc", "a\nb\nc\nd"],
    ["a\r\nb\r\n", "a\r\nc\r\n"],
    ["前缀\n旧值\n后缀\n", "前缀\n新值\n后缀\n"],
    ["same\nsame\nsame\n", "same\nsame\nsame\n"],
    ["keep\ndrop\ndrop\n", "keep\ninsert\ninsert\n"],
  ];
  for (const [before, after] of cases) {
    const ops = diffLineOps(before, after);
    assert.equal(applyLineOps(before, ops), after);
    const result = computeDiff(before, after, "demo.txt");
    assert.equal(result.patch, computeDiff(before, after, "demo.txt").patch, "diff must be deterministic");
    if (before !== after) assert.equal(result.ops.length > 0, true);
    const stats = diffStats(ops);
    assert.ok(stats.additions >= 0 && stats.deletions >= 0);
  }
  const largeBefore = Array.from({ length: 2200 }, (_, i) => `line ${i}\n`).join("");
  const largeAfter = largeBefore.replace("line 1100\n", "changed 1100\n");
  assert.equal(applyLineOps(largeBefore, diffLineOps(largeBefore, largeAfter)), largeAfter);
  // This product fits the LCS budget but exceeds a Uint16 value. Keep one
  // inserted line so the common subsequence has the full 70,000 entries.
  const line = "same\n";
  const deepBefore = Array.from({ length: 70000 }, () => line).join("");
  const deepAfter = deepBefore.slice(0, -line.length) + "last\n";
  const deepOps = diffLineOps(deepBefore, deepAfter);
  assert.equal(applyLineOps(deepBefore, deepOps), deepAfter);
  assert.equal(diffStats(deepOps).additions, 1);
  const ops = diffLineOps(largeBefore, largeAfter);
  const fullPatch = renderUnifiedPatch(largeBefore, largeAfter, "large.txt", ops);
  assert.match(fullPatch, /-line 1100/);
  assert.match(fullPatch, /\+changed 1100/);
  const boundedPatch = renderUnifiedPatch(largeBefore, largeAfter, "large.txt", ops, 256);
  assert.ok(boundedPatch.length < 400);
  assert.match(boundedPatch, /patch truncated/);
});

test("ProjectHistoryStore stores modified versions as bounded line deltas and preserves branching", (t) => {
  const { agent, cwd } = tempDir(t);
  const baseDir = join(agent, "adaptive");
  const store = new ProjectHistoryStore({ cwd, baseDir });
  t.after(() => store.close());
  const file = join(cwd, "src", "main.ts");
  const mk = (text, mode = 0o600) => ({ content: Buffer.from(text, "utf8"), mode });
  const c1 = store.createCommit({
    workspace: cwd,
    changes: [{ file, before: null, after: mk("v1\nbase\n") }],
  });
  const c2 = store.createCommit({
    workspace: cwd,
    parentId: c1.id,
    changes: [{ file, before: mk("v1\nbase\n"), after: mk("v1\nbase\nline2\n") }],
  });
  const c3 = store.createCommit({
    workspace: cwd,
    parentId: c1.id,
    changes: [{ file, before: mk("v1\nbase\n"), after: mk("v1\nbranch\n") }],
  });
  assert.equal(c2.changes[0].beforeHash, c1.changes[0].afterHash);
  assert.equal(c3.changes[0].beforeHash, c1.changes[0].afterHash);
  const row2 = store.db.prepare("SELECT format, base_hash FROM history_file_objects WHERE hash = ?").get(c2.changes[0].afterHash);
  const row3 = store.db.prepare("SELECT format, base_hash FROM history_file_objects WHERE hash = ?").get(c3.changes[0].afterHash);
  assert.equal(row2.format, "diff");
  assert.equal(row3.format, "diff");
  assert.equal(row2.base_hash, c1.changes[0].afterHash);
  assert.equal(store.getContent(c2.changes[0].afterHash).toString("utf8"), "v1\nbase\nline2\n");
  assert.equal(store.getContent(c3.changes[0].afterHash).toString("utf8"), "v1\nbranch\n");
  assert.equal(store.getContent(c1.changes[0].afterHash).toString("utf8"), "v1\nbase\n");
  assert.equal(store.listCommits().length, 3);
  assert.match(store.getCommit(c2.id).changes[0].patch, /\+line2/);

  // A mode-only change keeps the same content hash but records the new mode.
  const c4 = store.createCommit({
    workspace: cwd,
    changes: [{ file, before: mk("v1\nbase\nline2\n", 0o600), after: mk("v1\nbase\nline2\n", 0o755) }],
  });
  assert.equal(c4.changes[0].beforeHash, c4.changes[0].afterHash);
  assert.equal(c4.changes[0].afterMode, 0o755);
});

test("history store accepts pre-stored baselines and bounds stored patch memory", (t) => {
  const { agent, cwd } = tempDir(t);
  const store = new ProjectHistoryStore({ cwd, baseDir: join(agent, "adaptive") });
  t.after(() => store.close());
  const file = join(cwd, "large.txt");
  const before = Buffer.from("base\nline\n");
  const after = Buffer.from(Array.from({ length: 12000 }, (_, i) => `inserted line ${i}\n`).join(""));
  const baseHash = store.storeObject({ content: before, mode: 0o600 });
  const record = store.createChangeRecord(
    file,
    { hash: baseHash, mode: 0o600 },
    { content: after, mode: 0o600 },
  );
  assert.ok(record);
  assert.equal(record.beforeHash, baseHash);
  assert.equal(store.getContent(record.afterHash).equals(after), true);
  const row = store.db.prepare("SELECT format, base_hash FROM history_file_objects WHERE hash = ?").get(record.afterHash);
  assert.equal(row.format, "diff");
  assert.equal(row.base_hash, baseHash);
  assert.ok(record.patch.length <= MAX_STORED_PATCH + 200);
  assert.match(record.patch, /patch truncated/);
  const commit = store.commitRecords({ workspace: cwd }, [record]);
  const loaded = store.loadChanges(commit.id, cwd);
  assert.equal(loaded[0].before.content.equals(before), true);
  assert.equal(loaded[0].after.content.equals(after), true);
});

test("legacy full-image checkpoints migrate lazily without deleting original files", (t) => {
  const { agent, cwd } = tempDir(t);
  const baseDir = join(agent, "adaptive");
  const key = "df799067-ef8f-48d8-93c7-c09e3ad4ffb7";
  const legacyDir = join(agent, "pi-harness-history");
  mkdirSync(legacyDir, { recursive: true });
  const legacyPath = join(legacyDir, key);
  const file = join(cwd, "legacy.txt");
  writeFileSync(legacyPath, JSON.stringify({
    cwd,
    changes: [{
      file,
      before: { bytes: Buffer.from("legacy before\n").toString("base64"), mode: 0o600 },
      after: { bytes: Buffer.from("legacy after\n").toString("base64"), mode: 0o600 },
    }],
  }));
  const store = new ProjectHistoryStore({ cwd, baseDir });
  t.after(() => store.close());
  assert.equal(store.hasCommit(key), false);
  const imported = store.importLegacyCheckpoint(key, JSON.parse(readFileSync(legacyPath, "utf8")));
  assert.ok(imported);
  assert.equal(imported.reason, "legacy-import");
  assert.ok(store.hasCommit(key));
  assert.equal(store.getContent(imported.changes[0].afterHash).toString("utf8"), "legacy after\n");
  assert.equal(existsSync(legacyPath), true);
});
