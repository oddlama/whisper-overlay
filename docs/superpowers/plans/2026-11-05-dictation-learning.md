# Dictation Learning Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A dictated line into this Alacritty Grok window learns close spelling fixes, shows grammar problems after send, and keeps audio only when the whole edit was spelling.

**Architecture:** Pure functions in `src/learning.rs` apply patterns, align tokens, and run the guard. `src/lesson.rs` watches the newest Grok `chat_history.jsonl`, writes the shared learning file, snapshots 16 kHz PCM, and asks Bonsai after send. `keyboard.rs` applies patterns before typing. The HUD already handles `UiAction::StatusMessage`.

**Tech Stack:** Rust 2021, GTK4 HUD, Bonsai at `127.0.0.1:8080`, shared JSON from the StrataCorrect plan.

**Spec:** `docs/superpowers/specs/2026-11-05-dictation-learning-design.md`

## Global Constraints

- Do not learn from Voice Notes (`app_id` `voice-notes`). Do not press Enter there as part of this work.
- Do not rewrite `~/.config/whisper-overlay/glossary.txt`.
- Do not block or delay `type_text`. Bonsai for learning runs after send, timeout 8 seconds.
- Similarity: `1 - levenshtein / max(len)`, or `1` when equal or empty. Spelling tokens shorter than 3 are quarantined. Similarity below 0.5 is quarantined. Chain or burst (12 events in 1500 ms) below 0.72 is quarantined.
- A heavy rewrite stores no sentence-level pattern and no audio. A close swap inside it can still become a global pattern.
- Unknown preferred names go on `customWords` in lowercase and are accepted. `surface` keeps the typed casing.
- Pattern replace is whole-token and case-insensitive. `grocking` stays `grocking`.
- Pending lesson waits 10 minutes. Hearing directory `~/.local/state/whisper-overlay/hearing/`, at most 200 clips.
- Nemotron adaptation does not run in this plan.
- Work on `worktree-dictation-learning`. Do not commit on `main` or `production`.

## Review Focus

- A one-word dictation `Grock` is typed as `Grok `. Test in Task 2.
- `grocking` is not replaced. Test in Task 1.
- A rewrite that also fixes Grock stores the Grok pattern and writes no wav. Test in Task 3.
- Bonsai returning garbage still stores the aligner pair and shows no model finding. Test in Task 5.
- Two typed lines before one user record become one lesson joined by a space. Test in Task 4.

---

### Task 1: Pattern replace

**Files:**
- Create: `src/learning.rs`
- Modify: `src/main.rs` (add `mod learning;`)
- Test: `src/learning.rs` `#[cfg(test)]`

**Interfaces:**
- Consumes: nothing
- Produces:
  - `struct Pattern { key: String, surface: String }`
  - `fn apply_patterns(text: &str, patterns: &[Pattern]) -> String`
  - `fn glossary_suffix(patterns: &[Pattern]) -> String` (comma-separated `surface` values, unique)

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn replaces_grock_and_not_grocking() {
    let patterns = vec![Pattern { key: "grock".into(), surface: "Grok".into() }];
    assert_eq!(apply_patterns("Grock said grocking", &patterns), "Grok said grocking");
    assert_eq!(glossary_suffix(&patterns), "Grok");
}
```

- [ ] **Step 2: Run the test**

Run: `cargo test --bin whisper-overlay replaces_grock_and_not_grocking -- --test-threads=8`
Expected: FAIL, `apply_patterns` is not defined.

- [ ] **Step 3: Implement `apply_patterns` and `glossary_suffix`**

Split on whitespace. Replace a token only when its alphanumeric core matches `key` case-insensitively. Keep surrounding punctuation.

- [ ] **Step 4: Run the test**

Run: `cargo test --bin whisper-overlay replaces_grock_and_not_grocking -- --test-threads=8`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/learning.rs src/main.rs
git commit -m "feat: replace learned dictation tokens before typing"
```

