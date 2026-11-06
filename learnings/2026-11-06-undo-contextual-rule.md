# Undo an applied contextual rule and keep grammar patterns

## What changed
- `src/lesson.rs`: `PendingLesson` keeps `heard`, the line before `apply_token_surfaces`, until close. On close, a token whose sent letter core equals the heard core and whose typed core does not deletes that one contextual row (heard original, sent neighbors). The reverse pair is not stored. A different neighbor and a global row stay.
- `src/learning.rs`: `global_surface` still returns `None` for a spelling pair of two known words, including a bare pattern-map entry. It returns the surface when a `grammar` or `capitalization` correction has that original and that preferred. A rejected known-word spelling surface falls through to the pattern map.
- The shared temp word list at `whisper-overlay-dictation-word-list.txt` now also lists `was`, `were`, and `i`. The path is unchanged.

## Why it mattered
- The live path types the replaced line. Sending the original word again was a new pair (`send` → `sand`), so the `sand` → `send` row that had just fired stayed and the next dictation rewrote `sand`.
- Grammar and capitalization of dictionary words (`was` → `were`, `i` → `I`) are stored in the pattern map. The known-word gate dropped every two-known-word surface, so those patterns never typed.

## Gotchas / pitfalls
- `DICTATION_WORD_LIST` is still cached for the first path in the process. Both test writers must keep this path and the same list. A process that already cached `sand` / `send` only will not see `was` until restart.
- Delete neighbors still come from the sent token. An identical typed and sent line still deletes through `kept_original_contexts`.
- `keep_audio` is still the aligner's flag. A one-word revert can save a hearing clip whose pair list is empty.
- The aligner can still add the restored word to `customWords` before the reverse pattern is dropped. That is not a correction row.
- A quarantined grammar or capitalization correction does not unlock the known-word surface.

## Verification
- `cargo test --bin whisper-overlay reverted_sand_clears_the_applied_row -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay grammar_pattern_of_known_words_still_applies -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay -- --test-threads=8` — 53 passed.
