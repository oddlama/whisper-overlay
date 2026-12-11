## What changed

`eous_spell_cue_target` and `apply_eous_design_phrase` in `keyboard.rs` now rewrite EOS/IOS to EOUS after `spelled`, `spelled out`, `spelling`, and `spelling out`, not only `spelling out`. Phrase tests and a HUD plain-text test cover the dictated design-name sentence.

## Why it mattered

Whisper often wrote `EOS` after “spelled” while fixing `EOS design` to `EOUS design`, so the finished HUD and typed line disagreed on how the name is spelled.

## Gotchas / pitfalls

Match two-token cues (`spelled out`, `spelling out`) before single-token `spelling` so “out” is never treated as the EOS target. Bare `EOS` without a spell cue or `design` bigram must stay `EOS`. `apply_eous_design_phrase` after `clamp_refine_hearing` remains the single path for polish, word-budget fallback, and `dictation_corrected_plain`.

## Verification

`cargo test --bin whisper-overlay -q -- --test-threads=8` (allowed fail: `lesson::tests::judge_system_text_is_the_bonsai_prompt`). Installed release binary to `~/.cargo/bin/whisper-overlay`; restarted `whisper-overlay.service` and `hud-stt-heal.timer`.