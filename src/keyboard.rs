use color_eyre::eyre::Result;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::runtime;

const REFINE_RULES: &str = "You are a speech-to-text post-processor. Input is a raw ASR transcript \
of dictation, often mis-recognised. Return the text the speaker meant to say.\n\
Rules:\n\
1. Fix punctuation, capitalisation and sentence splits.\n\
2. Delete filler words (um, uh, like, you know) and resolve self-corrections.\n\
3. AGGRESSIVELY repair mis-recognitions: when a word or phrase is nonsense in context, replace it \
with the similar-sounding words that make sense. Trust meaning over the literal transcript.\n\
4. Never answer, explain, expand or comment on the content. Change nothing that already makes sense.\n\
Output ONLY the corrected text.";

/// Few-shot pairs. A bare instruction is not enough: the 27B model plays it
/// safe and leaves obvious mishears untouched unless it has seen the edit
/// distance it is allowed to travel.
const REFINE_SHOTS: [(&str, &str); 2] = [
    (
        "so i opened the term in all and ran get status on the mane branch but it through an heir about detached head",
        "So I opened the terminal and ran git status on the main branch, but it threw an error about detached HEAD.",
    ),
    (
        "the a p i returns jason so we need to pars it before we can loop over the ray",
        "The API returns JSON, so we need to parse it before we can loop over the array.",
    ),
];

/// User-editable list of terms the ASR keeps mangling (Mod+R, niri, ydotool...).
/// Read on every refinement so edits take effect without a restart.
fn glossary_path() -> PathBuf {
    let config = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
        });
    config.join("whisper-overlay").join("glossary.txt")
}

fn system_prompt() -> String {
    let terms: Vec<String> = fs::read_to_string(glossary_path())
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();

    if terms.is_empty() {
        return REFINE_RULES.to_string();
    }
    format!(
        "{REFINE_RULES}\nThe speaker often says these terms; restore their exact spelling when \
something sounds like one of them: {}",
        terms.join(", ")
    )
}

async fn refine_text_with_llm(raw_text: &str) -> String {
    if raw_text.split_whitespace().count() < 3 {
        return raw_text.to_string();
    }

    let mut messages = vec![serde_json::json!({ "role": "system", "content": system_prompt() })];
    for (user, assistant) in REFINE_SHOTS {
        messages.push(serde_json::json!({ "role": "user", "content": user }));
        messages.push(serde_json::json!({ "role": "assistant", "content": assistant }));
    }
    messages.push(serde_json::json!({ "role": "user", "content": raw_text }));

    let payload = serde_json::json!({
        "messages": messages,
        "max_tokens": std::cmp::max(raw_text.split_whitespace().count() * 2 + 40, 200),
        "temperature": 0.1
    });

    let body = payload.to_string();
    let req = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );

    // The text is no longer typed the instant it arrives, so a slower, better
    // refinement is affordable. 1.5s used to truncate longer dictations.
    let result = tokio::time::timeout(Duration::from_millis(8000), async {
        let mut stream = TcpStream::connect("127.0.0.1:8080").await.ok()?;
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.ok()?;
        let resp_str = String::from_utf8_lossy(&response);
        let body_start = resp_str.find("\r\n\r\n")? + 4;
        let json: serde_json::Value = serde_json::from_str(&resp_str[body_start..]).ok()?;
        let content = json["choices"][0]["message"]["content"].as_str()?;
        let cleaned = if content.contains("<think>") {
            content.split("</think>").last().unwrap_or(content)
        } else {
            content
        };
        let trimmed = cleaned.trim().trim_matches('"').trim();
        if !trimmed.is_empty() {
            Some(trimmed.to_string())
        } else {
            None
        }
    })
    .await;

    match result {
        Ok(Some(refined)) => {
            eprintln!("Bonsai LLM refined text: {refined}");
            refined
        }
        _ => raw_text.to_string(),
    }
}

use crate::app::UiAction;

