## What changed

`Grok` is in `~/.config/whisper-overlay/glossary.txt`. After the EOUS-design phrase pass, an unknown token one letter away from a single alphabetic glossary name of four or more letters takes that spelling. `grock` becomes `Grok`. A dictionary word such as `rock` stays. Bare `EOS` stays `EOS`. `EOUS` versus `EOS` folds still go through the hearing guard.

## Why it mattered

The pronunciation test was heard as `This is metastain the Pronunciation of EOS design and grock`. The phrase pass already rewrote `EOS design`. `grock` stayed because Bonsai is told not to add or drop letters inside a token, and the learning file has no `grock` → `Grok` pattern. The typed line can now spell Grok without waiting on the NeMo phrase-boosting server.

## Gotchas / pitfalls

`metastain` is not one edit from `me testing`, so this pass leaves it. Recovering that phrase needs another listen of the audio, not a letter fix. Short glossary tokens and multi-word lines are not near-miss candidates. Two glossary names at distance 1 leave the token unchanged. The glossary file is read on each line, so a new name does not need a restart. The overlay binary does.

## Verification

`cargo test --bin whisper-overlay -q -- --test-threads=8`: 102 passed, allowed fail `lesson::tests::judge_system_text_is_the_bonsai_prompt`. Installed binary sha256: `f5771fb3534ba10484afa2a2a97e8c39921e6c3b6e6e737c8558d90f9dd9b2ed`.
