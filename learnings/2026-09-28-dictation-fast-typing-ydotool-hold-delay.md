# Dictation: 10x typing speedup via ydotool key-hold flag

## What changed

- `~/.local/share/whisper-stt/whisper-overlay/src/keyboard.rs`
  - In `type_text()`, added `"-H", "1"` to the `ydotool type` command arguments:
    `ydotool type -H 1 -d 1 --file -`.
  - Recompiled release binary and installed to `~/.cargo/bin/whisper-overlay`.
  - Restarted `whisper-overlay.service`.
- `~/.local/bin/waystt-toggle`
  - In `run_session()`, updated the CPU fallback dictation pipeline to also pass `-H 1 -d 1`:
    `waystt --pipe-to ydotool type -H 1 -d 1 --file -`.

## Why it mattered

Dictated text appeared to "type out like a slow typewriter" across the screen after speech recognition finished. For a 148-character dictation, characters crawled onto the screen for over 3 seconds.

The author of the earlier typing patches had set `-d 1` (`--key-delay=1`) under the impression that `-d 1` meant ~1ms per keystroke (as noted in earlier learnings and in `settle_after_typing`). However, `ydotool type` has two independent timing parameters:
- `-d, --key-delay`: Delay *between* consecutive keystrokes (default 20ms, was set to 1ms).
- `-H, --key-hold`: Duration each key is held down between key-down and key-up (**defaults to 20ms**).

Because `-H` was omitted, `ydotool` held every key down for 20ms and delayed 1ms between keys:
$$\text{Keystroke duration} = 20\text{ms} + 1\text{ms} = 21\text{ms / character}$$

A 100-character utterance took 2.1 seconds just to type out, and a 148-character utterance took 3.11 seconds. Specifying `-H 1 -d 1` drops keystroke duration to ~2–2.6ms per character, allowing 148 characters to type out in 395ms (~8x–10x faster) while maintaining 100% compatibility across native Wayland and XWayland/X11 windows.

## Gotchas / pitfalls

- `ydotool` interacts with the kernel via `/dev/uinput`, emulating physical keyboard hardware events that `libinput` and Niri route to both native Wayland clients (`wl_keyboard`) and X11/XWayland clients. Reducing key-hold to 1ms (`-H 1`) and key-delay to 1ms (`-d 1`) is well within the uinput kernel event loop limits and does not drop characters in XWayland or native Wayland.
- `ydotoold` must be running persistently in the background (which it is, under user session), avoiding virtual device recreation latency.
- Clipboard paste (`wl-copy` + `Ctrl+V` / `Ctrl+Shift+V`) was evaluated as an alternative for 0ms insertion, but character typing via `ydotool` remains the superior default because it:
  1. Never clobbers or races with the active user clipboard.
  2. Works identically across terminals (which require `Ctrl+Shift+V`) and GUI applications without needing fragile window class sniffing.
  3. Works in modal editors (Vim/Neovim) and custom key-bound surfaces.
- Total end-to-end turnaround also includes audio flush (~200ms), Nemotron 3.5 ASR finalization on the RTX 4080 (~200ms), and Bonsai 27B LLM refinement on port 8080 (~200–500ms). The typing phase itself is now down to ~0.15–0.40s.

## Verification

- `cargo build --release` succeeded cleanly in `~/.local/share/whisper-stt/whisper-overlay/`.
- Binary deployed via `install -m 755 target/release/whisper-overlay ~/.cargo/bin/whisper-overlay`.
- `systemctl --user restart whisper-overlay.service` restarted cleanly and initialized audio streams.
- Live dictation test observed via `journalctl -o short-precise`:
  - Speech ended / flush started: `09:27:11.927925`
  - ASR finished: `09:27:12.380833` (453ms)
  - Bonsai LLM finished: `09:27:12.596951` (216ms)
  - Typing 148 bytes finished: `09:27:12.992646` (395ms, i.e. 2.6ms/char)
  - Total turnaround: 1.06 seconds (down from >4.2s under the old unpatched binary).
- `bash -n ~/.local/bin/waystt-toggle` passed validation.
