use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::learning::{decide_lesson, LessonDecision};

/// How long a typed line waits for the next Grok user record.
const LESSON_WINDOW_MS: u64 = 10 * 60 * 1000;
const POLL_INTERVAL: Duration = Duration::from_millis(400);

pub(crate) struct PendingLesson {
    pub(crate) typed: String,
    pub(crate) session_dir: PathBuf,
    pub(crate) offset: u64,
    pub(crate) deadline_ms: u64,
}

/// Voice Notes auto-submits, so there is no edit to learn.
pub(crate) fn should_open_lesson(voice_notes_submit: bool) -> bool {
    !voice_notes_submit
}

/// Directory under `root` whose `chat_history.jsonl` has the newest mtime.
pub(crate) fn newest_session_dir(root: &Path) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    let mut best: Option<(SystemTime, PathBuf)> = None;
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
            let modified = match entry.metadata().and_then(|meta| meta.modified()) {
                Ok(modified) => modified,
                Err(_) => continue,
            };
            let session = match path.parent() {
                Some(parent) => parent.to_path_buf(),
                None => continue,
            };
            let replace = match &best {
                Some((best_time, _)) => modified > *best_time,
                None => true,
            };
            if replace {
                best = Some((modified, session));
            }
        }
    }
    best.map(|(_, session)| session)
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
    let typed = lessons
        .iter()
        .filter(|lesson| now_ms <= lesson.deadline_ms)
        .map(|lesson| lesson.typed.as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    lessons.clear();
    if typed.is_empty() {
        return quiet_lesson();
    }
    decide_lesson(&typed, sent, now_ms)
}

/// Spawned from `spawn_virtual_keyboard` after `type_text` returns. Not awaited.
pub(crate) fn spawn_lesson_watcher() -> UnboundedSender<String> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    crate::runtime().spawn(watch_lessons(rx));
    tx
}

pub(crate) fn observe_typed(tx: &UnboundedSender<String>, payload: &str) {
    if payload.is_empty() {
        return;
    }
    if tx.send(payload.to_string()).is_err() {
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

async fn watch_lessons(mut rx: UnboundedReceiver<String>) {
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

async fn push_lesson(lessons: &mut Vec<PendingLesson>, payload: String) {
    let typed = lesson_text(&payload);
    if typed.is_empty() {
        return;
    }
    let now = wall_ms();
    let found = tokio::task::spawn_blocking(move || {
        let root = sessions_root();
        let session_dir = newest_session_dir(&root)?;
        let path = session_dir.join("chat_history.jsonl");
        let offset = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        Some((session_dir, offset))
    })
    .await
    .ok()
    .flatten();
    let Some((session_dir, offset)) = found else {
        eprintln!("no Grok session to learn from; dropping dictation");
        return;
    };
    lessons.push(PendingLesson {
        typed,
        session_dir,
        offset,
        deadline_ms: now.saturating_add(LESSON_WINDOW_MS),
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
        let decision = close_pending(&mut closing, &sent, now);
        let path = crate::learning::learning_file_path();
        let wrote =
            tokio::task::spawn_blocking(move || write_lesson_at(&path, &decision, now)).await;
        match wrote {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("could not merge dictation lesson: {error}"),
            Err(error) => eprintln!("lesson write task failed: {error}"),
        }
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

/// Corrections, spelling patterns, and `customWords` from `decision`.
/// Quarantine reason strings are not rows. Returns false when the value was
/// left untouched because the shape cannot be merged safely.
fn merge_decision_into(current: &mut Value, decision: &LessonDecision, now_ms: u64) -> bool {
    if decision.patterns.is_empty() && decision.custom_words.is_empty() {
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

    let mut touched = Vec::new();
    for pattern in &decision.patterns {
        let original = pattern.key.trim().to_lowercase();
        let surface = pattern.surface.clone();
        let preferred = surface.trim().to_lowercase();
        if original.is_empty() || preferred.is_empty() || surface.trim().is_empty() {
            continue;
        }
        touched.push(original.clone());
        let identity = format!("spelling|{original}|{preferred}|global||");
        let Some(corrections) = root
            .get_mut("corrections")
            .and_then(|value| value.as_array_mut())
        else {
            return false;
        };
        if let Some(existing) = corrections
            .iter_mut()
            .find(|correction| correction_identity(correction) == identity)
        {
            let count = json_u64(existing, "usageCount").saturating_add(1);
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
            corrections.push(serde_json::json!({
                "original": original,
                "preferred": preferred,
                "surface": surface,
                "type": "spelling",
                "source": "manual-override",
                "scope": "global",
                "timestamp": now_ms,
                "usageCount": 1,
                "lastUsed": now_ms,
            }));
        }
    }
    if let Some(corrections) = root
        .get_mut("corrections")
        .and_then(|value| value.as_array_mut())
    {
        cap_corrections(corrections);
    }
    sync_pattern_values(root, &touched);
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

fn bucket_ok(root: &Map<String, Value>, key: &str, is_ok: fn(&Value) -> bool) -> bool {
    match root.get(key) {
        None | Some(Value::Null) => true,
        Some(value) => is_ok(value),
    }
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

fn write_lesson_at(path: &Path, decision: &LessonDecision, now_ms: u64) -> std::io::Result<()> {
    if decision.patterns.is_empty() && decision.custom_words.is_empty() {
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
    if !merge_decision_into(&mut current, decision, now_ms) {
        eprintln!(
            "learning file {} is not mergeable; not overwriting",
            path.display()
        );
        return Ok(());
    }
    write_atomically(path, &current)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_dictations_join_before_one_user_record() {
        let mut lessons = vec![
            PendingLesson {
                typed: "Grock".into(),
                session_dir: PathBuf::new(),
                offset: 0,
                deadline_ms: 10,
            },
            PendingLesson {
                typed: "hello".into(),
                session_dir: PathBuf::new(),
                offset: 0,
                deadline_ms: 10,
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
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 5,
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
        let found = newest_session_dir(&root).unwrap();
        assert_eq!(found, newer);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_keeps_the_other_writer_and_skips_quarantine_reasons() {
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
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
        }];
        let decision = close_pending(&mut lessons, "Grok xy", 0);
        assert!(decision
            .patterns
            .iter()
            .any(|pattern| pattern.surface == "Grok"));
        assert!(!decision.quarantined.is_empty());
        write_lesson_at(&path, &decision, 5).unwrap();
        write_lesson_at(&path, &decision, 9).unwrap();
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
        assert_eq!(value["quarantine"].as_array().unwrap().len(), 1);
        assert_eq!(value["quarantine"][0]["key"], "keep");
        let words = value["customWords"].as_array().unwrap();
        assert!(words.iter().any(|word| word == "alpha"));
        for word in &decision.custom_words {
            assert!(words.iter().any(|stored| stored == word));
        }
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
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
        }];
        let decision = close_pending(&mut lessons, "Grok", 0);
        merge_decision_into(&mut current, &decision, 5);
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
            session_dir: PathBuf::new(),
            offset: 0,
            deadline_ms: 10,
        }];
        let decision = close_pending(&mut lessons, "Grok", 0);
        merge_decision_into(&mut current, &decision, 5000);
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
}
