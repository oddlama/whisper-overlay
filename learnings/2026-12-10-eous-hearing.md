# EOUS vs EOS hearing guard

## What changed
- `src/keyboard.rs`: `clamp_refine_hearing` after `refine_word_budget`; punctuate rule 13 and two few-shots for EOS/EOUS tokens.
- `src/learning.rs`: `letter_cores_strict_prefix_extension`; `apply_token_surfaces` skips prefix-extension learned patterns.
- Optional `~/.config/whisper-overlay/glossary.txt` line for EOUS.

## Why it mattered
- Nemotron has no hotword/`initial_prompt` path through the shim, so short names are fixed in post-processing, not decode.
- Bonsai could shorten EOUS to EOS inside one token while the word-count budget still passed.
- Learned `eos`→`eous` style patterns must not invent letters on the token the user actually said.

## Gotchas / pitfalls
- If the acoustic model outputs EOS, nothing downstream can recover a U that was never transcribed.
- Strict `starts_with` is not enough for EOUS/eos (`eous` does not start with `eos`); hearing guard folds terminal `ous`→`os` for that pair only.
- `teh`→`tea` and `grock`→`Grok` are not guarded and still run.

## Verification
- `cargo test --bin whisper-overlay -q -- --test-threads=8`
- New tests: `clamp_refine_hearing_*`, `prefix_surface_eos_to_eous_does_not_apply_on_eos`, `non_prefix_spelling_surface_still_applies`.