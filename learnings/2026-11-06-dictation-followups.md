# Close the deferred dictation-learning edges

Supersedes the open gotchas in `learnings/2026-11-06-undo-contextual-rule.md`. That note was not rewritten.

## What changed
- `src/learning.rs`: the word list is a `Mutex` of `(path key, HashSet)`. It reloads when `DICTATION_WORD_LIST` (or the default list path) changes, and it does not clone the set on each token. `both_known_words(original, preferred, words)` is unchanged. `passes_known_word_gate` and `known_spelling_context` borrow the reloaded set.
- `kept_original_contexts` takes neighbors from the typed line. `reverted_applied` takes them from the heard line. A sent insert no longer aims the delete at a different row.
- Unequal `swap_index` uses `align_tokens` and returns the typed index of the substitution whose cores are that original and preferred. `align_tokens` and `AlignOp` are `pub(crate)`.
- `whitespace_spans`, `alphanumeric_core`, and `neighbor_core` live in `learning.rs`. `lesson.rs` calls them. `apply_token_surfaces` and `first_replacement` use that one walker.
- `replacement_phrase` lowercases only the displayed neighbor. The core passed to `surface_for_token` stays as typed.
- `preview_grammar` picks a branch before any judge call: deterministic finding stops, replacement-only shows then may be replaced, neither waits for the judge, and a closed preview does not publish.
- `omit_reverted_pairs` drops the reverse pattern, its `customWords` entry, and its quarantine row. `keep_audio` is false when no spelling pattern remains.

## Why it mattered
- The first word-list path stuck for the process, so a later `DICTATION_WORD_LIST` was invisible and known-word checks lied.
- `sand the sand` edited to `extra sand the send` stored neighbors from the first `sand`. An inserted `extra` on send pointed a kept-word delete at the wrong contextual row.
- A one-word revert removed the pattern and still saved a hearing clip with an empty pair list. Restoring unknown `Grock` still wrote `customWords` (and could write a quarantine row) for the reverse pair.
- The HUD printed `after "The"` because the display used the raw neighbor.

## Gotchas / pitfalls
- The cache does not re-read a file when the path key stays the same. Writers of `whisper-overlay-dictation-word-list.txt` must keep that file's contents. `lock_dictation_word_list` serializes those tests.
- Equal-length `swap_index` is still a positional zip. Only unequal lines go through `align_tokens`.
- A reverted custom word is dropped when its core equals the heard core. Another pair in the same decision that added that same core is dropped too.
- `preview_branch` sees the open flag once up front. After an immediate replacement notice, `preview_grammar` checks again, because that notice sleeps. A deterministic finding returns before the socket.

## Verification
- `cargo test --bin whisper-overlay word_list_reloads_when_the_path_changes -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay unequal_line_uses_the_aligned_swap -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay kept_sand_uses_the_typed_neighbors -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay notice_lowercases_the_neighbor -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay preview_steps_cover_the_four_branches -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay reverted_word_does_not_keep_audio -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay reverted_unknown_word_is_not_stored -- --test-threads=8` — 1 passed.
- `cargo test --bin whisper-overlay -- --test-threads=8` — 60 passed.
