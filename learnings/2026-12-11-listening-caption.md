## What changed
- Listening and refining HUD captions run `apply_eous_design_phrase` and `apply_glossary_near_miss` on ASR markup before pango cues (`hud_markup_with_local_dictation_fixes` in `app.rs`).
- Unit test covers the pronunciation screenshot sentence; refining preview uses the same path.

## Why it mattered
- Live partials showed raw EOS/GROC while typing already showed EOUS design and Grok, so the user corrected against the wrong caption.

## Gotchas / pitfalls
- Cues stay `foreground=` spans; word confidence stays `color=` spans inside the dim wrapper so `extract_colored_words` still works.
- Partials never call Bonsai or learning surfaces—only the two fast keyboard passes.

## Verification
- `cargo test --bin whisper-overlay -q -- --test-threads=8` (105 pass; allowed `lesson::tests::judge_system_text_is_the_bonsai_prompt` fail).
- `cargo build --release --bin whisper-overlay`.
- Installed `~/.cargo/bin/whisper-overlay` sha256 `1b8b59d85d5c2b8759b8c209fb70f29094d64497e407e720d2b7a414ff3d6c9b`.