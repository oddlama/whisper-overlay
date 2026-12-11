## What changed

- `finalize_dictation_line` in `keyboard.rs` owns the Bonsai → surfaces → clear-grammar chain; `spawn_virtual_keyboard` sends `UiAction::Refined` with pre-refine ASR plain plus corrected text.
- The HUD `Refined` handler always repaints corrected markup (no 5% levenshtein skip), trims confidence colors to the ASR word span, and syncs `line_history` to the corrected line.
- Grammar `StatusMessage` lines show on `status_label` while refined transcript markup stays on `live_text`.

## Why it mattered

Paste and HUD had diverged when a refine changed only one token in a long line; the overlay kept streaming ASR on screen while ydotool typed the corrected string.

## Gotchas / pitfalls

- `line_history` can be longer than the final `to_type` plain text; color words must be sliced to the ASR word count before `format_refined_markup`.
- Pre-send grammar notices must not replace `live_text` after `Refined`; use `refined_hud_active` for that ordering.

## Verification

- `cargo test --bin whisper-overlay -q` (all tests passed).
- Manual Mod+R: HUD final line should match typed text (aside from intentional trailing space on non–Voice-Notes targets).