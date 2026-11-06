# Contextual dictation learning Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A hand fix of two real words applies only beside the words that were around it, and the HUD shows that rule before send.

**Architecture:** `learning.rs` decides whether both words are known and applies a contextual row only when the neighbors match. `lesson.rs` writes that row, drops it when the speaker keeps the original in the same place, and builds the HUD line. The reading-hold timer already shows and clears the HUD.

**Tech Stack:** Rust, `cargo test --bin whisper-overlay`. The package has no library target. This cargo rejects two test-name filters in one command.

**Spec:** `docs/superpowers/specs/2026-11-06-contextual-dictation-learning.md`

## Global Constraints

- Do not learn from Voice Notes (`app_id` `voice-notes`).
- Do not rewrite `~/.config/whisper-overlay/glossary.txt`.
- Do not delay `type_text`. The notice still runs after the line is typed and before Enter.
- Do not implement `SharedLearningFile.ts` or teach the plugin to read `learning-data.json`. That is `docs/superpowers/plans/2026-11-05-shared-learning-file.md`, and it waits until this plan has landed.
- Word list path: `/usr/share/dict/words`. Comparison is ASCII case-insensitive on the letter core. A missing file means no word is known.
- Neighbor: previous and next whitespace tokens, letter core, lowercased. No neighbor is `""`.
- Reading hold stays 200 words per minute, minimum 2500 ms, maximum 20000 ms.
- Work on `worktree-dictation-learning`. Do not commit on `main` or `production`.

## Review Focus

- `sand` between other words stays `sand` when the stored fix was `the` + `sand` + end of line. Task 1.
- `Grock` still becomes `Grok` with no neighbors required. Task 1.
- One kept `sand` beside `the` removes only that contextual row. Task 3.
- An empty original does not become a quarantine row whose preferred is the whole sentence. Task 3.
- The notice appears from the typed line and names the neighbor. It does not type the notice into the terminal. Task 4.

## File structure

- Modify `src/learning.rs`. Known-word check, contextual apply, skip a global pattern when both words are known.
- Modify `src/lesson.rs`. Write `scope` and `surroundingContext`, delete a rejected contextual row, build the HUD line.
- Tests live in those files. `cargo test --bin whisper-overlay <test-name>`.

---

### Task 1: Two known words are not a global replacement

**Files:**
- Modify: `src/learning.rs`
- Test: `src/learning.rs`

**Interfaces:**
- Consumes: `LearningFile`, `surface_for_token(token, prev, next, file) -> Option<String>`
- Produces: `both_known_words(original: &str, preferred: &str, words: &HashSet<String>) -> bool`. `global_surface` returns `None` when both the pattern key and the surface are known words, unless tests call `surface_for_token` with neighbors that match a contextual row.

- [ ] **Step 1: Write the failing test**

`known_word_pair_does_not_replace_without_neighbors`: a file with global pattern `sand` → `send`, and both words in the set, `surface_for_token("sand", Some("on"), Some("the"), file)` is `None`. `surface_for_token("sand", Some("the"), None, file)` is `Some("send")` only when a contextual correction has `prev` `the` and `next` `""`. `unknown_word_stays_global`: `Grock` is not in the set, `Grok` may be absent too, `surface_for_token("Grock", None, None, file)` is `Some("Grok")`.

- [ ] **Step 2: Run the test**

Run: `cargo test --bin whisper-overlay known_word_pair_does_not_replace_without_neighbors`

Expected: FAIL because the global pattern still answers.

- [ ] **Step 3: Implement the gate in `src/learning.rs`**

Load `/usr/share/dict/words` once into a `HashSet<String>` of lowercased letter cores. `both_known_words` is true only when both cores are in the set passed in. `global_surface` returns `None` when `both_known_words` is true for that pattern. Contextual rows are unchanged.

- [ ] **Step 4: Run the test**

