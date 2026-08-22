use color_eyre::eyre::Result;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;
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
            let interrupted = refocus_target_window();
            store_in_clipboard_history(&refined_text);
            type_text(&format!("{refined_text} "));
            if let Some(window_id) = interrupted {
                focus_window(window_id);
            }

            let _ = ui_sender.send(UiAction::HideWindow(Some(session_id))).await;
        }
    });

    Ok(())
}

/// Refocus the window the dictation was started from.
///
/// Typing goes to whatever holds focus at that moment, so anything that stole
/// focus while the user was speaking would swallow the text. stt-toggle records
/// the window id at key-down; this puts it back before a single character is
/// typed. A missing file or a window that has since closed is not an error --
/// in that case the text goes wherever focus currently is, as before.
///
/// Returns the window that had focus just now, when it is not the target, so
/// the caller can hand focus back after typing. Without that, dictating into a
/// window on another workspace drags the user off whatever they had moved on
/// to.
fn refocus_target_window() -> Option<u64> {
    let contents = fs::read_to_string(state_dir().join("target-window")).ok()?;
    let target: u64 = contents.trim().parse().ok()?;

    let current = focused_window_id();
    if current == Some(target) {
        return None;
    }

    if !focus_window(target) {
        return None;
    }
    current
}

fn focused_window_id() -> Option<u64> {
    let output = Command::new("niri")
        .args(["msg", "-j", "focused-window"])
        .output()
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    json.get("id")?.as_u64()
}

fn focus_window(window_id: u64) -> bool {
    let status = Command::new("niri")
        .args(["msg", "action", "focus-window", "--id", &window_id.to_string()])
        .status();
    match status {
        Ok(status) if status.success() => {
            // Focus changes are applied asynchronously by the compositor; acting
            // immediately can still race the previous window.
            std::thread::sleep(Duration::from_millis(120));
            true
        }
        Ok(_) => {
            eprintln!("window {window_id} is gone, leaving focus where it is");
            false
        }
        Err(e) => {
            eprintln!("could not focus window {window_id}: {e}");
            false
        }
    }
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
        .args(["type", "-d", "1", "--file", "-"])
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
