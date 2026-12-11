use std::collections::{HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::app::UiAction;
use crate::learning::{
    align_tokens, alphanumeric_core, apply_judge, both_known_words, correction_type_name,
    decide_lesson, kept_original_contexts, neighbor_core, omit_reverted_pairs, parse_judge,
    reverted_applied, sent_line_finding, surface_for_token, whitespace_spans, with_known_words,
    AlignOp, LearningFile, LessonDecision,
};

/// At most this many hearing clips. A clip is `stem.wav` plus `stem.json`, deleted together.
const HEARING_CLIP_CAP: usize = 200;
const JUDGE_SYSTEM: &str = r#"You compare a dictated line with the line the speaker sent. Return JSON only: {"pairs":[{"original":"","preferred":"","type":"spelling"}],"grammar":[{"message":""}]}. type is spelling, grammar, or capitalization. pairs are mishearings, not rewrites. grammar lists problems in the sent line. Do not rewrite the line. If a clear agreement or contraction error remains, name it; still do not rewrite."#;

/// One flushed capture, kept until the utterance that produced it opens a lesson or is dropped.
struct HeldClip {
    id: u64,
    pcm: Vec<u8>,
    claimed: bool,
}

static NEXT_UTTERANCE: AtomicU64 = AtomicU64::new(1);
static FLUSHED_AUDIO: Mutex<VecDeque<HeldClip>> = Mutex::new(VecDeque::new());
static STATUS_UI: Mutex<Option<mpsc::Sender<UiAction>>> = Mutex::new(None);
static CLIP_SEQ: AtomicU64 = AtomicU64::new(0);

/// How long a typed line waits for the next Grok user record.
const LESSON_WINDOW_MS: u64 = 10 * 60 * 1000;
const POLL_INTERVAL: Duration = Duration::from_millis(400);
/// Words per minute used to time the grammar notice. A longer notice stays up longer.
const READING_WPM: u64 = 200;
const READING_HOLD_MIN_MS: u64 = 2_500;
const READING_HOLD_MAX_MS: u64 = 20_000;

/// Sessions whose dictated line is in the terminal and has not been sent yet.
static PREVIEW_OPEN: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub(crate) struct PendingLesson {
    pub(crate) typed: String,
    /// Refined line before `apply_token_surfaces`. Kept until close.
    pub(crate) heard: String,
    pub(crate) session_dir: PathBuf,
    pub(crate) offset: u64,
    pub(crate) deadline_ms: u64,
    pub(crate) pcm: Vec<u8>,
    /// Dictation session that typed this line. A later session drops its finding.
    pub(crate) session_id: u64,
}

/// Voice Notes auto-submits, so there is no edit to learn.
pub(crate) fn should_open_lesson(voice_notes_submit: bool) -> bool {
    !voice_notes_submit
}

/// Directory under `root` whose `chat_history.jsonl` has the newest mtime,
/// plus that file's length from the same stat. A failed stat yields nothing.
pub(crate) fn newest_session_dir(root: &Path) -> Option<(PathBuf, u64)> {
    if !root.is_dir() {
        return None;
    }
    let mut best: Option<(SystemTime, PathBuf, u64)> = None;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if path.file_name().and_then(|name| name.to_str()) != Some("chat_history.jsonl") {
                continue;
            }
            let session = match path.parent() {
                Some(parent) => parent.to_path_buf(),
                None => continue,
            };
            let Some((modified, offset)) = ranked_history(entry.metadata()) else {
                continue;
            };
            let replace = match &best {
                Some((best_time, _, _)) => modified > *best_time,
                None => true,
            };
            if replace {
                best = Some((modified, session, offset));
            }
        }
    }
    best.map(|(_, session, offset)| (session, offset))
}

