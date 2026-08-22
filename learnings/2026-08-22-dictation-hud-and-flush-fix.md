# Dictation: whole-session HUD, LLM refinement, and the flush that never fired

## What changed

Voice dictation (hold Mod+R, speak, release) keeps its two-press shape: the
refined text types itself, no extra confirm press. What changed is what the
HUD shows, how the refinement is prompted, and a server bug that silently
dropped whole sessions.

- `~/.local/share/whisper-stt/realtime-stt-server.py`
  - **Flush watchdog.** The recorder thread only emitted the final `result`
    when `recorder.text()` returned fresh text *after* the client flush. If the
    speaker paused past `post_speech_silence_duration` (0.7s) before releasing
    the key, the last utterance had already finalised, nothing new arrived, and
    no `result` was ever sent. The client waited out its flush timeout and
    discarded the session. A watchdog thread now waits 2s after the flush and,
    if no result went out, sends the accumulated `session_text_parts` itself
    (or `flush_done` when nothing was transcribed). `Client.result_sent` keeps
    the watchdog and the recorder thread from both sending.
- `~/.local/share/whisper-stt/whisper-overlay/src/keyboard.rs`
  - Refinement prompt rewritten: explicit "aggressively repair
    mis-recognitions" rule, two few-shot pairs, and a user-editable glossary
    read from `~/.config/whisper-overlay/glossary.txt` on every request (no
    restart needed to add a term).
  - LLM timeout 1500ms -> 8000ms. The old ceiling silently fell back to raw
    ASR on longer dictations. Measured round trip on bonsai-27b is ~0.5s.
  - New `UiAction::Refined` shows the refined text in the HUD while it types.
    The "Refining text with Bonsai LLM" status was dropped as noise.
- `~/.local/share/whisper-stt/whisper-overlay/src/app.rs`
  - HUD line history no longer expires after 6s. The whole session stays on
    screen so the speaker can read back what they said; it clears on the next
    `Connected`.
  - `Disconnected` now hides the overlay when no text was handed to the typing
    task. Only that task sent `HideWindow`, so an empty ASR result left the
    HUD on screen indefinitely.

## Why it mattered

Two separate failures looked like one. Dictation appeared to "sometimes do
nothing" (the missing final `result`), and when it did nothing the HUD stayed
up forever (nobody sent `HideWindow`). Both are fixed at their real cause
rather than by a timeout.

## Gotchas / pitfalls

- A 27B model will *not* fix obvious homophones from an instruction alone; it
  plays safe and leaves them verbatim. It needed few-shot pairs before it
  would travel that edit distance, and a glossary before it would produce
  "Mod+R" from "modar".
- Power cost of the refine pass is a non-issue and was measured, not guessed:
  RTX 4080 idles at 18W with the model resident, peaks 99W for ~0.6s per
  refinement -- about 30 J, i.e. ~0.09 kWh per 10,000 dictations. The resident
  VRAM is paid for by Bonsai regardless.
- An intermediate design staged the refined text in
  `~/.local/state/stt-toggle/pending.txt` and pasted it on a third Mod+R.
  Reverted: the extra press slowed the flow and bought nothing, since the HUD
  text is not editable anyway. Nothing references that file now.
- Nerd-font glyphs in `app.rs` status markup are literal UTF-8 in the file;
  patching those lines by pasting text is how you end up with mojibake. Use
  `\u{f444}` escapes in new code.

## Verification

- `cargo build --release` clean, no warnings; binary installed to
  `~/.cargo/bin`; `whisper-overlay.service` and `whisper-stt-server.service`
  both report `active`.
- Server patch compile-checked with the venv-nemo interpreter
  (`python -m py_compile`) before restart; server logs `Server ready to accept
  connections`.
- Refinement prompt tested against the live llama-server with a real mangled
  transcript: `"when i press modar again"` -> `"when I press Mod+R again"`,
  0.48s round trip.
- Power figures from `nvidia-smi --query-gpu=power.draw -lms 100` sampled
  across a single refine request.
- Live speech behaviour of the final build not yet confirmed by the user.

## Follow-up: targeting, history, theming, and the inconsistent HUD

- **Text lands where it was aimed.** `stt-toggle` records `niri msg -j
  focused-window` at key-down; before typing, the overlay focuses that window
  id, types, then hands focus back to whatever the user moved to in the
  meantime. Without the hand-back, dictating into a window on another
  workspace dragged the view off the user's current work.
- **Dictations enter the Mod+V history.** Each refined result is piped to
  `cliphist store`, which writes to cliphist's database directly, so the live
  clipboard is never clobbered by dictating.
- **The HUD was inconsistent for two independent reasons.** Only the
  refine-and-type task sent `HideWindow`, so a second dictation started while
  the first was still refining got closed by the first one's message. Messages
  now carry a session id and stale ones are dropped. Separately,
  `whisper-overlay-theme` restarts the overlay -- which owns the evdev hold --
  so a Noctalia palette change mid-dictation silently killed the session. The
  script now skips the restart while a hold is active, and `stt-toggle`
  discards a hold marker older than the overlay's start time.
- **HUD colours follow the Noctalia bar capsule** (`bar.capsuleColorKey`), with
  every foreground colour chosen by measured WCAG contrast rather than trusted
  from the theme, since the capsule can be light or dark. The confidence ramp
  keeps its red-to-green hue sweep and negotiates only lightness.
- **Dimming unfocused windows needed the wallpaper gone.** niri has no
  per-window dim filter, only `opacity`, and `niri msg layers` showed
  `noctalia-wallpaper-*` sitting on the *background layer*, which paints above
  niri's `layout background-color`. So a solid workspace colour changed
  nothing and dimmed windows still showed the photo. The fix was Noctalia's
  own `wallpaper.useSolidColor`; with a flat backdrop, `opacity 0.17` reads as
  dim rather than see-through. Cost: no photo wallpaper.
