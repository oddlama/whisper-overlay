# Dictation targeting: confirm the focus, drain the keys, fall back to the clipboard

## What changed

Dictation already aimed its text at the window it was started from
(`stt-toggle` records `niri msg -j focused-window` at key-down, the overlay
refocuses that id before typing). The aim was not *trustworthy*: it hit often
enough to look correct and missed often enough that text landed in whichever
window the user had moved on to. Four separate causes, all in
`src/keyboard.rs`, plus one diagnostic gap in `stt-toggle`.

- `src/keyboard.rs`
  - **Focus is now confirmed, not assumed.** `focus_window` ran
    `niri msg action focus-window`, slept a fixed 120ms and declared victory.
    It now polls `niri msg -j focused-window` every 25ms for up to 1200ms until
    the target actually holds focus, then waits a 90ms `FOCUS_SETTLE` grace for
    the client to wire up its input method. Success means the compositor
    confirmed the move; exit status 0 only ever meant the request was accepted.
  - **A missed target no longer sprays text into an unrelated window.** The new
    `Aim` enum splits three cases that the old `Option<u64>` return conflated:
    `Landed` (type), `Untargeted` (no record at key-down -- type where focus is,
    the pre-targeting behaviour), `Missed` (a target was recorded but focus
    would not land). On `Missed` nothing is typed: the text goes to the live
    clipboard via `wl-copy` and a `notify-send` says so.
  - **The keys are drained before focus moves back.** `ydotool` exits when it
    has written to its uinput device, not when the compositor has delivered the
    events, so the hand-back to the user's current window was racing the tail of
    the dictation. `settle_after_typing` waits `120 + chars` ms, capped at
    600ms, matching `ydotool type -d 1`'s ~1ms per keystroke.
  - **The hand-back yields to anything that grabbed focus.** It now runs only
    when the target still holds focus after typing, instead of forcing focus
    somewhere unconditionally.
- `~/.local/bin/stt-toggle`
  - Writes `target-window.desc` (`id<TAB>app_id<TAB>title`) alongside the id, so
    a dictation that ends up on the clipboard can be traced to the window it was
    aimed at after the fact.

## Why it mattered

"Sometimes it goes to the wrong window" is the signature of a race, not of a
missing feature, and the feature was already there. The 120ms sleep was a guess
that a heavy toolkit (Chromium, Electron, Wine) loses; when it lost, the whole
dictation went into whatever the user had switched to. Both the confirmation
poll and the post-type drain replace guessed timings with observed state, and
the clipboard fallback means a miss now costs one Ctrl+V instead of the text.

## Gotchas / pitfalls

- `wl-copy` is deliberately on the failure path only. The happy path still uses
  `cliphist store`, which writes cliphist's database directly and leaves the
  live clipboard alone -- dictating must not clobber what the user copied.
- `focus_window` is called from a tokio task but blocks with
  `std::thread::sleep`. That is intentional and unchanged: the typing task is
  serial by construction (one dictation at a time) and the polling loop must not
  yield to another dictation mid-refocus.
- Restarting `whisper-overlay.service` kills an in-flight hold, because the
  overlay owns the evdev grab. Restart between dictations, not during one.
- `niri msg action focus-window --id` exits non-zero for a window that no longer
  exists, which is the only miss the old code could detect. Every other miss --
  focus refused, client too slow, another window grabbing it back -- was silent.

## Verification

- `cargo build --release` clean, no warnings; binary installed to
  `~/.cargo/bin/whisper-overlay`; `whisper-overlay.service` and
  `whisper-stt-server.service` both report `active` after restart.
- `bash -n ~/.local/bin/stt-toggle` passes; the new `jq` expression was run
  against live `niri msg -j focused-window` output and produced
  `32<TAB>Alacritty<TAB><title>`.
- Live speech behaviour not yet confirmed by the user: the miss path
  (clipboard + notification) needs a dictation aimed at a window that is then
  closed before the LLM refinement returns.
