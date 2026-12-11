## What changed

Rewrote `docs/plans/2026-12-11-hud-and-stt-accuracy.md` so display contract lands on the HF shim first, listening partials stay unboosted, boost list is separate from `glossary.txt`, and NeMo daily swap waits on an offline spike. Rust overlay: dim labeled listening partials, refining preview on `result` before Bonsai (raw ASR, not phrase-corrected final), grammar `StatusMessage` off `live_text` while refine/final HUD is active, final HUD still from `dictation_corrected_plain` via `UiAction::Refined`.

## Why it mattered

Held-key partials and interim phrase fixes were painted like the finished line, so the HUD disagreed with what ydotool typed after Bonsai and learning surfaces. Splitting listening, refining, and final states makes the caption trustworthy before decode-time boosting work.

## Gotchas / pitfalls

Do not use `glossary.txt` as the RNNT boost list; short tokens there false-positive at score 2–3. Do not boost partial streams — only lookahead-13 finals. A `result` already contains every session segment, so the refining caption must not also prepend utterance history. Installing the binary while Mod+R is held or STT is connected to `:7007` risks dropping an in-flight session.

## Verification

`cargo test --bin whisper-overlay -q -- --test-threads=8`: 101 passed, allowed fail `lesson::tests::judge_system_text_is_the_bonsai_prompt`. `cargo build --release --bin whisper-overlay`. Installed binary sha256: `82906fc7b874ab86616569499c30683cb706d753db970470220833893eb20b7c`.