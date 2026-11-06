# Dictation follow-ups

Branch `worktree-dictation-followups`. Not pushed.

## Tests

Each name is its own `cargo test --bin whisper-overlay <name> -- --test-threads=8` invocation.

| Test | Result |
| --- | --- |
| `word_list_reloads_when_the_path_changes` | 1 passed |
| `unequal_line_uses_the_aligned_swap` | 1 passed |
| `kept_sand_uses_the_typed_neighbors` | 1 passed |
| `notice_lowercases_the_neighbor` | 1 passed |
| `preview_steps_cover_the_four_branches` | 1 passed |
| `reverted_word_does_not_keep_audio` | 1 passed |
| `reverted_unknown_word_is_not_stored` | 1 passed |

Full suite, once, before commit:

`cargo test --bin whisper-overlay -- --test-threads=8` — 60 passed (1 suite, 0.16s).

No TCP client was opened. `preview_steps_cover_the_four_branches` calls `preview_branch`, `immediate_notice`, and `publish_after_judge` only.

## What landed

- Word list reloads when the path key changes. The set is not cloned per token.
- Unequal swap uses `align_tokens`. Typed `sand the sand`, sent `extra sand the send`, neighbors are `the` and `""`.
- Kept `sand` deletes the typed neighbors (`the` / `please`) and leaves `extra` / `please`.
- Revert neighbors come from the heard line.
- One token walker: `whitespace_spans`, `alphanumeric_core`, `neighbor_core`.
- Display lowercases the neighbor. Lookup core is unchanged.
- Preview branches: deterministic stops, replacement then judge, neither waits, closed does not publish.
- One-word revert clears `keep_audio` when no spelling pattern remains.
- Reverted unknown `Grock` adds no `customWords` entry and no quarantine row. `grock` is not in the temp word list.

## Concerns

- Same path, new file contents: the cache does not reload. Only a path-key change does.
- Equal-length `swap_index` is still the positional zip, not `align_tokens`.
- Dropping the reverted custom word matches the heard core, so a second pair in that same decision which added the same core is dropped too.
- Voice Notes, the glossary, mic volume, `type_text` timing, and the StrataCorrect plugin were not changed. The shared-learning-file plan was not started.