### Task 2: Type and prompt use the patterns

**Files:**
- Modify: `src/keyboard.rs` (`with_glossary` at line 187, payload at line 362, existing `#[cfg(test)]` module)
- Modify: `src/learning.rs`
- Test: `src/keyboard.rs`

**Interfaces:**
- Consumes: `apply_patterns`, `glossary_suffix`, `dictation_payload` in `keyboard.rs`
- Produces:
  - `fn load_global_patterns(path: &Path) -> Vec<Pattern>` from `patterns` plus each global spelling correction's `surface`
  - `fn prepare_payload(refined: &str, patterns: &[Pattern], submit: bool) -> String`
  - `pub(crate) fn append_learned_terms(rules: &str, patterns: &[Pattern]) -> String`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn one_word_grock_is_typed_with_trailing_space() {
    let patterns = vec![Pattern { key: "grock".into(), surface: "Grok".into() }];
    assert_eq!(prepare_payload("Grock", &patterns, false), "Grok ");
    assert_eq!(prepare_payload("Grock", &patterns, true), "Grok");
}

#[test]
fn quarantined_and_contextual_terms() {
    let file = sample_file_quarantine_grock_global_and_contextual_grok();
    assert_eq!(surface_for_token("grock", Some("hey"), Some("there"), &file), None);
    assert_eq!(surface_for_token("teh", Some("in"), Some("terminal"), &file).as_deref(), Some("the"));
}
```

`prepare_payload` lives in `keyboard.rs`. It calls `apply_patterns`, then the same trim and trailing-space rules as `dictation_payload`. `surface_for_token` skips a quarantined global pair. A contextual correction whose `prev` and `next` match wins over a global pattern. The `teh` fixture is contextual with prev `in` and next `terminal`, surface `the`.

- [ ] **Step 2: Run the test**

Run: `cargo test --bin whisper-overlay one_word_grock_is_typed_with_trailing_space quarantined_and_contextual_terms -- --test-threads=8`
Expected: FAIL

- [ ] **Step 3: Wire the call**

In `spawn_virtual_keyboard`, replace each token through `surface_for_token` before `prepare_payload`. `append_learned_terms` runs inside `with_glossary` after the hand list and does not rewrite `glossary.txt`. `learning_file_path()` is `STRATACORRECT_LEARNING_FILE` or `~/.local/share/stratacorrect/learning-data.json`. A missing file yields no patterns.

- [ ] **Step 4: Run the test**

Run: `cargo test --bin whisper-overlay -- --test-threads=8`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/learning.rs src/keyboard.rs
git commit -m "feat: apply shared spelling patterns when dictation types"
```

### Task 3: Align, guard, and hearing eligibility

**Files:**
- Modify: `src/learning.rs`
- Test: `src/learning.rs`

**Interfaces:**
- Consumes: `Pattern`
- Produces:
  - `struct LessonDecision { patterns: Vec<Pattern>, custom_words: Vec<String>, quarantined: Vec<String>, grammar: Vec<String>, keep_audio: bool }`
  - `fn decide_lesson(typed: &str, sent: &str, now_ms: u64) -> LessonDecision`
  - `fn parse_judge(body: &str) -> JudgeReply` with `pairs` and `grammar: Vec<String>`
  - `fn apply_judge(decision: &mut LessonDecision, judge: JudgeReply, heavy: bool)`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn grock_to_grok_keeps_audio_and_surface() {
    let d = decide_lesson("Grock", "Grok", 0);
    assert_eq!(d.patterns[0].surface, "Grok");
    assert_eq!(d.custom_words, vec!["grok".to_string()]);
    assert!(d.keep_audio);
}

#[test]
fn rewrite_keeps_the_close_pair_and_drops_audio() {
    let d = decide_lesson(
        "Grock ship it",
        "Grok please write the release notes",
        0,
    );
    assert_eq!(d.patterns[0].surface, "Grok");
    assert!(!d.keep_audio);
}