/// Mtime and length from one stat. A failed stat is not offset 0, so the lesson stays closed.
fn ranked_history(meta: std::io::Result<fs::Metadata>) -> Option<(SystemTime, u64)> {
    let meta = meta.ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

/// First `type == "user"` record at or after `offset`. `content[].text` is
/// concatenated. A trailing partial line is left for the next read.
pub(crate) fn take_new_user_text(jsonl: &str, offset: u64) -> Option<(String, u64)> {
    let mut cursor = (offset as usize).min(jsonl.len());
    while cursor < jsonl.len() && !jsonl.is_char_boundary(cursor) {
        cursor += 1;
    }
    while cursor < jsonl.len() {
        let rest = &jsonl[cursor..];
        if let Some(newline) = rest.find('\n') {
            let next = cursor + newline + 1;
            if let Some(text) = user_text(&rest[..newline]) {
                return Some((text, next as u64));
            }
            cursor = next;
            continue;
        }
        return user_text(rest).map(|text| (text, jsonl.len() as u64));
    }
    None
}

/// Join live typed lines and run the guard. An expired lesson teaches nothing.
/// The vec is always cleared. This does not write the shared file.
pub(crate) fn close_pending(
    lessons: &mut Vec<PendingLesson>,
    sent: &str,
    now_ms: u64,
) -> LessonDecision {
    let typed = live_typed(lessons, now_ms);
    let heard = live_heard(lessons, now_ms);
    lessons.clear();
    if typed.is_empty() {
        return quiet_lesson();
    }
    let mut decision = decide_lesson(&typed, sent, now_ms);
    omit_reverted_pairs(&mut decision, &heard, &typed, sent);
    decision
}

fn live_typed(lessons: &[PendingLesson], now_ms: u64) -> String {
    lessons
        .iter()
        .filter(|lesson| now_ms <= lesson.deadline_ms)
        .map(|lesson| lesson.typed.as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn live_heard(lessons: &[PendingLesson], now_ms: u64) -> String {
    lessons
        .iter()
        .filter(|lesson| now_ms <= lesson.deadline_ms)
        .map(|lesson| lesson.heard.as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Copy one streamed i16 chunk. The socket still receives the same bytes.
pub(crate) fn snapshot_pcm(chunk: &[u8], utterance: &mut Vec<u8>) {
    utterance.extend_from_slice(chunk);
}

/// Copy the untaken tail onto `utterance` and empty `pending`.
/// The returned bytes are that tail; the socket still has to send them.
pub(crate) fn take_residual(pending: &mut Vec<u8>, utterance: &mut Vec<u8>) -> Vec<u8> {
    let residual = std::mem::take(pending);
    snapshot_pcm(&residual, utterance);
    residual
}

/// Park this flush under a new id. Only that utterance may take or drop it.
/// Past 8 held clips, the oldest clip is deleted. Its id matches nothing else.
pub(crate) fn offer_flushed_audio(pcm: Vec<u8>) -> u64 {
    let id = NEXT_UTTERANCE.fetch_add(1, Ordering::Relaxed);
    let mut queue = FLUSHED_AUDIO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    const CAP: usize = 8;
    while queue.len() >= CAP {
        queue.pop_front();
    }
    queue.push_back(HeldClip {
        id,
        pcm,
        claimed: false,
    });
    id
}

/// `id` when that offer is still held. A missing or already claimed id yields
/// nothing; a newer clip is never returned in its place.
pub(crate) fn claim_flushed_audio(id: u64) -> Option<u64> {
    let mut queue = FLUSHED_AUDIO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let clip = queue
        .iter_mut()
        .find(|clip| clip.id == id && !clip.claimed)?;
    clip.claimed = true;
    Some(id)
}

fn take_flushed_audio(id: u64) -> Vec<u8> {
    let mut queue = FLUSHED_AUDIO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(index) = queue.iter().position(|clip| clip.id == id) else {
        return Vec::new();
    };
    queue.remove(index).map(|clip| clip.pcm).unwrap_or_default()
}

/// This utterance will not open a lesson. Drop its clip and no other.
pub(crate) fn discard_flushed_audio(id: u64) {
    let mut queue = FLUSHED_AUDIO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(index) = queue.iter().position(|clip| clip.id == id) {
        queue.remove(index);
    }
}

pub(crate) struct ObservedDictation {
    text: String,
    /// Line before `apply_token_surfaces`. The HUD names that change. Not typed.
    heard: String,
    utterance_id: Option<u64>,
    session_id: u64,
    /// Clear-grammar note already applied to the typed line. Not typed again.
    applied_note: Option<String>,
}

pub(crate) fn register_status_ui(sender: mpsc::Sender<UiAction>) {
    *STATUS_UI
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
}

/// Spawned from `spawn_virtual_keyboard` after `type_text` returns. Not awaited.
pub(crate) fn spawn_lesson_watcher() -> UnboundedSender<ObservedDictation> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    crate::runtime().spawn(watch_lessons(rx));
    tx
}

pub(crate) fn observe_typed(
    tx: &UnboundedSender<ObservedDictation>,
    payload: &str,
    heard: &str,
    utterance_id: Option<u64>,
    session_id: u64,
    applied_note: Option<String>,
) {
    if payload.is_empty() {
        if let Some(id) = utterance_id {
            discard_flushed_audio(id);
        }
        return;
    }
    let note = ObservedDictation {
        text: payload.to_string(),
        heard: heard.to_string(),
        utterance_id,
        session_id,
        applied_note,
    };
    if tx.send(note).is_err() {
        if let Some(id) = utterance_id {
            discard_flushed_audio(id);
        }
        eprintln!("lesson watcher is gone; dictation was not queued");
    }
}

fn user_text(line: &str) -> Option<String> {
    let line = line.trim().trim_end_matches('\r');
    if line.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("type").and_then(|kind| kind.as_str()) != Some("user") {
        return None;
    }
    Some(join_content(value.get("content")))
}

fn join_content(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    let Some(parts) = content.as_array() else {
        return String::new();
    };
    let mut text = String::new();
    for part in parts {
        if let Some(piece) = part.get("text").and_then(|value| value.as_str()) {
            text.push_str(piece);
        } else if let Some(piece) = part.as_str() {
            text.push_str(piece);
        }
    }
    text
}

fn quiet_lesson() -> LessonDecision {
    let mut decision = decide_lesson("", "", 0);
    decision.keep_audio = false;
    decision
}

fn sessions_root() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".grok/sessions")
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn lesson_text(payload: &str) -> String {
    payload.strip_suffix(' ').unwrap_or(payload).to_string()
}

async fn watch_lessons(mut rx: UnboundedReceiver<ObservedDictation>) {
    let mut lessons = Vec::new();
    while let Some(payload) = rx.recv().await {
        push_lesson(&mut lessons, payload).await;
        while let Ok(payload) = rx.try_recv() {
            push_lesson(&mut lessons, payload).await;
        }
        while !lessons.is_empty() {
            poll_lessons(&mut lessons).await;
            if lessons.is_empty() {
                break;
            }
            tokio::select! {
                biased;
                payload = rx.recv() => {
                    let Some(payload) = payload else {
                        return;
                    };
                    push_lesson(&mut lessons, payload).await;
                    while let Ok(payload) = rx.try_recv() {
                        push_lesson(&mut lessons, payload).await;
                    }
                }
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        }
    }
}

fn drop_unopened(utterance_id: Option<u64>) {
    if let Some(id) = utterance_id {
        discard_flushed_audio(id);
    }
}

async fn push_lesson(lessons: &mut Vec<PendingLesson>, payload: ObservedDictation) {
    let typed = lesson_text(&payload.text);
    let heard = lesson_text(&payload.heard);
    if typed.is_empty() {
        drop_unopened(payload.utterance_id);
        return;
    }
    let now = wall_ms();
    let found = tokio::task::spawn_blocking(move || newest_session_dir(&sessions_root()))
        .await
        .ok()
        .flatten();
    let Some((session_dir, offset)) = found else {
        eprintln!("no Grok session to learn from; dropping dictation");
        drop_unopened(payload.utterance_id);
        return;
    };
    let pcm = match payload.utterance_id {
        Some(id) => take_flushed_audio(id),
        None => Vec::new(),
    };
    mark_preview_open(payload.session_id);
    let session_id = payload.session_id;
    let preview_text = typed.clone();
    let preview_heard = heard.clone();
    let applied_note = payload.applied_note;
    lessons.push(PendingLesson {
        typed,
        heard,
        session_dir,
        offset,
        deadline_ms: now.saturating_add(LESSON_WINDOW_MS),
        pcm,
        session_id,
    });
    crate::runtime().spawn(async move {
        preview_grammar(session_id, preview_text, preview_heard, applied_note).await;
    });
}

async fn poll_lessons(lessons: &mut Vec<PendingLesson>) {
    let now = wall_ms();
    let mut expired = Vec::new();
    let mut kept = Vec::new();
    for lesson in lessons.drain(..) {
        if now > lesson.deadline_ms {
            expired.push(lesson);
        } else {
            kept.push(lesson);
        }
    }
    *lessons = kept;
    if !expired.is_empty() {
        for lesson in &expired {
            dismiss_preview(lesson.session_id).await;
        }
        let _ = close_pending(&mut expired, "", now);
    }
    if lessons.is_empty() {
        return;
    }

    let mut sessions = Vec::new();
    for lesson in lessons.iter() {
        if !sessions.contains(&lesson.session_dir) {
            sessions.push(lesson.session_dir.clone());
        }
    }
    for session in sessions {
        if !lessons.iter().any(|lesson| lesson.session_dir == session) {
            continue;
        }
        let min_offset = lessons
            .iter()
            .filter(|lesson| lesson.session_dir == session)
            .map(|lesson| lesson.offset)
            .min()
            .unwrap_or(0);
        let path = session.join("chat_history.jsonl");
        let jsonl = match fs::read_to_string(&path) {
            Ok(jsonl) => jsonl,
            Err(_) => continue,
        };
        let Some((sent, next)) = take_new_user_text(&jsonl, min_offset) else {
            continue;
        };
        let mut closing = Vec::new();
        let mut staying = Vec::new();
        for lesson in lessons.drain(..) {
            if lesson.session_dir == session && lesson.offset < next {
                closing.push(lesson);
            } else {
                staying.push(lesson);
            }
        }
        *lessons = staying;
        if closing.is_empty() {
            continue;
        }
        finish_lesson(&mut closing, &sent, now).await;
    }
}

async fn finish_lesson(lessons: &mut Vec<PendingLesson>, sent: &str, now: u64) {
    let session_ids: Vec<u64> = lessons.iter().map(|lesson| lesson.session_id).collect();
    for session_id in session_ids {
        // The line has been sent. A judge result that is still in flight must not
        // raise the notice after Enter, and one already showing should come down.
        dismiss_preview(session_id).await;
    }
    let typed = live_typed(lessons, now);
    let heard = live_heard(lessons, now);
    let pcm = concat_pcm(lessons);
    let mut decision = close_pending(lessons, sent, now);
    if !typed.is_empty() {
        // The aligner's flag, before `apply_judge` can add pairs.
        // An unchanged line is not heavy: `keep_audio` is also false then.
        // Grammar for the HUD was already shown from the typed line, before send.
        let heavy = decision.heavy;
        let judge = judge_lesson(&typed, sent).await;
        apply_judge(&mut decision, judge, heavy);
    }
    omit_reverted_pairs(&mut decision, &heard, &typed, sent);
    let path = crate::learning::learning_file_path();
    let keep_audio = decision.keep_audio;
    let pairs = clip_pairs(&decision);
    let heard_for_write = heard.clone();
    let typed_for_write = typed.clone();
    let sent_for_write = sent.to_string();
    let wrote = tokio::task::spawn_blocking(move || {
        write_lesson_at(
            &path,
            &mut decision,
            now,
            &heard_for_write,
            &typed_for_write,
            &sent_for_write,
        )
    })
    .await;
    match wrote {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("could not merge dictation lesson: {error}"),
        Err(error) => eprintln!("lesson write task failed: {error}"),
    }
    if keep_audio {
        save_clip(&typed, sent, &pairs, &pcm);
    }
}

fn correction_identity(value: &Value) -> String {
    let (prev, next) = surrounding_words(value);
    format!(
        "{}|{}|{}|{}|{}|{}",
        field_text(value, "type"),
        field_text(value, "original").to_lowercase(),
        field_text(value, "preferred").to_lowercase(),
        field_text(value, "scope"),
        prev,
        next,
    )
}

fn field_text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|field| field.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn surrounding_words(value: &Value) -> (String, String) {
    let surrounding = value.get("surroundingContext");
    let side = |name: &str| {
        surrounding
            .and_then(|value| value.get(name))
            .and_then(|field| field.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    (side("prev"), side("next"))
}

/// A spelling pair of two known words is context, not a new global spelling.
fn known_spelling_context(kind: &str, original: &str, preferred: &str) -> bool {
    kind == "spelling" && with_known_words(|words| both_known_words(original, preferred, words))
}

/// Previous and next letter cores of the swapped typed token. A missing side is `""`.
/// The next dictation is matched against the typed neighbors, not the edited line.
fn swap_neighbors(typed: &str, sent: &str, original: &str, preferred: &str) -> (String, String) {
    let typed_tokens: Vec<&str> = typed.split_whitespace().collect();
    let sent_tokens: Vec<&str> = sent.split_whitespace().collect();
    let Some(index) = swap_index(&typed_tokens, &sent_tokens, original, preferred) else {
        return (String::new(), String::new());
    };
    (
        neighbor_letter(&typed_tokens, index, -1),
        neighbor_letter(&typed_tokens, index, 1),
    )
}

fn swap_index(typed: &[&str], sent: &[&str], original: &str, preferred: &str) -> Option<usize> {
    if typed.len() == sent.len() {
        return typed.iter().zip(sent.iter()).position(|(left, right)| {
            token_core_is(left, original) && token_core_is(right, preferred)
        });
    }
    let mut typed_index = 0usize;
    for op in align_tokens(typed, sent) {
        match op {
            AlignOp::Same => typed_index += 1,
            AlignOp::Sub(left, right) => {
                if token_core_is(left, original) && token_core_is(right, preferred) {
                    return Some(typed_index);
                }
                typed_index += 1;
            }
            AlignOp::Del => typed_index += 1,
            AlignOp::Ins => {}
        }
    }
    None
}

fn neighbor_letter(tokens: &[&str], index: usize, step: isize) -> String {
    let mut cursor = index as isize;
    loop {
        cursor += step;
        if cursor < 0 || cursor >= tokens.len() as isize {
            return String::new();
        }
        if let Some(core) = letter_core_token(tokens[cursor as usize]) {
            return core.to_ascii_lowercase();
        }
    }
}

fn token_core_is(token: &str, expected: &str) -> bool {
    letter_core_token(token).is_some_and(|core| core.eq_ignore_ascii_case(expected))
}

fn token_cores_equal(left: &str, right: &str) -> bool {
    match (letter_core_token(left), letter_core_token(right)) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}

/// One alphabetic run. Internal punctuation has no core, matching `learning`.
fn letter_core_token(token: &str) -> Option<&str> {
    let start = token.find(|c: char| c.is_alphanumeric())?;
    let end_char = token.rfind(|c: char| c.is_alphanumeric())?;
    let end = end_char + token[end_char..].chars().next()?.len_utf8();
    let core = &token[start..end];
    if core.chars().all(|c: char| c.is_alphabetic()) {
        Some(core)
    } else {
        None
    }
}

fn json_u64(value: &Value, key: &str) -> u64 {
    let Some(number) = value.get(key).and_then(|field| field.as_number()) else {
        return 0;
    };
    if let Some(value) = number.as_u64() {
        return value;
    }
    number
        .as_i64()
        .map(|value| value.max(0) as u64)
        .unwrap_or(0)
}

/// Corrections, pattern-map entries, `customWords`, and quarantine rows.
/// Identical text is not a quarantine row. An existing quarantine key is kept.
/// Returns false when the value was left untouched because there is nothing to
/// merge or the shape cannot be merged safely.
fn merge_decision_into(
    current: &mut Value,
    decision: &LessonDecision,
    now_ms: u64,
    typed: &str,
    sent: &str,
) -> bool {
    if decision.patterns.is_empty()
        && decision.custom_words.is_empty()
        && decision.quarantined.is_empty()
    {
        return false;
    }
    if current.is_null() {
        *current = Value::Object(Map::new());
    }
    let Some(root) = current.as_object_mut() else {
        return false;
    };
    if !bucket_ok(root, "corrections", Value::is_array)
        || !bucket_ok(root, "patterns", Value::is_object)
        || !bucket_ok(root, "customWords", Value::is_array)
        || !bucket_ok(root, "quarantine", Value::is_array)
    {
        return false;
    }
    if !root.get("corrections").is_some_and(Value::is_array) {
        root.insert("corrections".into(), Value::Array(Vec::new()));
    }
    if !root.get("patterns").is_some_and(Value::is_object) {
        root.insert("patterns".into(), Value::Object(Map::new()));
    }
    if !root.get("quarantine").is_some_and(Value::is_array) {
        root.insert("quarantine".into(), Value::Array(Vec::new()));
    }
    if !root.get("customWords").is_some_and(Value::is_array) {
        root.insert("customWords".into(), Value::Array(Vec::new()));
    }

    // `bool` is true when this key is a grammar pair that has not reached two uses.
    let mut touched: Vec<(String, bool)> = Vec::new();
    for pattern in &decision.patterns {
        let original = pattern.key.trim().to_lowercase();
        let surface = pattern.surface.clone();
        let preferred = surface.trim().to_lowercase();
        if original.is_empty() || preferred.is_empty() || surface.trim().is_empty() {
            continue;
        }
        let correction_type = correction_type_name(&pattern.kind);
        if skip_stored_pair(&correction_type, &original, &surface) {
            continue;
        }
        let contextual = known_spelling_context(&correction_type, &original, &preferred);
        let (scope, prev, next) = if contextual {
            let (prev, next) = swap_neighbors(typed, sent, &original, &preferred);
            ("contextual", prev, next)
        } else {
            ("global", String::new(), String::new())
        };
        let identity = format!("{correction_type}|{original}|{preferred}|{scope}|{prev}|{next}");
        let Some(corrections) = root
            .get_mut("corrections")
            .and_then(|value| value.as_array_mut())
        else {
            return false;
        };
        let mut usage_count = 1u64;
        if let Some(existing) = corrections
            .iter_mut()
            .find(|correction| correction_identity(correction) == identity)
        {
            let count = json_u64(existing, "usageCount").saturating_add(1);
            usage_count = count;
            let old_last = json_u64(existing, "lastUsed");
            let Some(object) = existing.as_object_mut() else {
                continue;
            };
            object.insert("usageCount".into(), Value::from(count));
            if now_ms >= old_last {
                object.insert("lastUsed".into(), Value::from(now_ms));
                object.insert("surface".into(), Value::String(surface));
            }
        } else {
            let mut row = serde_json::json!({
                "original": original,
                "preferred": preferred,
                "surface": surface,
                "type": correction_type,
                "source": "manual-override",
                "scope": scope,
                "timestamp": now_ms,
                "usageCount": 1,
                "lastUsed": now_ms,
            });
            if contextual {
                if let Some(object) = row.as_object_mut() {
                    object.insert(
                        "surroundingContext".into(),
                        serde_json::json!({
                            "prev": prev,
                            "next": next,
                        }),
                    );
                }
            }
            corrections.push(row);
        }
        if !contextual && pattern_map_allows(&correction_type, usage_count, decision) {
            let first_use_grammar = correction_type == "grammar" && usage_count < 2;
            touched.push((original.clone(), first_use_grammar));
        }
    }
    if let Some(corrections) = root
        .get_mut("corrections")
        .and_then(|value| value.as_array_mut())
    {
        cap_corrections(corrections);
    }
    // A first-use grammar surface must not replace an existing spelling pattern.
    let touched: Vec<String> = touched
        .into_iter()
        .filter(|(key, first_use_grammar)| {
            !(*first_use_grammar && spelling_pattern_exists(root, key))
        })
        .map(|(key, _)| key)
        .collect();
    sync_pattern_values(root, &touched);
    union_quarantine(root, decision);
    if let Some(words) = root
        .get_mut("customWords")
        .and_then(|value| value.as_array_mut())
    {
        for word in &decision.custom_words {
            let word = word.trim().to_lowercase();
            if word.is_empty() {
                continue;
            }
            let known = words.iter().any(|value| {
                value
                    .as_str()
                    .is_some_and(|existing| existing.eq_ignore_ascii_case(&word))
            });
            if !known {
                words.push(Value::String(word));
            }
        }
    }
    true
}

fn union_quarantine(root: &mut Map<String, Value>, decision: &LessonDecision) {
    if decision.quarantined.is_empty() {
        return;
    }
    let Some(quarantine) = root
        .get_mut("quarantine")
        .and_then(|value| value.as_array_mut())
    else {
        return;
    };
    for entry in &decision.quarantined {
        if !entry.original.chars().any(|c| c.is_alphabetic()) {
            continue;
        }
        let key = if entry.key.trim().is_empty() {
            format!(
                "{}|{}=>{}",
                correction_type_name(&entry.kind),
                entry.original.trim().to_lowercase(),
                entry.preferred.trim().to_lowercase()
            )
        } else {
            entry.key.clone()
        };
        let known = quarantine
            .iter()
            .any(|row| row.get("key").and_then(|value| value.as_str()) == Some(key.as_str()));
        if known {
            continue;
        }
        quarantine.push(serde_json::json!({
            "key": key,
            "original": entry.original.trim().to_lowercase(),
            "preferred": entry.preferred.trim().to_lowercase(),
            "type": correction_type_name(&entry.kind),
            "reason": entry.reason,
        }));
    }
}

fn bucket_ok(root: &Map<String, Value>, key: &str, is_ok: fn(&Value) -> bool) -> bool {
    match root.get(key) {
        None | Some(Value::Null) => true,
        Some(value) => is_ok(value),
    }
}

/// Grammar enters the pattern map at `usageCount` 2. A non-heavy lesson whose
/// only accepted change is that grammar pair may enter on first use, unless
/// the key already has a spelling pattern.
fn pattern_map_allows(kind: &str, usage_count: u64, decision: &LessonDecision) -> bool {
    if kind != "grammar" {
        return true;
    }
    usage_count >= 2 || grammar_first_use_exception(decision)
}

fn grammar_first_use_exception(decision: &LessonDecision) -> bool {
    !decision.heavy
        && decision.patterns.len() == 1
        && decision
            .patterns
            .first()
            .is_some_and(|pattern| correction_type_name(&pattern.kind) == "grammar")
}

fn spelling_pattern_exists(root: &Map<String, Value>, key: &str) -> bool {
    let mapped = root
        .get("patterns")
        .and_then(|value| value.as_object())
        .is_some_and(|patterns| patterns.keys().any(|name| name.eq_ignore_ascii_case(key)));
    if !mapped {
        return false;
    }
    root.get("corrections")
        .and_then(|value| value.as_array())
        .is_some_and(|corrections| {
            corrections.iter().any(|correction| {
                field_text(correction, "original").eq_ignore_ascii_case(key)
                    && field_text(correction, "type").eq_ignore_ascii_case("spelling")
                    && !field_text(correction, "scope").eq_ignore_ascii_case("contextual")
            })
        })
}

fn sync_pattern_values(root: &mut Map<String, Value>, keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    let Some(corrections) = root.get("corrections").and_then(|value| value.as_array()) else {
        return;
    };
    let mut best: Vec<(String, u64, usize, String)> = Vec::new();
    for (index, correction) in corrections.iter().enumerate() {
        let original = field_text(correction, "original").to_lowercase();
        if !keys.iter().any(|key| key == &original) {
            continue;
        }
        // A grammar row below two uses must not supply the pattern while a
        // spelling correction for that key still exists.
        if field_text(correction, "type").eq_ignore_ascii_case("grammar")
            && json_u64(correction, "usageCount") < 2
            && corrections.iter().any(|other| {
                field_text(other, "original").eq_ignore_ascii_case(&original)
                    && field_text(other, "type").eq_ignore_ascii_case("spelling")
                    && !field_text(other, "scope").eq_ignore_ascii_case("contextual")
            })
        {
            continue;
        }
        let surface = correction
            .get("surface")
            .and_then(|value| value.as_str())
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                correction
                    .get("preferred")
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        if surface.is_empty() {
            continue;
        }
        let last = json_u64(correction, "lastUsed");
        let replace = match best.iter().find(|(key, _, _, _)| key == &original) {
            Some((_, best_last, best_index, _)) => (last, index) >= (*best_last, *best_index),
            None => true,
        };
        if replace {
            best.retain(|(key, _, _, _)| key != &original);
            best.push((original, last, index, surface));
        }
    }
    let Some(patterns) = root
        .get_mut("patterns")
        .and_then(|value| value.as_object_mut())
    else {
        return;
    };
    for (key, _, _, surface) in best {
        if let Some(existing) = patterns
            .keys()
            .find(|name| name.eq_ignore_ascii_case(&key))
            .cloned()
        {
            patterns.insert(existing, Value::String(surface));
        } else {
            patterns.insert(key, Value::String(surface));
        }
    }
}

fn cap_corrections(corrections: &mut Vec<Value>) {
    const CAP: usize = 1000;
    if corrections.len() <= CAP {
        return;
    }
    let mut order: Vec<usize> = (0..corrections.len()).collect();
    order.sort_by(|&left, &right| {
        json_u64(&corrections[left], "lastUsed")
            .cmp(&json_u64(&corrections[right], "lastUsed"))
            .then(left.cmp(&right))
    });
    let drop_count = corrections.len() - CAP;
    let mut drop: Vec<usize> = order.into_iter().take(drop_count).collect();
    drop.sort_unstable_by(|left, right| right.cmp(left));
    for index in drop {
        corrections.remove(index);
    }
}

fn write_lesson_at(
    path: &Path,
    decision: &mut LessonDecision,
    now_ms: u64,
    heard: &str,
    typed: &str,
    sent: &str,
) -> std::io::Result<()> {
    omit_reverted_pairs(decision, heard, typed, sent);
    let merging = !decision.patterns.is_empty()
        || !decision.custom_words.is_empty()
        || !decision.quarantined.is_empty();
    let kept = kept_original_contexts(typed, sent);
    let reverted = reverted_applied(heard, typed, sent);
    if !merging && kept.is_empty() && reverted.is_empty() {
        return Ok(());
    }
    let _lock = acquire_lock(path)?;
    let mut current = read_learning_value(path)?;
    if !current.is_object() && !current.is_null() {
        eprintln!(
            "learning file {} is not an object; not overwriting",
            path.display()
        );
        return Ok(());
    }
    if current.is_null() {
        current = Value::Object(Map::new());
    }
    let mut changed = false;
    if merging {
        if !merge_decision_into(&mut current, decision, now_ms, typed, sent) {
            eprintln!(
                "learning file {} is not mergeable; not overwriting",
                path.display()
            );
            return Ok(());
        }
        changed = true;
    }
    for (original, prev, next) in &kept {
        if reject_contextual(&mut current, original, prev, next) {
            changed = true;
        }
    }
    for revert in &reverted {
        if reject_contextual(&mut current, &revert.heard, &revert.prev, &revert.next) {
            changed = true;
        }
    }
    if changed {
        write_atomically(path, &current)?;
    }
    Ok(())
}

/// Remove one contextual correction with this original and these neighbors.
/// A different neighbor or a global row stays.
fn reject_contextual(file: &mut Value, original: &str, prev: &str, next: &str) -> bool {
    let Some(corrections) = file
        .get_mut("corrections")
        .and_then(|value| value.as_array_mut())
    else {
        return false;
    };
    let Some(index) = corrections
        .iter()
        .position(|row| contextual_same_neighbors(row, original, prev, next))
    else {
        return false;
    };
    corrections.remove(index);
    true
}

fn contextual_same_neighbors(row: &Value, original: &str, prev: &str, next: &str) -> bool {
    if !field_text(row, "scope").eq_ignore_ascii_case("contextual") {
        return false;
    }
    let stored = field_text(row, "original");
    let same_original =
        stored.eq_ignore_ascii_case(original) || token_cores_equal(&stored, original);
    if !same_original {
        return false;
    }
    let (row_prev, row_next) = surrounding_words(row);
    row_prev.eq_ignore_ascii_case(prev) && row_next.eq_ignore_ascii_case(next)
}

/// Equal spelling cores are not a fix. An original with no letters is not a row.
fn skip_stored_pair(kind: &str, original: &str, surface: &str) -> bool {
    if !original.chars().any(|c| c.is_alphabetic()) {
        return true;
    }
    kind == "spelling" && token_cores_equal(original, surface)
}

fn read_learning_value(path: &Path) -> std::io::Result<Value> {
    match fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Value::Object(Map::new())),
        Ok(text) => serde_json::from_str(&text)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(error) => Err(error),
    }
}

fn write_atomically(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let temp = temp_path(path);
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

fn sibling_name(path: &Path, suffix: &str) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("learning-data.json");
    path.with_file_name(format!(".{name}.{suffix}"))
}

fn temp_path(path: &Path) -> PathBuf {
    sibling_name(path, &format!("{}.tmp", std::process::id()))
}

fn lock_path(path: &Path) -> PathBuf {
    sibling_name(path, "lock")
}

struct LockGuard {
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_lock(path: &Path) -> std::io::Result<LockGuard> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let path = lock_path(path);
    let start = Instant::now();
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(LockGuard { path }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if lock_is_stale(&path) {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                if start.elapsed() > Duration::from_secs(2) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "learning file lock busy",
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(error),
        }
    }
}

fn lock_is_stale(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > Duration::from_secs(10))
}

fn concat_pcm(lessons: &[PendingLesson]) -> Vec<u8> {
    let mut pcm = Vec::new();
    for lesson in lessons {
        pcm.extend_from_slice(&lesson.pcm);
    }
    pcm
}

fn clip_pairs(decision: &LessonDecision) -> Vec<Value> {
    decision
        .patterns
        .iter()
        .map(|pattern| {
            serde_json::json!({
                "original": pattern.key,
                "preferred": pattern.surface,
                "type": correction_type_name(&pattern.kind),
            })
        })
        .collect()
}

/// 16 kHz, mono, 16-bit PCM.
pub(crate) fn write_wav(path: &Path, pcm_s16le: &[u8]) -> std::io::Result<()> {
    let data_len = u32::try_from(pcm_s16le.len())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    let mut bytes = Vec::with_capacity(44 + pcm_s16le.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&16_000u32.to_le_bytes());
    bytes.extend_from_slice(&32_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.extend_from_slice(pcm_s16le);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(&bytes)?;
    Ok(())
}

pub(crate) fn prune_hearing_dir(dir: &Path, max_clips: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    struct ClipGroup {
        stem: String,
        modified: SystemTime,
        paths: Vec<PathBuf>,
    }
    let mut groups: Vec<ClipGroup> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(stem) = name
            .strip_suffix(".wav")
            .or_else(|| name.strip_suffix(".json"))
        else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(UNIX_EPOCH);
        let path = entry.path();
        if let Some(group) = groups.iter_mut().find(|group| group.stem == stem) {
            if modified < group.modified {
                group.modified = modified;
            }
            group.paths.push(path);
        } else {
            groups.push(ClipGroup {
                stem: stem.to_string(),
                modified,
                paths: vec![path],
            });
        }
    }
    if groups.len() <= max_clips {
        return;
    }
    groups.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then(left.stem.cmp(&right.stem))
    });
    let drop_count = groups.len() - max_clips;
    for group in groups.into_iter().take(drop_count) {
        for path in group.paths {
            let _ = fs::remove_file(path);
        }
    }
}

fn hearing_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
                .join(".local/state")
        });
    base.join("whisper-overlay").join("hearing")
}