pub fn spawn_virtual_keyboard(
    mut virtual_keyboard_receiver: mpsc::Receiver<(u64, String)>,
    ui_sender: mpsc::Sender<UiAction>,
) -> Result<()> {
    runtime().spawn(async move {
        while let Some((session_id, line)) = virtual_keyboard_receiver.recv().await {
            // Strip newlines: upstream appends '\n' per utterance, which a
            // terminal or chat input treats as Enter.
            let text = line.replace('\n', " ");
            let text = text.trim();
            if text.is_empty() {
                continue;
            }

            let refined_text = refine_text_with_llm(text).await;

            // Show the refined text while it is being typed, so the user can see
            // what the LLM did without an extra keypress standing between
            // dictation and insertion.
            let _ = ui_sender
                .send(UiAction::Refined(session_id, refined_text.clone()))
                .await;

            // Aim the text at the window the dictation was started from, then
            // give focus back to wherever the user has moved on to.
            let target = target_window_id();
            let previous = focused_window_id();
            let aim = aim_at_target(target, previous);

            store_in_clipboard_history(&refined_text);

            match aim {
                // Nothing was aimed at (no window focused at key-down): type
                // where focus is, which is the pre-targeting behaviour.
                Aim::Untargeted => type_text(&format!("{refined_text} ")),
                Aim::Landed => {
                    type_text(&format!("{refined_text} "));
                    // ydotool exits once it has written to uinput, not once the
                    // compositor has delivered the keys. Handing focus back
                    // immediately drops the tail of a long dictation into the
                    // window the user moved to.
                    settle_after_typing(refined_text.len());
                    if let (Some(target), Some(previous)) = (target, previous) {
                        // Only hand back if the target still holds focus: if
                        // something else grabbed it meanwhile, forcing focus
                        // elsewhere would fight the user.
                        if previous != target && focused_window_id() == Some(target) {
                            focus_window(previous);
                        }
                    }
                }
                // The target is unreachable (closed, or focus refused to land).
                // Typing now would spray the dictation into an unrelated window,
                // so put it on the clipboard instead and say so.
                Aim::Missed => {
                    eprintln!("could not reach the target window; text left on the clipboard");
                    copy_to_clipboard(&refined_text);
                    notify_clipboard_fallback(&refined_text);
                }
            }

            let _ = ui_sender.send(UiAction::HideWindow(Some(session_id))).await;
        }
    });

    Ok(())
}

/// Outcome of pointing focus at the window the dictation was started from.
enum Aim {
    /// The target holds focus; it is safe to type.
    Landed,
    /// No target was recorded -- type wherever focus happens to be.
    Untargeted,
    /// A target was recorded but focus would not land on it.
    Missed,
}

/// Put focus on the window the dictation was started from.
///
/// Typing goes to whatever holds focus at that moment, so anything that stole
/// focus while the user was speaking would swallow the text. stt-toggle records
/// the window id at key-down; this puts it back before a single character is
/// typed.
///
/// A missing record is not an error -- the text then goes wherever focus
/// currently is, as before. A record that cannot be focused *is*: typing into
/// an unrelated window is worse than not typing, so the caller falls back to
/// the clipboard.
fn aim_at_target(target: Option<u64>, previous: Option<u64>) -> Aim {
    let Some(target) = target else {
        return Aim::Untargeted;
    };
    if previous == Some(target) {
        return Aim::Landed;
    }
    if focus_window(target) {
        Aim::Landed
    } else {
        Aim::Missed
    }
}

fn target_window_id() -> Option<u64> {
    let contents = fs::read_to_string(state_dir().join("target-window")).ok()?;
    contents.trim().parse().ok()
}

fn focused_window_id() -> Option<u64> {
    let output = Command::new("niri")
        .args(["msg", "-j", "focused-window"])
        .output()
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    json.get("id")?.as_u64()
}

/// How long to wait for the compositor to actually hand focus over.
///
/// niri applies focus asynchronously and the client has to process focus-in
/// before its text field will accept keys; a heavier toolkit (Chromium,
/// Electron, Wine) needs noticeably longer than a native one. The old fixed
/// 120ms sleep was a guess that a slow client lost, which is what made
/// dictation land in the wrong window "sometimes". Poll for the real state
/// instead.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(1200);
const FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Grace period after focus is confirmed, for the client to wire up its input
/// method. Confirmation only proves the compositor moved focus, not that the
/// application is ready to receive.
const FOCUS_SETTLE: Duration = Duration::from_millis(90);

