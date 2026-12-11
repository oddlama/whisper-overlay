## What changed

- `dictation_corrected_plain` in `keyboard.rs` runs surfaces, clear-grammar, then `apply_eous_design_phrase` once; HUD and ydotool both use that string.
- `UiAction::Refined` still passes ASR for color trimming; `hud_markup_for_corrected` in `app.rs` paints only corrected words, with a positional-color fallback when phrase rewrite changes token count.
- Tests cover the EOS design → EOUS design ASR line for typed payload and HUD plain text parity.

## Why it mattered

Phrase fix ran inside Bonsai polish but not on the final line after grammar, and confidence alignment could leave the streaming ASR readout on screen after release while paste already showed every `EOUS design`.

## Gotchas / pitfalls

- `clamp_refine_hearing` must stay before phrase rewrite inside polish; the final `apply_eous_design_phrase` on `corrected` is idempotent and must not replace bare `EOS`.
- Live partials while the key is held stay raw ASR; only the post-`Refined` readout must match paste.
- `format_refined_markup` is only for colors when plain text already matches; otherwise use `hud_markup_for_corrected`.

## Verification

- `cargo test --bin whisper-overlay -q -- --test-threads=8` (82 passed; `lesson::tests::judge_system_text_is_the_bonsai_prompt` still fails as allowed).
- Release binary installed to `~/.cargo/bin/whisper-overlay`; `whisper-overlay.service` and `hud-stt-heal.timer` restarted.