fn save_clip(typed: &str, sent: &str, pairs: &[Value], pcm: &[u8]) {
    if pcm.is_empty() {
        return;
    }
    let dir = hearing_dir();
    if let Err(error) = fs::create_dir_all(&dir) {
        eprintln!("could not create hearing dir: {error}");
        return;
    }
    let stem = format!(
        "{}-{}-{}",
        wall_ms(),
        std::process::id(),
        CLIP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let wav_path = dir.join(format!("{stem}.wav"));
    let json_path = dir.join(format!("{stem}.json"));
    if let Err(error) = write_wav(&wav_path, pcm) {
        eprintln!("could not write hearing clip: {error}");
        return;
    }
    let sidecar = serde_json::json!({
        "typed": typed,
        "sent": sent,
        "pairs": pairs,
    });
    match serde_json::to_string_pretty(&sidecar) {
        Ok(text) => {
            if let Err(error) = fs::write(&json_path, format!("{text}\n")) {
                eprintln!("could not write hearing sidecar: {error}");
            }
        }
        Err(error) => eprintln!("could not encode hearing sidecar: {error}"),
    }
    prune_hearing_dir(&dir, HEARING_CLIP_CAP);
}

/// How long the grammar notice stays up. `READING_WPM` is the reading speed.
/// A longer notice is given more time, inside a floor and a ceiling.
fn reading_hold_ms(message: &str) -> u64 {
    let words = message.split_whitespace().count().max(1) as u64;
    let ms = words.saturating_mul(60_000) / READING_WPM;
    ms.clamp(READING_HOLD_MIN_MS, READING_HOLD_MAX_MS)
}

fn mark_preview_open(session_id: u64) {
    PREVIEW_OPEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(session_id);
}

fn preview_is_open(session_id: u64) -> bool {
    PREVIEW_OPEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&session_id)
}

