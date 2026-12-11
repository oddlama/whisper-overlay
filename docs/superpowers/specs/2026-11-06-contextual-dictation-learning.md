# Contextual dictation learning

Dictation and StrataCorrect share one kind of memory. A fix the speaker makes by hand is context, not a new global spelling of the language. `sand` → `send` after "prior to the" must not change `sand` in "the sand on the beach."

## What is already true

StrataCorrect stores `scope` `global` or `contextual`, plus `surroundingContext.prev` and `surroundingContext.next` (the neighbor tokens, not a block or a page). `getPreferredCorrection` ranks a matching contextual row above a global row. A `manual-override` is forced to `contextual` and is excluded from the global pattern map.

The overlay writes the same `source` (`manual-override`) but with `scope` `global` and a pattern-map entry on the first spelling use. `surface_for_token` already prefers a contextual neighbor match, then the global pattern. The live file now has `patterns["sand"] = "send"` from one sentence. The next whole token `sand` would be typed as `send` in every sentence.

The shared-file plan (`docs/superpowers/plans/2026-11-05-shared-learning-file.md`) is not started. The plugin still reads only `logseq.settings.learningData`. This spec does not implement that plan. Shipping the shared file before this spec would copy the blind `sand` → `send` rule into Logseq.

## Rules

A word is known when its letter core is in the word list. The list is `/usr/share/dict/words`, read once, compared case-insensitively. A missing list means no word is known, and today's global behavior stays.

- Both the original and the preferred are known (`sand`, `send`): store `scope` `contextual` with `surroundingContext.prev` and `surroundingContext.next`. Do not write a global pattern. Apply the surface only when those neighbors match. Neighbors are the previous and next whitespace tokens' letter cores, lowercased. A missing neighbor is an empty string.
- The original is not known (`Grock`, `teh`): store `scope` `global` and a pattern on first spelling use, as today. `grocking` still does not match.
- The speaker sends the original token with the same neighbors that a contextual row has: delete that contextual row. A different neighbor leaves the row. StrataCorrect blocks a context rejection immediately. This is that rule.
- Identical original and preferred are not stored. An empty original is not a correction and not a quarantine row. A sentence is not one quarantine row.
- Grammar findings and an applied replacement are shown on the HUD before send, for the reading hold that already exists (200 words per minute, 2.5 seconds minimum, 20 seconds maximum). The replacement line names the words and the previous neighbor: `sand → send, after "the"`. A missing previous neighbor omits the after-clause. A grammar finding, when there is one, is the first sentence. The line in the terminal is not rewritten by the notice.

## Out of scope

The StrataCorrect plugin does not load the shared file in this spec. Nemotron is not trained. Voice Notes stays unlearned. `glossary.txt` is not rewritten. Typing is not delayed.
