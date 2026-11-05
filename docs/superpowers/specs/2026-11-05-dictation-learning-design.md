# Dictation learns words, hearing, and grammar

Date: 2026-11-05

## Intent

Mod+R dictation should get better at Vic's own words. Grok heard as Grock is the example. Most of the time the overlay types into the Alacritty window that is running Grok, Vic edits the line, then presses Enter. Those edits are usually fixes for what was heard. Sometimes the whole sentence is rewritten.

The learning record already exists in StrataCorrect (`LearningService`). Dictation and Logseq should write the same memory. A deterministic guard decides what is stored. Bonsai proposes learning pairs only for a heavy rewrite, and it returns a grammar finding for every dictated send. The recognizer gets better later, from clips the guard accepted. The sent line is checked for grammar and left as Vic sent it.

## Goals

- A close spelling fix becomes a pattern on first use and is applied on the next dictation, including a one- or two-word line.
- The same memory is what StrataCorrect already stores: corrections, patterns, and quarantine.
- A heavy rewrite does not become a global replacement and does not become a hearing label.
- Names Vic types, including Grok, can be learned even when the spelling dictionary does not know them.
- The sent line is checked for grammar. Problems are shown. The line is not rewritten.
- Accepted hearing clips are kept locally so Nemotron can be adapted later without slowing a live dictation.

## Non-goals

- Voice Notes (`app_id` `voice-notes`) auto-submits with Enter. This design does not learn from that window. There is no edit before send.
- The hand-written list in `~/.config/whisper-overlay/glossary.txt` stays Vic's. Learned patterns are not written into that file.
- The Logseq plugin UI is not embedded in the overlay.
- Nemotron is not trained, swapped, or reloaded on the send path.
- An unchanged sent line teaches nothing.

## Anti-goals

- A paraphrase stored as if it had been spoken.
- A grammar pass that rewrites the sent line.
- A dictation rewrite written into Logseq's memory as a global spelling pattern.
- Audio kept for a line whose wording changed beyond spelling.

## Constraints

- The recognizer is Nemotron 3.5 streaming 0.6B. `nemotron-shim` accepts `initial_prompt` and ignores it. A word list cannot bias the live decode.
- Bonsai is `bonsai-8b` at `127.0.0.1:8080`. The refine pass in `src/keyboard.rs` skips lines shorter than three words.
- StrataCorrect persists `learningData` through `logseq.settings`. That object is not on disk for the overlay while Logseq is closed.
- `validateCorrection` rejects a spelling preference longer than two characters when `isWordSpelledCorrectly` is false. Grok is not a dictionary word. Proper-noun detection does not know it either.
- Spelling pairs are quarantined when either token is shorter than 3 characters, when normalized similarity is below 0.5, or when a chain or a burst (12 events in 1.5s) is below 0.72. Those constants live on `LearningService`.
- Pattern values for spelling are lowercased today. Dictation needs the casing Vic typed (`Grok`).
- This Alacritty window does not receive Enter from the overlay. Vic sends the line.

## Approaches

1. **Port the gates, keep a dictation-only store.** The overlay implements similarity, quarantine, and the small punctuation rules, and keeps its own file. Logseq never sees dictation lessons. Rejected because Vic asked for one memory.

2. **Let Bonsai decide and write memory.** One model call classifies the edit, fixes grammar, and stores pairs. Rejected as the writer. Bonsai can store a paraphrase as speech. The guard exists to stop that.

3. **Write only through the live plugin.** Dictation appends to `logseq.settings` while Logseq is open. Rejected as the only path. Dictation has to learn while Logseq is closed.

**Chosen combination.** Port the guard next to the overlay. Bonsai proposes and does not write. Both sides read and write one shared file in the `learningData` shape. The plugin keeps using that memory for Logseq corrections.

## How it works

### Shared memory

Source of truth: `~/.local/share/stratacorrect/learning-data.json`

```json
{
  "corrections": [],
  "patterns": {},
  "quarantine": [],
  "customWords": []
}
```

A correction matches `UserCorrection`: `original`, `preferred`, `context`, `surroundingContext`, `type` (`spelling`, `grammar`, or `capitalization`), `source`, `scope` (`global` or `contextual`), `timestamp`, `usageCount`, `lastUsed`. Dictation adds `surface`, the preferred text with Vic's casing. The plugin round-trips `surface` and `customWords`. It does not drop them on save.

Load order in the plugin: the file wins over `logseq.settings.learningData` when the file exists. Save writes the file, then the settings key. Writers merge by correction identity (`type`, lowercased `original`, lowercased `preferred`, `scope`, surrounding words). Usage counts add. A newer `lastUsed` wins. Quarantine union is by the existing quarantine key. `customWords` is a union. A last-write of the whole file is not allowed.

Cap remains 1000 corrections, oldest `lastUsed` dropped, matching the plugin.

### What a send teaches

When the overlay types into a window that is not Voice Notes, it stores a pending lesson: window id, the exact typed string, the audio, and the time. It does not read the prompt buffer and it does not take Enter.

The lesson closes when that window submits a user message. The submitted text is the label. Several dictations before one Enter are one lesson: the typed strings are concatenated in order. If no submitted text can be tied to that window, the lesson is discarded. Nothing is inferred.

Alignment:

- Compare tokens. A swap whose tokens are at least 3 characters and whose normalized similarity is at least 0.5 is a spelling candidate.
- Insertions and deletions are not spelling pairs.
- If any change is not an accepted spelling pair, the line is a heavy rewrite. Close spelling candidates inside it are still extracted and can become global patterns. The sentence is not stored as one quarantine entry and it is not stored as one pattern. The audio is not a hearing label.

Candidates go through the guard before anything is stored:

- Reject empty preferences, short-token pairs, similarity below 0.5, chain or burst rules below 0.72, and the punctuation failures already in `validateCorrection` (modal `of`, missing space after a comma, missing space after a period before a capital, excessive spaces).
- If the preferred spelling is not a dictionary word, add its lowercased form to `customWords` and accept it. Vic typing the word is the evidence. This is how Grok gets in.
- A candidate that fails for any other reason is quarantined with the same reason strings the plugin uses, or dropped when the plugin would drop it (identical text).
- A passing spelling pair is stored with `source: "manual-override"`, `scope: "global"`, `surface` set to the typed casing, and becomes a pattern on first use. The pattern value is `surface`, not a lowercased copy.
- Grammar and capitalization candidates are stored only after Bonsai proposes them and the same validation passes. Grammar becomes a pattern on the second use unless Vic's edit was only that change, in which case first use is enough. That matches `minUsageForPattern` when `wasEdited` is set.

### Sent text

A pending lesson records the session directory under `~/.grok/sessions` whose `chat_history.jsonl` has the newest mtime when the overlay types, and the file length at that moment. For 10 minutes the overlay watches that file. The first new record with `"type":"user"` is the sent text. Join each `content[].text`. Several dictations before that record are one lesson: join the typed strings in order with a single space. If 10 minutes pass with no new user record, drop the lesson and its audio. Voice Notes does not open a lesson.

### Bonsai's job

Every closed lesson asks Bonsai once, after send. Typing does not wait. The prompt gets the typed text and the sent text as data. It returns JSON only, with `pairs` (`original`, `preferred`, `type`) and `grammar` (`message` only). It does not return a rewritten line.

Proposed pairs are used only when the line is a heavy rewrite. On a small edit the aligner owns the pairs, and Bonsai's pairs are ignored. Grammar findings are used on every lesson. The call timeout is 8 seconds. If Bonsai is down, the body is not JSON, or the call times out, the grammar list is empty and the aligner's spelling candidates are still considered. Every pair that is used still passes the guard. Bonsai does not write the file.

### Applying memory on the next dictation

`with_glossary` keeps reading `glossary.txt`. It also appends global spelling patterns from the shared file, using `surface` when present. The hand list is unchanged.

Before typing, including lines shorter than three words, the overlay replaces whole tokens that match a global spelling pattern. Matching is case-insensitive. The replacement is `surface`. Tokens inside a longer word are left alone. The existing Bonsai punctuate pass still runs only for lines of three or more words, and it still sees those terms in its prompt.

A contextual correction beats a global one when the neighboring words match, matching `getPreferredCorrection`. A quarantined pair is not applied. A stored pair that fails validation on read is skipped and left stored.

### Grammar on the sent line

The check is the deterministic punctuation and capitalization rules above, plus Bonsai's findings on that line. The first problem is shown on the overlay HUD until the next dictation. Nothing is typed back into the terminal. The sent message is not changed. A finding does not by itself create a learned pair. Only a pair that passed the guard is stored.

### Hearing

For a lesson whose every change was an accepted spelling pair, keep the audio and a sidecar with the typed text, the sent text, and the accepted pairs. Directory: `~/.local/state/whisper-overlay/hearing/`. Heavy rewrites and discarded lessons delete their audio.

A separate offline step adapts Nemotron from that directory only. It does not run on send, and it does not run just because a clip was saved. Loading adapted weights into `whisper-stt-server` is part of that later step, not part of typing. Clips that fail the rule above are never training input.

## Calls made in this design

- Shared file `~/.local/share/stratacorrect/learning-data.json` is the source of truth, because `logseq.settings` is unavailable while Logseq is closed.
- Unknown preferred names go onto `customWords` and are accepted. Otherwise Grok never passes the spelling check.
- Pattern values keep Vic's casing in `surface`.
- The local token replace runs even under three words, because those lines never reach Bonsai.
- Grammar problems go to the HUD and do not alter the sent line. Every closed lesson asks Bonsai for grammar findings. Pairs from Bonsai are used only on a heavy rewrite.
- The sent text is the first new `type:user` record in the newest `~/.grok/sessions/*/chat_history.jsonl`. The lesson waits 10 minutes.
- Voice Notes is out of this version.
- Similarity is `1 - levenshtein / max(length)`, or `1` when the strings are equal or empty.
- Eligible hearing clips are kept up to 200, oldest deleted. Hearing adaptation stays offline and only consumes clips whose entire edit was accepted spelling pairs. The HUD uses `UiAction::StatusMessage`.

## Left to the builder

- The file lock and the merge implementation, as long as a full-file overwrite cannot drop the other writer's new pairs.
- The offline Nemotron adaptation method, as long as live dictation latency is unchanged and the server can load the result. Saving eligible clips is in scope. Running the adaptation is not.