fn take_preview(session_id: u64) -> bool {
    PREVIEW_OPEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&session_id)
}

/// Words named on the HUD when `surface_for_token` changes one typed token.
/// `prev` is that token's previous neighbor. Empty means that side is absent.
#[derive(Clone)]
struct ReplacementNotice {
    original: String,
    surface: String,
    prev: String,
}

/// Grammar finding, then the replacement. `None` when both are empty.
/// A grammar finding that does not end with `.`, `!`, or `?` gains a period.
fn notice_line(
    grammar: Option<&str>,
    replacement: Option<ReplacementNotice>,
    applied_note: Option<&str>,
) -> Option<String> {
    let grammar = grammar.map(str::trim).filter(|text| !text.is_empty());
    let replacement = replacement.as_ref().and_then(replacement_phrase);
    let applied = applied_note.map(str::trim).filter(|text| !text.is_empty());
    let mut parts = Vec::new();
    if let Some(grammar) = grammar {
        parts.push(closed_sentence(grammar));
    }
    if let Some(replacement) = replacement {
        parts.push(replacement);
    }
    if let Some(applied) = applied {
        parts.push(applied.to_string());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// Banner before the judge. A replacement does not wait for a grammar sentence.
/// `None` when both sides are empty, so the caller waits for the judge.
fn immediate_notice(
    deterministic: Option<&str>,
    replacement: Option<&ReplacementNotice>,
    applied_note: Option<&str>,
) -> Option<String> {
    let applied = applied_note.map(str::trim).filter(|text| !text.is_empty());
    if deterministic.is_none() && replacement.is_none() && applied.is_none() {
        return None;
    }
    notice_line(deterministic, replacement.cloned(), applied)
}

fn closed_sentence(grammar: &str) -> String {
    if matches!(grammar.chars().next_back(), Some('.' | '!' | '?')) {
        grammar.to_string()
    } else {
        format!("{grammar}.")
    }
}

fn replacement_phrase(notice: &ReplacementNotice) -> Option<String> {
    let original = notice.original.trim();
    let surface = notice.surface.trim();
    if original.is_empty() && surface.is_empty() {
        return None;
    }
    let prev = notice.prev.trim();
    if prev.is_empty() {
        Some(format!("{original} → {surface}"))
    } else {
        Some(format!(
            "{original} → {surface}, after \"{}\"",
            prev.to_ascii_lowercase()
        ))
    }
}

/// First visible change `surface_for_token` applies on this line.
/// Neighbors are the previous and next alphanumeric cores. A missing core is absent.
fn first_replacement(typed: &str) -> Option<ReplacementNotice> {
    if typed.is_empty() {
        return None;
    }
    let file = crate::learning::load_learning_file(&crate::learning::learning_file_path());
    if file.corrections.is_empty() && file.patterns.is_empty() {
        return None;
    }
    replacement_applied(typed, &file)
}

fn replacement_applied(typed: &str, file: &LearningFile) -> Option<ReplacementNotice> {
    let spans = whitespace_spans(typed);
    let cores: Vec<Option<&str>> = spans
        .iter()
        .map(|(start, end)| alphanumeric_core(&typed[*start..*end]).map(|(_, core, _)| core))
        .collect();
    for (index, (start, end)) in spans.iter().copied().enumerate() {
        let Some((_, core, _)) = alphanumeric_core(&typed[start..end]) else {
            continue;
        };
        let prev = neighbor_core(&cores, index, -1);
        let next = neighbor_core(&cores, index, 1);
        let Some(surface) = surface_for_token(core, prev, next, file) else {
            continue;
        };
        let surface = surface.trim();
        if surface.is_empty() || surface == core {
            continue;
        }
        return Some(ReplacementNotice {
            original: core.to_string(),
            surface: surface.to_string(),
            prev: prev.unwrap_or("").to_string(),
        });
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
enum PreviewBranch {
    /// Deterministic finding. Shown now. The judge is not called.
    Deterministic,
    /// Replacement and no deterministic finding. Shown now. The judge may replace it.
    ReplacementThenJudge,
    /// Nothing to show yet. Wait for the judge.
    WaitForJudge,
    /// Preview already closed. Do not publish.
    Closed,
}

fn preview_branch(
    open: bool,
    deterministic: Option<&str>,
    replacement: Option<&ReplacementNotice>,
    applied_note: Option<&str>,
) -> PreviewBranch {
    let noted = applied_note.is_some_and(|note| !note.trim().is_empty());
    if !open {
        PreviewBranch::Closed
    } else if deterministic.is_some() {
        PreviewBranch::Deterministic
    } else if replacement.is_some() || noted {
        PreviewBranch::ReplacementThenJudge
    } else {
        PreviewBranch::WaitForJudge
    }
}

/// A replacement that already showed stays up when the judge has no grammar.
fn publish_after_judge(had_replacement: bool, grammar: Option<&str>) -> bool {
    !(had_replacement && grammar.is_none())
}

/// The typed line is in the terminal and has not been sent. Grammar comes from
/// that line. The replacement is named from the heard line, before it was replaced.
/// A known replacement is shown before the judge. A later grammar sentence starts
/// a new hold. A deterministic finding does not wait for the judge.
async fn preview_grammar(
    session_id: u64,
    typed: String,
    heard: String,
    applied_note: Option<String>,
) {
    let replacement = first_replacement(&heard);
    let deterministic = sent_line_finding(&typed, &[]);
    let note = applied_note.as_deref();
    match preview_branch(
        preview_is_open(session_id),
        deterministic.as_deref(),
        replacement.as_ref(),
        note,
    ) {
        PreviewBranch::Closed => return,
        PreviewBranch::Deterministic => {
            if let Some(message) =
                immediate_notice(deterministic.as_deref(), replacement.as_ref(), note)
            {
                show_for_reading(session_id, message).await;
            }
            return;
        }
        PreviewBranch::ReplacementThenJudge => {
            if let Some(message) =
                immediate_notice(deterministic.as_deref(), replacement.as_ref(), note)
            {
                show_for_reading(session_id, message).await;
            }
        }
        PreviewBranch::WaitForJudge => {}
    }
    if !preview_is_open(session_id) {
        return;
    }
    let judge = judge_lesson(&typed, &typed).await;
    if !preview_is_open(session_id) {
        return;
    }
    let grammar =
        sent_line_finding(&typed, &judge.grammar).filter(|message| !message.trim().is_empty());
    let keep_note = note.is_some_and(|text| !text.trim().is_empty());
    if !publish_after_judge(replacement.is_some() || keep_note, grammar.as_deref()) {
        return;
    }
    show_notice(session_id, grammar.as_deref(), replacement, note).await;
}

async fn show_notice(
    session_id: u64,
    grammar: Option<&str>,
    replacement: Option<ReplacementNotice>,
    applied_note: Option<&str>,
) {
    if let Some(message) = notice_line(grammar, replacement, applied_note) {
        show_for_reading(session_id, message).await;
    }
}

async fn show_for_reading(session_id: u64, message: String) {
    if !preview_is_open(session_id) {
        return;
    }
    publish_grammar(session_id, &message).await;
    tokio::time::sleep(Duration::from_millis(reading_hold_ms(&message))).await;
    hide_grammar(session_id).await;
}

async fn dismiss_preview(session_id: u64) {
    if take_preview(session_id) {
        hide_grammar(session_id).await;
    }
}

async fn hide_grammar(session_id: u64) {
    let sender = STATUS_UI
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let Some(sender) = sender else {
        return;
    };
    let _ = sender.send(UiAction::HideWindow(Some(session_id))).await;
}

async fn publish_grammar(session_id: u64, message: &str) {
    let sender = STATUS_UI
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let Some(sender) = sender else {
        return;
    };
    if sender
        .send(UiAction::StatusMessage(session_id, message.to_string()))
        .await
        .is_err()
    {
        eprintln!("grammar finding was not shown; overlay UI is gone");
    }
}

pub(crate) async fn judge_lesson(typed: &str, sent: &str) -> crate::learning::JudgeReply {
    let user = format!("<dictated>\n{typed}\n</dictated>\n<sent>\n{sent}\n</sent>");
    let body = tokio::time::timeout(Duration::from_secs(8), request_judge(&user)).await;
    match body {
        Ok(Some(content)) => parse_judge(judge_json(&content)),
        _ => {
            eprintln!("dictation judge failed; keeping the aligner result");
            parse_judge("")
        }
    }
}

fn judge_json(content: &str) -> &str {
    let trimmed = content.trim();
    match (trimmed.find('{'), trimmed.rfind('}')) {
        (Some(start), Some(end)) if end >= start => &trimmed[start..=end],
        _ => trimmed,
    }
}

async fn request_judge(user: &str) -> Option<String> {
    let payload = serde_json::json!({
        "messages": [
            {"role": "system", "content": JUDGE_SYSTEM},
            {"role": "user", "content": user},
        ],
        "temperature": 0,
        "max_tokens": 512,
    });
    let body = payload.to_string();
    let req = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let mut stream = TcpStream::connect("127.0.0.1:8080").await.ok()?;
    stream.write_all(req.as_bytes()).await.ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.ok()?;
    let resp_str = String::from_utf8_lossy(&response);
    let body_start = resp_str.find("\r\n\r\n").map(|index| index + 4)?;
    let json: Value = serde_json::from_str(&resp_str[body_start..]).ok()?;
    json["choices"][0]["message"]["content"]
        .as_str()
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_hold_grows_with_length_and_stays_bounded() {
        let brief = reading_hold_ms("Fix this.");
        assert_eq!(brief, READING_HOLD_MIN_MS);
        let words = 40u64;
        let notice = "word ".repeat(words as usize);
        assert_eq!(reading_hold_ms(notice.trim()), words * 60_000 / READING_WPM);
        let huge = "word ".repeat(500);
        assert_eq!(reading_hold_ms(huge.trim()), READING_HOLD_MAX_MS);
    }

    #[test]
    fn notice_names_the_neighbor() {
        let after_the = ReplacementNotice {
            original: "sand".into(),
            surface: "send".into(),
            prev: "the".into(),
        };
        assert_eq!(
            notice_line(None, Some(after_the), None).as_deref(),
            Some("sand → send, after \"the\"")
        );
        let no_neighbor = ReplacementNotice {
            original: "Grock".into(),
            surface: "Grok".into(),
            prev: String::new(),
        };
        assert_eq!(
            notice_line(None, Some(no_neighbor), None).as_deref(),
            Some("Grock → Grok")
        );
    }

    #[test]
    fn notice_lowercases_the_neighbor() {
        let notice = ReplacementNotice {
            original: "sand".into(),
            surface: "send".into(),
            prev: "The".into(),
        };
        assert_eq!(
            replacement_phrase(&notice).as_deref(),
            Some("sand → send, after \"the\"")
        );
        assert_eq!(notice.prev, "The");
    }

    #[test]
    fn preview_steps_cover_the_four_branches() {
        let replacement = ReplacementNotice {
            original: "sand".into(),
            surface: "send".into(),
            prev: "the".into(),
        };
        let finding = Some("Missing space after comma");
        assert_eq!(
            preview_branch(true, finding, None, None),
            PreviewBranch::Deterministic
        );
        assert!(immediate_notice(finding, None, None).is_some());
        assert_eq!(
            preview_branch(true, None, Some(&replacement), None),
            PreviewBranch::ReplacementThenJudge
        );
        assert!(immediate_notice(None, Some(&replacement), None).is_some());
        assert!(publish_after_judge(true, Some("they was")));
        assert!(!publish_after_judge(true, None));
        assert_eq!(
            preview_branch(true, None, None, None),
            PreviewBranch::WaitForJudge
        );
        assert!(immediate_notice(None, None, None).is_none());
        assert_eq!(
            preview_branch(false, finding, Some(&replacement), None),
            PreviewBranch::Closed
        );
        assert_eq!(
            preview_branch(true, finding, Some(&replacement), None),
            PreviewBranch::Deterministic
        );
    }

    #[test]
    fn clear_grammar_note_shows_without_a_finding() {
        let note = Some("thats → that's.");
        assert_ne!(
            preview_branch(true, None, None, note),
            PreviewBranch::Deterministic
        );
        assert_eq!(
            notice_line(None, None, note).as_deref(),
            Some("thats → that's.")
        );
    }

    #[test]
    fn unequal_line_uses_the_aligned_swap() {
        let (prev, next) = swap_neighbors("sand the sand", "extra sand the send", "sand", "send");
        assert_eq!(prev, "the");
        assert_eq!(next, "");
    }

    #[test]
    fn notice_puts_grammar_first() {
        let replacement = ReplacementNotice {
            original: "sand".into(),
            surface: "send".into(),
            prev: "the".into(),
        };
        assert_eq!(
            notice_line(
                Some("Use \"have\" not \"of\" after modal verbs"),
                Some(replacement),
                None,
            )
            .as_deref(),
            Some("Use \"have\" not \"of\" after modal verbs. sand → send, after \"the\"")
        );
        assert_eq!(
            notice_line(Some("Use \"have\" not \"of\" after modal verbs"), None, None).as_deref(),
            Some("Use \"have\" not \"of\" after modal verbs.")
        );
        assert_eq!(
            notice_line(Some("Already done."), None, None).as_deref(),
            Some("Already done.")
        );
        assert_eq!(
            notice_line(Some("Really?"), None, None).as_deref(),
            Some("Really?")
        );
        assert_eq!(notice_line(Some("Stop!"), None, None).as_deref(), Some("Stop!"));
        let alone = ReplacementNotice {
            original: "sand".into(),
            surface: "send".into(),
            prev: "the".into(),
        };
        assert_eq!(
            notice_line(None, Some(alone), None).as_deref(),
            Some("sand → send, after \"the\"")
        );
        assert_eq!(notice_line(None, None, None), None);
        assert_eq!(notice_line(Some("   "), None, None), None);
    }

    #[test]
    fn notice_uses_the_reading_hold() {
        let line = notice_line(
            None,
            Some(ReplacementNotice {
                original: "sand".into(),
                surface: "send".into(),
                prev: "the".into(),
            }),
            None,
        )
        .expect("short replacement line");
        assert_eq!(line, "sand → send, after \"the\"");
        assert_eq!(reading_hold_ms(&line), READING_HOLD_MIN_MS);
    }

    #[test]
    fn replacement_notice_does_not_wait_for_grammar() {
        let replacement = ReplacementNotice {
            original: "sand".into(),
            surface: "send".into(),
            prev: "the".into(),
        };
        assert_eq!(
            notice_line(None, Some(replacement.clone()), None).as_deref(),
            Some("sand → send, after \"the\"")
        );
        assert_eq!(
            immediate_notice(None, Some(&replacement), None).as_deref(),
            Some("sand → send, after \"the\"")
        );
        assert!(immediate_notice(None, None, None).is_none());
    }

    #[test]
    fn heard_sand_names_the_rule_typed_send_does_not() {
        use crate::learning::{Correction, LearningFile, Surrounding};
        let file = LearningFile {
            corrections: vec![Correction {
                original: "sand".into(),
                preferred: "send".into(),
                surface: Some("send".into()),
                kind: "spelling".into(),
                scope: "contextual".into(),
                surrounding_context: Some(Surrounding {
                    prev: Some("the".into()),
                    next: Some(String::new()),
                }),
                ..Correction::default()
            }],
            ..LearningFile::default()
        };
        let heard = replacement_applied("prior to the sand.", &file).expect("heard sand");
        assert_eq!(heard.original, "sand");
        assert_eq!(heard.surface, "send");
        assert_eq!(heard.prev, "the");
        assert_eq!(
            notice_line(None, Some(heard), None).as_deref(),
            Some("sand → send, after \"the\"")
        );
        assert!(replacement_applied("prior to the send.", &file).is_none());
    }

    #[test]
    fn a_sent_line_drops_a_grammar_notice_that_has_not_appeared_yet() {
        let session_id = 900_001;
        mark_preview_open(session_id);
        assert!(preview_is_open(session_id));
        assert!(take_preview(session_id));
        assert!(!preview_is_open(session_id));
    }

    #[test]
    fn two_dictations_join_before_one_user_record() {
        let mut lessons = vec![
            PendingLesson {
                typed: "Grock".into(),
                heard: String::new(),
                session_dir: PathBuf::new(),
                offset: 0,
                deadline_ms: 10,
                pcm: Vec::new(),
                session_id: 0,
            },
            PendingLesson {
                typed: "hello".into(),
                heard: String::new(),
                session_dir: PathBuf::new(),
                offset: 0,
                deadline_ms: 10,
                pcm: Vec::new(),
                session_id: 0,
            },
        ];
        let d = close_pending(&mut lessons, "Grok hello", 1);
        assert!(lessons.is_empty());
        assert_eq!(d.patterns[0].surface, "Grok");
        assert!(d.keep_audio);
    }

    #[test]
    fn user_record_text_is_joined() {
        let line = r#"{"type":"user","content":[{"type":"text","text":"Grok hello"}]}"#;
        let (text, next) = take_new_user_text(line, 0).unwrap();
        assert_eq!(text, "Grok hello");
        assert!(next > 0);
    }

    #[test]
    fn voice_notes_does_not_open_a_lesson() {
        assert!(!should_open_lesson(true));
        assert!(should_open_lesson(false));
    }

    #[test]
    fn expired_lesson_teaches_nothing() {
        let mut lessons = vec![PendingLesson {
            typed: "Grock".into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 5,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let d = close_pending(&mut lessons, "Grok", 6);
        assert!(lessons.is_empty());
        assert!(d.patterns.is_empty());
    }

    #[test]
    fn bytes_before_offset_are_ignored() {
        let jsonl = "{\"type\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"old\"}]}\n{\"type\":\"assistant\",\"content\":[]}\n{\"type\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Grok\"},{\"type\":\"text\",\"text\":\" hello\"}]}\n";
        let old_end = jsonl.find('\n').unwrap() as u64 + 1;
        let (text, next) = take_new_user_text(jsonl, old_end).unwrap();
        assert_eq!(text, "Grok hello");
        assert!(next > old_end);
        assert!(take_new_user_text(jsonl, next).is_none());
    }

    #[test]
    fn newest_session_dir_picks_the_latest_history() {
        let root = std::env::temp_dir().join(format!(
            "whisper-sessions-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&root);
        let older = root.join("cwd").join("old");
        let newer = root.join("cwd").join("new");
        fs::create_dir_all(&older).unwrap();
        fs::create_dir_all(&newer).unwrap();
        let older_file = older.join("chat_history.jsonl");
        let newer_file = newer.join("chat_history.jsonl");
        fs::write(&older_file, "{}\n").unwrap();
        fs::write(&newer_file, "{}\n").unwrap();
        set_mtime(&older_file, 10);
        set_mtime(&newer_file, 20);
        let (found, offset) = newest_session_dir(&root).unwrap();
        assert_eq!(found, newer);
        assert_eq!(offset, fs::metadata(&newer_file).unwrap().len());
        assert_ne!(offset, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_keeps_the_other_writer_and_unions_quarantine() {
        let dir = std::env::temp_dir().join(format!(
            "whisper-lesson-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        fs::write(
            &path,
            r#"{"extra":1,"corrections":[{"original":"teh","preferred":"the","surface":"the","type":"spelling","scope":"global","source":"logseq","usageCount":3,"lastUsed":2}],"patterns":{"teh":"the"},"quarantine":[{"key":"keep","original":"nope","preferred":"nah","type":"spelling"}],"customWords":["alpha"]}"#,
        )
        .unwrap();
        let mut lessons = vec![PendingLesson {
            typed: "Grock ab".into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut decision = close_pending(&mut lessons, "Grok xy", 0);
        assert!(decision
            .patterns
            .iter()
            .any(|pattern| pattern.surface == "Grok"));
        assert!(!decision.quarantined.is_empty());
        write_lesson_at(&path, &mut decision, 5, "", "Grock ab", "Grok xy").unwrap();
        write_lesson_at(&path, &mut decision, 9, "", "Grock ab", "Grok xy").unwrap();
        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["extra"], 1);
        let corrections = value["corrections"].as_array().unwrap();
        assert_eq!(corrections.len(), 2);
        assert!(corrections.iter().any(|correction| {
            correction["original"] == "teh"
                && correction["usageCount"] == 3
                && correction["source"] == "logseq"
                && correction["surface"] == "the"
        }));
        let grok = corrections
            .iter()
            .find(|correction| correction["original"] == "grock")
            .unwrap();
        assert_eq!(grok["preferred"], "grok");
        assert_eq!(grok["surface"], "Grok");
        assert_eq!(grok["source"], "manual-override");
        assert_eq!(grok["scope"], "global");
        assert_eq!(grok["type"], "spelling");
        assert_eq!(grok["usageCount"], 2);
        assert_eq!(grok["lastUsed"], 9);
        assert_eq!(value["patterns"]["grock"], "Grok");
        assert_eq!(value["patterns"]["teh"], "the");
        let quarantine = value["quarantine"].as_array().unwrap();
        assert_eq!(quarantine.len(), 2);
        assert!(quarantine.iter().any(|row| row["key"] == "keep"));
        assert!(quarantine.iter().any(|row| {
            row["key"] == "spelling|ab=>xy"
                && row["reason"] == "short-token-spelling-pair"
                && row["type"] == "spelling"
        }));
        assert!(value["corrections"]
            .as_array()
            .unwrap()
            .iter()
            .all(|correction| correction["original"] != "ab"));
        let words = value["customWords"].as_array().unwrap();
        assert!(words.iter().any(|word| word == "alpha"));
        for word in &decision.custom_words {
            assert!(words.iter().any(|stored| stored == word));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// `sand`, `send`, `was`, `were`, and `i` are known. `grock` is not.
    /// Drop clears the override. Same path as the learning tests.
    struct SandSendWords {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl SandSendWords {
        fn set() -> Self {
            let lock = crate::learning::lock_dictation_word_list();
            let path = std::env::temp_dir().join("whisper-overlay-dictation-word-list.txt");
            fs::write(&path, "sand\nsend\nwas\nwere\ni\n").expect("dictation word list");
            std::env::set_var("DICTATION_WORD_LIST", &path);
            Self { _lock: lock }
        }
    }

    impl Drop for SandSendWords {
        fn drop(&mut self) {
            std::env::remove_var("DICTATION_WORD_LIST");
        }
    }

    fn written_lesson(label: &str, typed: &str, sent: &str) -> (PathBuf, Value) {
        let dir = std::env::temp_dir().join(format!(
            "whisper-lesson-{label}-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        let mut lessons = vec![PendingLesson {
            typed: typed.into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut decision = close_pending(&mut lessons, sent, 1);
        write_lesson_at(&path, &mut decision, 5, "", typed, sent).unwrap();
        let value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        (dir, value)
    }

    #[test]
    fn sand_to_send_is_contextual() {
        let _words = SandSendWords::set();
        let (dir, value) = written_lesson("sand", "prior to the sand.", "prior to the send.");
        let correction = value["corrections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|correction| correction["original"] == "sand")
            .expect("sand correction");
        assert_eq!(correction["scope"], "contextual");
        assert_eq!(correction["source"], "manual-override");
        assert_eq!(correction["surface"], "send");
        assert_eq!(correction["surroundingContext"]["prev"], "the");
        assert_eq!(correction["surroundingContext"]["next"], "");
        assert!(value["patterns"].get("sand").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grock_to_grok_stays_global() {
        let _words = SandSendWords::set();
        let (dir, value) = written_lesson("grock", "Grock", "Grok");
        let correction = value["corrections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|correction| correction["original"] == "grock")
            .expect("grock correction");
        assert_eq!(correction["scope"], "global");
        assert_eq!(value["patterns"]["grock"], "Grok");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn kept_sand_clears_the_same_neighbors() {
        let dir = std::env::temp_dir().join(format!(
            "whisper-lesson-kept-sand-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        fs::write(
            &path,
            r#"{
  "corrections": [
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "contextual",
      "surroundingContext": {"prev": "the", "next": ""}
    },
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "contextual",
      "surroundingContext": {"prev": "some", "next": "on"}
    },
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "global"
    }
  ],
  "patterns": {"grock": "Grok"},
  "quarantine": [],
  "customWords": []
}"#,
        )
        .unwrap();
        let typed = "the sand.";
        let sent = "the sand.";
        let mut lessons = vec![PendingLesson {
            typed: typed.into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut decision = close_pending(&mut lessons, sent, 1);
        write_lesson_at(&path, &mut decision, 5, "", typed, sent).unwrap();
        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let corrections = value["corrections"].as_array().unwrap();
        assert_eq!(corrections.len(), 2);
        assert!(
            corrections.iter().all(|correction| {
                !(correction["scope"] == "contextual"
                    && correction["original"] == "sand"
                    && correction["surroundingContext"]["prev"] == "the"
                    && correction["surroundingContext"]["next"] == "")
            }),
            "kept sand beside the drops that contextual row"
        );
        assert!(corrections.iter().any(|correction| {
            correction["scope"] == "contextual"
                && correction["original"] == "sand"
                && correction["surroundingContext"]["prev"] == "some"
                && correction["surroundingContext"]["next"] == "on"
        }));
        assert!(corrections.iter().any(|correction| {
            correction["scope"] == "global" && correction["original"] == "sand"
        }));
        assert_eq!(value["patterns"]["grock"], "Grok");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn kept_sand_uses_the_typed_neighbors() {
        let dir = std::env::temp_dir().join(format!(
            "whisper-lesson-kept-typed-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        fs::write(
            &path,
            r#"{
  "corrections": [
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "contextual",
      "surroundingContext": {"prev": "the", "next": "please"}
    },
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "contextual",
      "surroundingContext": {"prev": "extra", "next": "please"}
    }
  ],
  "patterns": {},
  "quarantine": [],
  "customWords": []
}"#,
        )
        .unwrap();
        let typed = "the sand please.";
        let sent = "the sand extra please.";
        let mut lessons = vec![PendingLesson {
            typed: typed.into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut decision = close_pending(&mut lessons, sent, 1);
        write_lesson_at(&path, &mut decision, 5, "", typed, sent).unwrap();
        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let corrections = value["corrections"].as_array().unwrap();
        assert!(
            corrections.iter().all(|correction| {
                !(correction["scope"] == "contextual"
                    && correction["original"] == "sand"
                    && correction["surroundingContext"]["prev"] == "the"
                    && correction["surroundingContext"]["next"] == "please")
            }),
            "kept sand uses the typed neighbors, not the inserted word"
        );
        assert!(corrections.iter().any(|correction| {
            correction["scope"] == "contextual"
                && correction["original"] == "sand"
                && correction["surroundingContext"]["prev"] == "extra"
                && correction["surroundingContext"]["next"] == "please"
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reverted_sand_clears_the_applied_row() {
        let dir = std::env::temp_dir().join(format!(
            "whisper-lesson-reverted-sand-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        fs::write(
            &path,
            r#"{
  "corrections": [
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "contextual",
      "surroundingContext": {"prev": "the", "next": ""}
    },
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "contextual",
      "surroundingContext": {"prev": "some", "next": "on"}
    },
    {
      "original": "sand",
      "preferred": "send",
      "surface": "send",
      "type": "spelling",
      "source": "manual-override",
      "scope": "global"
    }
  ],
  "patterns": {"grock": "Grok"},
  "quarantine": [],
  "customWords": []
}"#,
        )
        .unwrap();
        let heard = "prior to the sand.";
        let typed = "prior to the send.";
        let sent = "prior to the sand.";
        let mut lessons = vec![PendingLesson {
            typed: typed.into(),
            heard: heard.into(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut decision = close_pending(&mut lessons, sent, 1);
        assert!(
            decision.patterns.iter().all(|pattern| {
                !(pattern.key.eq_ignore_ascii_case("send")
                    && pattern.surface.eq_ignore_ascii_case("sand"))
            }),
            "a reverted token is not stored as the reverse pair"
        );
        write_lesson_at(&path, &mut decision, 5, heard, typed, sent).unwrap();
        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let corrections = value["corrections"].as_array().unwrap();
        assert_eq!(corrections.len(), 2);
        assert!(
            corrections.iter().all(|correction| {
                !(correction["scope"] == "contextual"
                    && correction["original"] == "sand"
                    && correction["surroundingContext"]["prev"] == "the"
                    && correction["surroundingContext"]["next"] == "")
            }),
            "reverting sand drops the contextual row that rewrote it"
        );
        assert!(corrections.iter().any(|correction| {
            correction["scope"] == "contextual"
                && correction["original"] == "sand"
                && correction["surroundingContext"]["prev"] == "some"
                && correction["surroundingContext"]["next"] == "on"
        }));
        assert!(corrections.iter().any(|correction| {
            correction["scope"] == "global" && correction["original"] == "sand"
        }));
        assert!(corrections.iter().all(|correction| {
            !(correction["original"] == "send"
                && (correction["preferred"] == "sand" || correction["surface"] == "sand"))
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reverted_unknown_word_is_not_stored() {
        let _words = SandSendWords::set();
        let dir = std::env::temp_dir().join(format!(
            "whisper-lesson-reverted-grock-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        fs::write(
            &path,
            r#"{"corrections":[],"patterns":{},"quarantine":[{"key":"keep","original":"nope","preferred":"nah","type":"spelling"}],"customWords":["alpha"]}"#,
        )
        .unwrap();
        let heard = "Grock";
        let typed = "Grok";
        let sent = "Grock";
        let mut lessons = vec![PendingLesson {
            typed: typed.into(),
            heard: heard.into(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut decision = close_pending(&mut lessons, sent, 0);
        assert!(
            decision
                .custom_words
                .iter()
                .all(|word| !word.eq_ignore_ascii_case("grock")),
            "restored grock is not a custom word"
        );
        assert!(
            decision.quarantined.iter().all(|entry| {
                !(entry.original.eq_ignore_ascii_case("grok")
                    && entry.preferred.eq_ignore_ascii_case("grock"))
            }),
            "the reverse pair is not quarantined"
        );
        write_lesson_at(&path, &mut decision, 5, heard, typed, sent).unwrap();
        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let words = value["customWords"].as_array().unwrap();
        assert!(words.iter().all(|word| word != "grock"));
        assert!(words.iter().any(|word| word == "alpha"));
        let quarantine = value["quarantine"].as_array().unwrap();
        assert!(quarantine.iter().all(|row| {
            row["key"] != "spelling|grok=>grock"
                && !(row["original"] == "grok" && row["preferred"] == "grock")
                && !(row["original"] == "Grok" && row["preferred"] == "Grock")
        }));
        assert!(quarantine.iter().any(|row| row["key"] == "keep"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn identical_and_empty_pairs_are_not_stored() {
        let mut plain = vec![PendingLesson {
            typed: "working".into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut plain = close_pending(&mut plain, "working", 0);
        assert!(plain.patterns.is_empty());

        let mut punctuated = vec![PendingLesson {
            typed: "working.".into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut punctuated = close_pending(&mut punctuated, "working", 0);
        assert!(
            punctuated.patterns.iter().all(|pattern| {
                !(pattern.key.eq_ignore_ascii_case("working")
                    && pattern.surface.eq_ignore_ascii_case("working"))
            }),
            "working → working is not a correction"
        );

        let mut decision = heavy_rewrite("qqqq qqqw qqqe", "zzzz zzzx zzzc");
        let reply = parse_judge(
            r#"{"pairs":[{"original":"working","preferred":"working","type":"spelling"},{"original":"","preferred":"send the notes today","type":"spelling"}],"grammar":[]}"#,
        );
        apply_judge(&mut decision, reply, true);
        assert!(decision.patterns.iter().all(|pattern| {
            !(pattern.key.eq_ignore_ascii_case("working")
                && pattern.surface.eq_ignore_ascii_case("working"))
        }));
        assert!(
            decision.quarantined.iter().all(|entry| entry
                .original
                .chars()
                .any(|c| c.is_alphabetic())
                && entry.preferred != "send the notes today"),
            "an empty original is not a quarantine object"
        );

        let dir = std::env::temp_dir().join(format!(
            "whisper-lesson-identical-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        fs::write(
            &path,
            r#"{"corrections":[],"patterns":{},"quarantine":[],"customWords":[]}"#,
        )
        .unwrap();
        write_lesson_at(&path, &mut plain, 4, "", "working", "working").unwrap();
        write_lesson_at(&path, &mut punctuated, 5, "", "working.", "working").unwrap();
        write_lesson_at(
            &path,
            &mut decision,
            6,
            "",
            "qqqq qqqw qqqe",
            "zzzz zzzx zzzc",
        )
        .unwrap();
        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let corrections = value["corrections"].as_array().unwrap();
        assert!(corrections.iter().all(|correction| {
            correction["original"] != "working" && correction["original"] != ""
        }));
        assert!(value["patterns"].get("working").is_none());
        let quarantine = value["quarantine"].as_array().unwrap();
        assert!(quarantine.iter().all(|row| {
            row["original"]
                .as_str()
                .is_some_and(|original| original.chars().any(|c| c.is_alphabetic()))
                && row["preferred"] != "send the notes today"
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn later_last_used_keeps_its_surface() {
        let mut current = serde_json::json!({
            "corrections": [{
                "original": "grock",
                "preferred": "grok",
                "surface": "GROK",
                "type": "spelling",
                "scope": "global",
                "usageCount": 4,
                "lastUsed": 50
            }],
            "patterns": {"grock": "GROK"},
            "quarantine": [],
            "customWords": []
        });
        let mut lessons = vec![PendingLesson {
            typed: "Grock".into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let decision = close_pending(&mut lessons, "Grok", 0);
        merge_decision_into(&mut current, &decision, 5, "Grock", "Grok");
        assert_eq!(current["corrections"][0]["surface"], "GROK");
        assert_eq!(current["corrections"][0]["usageCount"], 5);
        assert_eq!(current["corrections"][0]["lastUsed"], 50);
        assert_eq!(current["patterns"]["grock"], "GROK");
        assert_eq!(current["corrections"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn cap_drops_the_oldest_last_used() {
        let mut corrections = Vec::new();
        corrections.push(serde_json::json!({
            "original": "dropme",
            "preferred": "dropme",
            "surface": "dropme",
            "type": "spelling",
            "scope": "global",
            "usageCount": 1,
            "lastUsed": 0
        }));
        for index in 1..1000 {
            corrections.push(serde_json::json!({
                "original": format!("w{index}"),
                "preferred": format!("p{index}"),
                "surface": format!("p{index}"),
                "type": "spelling",
                "scope": "global",
                "usageCount": 1,
                "lastUsed": index
            }));
        }
        let mut current = serde_json::json!({
            "corrections": corrections,
            "patterns": {},
            "quarantine": [],
            "customWords": []
        });
        let mut lessons = vec![PendingLesson {
            typed: "Grock".into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let decision = close_pending(&mut lessons, "Grok", 0);
        merge_decision_into(&mut current, &decision, 5000, "Grock", "Grok");
        let corrections = current["corrections"].as_array().unwrap();
        assert_eq!(corrections.len(), 1000);
        assert!(corrections
            .iter()
            .all(|correction| correction["original"] != "dropme"));
        assert!(corrections
            .iter()
            .any(|correction| correction["original"] == "grock" && correction["lastUsed"] == 5000));
    }

    fn set_mtime(path: &Path, secs: u64) {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn wav_header_is_16khz_mono() {
        let dir = std::env::temp_dir().join("hearing-test-wav");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.wav");
        write_wav(&path, &[1, 0, 2, 0]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[22..24], &1u16.to_le_bytes());
        assert_eq!(&bytes[24..28], &16_000u32.to_le_bytes());
        assert_eq!(&bytes[34..36], &16u16.to_le_bytes());
        assert_eq!(&bytes[44..], &[1, 0, 2, 0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_hearing_dir_keeps_two_hundred_paired_stems() {
        let dir = std::env::temp_dir().join(format!(
            "hearing-test-prune-{}-{}",
            std::process::id(),
            wall_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for index in 0..201 {
            let stem = format!("clip-{index:04}");
            let wav = dir.join(format!("{stem}.wav"));
            let json = dir.join(format!("{stem}.json"));
            std::fs::write(&wav, b"x").unwrap();
            std::fs::write(&json, b"{}\n").unwrap();
            set_mtime(&wav, 1_000 + index);
            set_mtime(&json, 1_000 + index);
        }
        prune_hearing_dir(&dir, 200);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let mut stems: Vec<String> = names
            .iter()
            .filter_map(|name| {
                name.strip_suffix(".wav")
                    .or_else(|| name.strip_suffix(".json"))
            })
            .map(str::to_string)
            .collect();
        stems.sort();
        stems.dedup();
        assert_eq!(stems.len(), 200);
        assert!(!stems.iter().any(|stem| stem == "clip-0000"));
        for stem in &stems {
            assert!(
                dir.join(format!("{stem}.wav")).is_file(),
                "{stem} missing wav"
            );
            assert!(
                dir.join(format!("{stem}.json")).is_file(),
                "{stem} missing json"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn heavy_rewrite(typed: &str, sent: &str) -> LessonDecision {
        let mut lessons = vec![PendingLesson {
            typed: typed.into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        close_pending(&mut lessons, sent, 0)
    }

    #[test]
    fn short_token_refusal_is_quarantined_without_a_correction() {
        let mut decision = heavy_rewrite("qqqq qqqw qqqe", "zzzz zzzx zzzc");
        assert!(decision.heavy);
        assert!(decision.patterns.is_empty());
        let reply = parse_judge(
            r#"{"pairs":[{"original":"ab","preferred":"cd","type":"spelling"}],"grammar":[]}"#,
        );
        apply_judge(&mut decision, reply, true);
        assert!(decision.patterns.iter().all(|pattern| pattern.key != "ab"));
        let entry = decision
            .quarantined
            .iter()
            .find(|entry| entry.original == "ab")
            .expect("short token is a quarantine object");
        assert_eq!(entry.preferred, "cd");
        assert_eq!(entry.kind, "spelling");
        assert_eq!(entry.key, "spelling|ab=>cd");
        assert_eq!(entry.reason, "short-token-spelling-pair");
        let mut current = serde_json::json!({
            "quarantine": [{
                "key": "keep",
                "original": "nope",
                "preferred": "nah",
                "type": "spelling"
            }]
        });
        merge_decision_into(
            &mut current,
            &decision,
            5,
            "qqqq qqqw qqqe",
            "zzzz zzzx zzzc",
        );
        let quarantine = current["quarantine"].as_array().expect("quarantine array");
        assert!(quarantine.iter().any(|row| row["key"] == "keep"));
        assert!(quarantine.iter().any(|row| {
            row["key"] == "spelling|ab=>cd"
                && row["original"] == "ab"
                && row["preferred"] == "cd"
                && row["type"] == "spelling"
                && row["reason"] == "short-token-spelling-pair"
        }));
        let corrections = current
            .get("corrections")
            .and_then(|value| value.as_array());
        assert!(corrections
            .map(|rows| rows.iter().all(|row| row["original"] != "ab"))
            .unwrap_or(true));
    }

    #[test]
    fn failed_stat_does_not_record_offset_zero_or_open_a_lesson() {
        assert!(
            ranked_history(Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "stat"
            )))
            .is_none(),
            "a failed stat must not become offset 0"
        );
        let root =
            std::env::temp_dir().join(format!("whisper-stat-{}-{}", std::process::id(), wall_ms()));
        let _ = fs::remove_dir_all(&root);
        let session = root.join("blocked");
        fs::create_dir_all(&session).unwrap();
        fs::write(session.join("chat_history.jsonl"), b"not-empty\n").unwrap();
        let mut perms = fs::metadata(&session).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o644);
        fs::set_permissions(&session, perms.clone()).unwrap();
        let opened = newest_session_dir(&root);
        perms.set_mode(0o755);
        fs::set_permissions(&session, perms).unwrap();
        let _ = fs::remove_dir_all(&root);
        assert!(
            opened.is_none(),
            "a history that cannot be stat'd does not open a lesson"
        );
    }

    #[test]
    fn sent_should_of_is_a_finding_without_a_correction() {
        let finding = sent_line_finding("should of", &[]);
        assert_eq!(
            finding.as_deref(),
            Some("Use \"have\" not \"of\" after modal verbs")
        );
        let decision = heavy_rewrite("should of", "should of");
        assert!(decision.patterns.is_empty());
        assert!(decision.grammar.is_empty());
        let mut current = serde_json::json!({});
        assert!(!merge_decision_into(
            &mut current,
            &decision,
            1,
            "should of",
            "should of",
        ));
        assert!(current.get("corrections").is_none());
    }

    #[test]
    fn grammar_usage_count_one_does_not_change_patterns() {
        let mut decision = heavy_rewrite("qqqq qqqw qqqe", "zzzz zzzx zzzc");
        assert!(
            decision.patterns.is_empty(),
            "the rewrite itself is not a pair"
        );
        assert!(!decision.keep_audio);
        let reply = parse_judge(
            r#"{"pairs":[{"original":"was","preferred":"were","type":"grammar"}],"grammar":[]}"#,
        );
        apply_judge(&mut decision, reply, true);
        let mut current = serde_json::json!({
            "corrections": [],
            "patterns": {},
            "quarantine": [],
            "customWords": []
        });
        assert!(merge_decision_into(
            &mut current,
            &decision,
            5,
            "qqqq qqqw qqqe",
            "zzzz zzzx zzzc",
        ));
        let grammar = current["corrections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|correction| correction["original"] == "was")
            .unwrap();
        assert_eq!(grammar["type"], "grammar");
        assert_eq!(grammar["usageCount"], 1);
        assert_eq!(grammar["surface"], "were");
        assert!(
            current["patterns"].get("was").is_none(),
            "a first accepted grammar pair is stored but not a replacement"
        );

        assert!(merge_decision_into(
            &mut current,
            &decision,
            6,
            "qqqq qqqw qqqe",
            "zzzz zzzx zzzc",
        ));
        let grammar = current["corrections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|correction| correction["original"] == "was")
            .unwrap();
        assert_eq!(grammar["usageCount"], 2);
        assert_eq!(current["patterns"]["was"], "were");
    }

    #[test]
    fn first_use_grammar_does_not_replace_a_spelling_pattern() {
        let mut decision = heavy_rewrite("qqqq qqqw qqqe", "zzzz zzzx zzzc");
        let reply = parse_judge(
            r#"{"pairs":[{"original":"was","preferred":"were","type":"grammar"}],"grammar":[]}"#,
        );
        apply_judge(&mut decision, reply, true);
        let mut current = serde_json::json!({
            "corrections": [{
                "original": "was",
                "preferred": "waz",
                "surface": "Waz",
                "type": "spelling",
                "scope": "global",
                "usageCount": 4,
                "lastUsed": 10
            }],
            "patterns": {"was": "Waz"},
            "quarantine": [],
            "customWords": []
        });
        assert!(merge_decision_into(
            &mut current,
            &decision,
            11,
            "qqqq qqqw qqqe",
            "zzzz zzzx zzzc",
        ));
        assert_eq!(current["patterns"]["was"], "Waz");
        let grammar = current["corrections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|correction| correction["type"] == "grammar")
            .unwrap();
        assert_eq!(grammar["usageCount"], 1);
        assert_eq!(grammar["surface"], "were");
    }

    #[test]
    fn capitalization_pair_keeps_its_type_on_disk() {
        let mut lessons = vec![PendingLesson {
            typed: "Grock ship it".into(),
            heard: String::new(),
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
            pcm: Vec::new(),
            session_id: 0,
        }];
        let mut decision = close_pending(&mut lessons, "Grok please write the release notes", 0);
        let heavy = decision.heavy;
        assert!(heavy);
        let reply = parse_judge(
            r#"{"pairs":[{"original":"mcdonald","preferred":"McDonald","type":"capitalization"},{"original":"was","preferred":"were","type":"grammar"}],"grammar":[{"message":"they <was> &"}]}"#,
        );
        apply_judge(&mut decision, reply, heavy);
        assert_eq!(decision.grammar, vec!["they <was> &".to_string()]);
        assert!(decision.patterns.iter().any(|pattern| {
            pattern.key == "mcdonald"
                && pattern.surface == "McDonald"
                && pattern.kind == "capitalization"
        }));
        assert!(decision.patterns.iter().any(|pattern| pattern.key == "was"
            && pattern.surface == "were"
            && pattern.kind == "grammar"));
        let mut current = serde_json::json!({});
        assert!(merge_decision_into(
            &mut current,
            &decision,
            5,
            "Grock ship it",
            "Grok please write the release notes",
        ));
        let corrections = current["corrections"].as_array().unwrap();
        let stored = corrections
            .iter()
            .find(|correction| correction["original"] == "mcdonald")
            .unwrap();
        assert_eq!(stored["type"], "capitalization");
        assert_eq!(stored["preferred"], "mcdonald");
        assert_eq!(stored["surface"], "McDonald");
        let grammar = corrections
            .iter()
            .find(|correction| correction["original"] == "was")
            .unwrap();
        assert_eq!(grammar["type"], "grammar");
        assert_eq!(grammar["preferred"], "were");
        assert_eq!(grammar["usageCount"], 1);
        assert_eq!(current["patterns"]["mcdonald"], "McDonald");
        assert!(current["patterns"].get("was").is_none());
    }

    fn lock_flushed_queue() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn drain_flushed() {
        FLUSHED_AUDIO
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    #[test]
    fn discarded_clip_does_not_attach_to_a_later_utterance() {
        let _guard = lock_flushed_queue();
        drain_flushed();
        let first = offer_flushed_audio(vec![1, 0]);
        let second = offer_flushed_audio(vec![2, 0]);
        assert_eq!(claim_flushed_audio(first), Some(first));
        assert_eq!(claim_flushed_audio(second), Some(second));
        discard_flushed_audio(first);
        assert!(take_flushed_audio(first).is_empty());
        assert_eq!(take_flushed_audio(second), vec![2, 0]);
    }

    #[test]
    fn unclaimed_offer_is_not_returned_by_a_later_claim() {
        let _guard = lock_flushed_queue();
        drain_flushed();
        let orphan = offer_flushed_audio(vec![3, 0]);
        let later = offer_flushed_audio(vec![4, 0]);
        assert_eq!(claim_flushed_audio(later), Some(later));
        assert_eq!(take_flushed_audio(later), vec![4, 0]);
        // The offer that was never claimed is still its own clip.
        assert_eq!(take_flushed_audio(orphan), vec![3, 0]);

        drain_flushed();
        let dropped = offer_flushed_audio(vec![1, 0]);
        let mut newest = dropped;
        for n in 2..=9 {
            newest = offer_flushed_audio(vec![n, 0]);
        }
        assert_eq!(claim_flushed_audio(dropped), None);
        assert!(take_flushed_audio(dropped).is_empty());
        assert_eq!(claim_flushed_audio(newest), Some(newest));
        assert_eq!(take_flushed_audio(newest), vec![9, 0]);
    }

    #[test]
    fn take_residual_clears_the_capture_tail() {
        let mut pending = vec![1, 0, 2, 0];
        let mut utterance = vec![9, 9];
        let residual = take_residual(&mut pending, &mut utterance);
        assert!(pending.is_empty());
        assert_eq!(utterance, vec![9, 9, 1, 0, 2, 0]);
        assert_eq!(residual, vec![1, 0, 2, 0]);
    }

    #[test]
    fn judge_system_text_is_the_bonsai_prompt() {
        assert_eq!(
            JUDGE_SYSTEM,
            r#"You compare a dictated line with the line the speaker sent. Return JSON only: {"pairs":[{"original":"","preferred":"","type":"spelling"}],"grammar":[{"message":""}]}. type is spelling, grammar, or capitalization. pairs are mishearings, not rewrites. grammar lists problems in the sent line. Do not rewrite the line."#
        );
    }
}
