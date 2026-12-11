## What changed

An unknown token can take a glossary name from two edits when the extra edit is one leading letter, so `ROC` becomes `Grok` and `rock` stays `rock`. Closed-class words such as `out` are never renamed. `There should` no longer becomes `Their should`. `There should be a lot smarter` becomes `It should be a lot smarter`, while `There should be a better way` stays. A correction whose preferred spelling is a glossary name is stored even when the letters are far apart.

## Why it mattered

The pronunciation retest was heard as `This is me testing the pronunciation of EOS design and ROC`. The one-letter pass ignored `ROC` because it is three letters and two edits from `Grok`. The following sentence, `There should be a lot smarter`, is not a clause. Names the speaker corrects to a glossary spelling were being dropped when the letter overlap was low, so the next dictation could not reuse them.

## Gotchas / pitfalls

`this` and `that` are both grammatical, so this pass does not choose between them. A glossary name is learned only after the sent line actually contains that spelling. Saying the correction in a later sentence does not edit the previous line. `rock` is a dictionary word and is not rewritten.

## Verification

`cargo test --bin whisper-overlay -q -- --test-threads=8`: 104 passed, allowed fail `lesson::tests::judge_system_text_is_the_bonsai_prompt`. Installed binary sha256: `1b9a6e3dae70ab87c6cc87aa82c69b36e7b5c726add2abc3a2ae4f08ae46276e`.
