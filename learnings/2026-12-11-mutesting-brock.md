## What changed

`apply_local_dictation_repairs` in `keyboard.rs` chains EOUS-design phrase, fused `me testing` (mutesting/metesting/metastain before `pronunciation`), design-neighbor Grok (brock/grock/groc/roc after `design`), then glossary near-miss. `dictation_corrected_plain`, listening/refining HUD markup in `app.rs`, and tests share that helper.

## Why it mattered

Live captions and typed text disagreed when ASR fused “me testing” or heard Brock instead of Grok next to EOUS design, while glossary near-miss alone could not fix Brock because it is a dictionary word.

## Gotchas / pitfalls

Design-neighbor Grok must run before the known-word gate in glossary near-miss. Do not split mutesting without `pronunciation` within two tokens. `rock`, `broke`, `block`, and `brook` are not Grok aliases; Brock without a nearby `design` token stays Brock.

## Verification

`cargo test --bin whisper-overlay -q -- --test-threads=8` (only `lesson::tests::judge_system_text_is_the_bonsai_prompt` may fail). `cargo build --release --bin whisper-overlay`.