#[test]
fn garbage_judge_does_not_erase_the_aligner() {
    let mut d = decide_lesson("Grock", "Grok", 0);
    apply_judge(&mut d, parse_judge("not json"), false);
    assert_eq!(d.patterns[0].surface, "Grok");
    assert!(parse_judge("not json").grammar.is_empty());
}

#[test]
fn small_edit_ignores_judge_pairs_and_keeps_grammar() {
    let mut d = decide_lesson("Grock", "Grok", 0);
    let reply = parse_judge(r#"{"pairs":[{"original":"hello","preferred":"should of","type":"spelling"}],"grammar":[{"message":"they was"}]}"#);
    apply_judge(&mut d, reply, false);
    assert_eq!(d.patterns.len(), 1);
    assert_eq!(d.patterns[0].surface, "Grok");
    assert_eq!(d.grammar, vec!["they was".to_string()]);
}
```

- [ ] **Step 2: Run the tests**

Run: `cargo test --bin whisper-overlay grock_to_grok_keeps_audio_and_surface rewrite_keeps_the_close_pair_and_drops_audio garbage_judge_does_not_erase_the_aligner small_edit_ignores_judge_pairs_and_keeps_grammar -- --test-threads=8`
Expected: FAIL

- [ ] **Step 3: Implement the decision**

Tokenize on whitespace. A swap of tokens at least 3 characters with similarity at least 0.5 is a spelling candidate. Anything else makes `keep_audio` false. Quarantine short tokens, similarity below 0.5, and the burst or chain rule. Reject modal `of`, a comma without a following space (unless the next character is a digit), a period glued to a capital, and three or more spaces. Those failures quarantine and do not become patterns. A preferred token that is only letters and not in the loaded `customWords` or pattern surfaces is still accepted and added to `custom_words` in lowercase. `apply_judge` adds grammar strings always. It adds pairs only when `heavy` is true, and those pairs still pass the same guard. `heavy` means `keep_audio` was already false.

- [ ] **Step 4: Run the tests**

Run: `cargo test --bin whisper-overlay -- --test-threads=8`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/learning.rs
git commit -m "feat: decide which dictation edits are safe to learn"
```

### Task 4: Close a lesson from the Grok transcript

**Files:**
- Create: `src/lesson.rs`
- Modify: `src/main.rs` (`mod lesson;`)
- Modify: `src/keyboard.rs` (after a successful `type_text` when `submit` is false)
- Test: `src/lesson.rs`

**Interfaces:**
- Consumes: `decide_lesson`, `write` side of the shared JSON using the same identity as `correctionId` in the StrataCorrect plan
- Produces:
  - `struct PendingLesson { typed: String, session_dir: PathBuf, offset: u64, deadline_ms: u64 }`
  - `fn newest_session_dir(root: &Path) -> Option<PathBuf>`
  - `fn take_new_user_text(jsonl: &str, offset: u64) -> Option<(String, u64)>`
  - `fn close_pending(lessons: &mut Vec<PendingLesson>, sent: &str, now_ms: u64) -> LessonDecision`
  - `fn should_open_lesson(voice_notes_submit: bool) -> bool`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn two_dictations_join_before_one_user_record() {
    let mut lessons = vec![
        PendingLesson { typed: "Grock".into(), session_dir: PathBuf::new(), offset: 0, deadline_ms: 10 },
        PendingLesson { typed: "hello".into(), session_dir: PathBuf::new(), offset: 0, deadline_ms: 10 },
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
        typed: "Grock".into(), session_dir: PathBuf::new(), offset: 0, deadline_ms: 5,
    }];
    let d = close_pending(&mut lessons, "Grok", 6);
    assert!(lessons.is_empty());
    assert!(d.patterns.is_empty());
}
```

- [ ] **Step 2: Run the tests**

Run: `cargo test --bin whisper-overlay two_dictations_join_before_one_user_record user_record_text_is_joined voice_notes_does_not_open_a_lesson expired_lesson_teaches_nothing -- --test-threads=8`
Expected: FAIL, `close_pending` is not defined.

- [ ] **Step 3: Implement the watcher**

On a successful type into a non-Voice-Notes window, push a `PendingLesson` with the typed payload minus the trailing space, the newest session dir, and the current file length. Deadline is now plus 10 minutes. A background task polls that file. `take_new_user_text` reads only bytes past `offset` and returns the first `type == "user"` record. `close_pending` joins pending typed strings with one space, calls `decide_lesson`, and clears the vec. Spawn the watcher from `spawn_virtual_keyboard` without awaiting it before `type_text` returns. Voice Notes (`wants_agent_submit`) pushes nothing.

Merge the decision into the shared file: spelling patterns use `surface` as the pattern value, `source` is `manual-override`, `scope` is `global`, `usageCount` starts at 1. Read-merge-write with a temp file and rename. Same identity string as the TypeScript `correctionId`.

- [ ] **Step 4: Run the tests**

Run: `cargo test --bin whisper-overlay -- --test-threads=8`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/lesson.rs src/main.rs src/keyboard.rs src/learning.rs
git commit -m "feat: learn dictation fixes from the Grok transcript"
```

