# Dictation lessons follow the spec gates

## What changed
- `src/learning.rs`, `src/lesson.rs`, `src/app.rs`, `src/keyboard.rs`. Grammar rows are stored immediately but enter the pattern map only at `usageCount` 2 (capitalization and spelling still enter on first use). Hearing audio is kept only for a lesson whose every change was an accepted spelling pair. Invalid surfaces are skipped on read. The sent line is checked with the deterministic punctuation and capitalization rules before Bonsai's grammar list. Hearing clips are pruned as wav-plus-json stems, capped at 200. Refusals are quarantine objects, unioned by key. A grammar HUD line carries the dictation's session id and is dropped when that session is no longer current. The chat-history length comes from the same stat that picks the newest `chat_history.jsonl`.

## Why it mattered
- The review's Important 1–8 items were changing the next typed line, what a later adaptation would train on, or spec behavior this branch did not implement. The controller rulings are in `.superpowers/sdd/2026-11-05-dictation-learning/final-fix-report.md`.

## Gotchas / pitfalls
- `keep_audio` is not the inverse of `heavy`. An unchanged line is neither: it teaches nothing, and it is not a heavy rewrite, so judge pairs stay off.
- A first-use grammar pair must not overwrite a spelling pattern for the same key. Bonsai pairs run only when the aligner marked the line heavy, so a judge grammar pair does not get the single-change first-use exception.
- `surface_for_token` still prefers a global spelling correction's own surface over the pattern map. A second grammar store updates the map, and it replaces the token on the next dictation only when no spelling row wins that lookup.
- Quarantine `kind` empty still matches spelling, so old rows keep suppressing spelling pairs. Grammar and capitalization match only their own type.
- Do not stat `chat_history.jsonl` again after the walk, and do not turn a failed stat into offset 0. That opens the lesson on the wrong record.

## Verification
- `cargo test --bin whisper-overlay -- --test-threads=8` — 38 passed.
