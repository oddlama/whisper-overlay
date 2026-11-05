# Shared Learning File Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** StrataCorrect reads and writes one on-disk learning file that dictation can share, without dropping `surface` or `customWords`.

**Architecture:** A small file module owns the path, the merge, and the atomic write. `LearningService` loads that file ahead of `logseq.settings.learningData` and writes the file before the settings key. Custom words from the file are added with `userDictionary.addWord`.

**Tech Stack:** TypeScript, Jest, Logseq settings mock already used by `tests/unit/LearningService.test.ts`.

**Spec:** `docs/superpowers/specs/2026-11-05-dictation-learning-design.md` in the whisper-overlay repo. The file shape and merge rules are the "Shared memory" section.

## Global Constraints

- Source of truth path: `~/.local/share/stratacorrect/learning-data.json`, unless `STRATACORRECT_LEARNING_FILE` is set.
- File shape: `corrections`, `patterns`, `quarantine`, `customWords`.
- Correction identity: `type`, lowercased trimmed `original`, lowercased trimmed `preferred`, `scope`, neighboring `prev` and `next`.
- Usage counts add. The later `lastUsed` wins. Quarantine is a union by `key`. `customWords` is a lowercased union.
- Cap 1000 corrections. Drop the oldest `lastUsed`.
- The file wins over `logseq.settings.learningData` when the file exists.
- Save writes the file, then the settings key. A full-file overwrite must not drop the other writer's rows: merge, write temp, rename.
- `surface` and `customWords` round-trip. Do not lowercase `surface`.
- Work on a `worktree-*` branch. Do not commit on `main` or `production`.

## Review Focus

- A file written while Logseq is closed is what the plugin loads on the next start. Test in Task 2.
- Two writers adding different pairs both survive a save. Test in Task 1.
- `surface: "Grok"` is still `Grok` after initialize and persist. Test in Task 2.
- `customWords: ["grok"]` makes `userDictionary.isCustomWord("grok")` true. Test in Task 2.
- A 1001st correction drops the oldest `lastUsed`, not the newest. Test in Task 1.

---

### Task 1: Merge and atomic write

**Files:**
- Create: `src/services/SharedLearningFile.ts`
- Test: `tests/unit/SharedLearningFile.test.ts`

**Interfaces:**
- Consumes: nothing
- Produces:
  - `emptyShared(): SharedLearningFile`
  - `correctionId(correction): string` using `|` between type, original, preferred, scope, prev, next
  - `mergeShared(current, incoming): SharedLearningFile`
  - `readShared(path: string): SharedLearningFile` (missing file returns empty)
  - `writeSharedMerged(path: string, incoming: SharedLearningFile): SharedLearningFile`
  - `learningFilePath(): string`

- [ ] **Step 1: Write the failing test**

```typescript
it("keeps both writers and Grok's casing", () => {
  const current = emptyShared();
  current.corrections.push({
    original: "teh", preferred: "the", surface: "the", type: "spelling",
    scope: "global", usageCount: 1, lastUsed: 1, timestamp: 1,
  });
  const incoming = emptyShared();
  incoming.corrections.push({
    original: "grock", preferred: "grok", surface: "Grok", type: "spelling",
    scope: "global", usageCount: 1, lastUsed: 2, timestamp: 2,
  });
  incoming.customWords.push("grok");
  const merged = mergeShared(current, incoming);
  expect(merged.corrections.map((c) => c.surface).sort()).toEqual(["Grok", "the"]);
  expect(merged.customWords).toEqual(["grok"]);
});
```

Add a second test: 1001 corrections keep the one with `lastUsed: 9999` and drop `lastUsed: 0`. Add a third: `writeSharedMerged` twice, second writer adds `ydotool` → `ydotool`, and the file still contains `Grok`.

- [ ] **Step 2: Run the test**

Run: `npx jest tests/unit/SharedLearningFile.test.ts --watchman=false`
Expected: FAIL, `mergeShared` is not defined.

- [ ] **Step 3: Implement `SharedLearningFile.ts`**

Pattern values follow the correction with the later `lastUsed`. When a key exists only in a pattern map, the incoming value wins. Write via a temp file in the same directory, then rename.

- [ ] **Step 4: Run the test**

Run: `npx jest tests/unit/SharedLearningFile.test.ts --watchman=false`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/services/SharedLearningFile.ts tests/unit/SharedLearningFile.test.ts
git commit -m "feat: merge shared StrataCorrect learning file"
```

### Task 2: Plugin load and save

**Files:**
- Modify: `src/services/LearningService.ts` (`initialize` around line 113, `persist` around line 1289, `UserCorrection`)
- Test: `tests/unit/LearningService.sharedFile.test.ts`

**Interfaces:**
- Consumes: `readShared`, `writeSharedMerged`, `learningFilePath`, `SharedLearningFile` from Task 1
- Produces: `LearningService.initialize` loads the file first; `persist` writes it. Optional `surface?: string` on `UserCorrection`. `customWords` held beside `learningData` and passed to `userDictionary.addWord`.

- [ ] **Step 1: Write the failing test**

Set `STRATACORRECT_LEARNING_FILE` to a temp path. Write a file with one correction `{ original: "grock", preferred: "grok", surface: "Grok", type: "spelling", scope: "global", usageCount: 1, lastUsed: 1, timestamp: 1 }` and `customWords: ["grok"]`. Install a minimal `global.logseq` with `settings: { learningData: { corrections: [], patterns: {}, quarantine: [] } }` and `updateSettings`. Call `initialize`, then `persist`.

Assert the file still has `surface === "Grok"` and `customWords` includes `"grok"`. Assert `userDictionary.isCustomWord("grok")` is true. Assert in-memory corrections come from the file, not the empty settings object.

- [ ] **Step 2: Run the test**

Run: `npx jest tests/unit/LearningService.sharedFile.test.ts --watchman=false`
Expected: FAIL because initialize still prefers settings and persist does not write the file.

- [ ] **Step 3: Implement the load and save**

In `initialize`, when `logseq.settings` exists, `readShared(learningFilePath())`. If that file exists, use it instead of `logseq.settings.learningData`. Copy `surface` onto each correction. For each `customWords` entry, `await userDictionary.addWord`. In `persist`, build the shared object from memory, including `surface` and `customWords`, call `writeSharedMerged`, then write the settings key as today (corrections, patterns, quarantine).

- [ ] **Step 4: Run the test**

Run: `npx jest tests/unit/LearningService.sharedFile.test.ts tests/unit/LearningService.test.ts --watchman=false`
Expected: PASS, including the existing safety-guard tests.

- [ ] **Step 5: Commit**

```bash
git add src/services/LearningService.ts tests/unit/LearningService.sharedFile.test.ts
git commit -m "feat: load and save shared learning data from disk"
```