Run: `cargo test --bin whisper-overlay known_word_pair_does_not_replace_without_neighbors` then `cargo test --bin whisper-overlay unknown_word_stays_global`

Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/learning.rs
git commit -m "feat: skip global replacements of two known words"
```

### Task 2: A hand fix of two known words stores the neighbors

**Files:**
- Modify: `src/lesson.rs`
- Test: `src/lesson.rs`

**Interfaces:**
- Consumes: `both_known_words` from Task 1. Lesson identity `type|original|preferred|scope|prev|next`.
- Produces: a correction object with `scope` `contextual`, `source` `manual-override`, `surroundingContext.prev`, `surroundingContext.next`, and no `patterns.sand` key. `Grock` → `Grok` still writes `scope` `global` and `patterns.grock`.

- [ ] **Step 1: Write the failing test**

`sand_to_send_is_contextual`: typed `prior to the sand.` sent `prior to the send.` against a word set containing `sand` and `send`. The written correction has `scope` `contextual`, `prev` `the`, `next` `""`, `surface` `send`. The pattern map has no `sand` key. `grock_to_grok_stays_global` still has `patterns.grock` = `Grok` when `Grock` is not a known word.

- [ ] **Step 2: Run the test**

Run: `cargo test --bin whisper-overlay sand_to_send_is_contextual`

Expected: FAIL because the writer hardcodes `scope` `global` and identity `global||`.

- [ ] **Step 3: Implement the writer branch in `src/lesson.rs`**

When `both_known_words` is true, set `scope` to `contextual`, fill `surroundingContext` from the swapped token's neighbors, and do not push that key into the pattern map. Otherwise keep the current global spelling write.

- [ ] **Step 4: Run the test**

Run: `cargo test --bin whisper-overlay sand_to_send_is_contextual` then `cargo test --bin whisper-overlay grock_to_grok_stays_global`

Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/lesson.rs
git commit -m "feat: store known-word dictation fixes with their neighbors"
```

### Task 3: Keeping the original word clears that context only

**Files:**
- Modify: `src/lesson.rs`, `src/learning.rs`
- Test: `src/lesson.rs`

**Interfaces:**
- Consumes: the contextual row from Task 2.
- Produces: `reject_contextual(file, original, prev, next)` removes one matching contextual correction and does not remove other neighbors or global rows. Identical pairs and empty originals are dropped before insert.

- [ ] **Step 1: Write the failing test**

`kept_sand_clears_the_same_neighbors`: file has contextual `sand` → `send` with `prev` `the` and `next` `""`. Typed and sent `the sand.` removes that row. A second row `sand` → `send` with `prev` `some` and `next` `on` remains. `identical_and_empty_pairs_are_not_stored`: a pair `working` → `working` adds no correction and no pattern. An empty original does not add a quarantine object.

- [ ] **Step 2: Run the test**

Run: `cargo test --bin whisper-overlay kept_sand_clears_the_same_neighbors`

Expected: FAIL because the row is still present.

- [ ] **Step 3: Implement `reject_contextual` and the drop rules**

Call `reject_contextual` from the lesson close when a token's typed core and sent core are equal and a contextual row exists for that core and those neighbors. Skip insert when the letter cores are equal or the original core is empty.

- [ ] **Step 4: Run the test**

Run: `cargo test --bin whisper-overlay kept_sand_clears_the_same_neighbors` then `cargo test --bin whisper-overlay identical_and_empty_pairs_are_not_stored`

Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/learning.rs src/lesson.rs
git commit -m "feat: drop a contextual fix when the original word is kept"
```

### Task 4: The HUD names the rule before send

**Files:**
- Modify: `src/lesson.rs`
- Test: `src/lesson.rs`

**Interfaces:**
- Consumes: `reading_hold_ms`, `preview_grammar`, the contextual row from Task 2.
- Produces: `notice_line(grammar: Option<&str>, replacement: Option<ReplacementNotice>) -> Option<String>`. `ReplacementNotice` is `{ original, surface, prev }`. The line is `sand → send, after "the"` when `prev` is non-empty, and `Grock → Grok` when `prev` is empty. A grammar finding is a first sentence, then the replacement sentence. `None` when both inputs are empty. `preview_grammar` shows `notice_line` through the existing reading hold. The notice is not passed to `type_text`.

- [ ] **Step 1: Write the failing test**

`notice_names_the_neighbor`: `notice_line(None, Some(sand, send, prev the))` equals `sand → send, after "the"`. `notice_puts_grammar_first`: grammar `Use "have" not "of" after modal verbs` plus that replacement is two sentences, grammar first. `notice_uses_the_reading_hold`: the combined line's `reading_hold_ms` is greater than `reading_hold_ms("Fix this.")` when the combined line has more than 40 words worth of text, or equal to the minimum when it is shorter than that floor. Use a replacement line that is under the floor and assert `reading_hold_ms` of it equals `READING_HOLD_MIN_MS`.

- [ ] **Step 2: Run the test**

Run: `cargo test --bin whisper-overlay notice_names_the_neighbor`

Expected: FAIL because `notice_line` does not exist.

- [ ] **Step 3: Implement `notice_line` and call it from `preview_grammar`**

Build the string. Do not append it to the typed payload.

- [ ] **Step 4: Run the test**

Run: `cargo test --bin whisper-overlay notice_names_the_neighbor` then `cargo test --bin whisper-overlay -- --test-threads=8`

Expected: the full suite PASS

- [ ] **Step 5: Commit**

```bash
git add src/lesson.rs
git commit -m "feat: show the dictation rule and its neighbor before send"
```