### Task 5: Audio clips, Bonsai grammar, HUD

**Files:**
- Modify: `src/app.rs` (audio `mem::take` at line 295, `UiAction::StatusMessage` at line 738)
- Modify: `src/lesson.rs`
- Modify: `src/learning.rs`
- Test: `src/lesson.rs`

**Interfaces:**
- Consumes: `LessonDecision`, `parse_judge`, `apply_judge`, `UiAction::StatusMessage(String)`
- Produces:
  - `fn snapshot_pcm(chunk: &[u8], utterance: &mut Vec<u8>)`
  - `fn write_wav(path: &Path, pcm_s16le: &[u8]) -> std::io::Result<()>` 16 kHz, mono, 16-bit
  - `fn prune_hearing_dir(dir: &Path, max_clips: usize)`
  - `async fn judge_lesson(typed: &str, sent: &str) -> JudgeReply` POST `/v1/chat/completions` to `127.0.0.1:8080`, timeout 8 seconds, temperature 0

- [ ] **Step 1: Write the failing test**

```rust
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
}
```

Add `prune_hearing_dir` test: 201 files leave 200 and the oldest name is gone.

- [ ] **Step 2: Run the tests**

Run: `cargo test --bin whisper-overlay wav_header_is_16khz_mono -- --test-threads=8`
Expected: FAIL

- [ ] **Step 3: Implement clip, judge, and HUD**

Append each streamed i16 chunk into an utterance buffer while audio is active. On flush, move that buffer onto the newest open lesson. When the lesson closes, if `keep_audio` is false, drop the buffer. If true, `write_wav` plus a `.json` sidecar with `typed`, `sent`, and the pairs, then `prune_hearing_dir(..., 200)`.

After `decide_lesson`, call `judge_lesson`. Feed the reply through `apply_judge` with `heavy = !decision.keep_audio` from the aligner, computed before the judge adds pairs. Then merge to disk. The first grammar string, if any, is `UiAction::StatusMessage`. Escape `<`, `>`, and `&` before markup. Do not type that string.

The judge system text is: `You compare a dictated line with the line the speaker sent. Return JSON only: {"pairs":[{"original":"","preferred":"","type":"spelling"}],"grammar":[{"message":""}]}. type is spelling, grammar, or capitalization. pairs are mishearings, not rewrites. grammar lists problems in the sent line. Do not rewrite the line.`

- [ ] **Step 4: Run the tests**

Run: `cargo test --bin whisper-overlay -- --test-threads=8`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/app.rs src/lesson.rs src/learning.rs
git commit -m "feat: show dictation grammar findings and keep eligible audio"
```