/// Focus a window and wait until the compositor confirms it, or give up.
fn focus_window(window_id: u64) -> bool {
    let status = Command::new("niri")
        .args(["msg", "action", "focus-window", "--id", &window_id.to_string()])
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(_) => {
            eprintln!("window {window_id} is gone, leaving focus where it is");
            return false;
        }
        Err(e) => {
            eprintln!("could not focus window {window_id}: {e}");
            return false;
        }
    }

    let deadline = Instant::now() + FOCUS_TIMEOUT;
    loop {
        if focused_window_id() == Some(window_id) {
            std::thread::sleep(FOCUS_SETTLE);
            return true;
        }
        if Instant::now() >= deadline {
            eprintln!("focus never landed on window {window_id} within {FOCUS_TIMEOUT:?}");
            return false;
        }
        std::thread::sleep(FOCUS_POLL_INTERVAL);
    }
}

/// Wait for the typed keys to drain before letting focus move again.
///
/// `ydotool` exits once it has written the events to its uinput device, which
/// is well before the compositor has delivered them to the client. Handing
/// focus back at that moment drops the tail of a long dictation into whatever
/// the user moved on to. `type -d 1` spends ~1ms per keystroke, so scale the
/// wait with the payload and keep a floor for short ones.
fn settle_after_typing(chars: usize) {
    let millis = (120 + chars).min(600) as u64;
    std::thread::sleep(Duration::from_millis(millis));
}

/// Push the dictation into cliphist so it shows up in the Mod+V history.
///
/// `cliphist store` writes straight to its database, so the live clipboard is
/// left alone -- nothing the user copied gets clobbered by dictating.
fn store_in_clipboard_history(text: &str) {
    let result = Command::new("cliphist")
        .arg("store")
        .stdin(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .take()
                .expect("stdin was piped")
                .write_all(text.as_bytes())?;
            child.wait()
        });
    if let Err(e) = result {
        eprintln!("could not add dictation to clipboard history: {e}");
    }
}

/// Put the dictation on the live clipboard.
///
/// Only used when the text could not be typed into its target window --
/// dictating normally must not clobber whatever the user has copied, which is
/// why the happy path uses `cliphist store` instead.
fn copy_to_clipboard(text: &str) {
    let result = Command::new("wl-copy")
        .arg("--")
        .arg(text)
        .status();
    match result {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("wl-copy exited with {status}"),
        Err(e) => eprintln!("could not copy dictation to the clipboard: {e}"),
    }
}

/// Tell the user where the text went when it could not be typed.
fn notify_clipboard_fallback(text: &str) {
    let preview: String = text.chars().take(60).collect();
    let ellipsis = if text.chars().count() > 60 { "..." } else { "" };
    let _ = Command::new("notify-send")
        .args([
            "--app-name=whisper-overlay",
            "--icon=audio-input-microphone",
            "Dictation copied to clipboard",
            &format!("Target window was gone -- paste it: {preview}{ellipsis}"),
        ])
        .status();
}

fn state_dir() -> PathBuf {
    std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
                .join(".local/state")
        })
        .join("stt-toggle")
}

/// Types the refined text into whatever window has focus.
/// Enigo's wayland/x11 backends report success but the text never reaches
/// niri-focused windows; ydotool's uinput virtual device does.
fn type_text(payload: &str) {
    let result = Command::new("ydotool")
        .args(["type", "-H", "1", "-d", "1", "--file", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .take()
                .expect("stdin was piped")
                .write_all(payload.as_bytes())?;
            child.wait()
        });
    match result {
        Ok(status) if status.success() => eprintln!("typed {} bytes via ydotool", payload.len()),
        Ok(status) => eprintln!("ydotool type exited with {status}"),
        Err(e) => eprintln!("Failed to type text via ydotool: {e}"),
    }
}
