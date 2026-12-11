# Agent-ordered dictation punctuate pass

## What changed

- `PUNCTUATE_RULES` and two new `PUNCTUATE_SHOTS` in `src/keyboard.rs`: ask-first reorder for cart-before-horse speech, tighter grammar fixes, and a hard word-count cap at or below the ASR transcript.
- `refine_word_budget` drops an over-long Bonsai reply back to the raw transcript before surfaces and `apply_clear_grammar`.
- Unit tests cover shot word budgets, the post-refine chain on the cart-before-horse example, and the word-budget guard.

## Why it mattered

Dictation into Grok often buried the real request behind motives and false starts, and left obvious speech grammar for the agent to untangle. One punctuate call now yields one or two paste-ready sentences without a second HTTP hop or HUD drift from `UiAction::Refined`.

## Gotchas / pitfalls

- Relaxed the old “never shorten or paraphrase” pair on purpose; the word budget and shots bound how far reorder goes.
- Live Bonsai can still miss ask-first; the guard only prevents longer output, not wrong order.
- `refine_word_budget` runs on whitespace token count, same as the prompt rule.

## Verification

- `cargo test --bin whisper-overlay -q -- --test-threads=8` (only expected failure: `lesson::tests::judge_system_text_is_the_bonsai_prompt`).
- Release build installed to `~/.cargo/bin/whisper-overlay`; `whisper-overlay.service` and `hud-stt-heal.timer` restarted per memory.