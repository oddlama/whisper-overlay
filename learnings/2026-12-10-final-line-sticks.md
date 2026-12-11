## What changed

Added `should_apply_live_model_result_to_hud` in `app.rs` and wired the ModelResult handler so live markup and utterance `line_history` commits stop once `typing_pending` is set (after the session `result`) or `refined_hud_active` is true (after `UiAction::Refined`).

## Why it mattered

Live ASR partials and utterance commits could paint raw EOS markup after refine had already produced a corrected EOUS line. The overlay looked like it was “settling” on EOS even when Bonsai polish and ydotool used EOUS (see 13:02 local test log).

## Gotchas / pitfalls

- The lock is per dictation session; `Connected` and `ShowWindow` still reset history and flags.
- `result` messages never repaint the HUD (unchanged); refine latency still leaves the last partial visible until `Refined` arrives.
- 13:03 transcript text stayed EOS-heavy in Bonsai output where spell cues did not match phrase rules; that is separate from the overwrite bug.

## Verification

- `cargo test --bin whisper-overlay -q -- --test-threads=8` — 93 passed, only `lesson::tests::judge_system_text_is_the_bonsai_prompt` failed (allowed).
- Release binary installed to `~/.cargo/bin/whisper-overlay`; `whisper-overlay.service` and `hud-stt-heal.timer` restarted active.