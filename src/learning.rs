use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;

pub struct Pattern {
    pub key: String,
    pub surface: String,
    /// `spelling`, `grammar`, or `capitalization`. A surface with no judge type is spelling.
    pub kind: String,
}

/// Replace a whitespace token only when its alphanumeric core matches `key`.
/// Punctuation around that core is left in place. A longer word such as
/// `grocking` does not match the key `grock`.
pub fn apply_patterns(text: &str, patterns: &[Pattern]) -> String {
    if patterns.is_empty() || text.is_empty() {
        return text.to_string();
    }

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let ws_len = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        out.push_str(&rest[..ws_len]);
        rest = &rest[ws_len..];
        if rest.is_empty() {
            break;
        }
        let token_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        out.push_str(&replace_token(&rest[..token_len], patterns));
        rest = &rest[token_len..];
    }
    out
}

/// Comma-separated unique `surface` values. The first occurrence wins.
/// A surface that fails the punctuation or capitalization rules is left out.
pub fn glossary_suffix(patterns: &[Pattern]) -> String {
    let mut surfaces: Vec<&str> = Vec::new();
    for pattern in patterns {
        if rejected_surface(&pattern.surface) {
            continue;
        }
        if !surfaces.contains(&pattern.surface.as_str()) {
            surfaces.push(pattern.surface.as_str());
        }
    }
    surfaces.join(", ")
}

/// Shared StrataCorrect file. `STRATACORRECT_LEARNING_FILE` overrides the
/// default `~/.local/share/stratacorrect/learning-data.json`.
pub(crate) fn learning_file_path() -> PathBuf {
    if let Ok(path) = std::env::var("STRATACORRECT_LEARNING_FILE") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".local/share/stratacorrect/learning-data.json")
}

/// Missing or unreadable files yield an empty memory, so typing still runs.
pub(crate) fn load_learning_file(path: &Path) -> LearningFile {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return LearningFile::default();
        }
        Err(error) => {
            eprintln!("could not read learning file {}: {error}", path.display());
            return LearningFile::default();
        }
    };
    match serde_json::from_str(&text) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("could not parse learning file {}: {error}", path.display());
            LearningFile::default()
        }
    }
}

/// Pattern-map entries, then each global spelling correction's surface.
/// A quarantined pair is left out.
pub(crate) fn load_global_patterns(path: &Path) -> Vec<Pattern> {
    global_patterns(&load_learning_file(path))
}

/// Contextual spelling whose `prev` and `next` match wins. Otherwise the
/// global pattern. A quarantined pair is skipped.
pub(crate) fn surface_for_token(
    token: &str,
    prev: Option<&str>,
    next: Option<&str>,
    file: &LearningFile,
) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    contextual_surface(token, prev, next, file).or_else(|| global_surface(token, file))
}

/// One replacement per token. Punctuation around the alphanumeric core stays.
pub(crate) fn apply_token_surfaces(text: &str, file: &LearningFile) -> String {
    if text.is_empty() || (file.corrections.is_empty() && file.patterns.is_empty()) {
        return text.to_string();
    }

    let tokens = whitespace_spans(text);

    let cores: Vec<Option<&str>> = tokens
        .iter()
        .map(|(start, end)| alphanumeric_core(&text[*start..*end]).map(|(_, core, _)| core))
        .collect();

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (index, (start, end)) in tokens.iter().copied().enumerate() {
        out.push_str(&text[cursor..start]);
        let token = &text[start..end];
        if let Some((prefix, core, suffix)) = alphanumeric_core(token) {
            let prev = neighbor_core(&cores, index, -1);
            let next = neighbor_core(&cores, index, 1);
            if let Some(surface) = surface_for_token(core, prev, next, file) {
                if letter_cores_hearing_guard(core, &surface) {
                    out.push_str(token);
                } else {
                    out.push_str(prefix);
                    out.push_str(&surface);
                    out.push_str(suffix);
                }
            } else {
                out.push_str(token);
            }
        } else {
            out.push_str(token);
        }
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct LearningFile {
    pub(crate) corrections: Vec<Correction>,
    pub(crate) patterns: BTreeMap<String, String>,
    pub(crate) quarantine: Vec<QuarantineEntry>,
    pub(crate) custom_words: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Correction {
    pub(crate) original: String,
    pub(crate) preferred: String,
    pub(crate) surface: Option<String>,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) scope: String,
    pub(crate) surrounding_context: Option<Surrounding>,
    pub(crate) usage_count: u64,
    pub(crate) last_used: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Surrounding {
    pub(crate) prev: Option<String>,
    pub(crate) next: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct QuarantineEntry {
    pub(crate) key: String,
    pub(crate) original: String,
    pub(crate) preferred: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    /// Plugin reason string. Missing on rows written before this field existed.
    #[serde(default)]
    pub(crate) reason: String,
}

fn replace_token(token: &str, patterns: &[Pattern]) -> String {
    let Some((prefix, core, suffix)) = alphanumeric_core(token) else {
        return token.to_string();
    };
    for pattern in patterns {
        if core.eq_ignore_ascii_case(&pattern.key) {
            let mut replaced =
                String::with_capacity(prefix.len() + pattern.surface.len() + suffix.len());
            replaced.push_str(prefix);
            replaced.push_str(&pattern.surface);
            replaced.push_str(suffix);
            return replaced;
        }
    }
    token.to_string()
}

/// Whitespace-separated token byte ranges. The separator itself is not a span.
pub(crate) fn whitespace_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut rest = text;
    let mut offset = 0usize;
    while !rest.is_empty() {
        let ws_len = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        rest = &rest[ws_len..];
        offset += ws_len;
        if rest.is_empty() {
            break;
        }
        let token_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        spans.push((offset, offset + token_len));
        rest = &rest[token_len..];
        offset += token_len;
    }
    spans
}

/// Leading punctuation, one alphanumeric run, then trailing punctuation.
/// Internal punctuation means this token has no single core.
pub(crate) fn alphanumeric_core(token: &str) -> Option<(&str, &str, &str)> {
    let start = token.find(|c: char| c.is_alphanumeric())?;
    let end_char = token.rfind(|c: char| c.is_alphanumeric())?;
    let end = end_char + token[end_char..].chars().next()?.len_utf8();
    let core = &token[start..end];
    if core.chars().all(|c| c.is_alphanumeric()) {
        Some((&token[..start], core, &token[end..]))
    } else {
        None
    }
}

fn global_patterns(file: &LearningFile) -> Vec<Pattern> {
    let mut patterns = Vec::new();
    for (key, surface) in &file.patterns {
        if key.is_empty() || !text_is_usable(surface) {
            continue;
        }
        if file
            .quarantine
            .iter()
            .any(|entry| entry_matches_pair(entry, "spelling", key, surface))
        {
            continue;
        }
        patterns.push(Pattern {
            key: key.clone(),
            surface: surface.clone(),
            kind: "spelling".into(),
        });
    }
    for correction in &file.corrections {
        if !is_global_spelling(correction) || correction_quarantined(file, correction) {
            continue;
        }
        let Some(surface) = shown_surface(correction) else {
            continue;
        };
        patterns.push(Pattern {
            key: correction.original.clone(),
            surface,
            kind: "spelling".into(),
        });
    }
    patterns
}

fn global_surface(token: &str, file: &LearningFile) -> Option<String> {
    let mut best: Option<(u64, u64, String)> = None;
    for correction in &file.corrections {
        if !is_global_spelling(correction) || !correction.original.eq_ignore_ascii_case(token) {
            continue;
        }
        if correction_quarantined(file, correction) {
            continue;
        }
        let Some(surface) = correction_global_text(correction, token, file) else {
            continue;
        };
        let rank = (correction.usage_count, correction.last_used);
        if best
            .as_ref()
            .map(|(usage, last, _)| rank > (*usage, *last))
            .unwrap_or(true)
        {
            best = Some((rank.0, rank.1, surface));
        }
    }
    if let Some((_, _, surface)) = best {
        if passes_known_word_gate(token, &surface, file) {
            return Some(surface);
        }
    }
    let surface = unquarantined_pattern(token, file)?;
    if !passes_known_word_gate(token, &surface, file) {
        return None;
    }
    Some(surface)
}

/// A dictionary pair is not a global spelling. Grammar and capitalization
/// still apply when a correction of that kind has this original and preferred.
fn passes_known_word_gate(token: &str, surface: &str, file: &LearningFile) -> bool {
    if !with_known_words(|words| both_known_words(token, surface, words)) {
        return true;
    }
    file.corrections.iter().any(|correction| {
        if correction_quarantined(file, correction) {
            return false;
        }
        let kind = correction.kind.trim();
        let non_spelling =
            kind.eq_ignore_ascii_case("grammar") || kind.eq_ignore_ascii_case("capitalization");
        non_spelling
            && correction
                .original
                .trim()
                .eq_ignore_ascii_case(token.trim())
            && correction
                .preferred
                .trim()
                .eq_ignore_ascii_case(surface.trim())
    })
}

const SYSTEM_WORD_LIST: &str = "/usr/share/dict/words";
const FREQUENCY_WORD_LIST: &str = "/mnt/FastStorage/SynologyDrive/DesignWork/Portfolio/Github/Logseq_Plugins/StrataCorrect/src/data/frequency_dictionary_en.txt";

/// True only when both letter cores are in `words`.
pub(crate) fn both_known_words(original: &str, preferred: &str, words: &HashSet<String>) -> bool {
    match (lower_letter_core(original), lower_letter_core(preferred)) {
        (Some(original), Some(preferred)) => {
            words.contains(&original) && words.contains(&preferred)
        }
        _ => false,
    }
}

fn lower_letter_core(token: &str) -> Option<String> {
    letter_core(token).map(|core| core.to_ascii_lowercase())
}

/// `DICTATION_WORD_LIST` while that file exists; otherwise the system
/// dictionary, then the frequency list. The set reloads when that path
/// changes. No file means no word is known, so global replacements stay.
pub(crate) fn with_known_words<T>(use_words: impl FnOnce(&HashSet<String>) -> T) -> T {
    let mut cache = KNOWN_WORDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = word_list_key();
    let reload = cache
        .as_ref()
        .map(|(cached, _)| cached != &key)
        .unwrap_or(true);
    if reload {
        let words = if key.is_empty() {
            HashSet::new()
        } else {
            read_word_list(Path::new(&key))
        };
        *cache = Some((key, words));
    }
    use_words(&cache.as_ref().expect("word list").1)
}

static KNOWN_WORDS: Mutex<Option<(String, HashSet<String>)>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn lock_dictation_word_list() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn word_list_key() -> String {
    if let Some(path) = dictation_word_list_override() {
        return path.to_string_lossy().into_owned();
    }
    match default_word_list() {
        Some(path) => path.to_string_lossy().into_owned(),
        None => String::new(),
    }
}

fn dictation_word_list_override() -> Option<PathBuf> {
    let path = std::env::var("DICTATION_WORD_LIST").ok()?;
    if path.is_empty() {
        return None;
    }
    let path = PathBuf::from(path);
    path.is_file().then_some(path)
}

fn default_word_list() -> Option<PathBuf> {
    [SYSTEM_WORD_LIST, FREQUENCY_WORD_LIST]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

fn read_word_list(path: &Path) -> HashSet<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return HashSet::new();
    };
    let mut words = HashSet::new();
    for line in text.lines() {
        let Some(field) = line.split_whitespace().next() else {
            continue;
        };
        if !field.is_empty() {
            words.insert(field.to_ascii_lowercase());
        }
    }
    words
}

/// Surface, then the pattern map, then `preferred`. A rejected string is skipped
/// for this load. A rejected stored surface does not fall through to another copy.
fn correction_global_text(
    correction: &Correction,
    token: &str,
    file: &LearningFile,
) -> Option<String> {
    if let Some(surface) = correction.surface.as_deref() {
        if has_text(surface) {
            return acceptable_text(surface);
        }
    }
    if let Some(surface) = unquarantined_pattern(token, file) {
        return Some(surface);
    }
    acceptable_text(&correction.preferred)
}

fn unquarantined_pattern(token: &str, file: &LearningFile) -> Option<String> {
    for (key, surface) in &file.patterns {
        if key.eq_ignore_ascii_case(token)
            && text_is_usable(surface)
            && !file
                .quarantine
                .iter()
                .any(|entry| entry_matches_pair(entry, "spelling", key, surface))
        {
            return Some(surface.clone());
        }
    }
    None
}

fn contextual_surface(
    token: &str,
    prev: Option<&str>,
    next: Option<&str>,
    file: &LearningFile,
) -> Option<String> {
    let mut best: Option<(u64, u64, String)> = None;
    for correction in &file.corrections {
        if !is_spelling(correction) || !is_contextual(correction) {
            continue;
        }
        if !correction.original.eq_ignore_ascii_case(token) {
            continue;
        }
        if correction_quarantined(file, correction) {
            continue;
        }
        if !surrounding_matches(correction.surrounding_context.as_ref(), prev, next) {
            continue;
        }
        let Some(surface) = shown_surface(correction) else {
            continue;
        };
        let rank = (correction.usage_count, correction.last_used);
        if best
            .as_ref()
            .map(|(usage, last, _)| rank > (*usage, *last))
            .unwrap_or(true)
        {
            best = Some((rank.0, rank.1, surface));
        }
    }
    best.map(|(_, _, surface)| surface)
}

fn is_spelling(correction: &Correction) -> bool {
    correction.kind.eq_ignore_ascii_case("spelling")
}

fn is_contextual(correction: &Correction) -> bool {
    correction.scope.eq_ignore_ascii_case("contextual")
}

fn is_global_spelling(correction: &Correction) -> bool {
    is_spelling(correction) && !is_contextual(correction) && !correction.original.is_empty()
}

fn shown_surface(correction: &Correction) -> Option<String> {
    if let Some(surface) = correction.surface.as_deref() {
        if has_text(surface) {
            return acceptable_text(surface);
        }
    }
    acceptable_text(&correction.preferred)
}

fn text_is_usable(text: &str) -> bool {
    has_text(text) && !rejected_surface(text)
}

fn acceptable_text(text: &str) -> Option<String> {
    if text_is_usable(text) {
        Some(text.to_string())
    } else {
        None
    }
}

fn rejected_surface(text: &str) -> bool {
    punctuation_reason(text).is_some() || capitalization_reason(text).is_some()
}

fn has_text(value: &str) -> bool {
    value.chars().any(|c| !c.is_whitespace())
}

fn correction_quarantined(file: &LearningFile, correction: &Correction) -> bool {
    let kind = correction.kind.as_str();
    if file
        .quarantine
        .iter()
        .any(|entry| entry_matches_pair(entry, kind, &correction.original, &correction.preferred))
    {
        return true;
    }
    correction.surface.as_deref().is_some_and(|surface| {
        file.quarantine
            .iter()
            .any(|entry| entry_matches_pair(entry, kind, &correction.original, surface))
    })
}

/// Empty `kind` still matches spelling, so older rows keep suppressing spelling pairs.
/// Grammar and capitalization match only their own type.
fn kinds_compatible(entry_kind: &str, pair_kind: &str) -> bool {
    let pair_kind = if pair_kind.trim().is_empty() {
        "spelling"
    } else {
        pair_kind
    };
    if entry_kind.trim().is_empty() {
        return pair_kind.eq_ignore_ascii_case("spelling");
    }
    entry_kind.eq_ignore_ascii_case(pair_kind)
}

fn entry_matches_pair(
    entry: &QuarantineEntry,
    kind: &str,
    original: &str,
    preferred: &str,
) -> bool {
    if !entry.original.is_empty() || !entry.preferred.is_empty() {
        return kinds_compatible(&entry.kind, kind)
            && entry.original.eq_ignore_ascii_case(original)
            && entry.preferred.eq_ignore_ascii_case(preferred);
    }
    let Some((key_kind, rest)) = entry.key.split_once('|') else {
        return false;
    };
    let Some((key_original, key_preferred)) = rest.split_once("=>") else {
        return false;
    };
    kinds_compatible(key_kind, kind)
        && key_original.eq_ignore_ascii_case(original)
        && key_preferred.eq_ignore_ascii_case(preferred)
}

fn surrounding_matches(
    surrounding: Option<&Surrounding>,
    prev: Option<&str>,
    next: Option<&str>,
) -> bool {
    let Some(surrounding) = surrounding else {
        return false;
    };
    let constrains = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .is_some_and(|side| !side.is_empty())
    };
    if !constrains(&surrounding.prev) && !constrains(&surrounding.next) {
        return false;
    }
    side_matches(surrounding.prev.as_deref(), prev)
        && side_matches(surrounding.next.as_deref(), next)
}

fn side_matches(expected: Option<&str>, actual: Option<&str>) -> bool {
    let expected = expected.map(str::trim).unwrap_or("");
    let actual = actual.map(str::trim).unwrap_or("");
    // An empty expected side is a missing neighbor, not a wildcard.
    if expected.is_empty() {
        return actual.is_empty();
    }
    actual.eq_ignore_ascii_case(expected)
}

const MIN_TOKEN_LEN: usize = 3;
const MIN_SIMILARITY: f64 = 0.5;
const CHAIN_SIMILARITY: f64 = 0.72;
const BURST_WINDOW_MS: u64 = 1500;
const BURST_MAX_EVENTS: usize = 12;

struct SpellingAttempt {
    at_ms: u64,
    original: String,
    preferred: String,
}

static RECENT_SPELLING: Mutex<Vec<SpellingAttempt>> = Mutex::new(Vec::new());

pub(crate) struct LessonDecision {
    pub(crate) patterns: Vec<Pattern>,
    pub(crate) custom_words: Vec<String>,
    pub(crate) quarantined: Vec<QuarantineEntry>,
    pub(crate) grammar: Vec<String>,
    /// Set only when every aligner change was an accepted spelling pair and
    /// there was at least one. An unchanged line stays false.
    pub(crate) keep_audio: bool,
    /// An insert, delete, or rejected swap. An unchanged line is not heavy,
    /// so judge pairs stay off it. Not the inverse of `keep_audio`.
    pub(crate) heavy: bool,
    /// Clock from `decide_lesson`. `apply_judge` reuses it so both calls share one burst window.
    now_ms: u64,
}

pub(crate) struct JudgePair {
    pub(crate) original: String,
    pub(crate) preferred: String,
    pub(crate) kind: String,
}

pub(crate) struct JudgeReply {
    pub(crate) pairs: Vec<JudgePair>,
    pub(crate) grammar: Vec<String>,
}

#[derive(Deserialize)]
struct JudgeBody {
    #[serde(default)]
    pairs: Vec<JudgePairBody>,
    #[serde(default)]
    grammar: Vec<JudgeGrammarBody>,
}

#[derive(Deserialize)]
struct JudgePairBody {
    #[serde(default)]
    original: String,
    #[serde(default)]
    preferred: String,
    #[serde(default, rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct JudgeGrammarBody {
    #[serde(default)]
    message: String,
}

enum PairFate {
    Accept,
    Drop,
    Quarantine(&'static str),
}

pub(crate) enum AlignOp<'a> {
    Same,
    Sub(&'a str, &'a str),
    Del,
    Ins,
}

#[derive(Clone, Copy)]
enum Step {
    Sub,
    Del,
    Ins,
}

/// Token alignment plus the spelling guard. Hearing audio stays only when
/// every change was an accepted spelling pair and there was at least one.
pub(crate) fn decide_lesson(typed: &str, sent: &str, now_ms: u64) -> LessonDecision {
    let file = load_learning_file(&learning_file_path());
    let mut known = loaded_words(&file);
    let mut decision = LessonDecision {
        patterns: Vec::new(),
        custom_words: Vec::new(),
        quarantined: Vec::new(),
        grammar: Vec::new(),
        keep_audio: false,
        heavy: false,
        now_ms,
    };
    let typed_tokens: Vec<&str> = typed.split_whitespace().collect();
    let sent_tokens: Vec<&str> = sent.split_whitespace().collect();
    let mut accepted_spelling = 0usize;
    for op in align_tokens(&typed_tokens, &sent_tokens) {
        match op {
            AlignOp::Same => {}
            AlignOp::Del | AlignOp::Ins => decision.heavy = true,
            AlignOp::Sub(original, preferred) => match take_pair(
                &mut decision,
                &mut known,
                original,
                preferred,
                "spelling",
                now_ms,
            ) {
                PairFate::Accept => accepted_spelling += 1,
                PairFate::Drop => {}
                PairFate::Quarantine(_) => decision.heavy = true,
            },
        }
    }
    decision.keep_audio = accepted_spelling > 0 && !decision.heavy;
    decision
}

/// Sent tokens whose letter core still matches the typed token. `prev` and
/// `next` are that typed token's neighbor cores. A missing side is `""`.
pub(crate) fn kept_original_contexts(typed: &str, sent: &str) -> Vec<(String, String, String)> {
    let typed_tokens: Vec<&str> = typed.split_whitespace().collect();
    let sent_tokens: Vec<&str> = sent.split_whitespace().collect();
    let ops = align_tokens(&typed_tokens, &sent_tokens);
    let mut typed_index = 0usize;
    let mut kept = Vec::new();
    for op in ops {
        match op {
            AlignOp::Same => {
                push_kept_context(&mut kept, &typed_tokens, typed_index);
                typed_index += 1;
            }
            AlignOp::Sub(original, preferred) => {
                if letter_cores_equal(original, preferred) {
                    push_kept_context(&mut kept, &typed_tokens, typed_index);
                }
                typed_index += 1;
            }
            AlignOp::Del => typed_index += 1,
            AlignOp::Ins => {}
        }
    }
    kept
}

pub(crate) struct RevertedToken {
    /// Heard letter core. This is the contextual row's original.
    pub(crate) heard: String,
    /// Typed letter core. The reverse pair uses this as its original.
    pub(crate) typed: String,
    pub(crate) prev: String,
    pub(crate) next: String,
}

/// Sent core matches the heard core and the typed core does not.
/// `prev` and `next` are that heard token's neighbor cores. A missing side is `""`.
pub(crate) fn reverted_applied(heard: &str, typed: &str, sent: &str) -> Vec<RevertedToken> {
    let heard_tokens: Vec<&str> = heard.split_whitespace().collect();
    let typed_tokens: Vec<&str> = typed.split_whitespace().collect();
    let sent_tokens: Vec<&str> = sent.split_whitespace().collect();
    let heard_for_typed = heard_aligned_to_typed(&heard_tokens, &typed_tokens);
    let ops = align_tokens(&typed_tokens, &sent_tokens);
    let mut typed_index = 0usize;
    let mut found = Vec::new();
    for op in ops {
        match op {
            AlignOp::Same => typed_index += 1,
            AlignOp::Sub(original, preferred) => {
                if let Some((heard_index, heard_token)) =
                    heard_for_typed.get(typed_index).copied().flatten()
                {
                    if letter_cores_equal(preferred, heard_token)
                        && !letter_cores_equal(original, heard_token)
                    {
                        if let (Some(heard_core), Some(typed_core)) =
                            (letter_core(heard_token), letter_core(original))
                        {
                            found.push(RevertedToken {
                                heard: heard_core.to_ascii_lowercase(),
                                typed: typed_core.to_ascii_lowercase(),
                                prev: kept_neighbor(&heard_tokens, heard_index, -1),
                                next: kept_neighbor(&heard_tokens, heard_index, 1),
                            });
                        }
                    }
                }
                typed_index += 1;
            }
            AlignOp::Del => typed_index += 1,
            AlignOp::Ins => {}
        }
    }
    found
}

fn heard_aligned_to_typed<'a>(
    heard: &[&'a str],
    typed: &[&'a str],
) -> Vec<Option<(usize, &'a str)>> {
    if heard.len() == typed.len() {
        return heard
            .iter()
            .copied()
            .enumerate()
            .map(|(index, token)| Some((index, token)))
            .collect();
    }
    let mut map = vec![None; typed.len()];
    let ops = align_tokens(heard, typed);
    let mut heard_index = 0usize;
    let mut typed_index = 0usize;
    for op in ops {
        match op {
            AlignOp::Same | AlignOp::Sub(_, _) => {
                if typed_index < map.len() {
                    if let Some(token) = heard.get(heard_index).copied() {
                        map[typed_index] = Some((heard_index, token));
                    }
                }
                heard_index += 1;
                typed_index += 1;
            }
            AlignOp::Del => heard_index += 1,
            AlignOp::Ins => typed_index += 1,
        }
    }
    map
}

/// Drop the reverse `typed → heard` pattern, its custom word, and its quarantine row.
/// `keep_audio` is false when no spelling pattern remains.
pub(crate) fn omit_reverted_pairs(
    decision: &mut LessonDecision,
    heard: &str,
    typed: &str,
    sent: &str,
) {
    let reverts = reverted_applied(heard, typed, sent);
    if reverts.is_empty() {
        return;
    }
    decision.patterns.retain(|pattern| {
        !reverts
            .iter()
            .any(|revert| matches_reverted_pair(&pattern.key, &pattern.surface, revert))
    });
    decision.custom_words.retain(|word| {
        !reverts.iter().any(|revert| {
            let core = letter_core(word)
                .map(|core| core.to_ascii_lowercase())
                .unwrap_or_else(|| word.trim().to_ascii_lowercase());
            core == revert.heard
        })
    });
    decision.quarantined.retain(|entry| {
        !reverts
            .iter()
            .any(|revert| matches_reverted_pair(&entry.original, &entry.preferred, revert))
    });
    if !decision
        .patterns
        .iter()
        .any(|pattern| pattern.kind.eq_ignore_ascii_case("spelling"))
    {
        decision.keep_audio = false;
    }
}

fn matches_reverted_pair(original: &str, preferred: &str, revert: &RevertedToken) -> bool {
    let core = |token: &str| {
        letter_core(token)
            .map(|core| core.to_ascii_lowercase())
            .unwrap_or_else(|| token.trim().to_ascii_lowercase())
    };
    core(original) == revert.typed && core(preferred) == revert.heard
}

fn push_kept_context(kept: &mut Vec<(String, String, String)>, tokens: &[&str], index: usize) {
    if index >= tokens.len() {
        return;
    }
    let Some(core) = letter_core(tokens[index]) else {
        return;
    };
    kept.push((
        core.to_ascii_lowercase(),
        kept_neighbor(tokens, index, -1),
        kept_neighbor(tokens, index, 1),
    ));
}

fn kept_neighbor(tokens: &[&str], index: usize, step: isize) -> String {
    let mut cursor = index as isize;
    loop {
        cursor += step;
        if cursor < 0 || cursor >= tokens.len() as isize {
            return String::new();
        }
        if let Some(core) = letter_core(tokens[cursor as usize]) {
            return core.to_ascii_lowercase();
        }
    }
}

fn letter_cores_equal(left: &str, right: &str) -> bool {
    match (letter_core(left), letter_core(right)) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}

pub(crate) fn parse_judge(body: &str) -> JudgeReply {
    let Ok(parsed) = serde_json::from_str::<JudgeBody>(body) else {
        return JudgeReply {
            pairs: Vec::new(),
            grammar: Vec::new(),
        };
    };
    JudgeReply {
        pairs: parsed
            .pairs
            .into_iter()
            .map(|pair| JudgePair {
                original: pair.original,
                preferred: pair.preferred,
                kind: pair.kind,
            })
            .collect(),
        grammar: parsed
            .grammar
            .into_iter()
            .filter_map(|item| {
                if item.message.trim().is_empty() {
                    None
                } else {
                    Some(item.message)
                }
            })
            .collect(),
    }
}

/// Grammar is always kept. Pairs are added only when `heavy` is set, and
/// each pair still has to pass the aligner guard.
pub(crate) fn apply_judge(decision: &mut LessonDecision, judge: JudgeReply, heavy: bool) {
    decision.grammar.extend(
        judge
            .grammar
            .into_iter()
            .filter(|message| !message.trim().is_empty()),
    );
    if !heavy {
        return;
    }
    let file = load_learning_file(&learning_file_path());
    let mut known = loaded_words(&file);
    for word in &decision.custom_words {
        known.insert(word.to_lowercase());
    }
    let now_ms = decision.now_ms;
    for pair in judge.pairs {
        let _ = take_pair(
            decision,
            &mut known,
            &pair.original,
            &pair.preferred,
            &pair.kind,
            now_ms,
        );
    }
}

fn take_pair(
    decision: &mut LessonDecision,
    known: &mut BTreeSet<String>,
    original: &str,
    preferred: &str,
    kind: &str,
    now_ms: u64,
) -> PairFate {
    let fate = judge_pair(original, preferred, kind, now_ms);
    match fate {
        PairFate::Accept => {
            let preferred = preferred.trim();
            push_pattern(
                decision,
                pattern_key(original.trim()),
                pattern_surface(preferred),
                kind,
            );
            add_custom_words(decision, known, preferred);
        }
        PairFate::Drop => {}
        PairFate::Quarantine(reason) => {
            let original = original.trim();
            let preferred = preferred.trim();
            let kind_name = correction_type_name(kind);
            decision.quarantined.push(QuarantineEntry {
                key: format!(
                    "{kind_name}|{}=>{}",
                    original.to_lowercase(),
                    preferred.to_lowercase()
                ),
                original: original.to_string(),
                preferred: preferred.to_string(),
                kind: kind_name.to_string(),
                reason: reason.to_string(),
            });
        }
    }
    fate
}

/// One left-to-right repair of clear contractions, agreement, and a/an.
/// Does not call a model, store a pair, or paraphrase. `None` when unchanged.
pub(crate) fn apply_clear_grammar(text: &str) -> (String, Option<String>) {
    let (leading, mut words) = split_grammar_words(text);
    if words.is_empty() {
        return (text.to_string(), None);
    }
    let mut edits = Vec::new();
    fix_missing_apostrophes(&mut words, &mut edits);
    fix_context_contractions(&mut words, &mut edits);
    fix_their_there(&mut words, &mut edits);
    fix_existential_comparative(&mut words, &mut edits);
    fix_agreement(&mut words, &mut edits);
    fix_articles(&mut words, &mut edits);
    let corrected = join_grammar_words(&leading, &words);
    (corrected, grammar_note(&edits))
}

struct GrammarWord {
    prefix: String,
    core: String,
    suffix: String,
    trail: String,
}

fn split_grammar_words(text: &str) -> (String, Vec<GrammarWord>) {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    let mut leading = String::new();
    while index < chars.len() && chars[index].is_whitespace() {
        leading.push(chars[index]);
        index += 1;
    }
    let mut words = Vec::new();
    while index < chars.len() {
        let start = index;
        while index < chars.len() && !chars[index].is_whitespace() {
            index += 1;
        }
        let raw: String = chars[start..index].iter().collect();
        let mut trail = String::new();
        while index < chars.len() && chars[index].is_whitespace() {
            trail.push(chars[index]);
            index += 1;
        }
        let (prefix, core, suffix) = split_letter_core(&raw);
        words.push(GrammarWord {
            prefix,
            core,
            suffix,
            trail,
        });
    }
    (leading, words)
}

/// Letters plus apostrophes. Other characters stay in the prefix or suffix.
fn split_letter_core(raw: &str) -> (String, String, String) {
    let chars: Vec<char> = raw.chars().collect();
    let mut start = 0;
    while start < chars.len() && !is_core_char(chars[start]) {
        start += 1;
    }
    let mut end = start;
    while end < chars.len() && is_core_char(chars[end]) {
        end += 1;
    }
    (
        chars[..start].iter().collect(),
        chars[start..end].iter().collect(),
        chars[end..].iter().collect(),
    )
}

fn is_core_char(c: char) -> bool {
    c.is_alphabetic() || c == '\''
}

fn join_grammar_words(leading: &str, words: &[GrammarWord]) -> String {
    let mut out = String::with_capacity(leading.len());
    out.push_str(leading);
    for word in words {
        out.push_str(&word.prefix);
        out.push_str(&word.core);
        out.push_str(&word.suffix);
        out.push_str(&word.trail);
    }
    out
}

fn grammar_note(edits: &[(String, String)]) -> Option<String> {
    if edits.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for (from, to) in edits.iter().take(3) {
        parts.push(format!("{from} → {to}."));
    }
    let mut note = parts.join(" ");
    let extra = edits.len().saturating_sub(3);
    if extra > 0 {
        note.push_str(&format!(" and {extra} more."));
    }
    Some(note)
}

fn push_core_edit(word: &mut GrammarWord, cased: String, edits: &mut Vec<(String, String)>) {
    if word.core == cased {
        return;
    }
    edits.push((word.core.to_lowercase(), cased.to_lowercase()));
    word.core = cased;
}

fn apply_first_cap(original: &str, replacement: &str) -> String {
    let mut chars = replacement.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let upper = original.chars().next().is_some_and(|c| c.is_uppercase());
    let first = if upper {
        first.to_ascii_uppercase()
    } else {
        first.to_ascii_lowercase()
    };
    format!("{first}{}", chars.as_str())
}

fn missing_apostrophe(lower: &str) -> Option<&'static str> {
    Some(match lower {
        "thats" => "that's",
        "whats" => "what's",
        "wheres" => "where's",
        "whos" => "who's",
        "hows" => "how's",
        "heres" => "here's",
        "theres" => "there's",
        "isnt" => "isn't",
        "arent" => "aren't",
        "wasnt" => "wasn't",
        "werent" => "weren't",
        "hasnt" => "hasn't",
        "havent" => "haven't",
        "hadnt" => "hadn't",
        "doesnt" => "doesn't",
        "dont" => "don't",
        "didnt" => "didn't",
        "wont" => "won't",
        "cant" => "can't",
        "couldnt" => "couldn't",
        "wouldnt" => "wouldn't",
        "shouldnt" => "shouldn't",
        "mustnt" => "mustn't",
        "youre" => "you're",
        "youve" => "you've",
        "youll" => "you'll",
        "youd" => "you'd",
        "theyre" => "they're",
        "theyve" => "they've",
        "theyll" => "they'll",
        "theyd" => "they'd",
        "hed" => "he'd",
        "shed" => "she'd",
        "weve" => "we've",
        "im" => "i'm",
        "ive" => "i've",
        _ => return None,
    })
}

fn fix_missing_apostrophes(words: &mut [GrammarWord], edits: &mut Vec<(String, String)>) {
    for word in words.iter_mut() {
        let lower = word.core.to_lowercase();
        if lower.contains('\'') {
            continue;
        }
        let Some(replacement) = missing_apostrophe(&lower) else {
            continue;
        };
        push_core_edit(word, apply_first_cap(&word.core, replacement), edits);
    }
}

fn its_predicate(next: &str) -> bool {
    matches!(
        next,
        "a" | "an"
            | "the"
            | "not"
            | "been"
            | "being"
            | "going"
            | "gonna"
            | "just"
            | "so"
            | "too"
            | "really"
            | "very"
            | "only"
            | "still"
            | "already"
            | "never"
            | "always"
            | "my"
            | "your"
            | "his"
            | "her"
            | "their"
            | "our"
            | "this"
            | "that"
            | "these"
            | "those"
            | "here"
            | "there"
            | "time"
            | "like"
            | "about"
            | "ready"
            | "sure"
            | "right"
            | "wrong"
            | "good"
            | "bad"
            | "fine"
            | "done"
            | "hard"
            | "easy"
            | "true"
            | "false"
    )
}

fn lets_verb(next: &str) -> bool {
    matches!(
        next,
        "go" | "see"
            | "try"
            | "make"
            | "get"
            | "do"
            | "not"
            | "just"
            | "be"
            | "start"
            | "stop"
            | "look"
            | "check"
            | "wait"
            | "say"
            | "take"
            | "put"
            | "keep"
            | "call"
            | "ask"
            | "run"
            | "move"
            | "talk"
            | "think"
            | "hope"
            | "assume"
            | "use"
    )
}

fn fix_context_contractions(words: &mut [GrammarWord], edits: &mut Vec<(String, String)>) {
    for index in 0..words.len() {
        let Some(next) = words.get(index + 1).map(|word| word.core.to_lowercase()) else {
            continue;
        };
        let lower = words[index].core.to_lowercase();
        let cased = match lower.as_str() {
            "its" if its_predicate(&next) => apply_first_cap(&words[index].core, "it's"),
            "lets" if lets_verb(&next) => apply_first_cap(&words[index].core, "let's"),
            "ill" if lets_verb(&next) => "I'll".to_string(),
            _ => continue,
        };
        push_core_edit(&mut words[index], cased, edits);
    }
}

fn is_copula(next: &str) -> bool {
    matches!(
        next,
        "is" | "are" | "was" | "were" | "isn't" | "aren't"
    )
}

fn is_determiner(next: &str) -> bool {
    matches!(
        next,
        "a" | "an" | "the" | "this" | "that" | "these" | "those" | "my" | "your" | "his" | "her"
            | "our" | "their"
    )
}

fn fix_their_there(words: &mut [GrammarWord], edits: &mut Vec<(String, String)>) {
    for index in 0..words.len() {
        let Some(next) = words.get(index + 1).map(|word| word.core.to_lowercase()) else {
            continue;
        };
        let lower = words[index].core.to_lowercase();
        let replacement = if lower == "their" && matches!(next.as_str(), "going" | "gonna") {
            "they're"
        } else if lower == "their" && is_copula(&next) {
            "there"
        } else if lower == "there" && matches!(next.as_str(), "going" | "gonna" | "not") {
            "they're"
        } else if (lower == "they're" || lower == "there") && takes_their(&next) {
            "their"
        } else {
            continue;
        };
        let cased = apply_first_cap(&words[index].core, replacement);
        push_core_edit(&mut words[index], cased, edits);
    }
}

fn is_comparative_predicate(word: &str) -> bool {
    matches!(
        word,
        "smarter"
            | "better"
            | "faster"
            | "clearer"
            | "easier"
            | "harder"
            | "stronger"
            | "simpler"
            | "worse"
            | "nicer"
            | "safer"
    )
}

fn is_degree_word(word: &str) -> bool {
    matches!(word, "a" | "lot" | "much" | "far" | "bit" | "little" | "more")
}

fn is_predicate_follower(word: &str) -> bool {
    matches!(
        word,
        "with" | "than" | "when" | "if" | "as" | "to" | "for" | "and" | "or" | "but" | "about"
            | "at" | "in" | "on" | "of" | "now"
    )
}

/// "There should be a lot smarter" has no noun. "There should be a better way" does.
fn fix_existential_comparative(words: &mut [GrammarWord], edits: &mut Vec<(String, String)>) {
    let mut index = 0;
    while index + 2 < words.len() {
        let first = words[index].core.to_lowercase();
        let second = words[index + 1].core.to_lowercase();
        let third = words[index + 2].core.to_lowercase();
        if !matches!(first.as_str(), "there" | "their") || second != "should" || third != "be" {
            index += 1;
            continue;
        }
        let mut cursor = index + 3;
        while cursor < words.len() && is_degree_word(&words[cursor].core.to_lowercase()) {
            cursor += 1;
        }
        if cursor >= words.len() || !is_comparative_predicate(&words[cursor].core.to_lowercase()) {
            index += 1;
            continue;
        }
        if let Some(next) = words.get(cursor + 1).map(|word| word.core.to_lowercase()) {
            if !is_predicate_follower(&next) {
                index += 1;
                continue;
            }
        }
        let cased = apply_first_cap(&words[index].core, "it");
        push_core_edit(&mut words[index], cased, edits);
        index = cursor + 1;
    }
}

fn is_modal(next: &str) -> bool {
    matches!(
        next,
        "should" | "would" | "could" | "can" | "will" | "must" | "may" | "might" | "shall"
    )
}

fn takes_their(next: &str) -> bool {
    !next.is_empty()
        && !is_determiner(next)
        && !is_copula(next)
        && !is_modal(next)
        && !its_predicate(next)
        && !next.ends_with("ing")
}

fn singular_verb(verb: &str) -> Option<&'static str> {
    Some(match verb {
        "are" => "is",
        "aren't" => "isn't",
        "don't" => "doesn't",
        "have" => "has",
        "were" => "was",
        "weren't" => "wasn't",
        _ => return None,
    })
}

fn plural_verb(verb: &str) -> Option<&'static str> {
    Some(match verb {
        "is" => "are",
        "isn't" => "aren't",
        "doesn't" => "don't",
        "has" => "have",
        "was" => "were",
        "wasn't" => "weren't",
        _ => return None,
    })
}

fn is_complement_or_clause(word: &str) -> bool {
    matches!(
        word,
        "and" | "but"
            | "or"
            | "so"
            | "because"
            | "if"
            | "when"
            | "while"
            | "although"
            | "though"
            | "know"
            | "knows"
            | "think"
            | "thinks"
            | "said"
            | "say"
            | "says"
            | "mean"
            | "means"
            | "guess"
            | "guesses"
            | "hope"
            | "hopes"
            | "believe"
            | "believes"
            | "sure"
            | "remember"
            | "remembers"
            | "see"
            | "sees"
            | "saw"
            | "heard"
            | "feel"
            | "feels"
            | "felt"
            | "wish"
            | "wishes"
            | "want"
            | "wants"
            | "need"
            | "needs"
            | "seem"
            | "seems"
            | "let"
            | "lets"
    )
}

fn is_noun_determiner(word: &str) -> bool {
    matches!(
        word,
        "the" | "a"
            | "an"
            | "this"
            | "that"
            | "these"
            | "those"
            | "my"
            | "your"
            | "his"
            | "her"
            | "our"
            | "their"
            | "its"
            | "some"
            | "any"
            | "every"
            | "each"
            | "both"
            | "few"
            | "many"
            | "several"
    )
}

fn looks_like_simple_noun(word: &str) -> bool {
    !word.is_empty()
        && word.chars().all(|c| c.is_alphabetic() || c == '\'')
        && !is_noun_determiner(word)
        && !is_complement_or_clause(word)
        && !matches!(
            word,
            "is" | "are"
                | "was"
                | "were"
                | "be"
                | "been"
                | "being"
                | "am"
                | "not"
                | "do"
                | "does"
                | "did"
                | "have"
                | "has"
                | "had"
                | "i"
                | "he"
                | "she"
                | "it"
                | "we"
                | "they"
                | "you"
                | "a"
                | "an"
        )
}

fn is_plural_antecedent(word: &str) -> bool {
    if is_complement_or_clause(word) {
        return false;
    }
    if matches!(
        word,
        "people" | "children" | "men" | "women" | "mice" | "teeth" | "feet" | "geese" | "oxen"
    ) {
        return true;
    }
    if matches!(
        word,
        "this" | "is" | "was" | "his" | "as" | "us" | "has" | "does" | "news" | "series"
            | "species" | "plus" | "bus" | "gas" | "says" | "means"
    ) {
        return false;
    }
    word.ends_with('s') && !word.ends_with("ss")
}

/// `were` after `if`, `wish`, or `as` is subjunctive. A determiner may sit between.
fn agreement_blocked(words: &[GrammarWord], index: usize, verb: &str) -> bool {
    if !matches!(verb, "were" | "weren't") {
        return false;
    }
    let mut look = index;
    if look > 0 {
        let before = words[look - 1].core.to_lowercase();
        if is_noun_determiner(&before) && look >= 2 {
            look -= 1;
        }
    }
    if look == 0 {
        return false;
    }
    matches!(
        words[look - 1].core.to_lowercase().as_str(),
        "if" | "wish" | "as"
    )
}

fn fix_agreement(words: &mut Vec<GrammarWord>, edits: &mut Vec<(String, String)>) {
    let mut index = 0;
    while index + 1 < words.len() {
        let subject = words[index].core.to_lowercase();
        let verb = words[index + 1].core.to_lowercase();
        let prev = if index == 0 {
            None
        } else {
            Some(words[index - 1].core.to_lowercase())
        };
        if subject.is_empty() || verb.is_empty() {
            index += 1;
            continue;
        }
        if agreement_blocked(words, index, &verb) {
            index += 1;
            continue;
        }
        if subject == "i" {
            match verb.as_str() {
                "is" | "are" => {
                    let cased = apply_first_cap(&words[index + 1].core, "am");
                    push_core_edit(&mut words[index + 1], cased, edits);
                }
                "isn't" | "aren't" => expand_im_not(words, index + 1, edits),
                "doesn't" => {
                    let cased = apply_first_cap(&words[index + 1].core, "don't");
                    push_core_edit(&mut words[index + 1], cased, edits);
                }
                "were" => {
                    let cased = apply_first_cap(&words[index + 1].core, "was");
                    push_core_edit(&mut words[index + 1], cased, edits);
                }
                _ => {}
            }
            index += 1;
            continue;
        }
        let plural = if subject == "that" {
            prev.as_deref().is_some_and(is_plural_antecedent)
        } else if matches!(subject.as_str(), "we" | "they" | "these" | "those" | "you") {
            true
        } else {
            is_plural_antecedent(&subject)
        };
        let singular = if matches!(subject.as_str(), "he" | "she" | "it" | "this" | "that") {
            true
        } else {
            !plural
                && prev.as_deref().is_some_and(is_noun_determiner)
                && looks_like_simple_noun(&subject)
        };
        let mapped = if plural {
            plural_verb(&verb)
        } else if singular {
            singular_verb(&verb)
        } else {
            None
        };
        if let Some(replacement) = mapped {
            let cased = apply_first_cap(&words[index + 1].core, replacement);
            push_core_edit(&mut words[index + 1], cased, edits);
        }
        index += 1;
    }
}

fn expand_im_not(words: &mut Vec<GrammarWord>, index: usize, edits: &mut Vec<(String, String)>) {
    let from = words[index].core.to_lowercase();
    edits.push((from, "I'm not".to_string()));
    let suffix = std::mem::take(&mut words[index].suffix);
    let trail = std::mem::take(&mut words[index].trail);
    words[index].core = "I'm".to_string();
    words[index].trail = " ".to_string();
    words.insert(
        index + 1,
        GrammarWord {
            prefix: String::new(),
            core: "not".to_string(),
            suffix,
            trail,
        },
    );
}

fn fix_articles(words: &mut [GrammarWord], edits: &mut Vec<(String, String)>) {
    for index in 0..words.len() {
        let lower = words[index].core.to_lowercase();
        if lower != "a" && lower != "an" {
            continue;
        }
        let Some(next_raw) = words.get(index + 1).map(|word| {
            format!("{}{}{}", word.prefix, word.core, word.suffix)
        }) else {
            continue;
        };
        if next_raw.is_empty() || starts_with_digit(&next_raw) || words[index + 1].core.is_empty()
        {
            continue;
        }
        let next = words[index + 1].core.to_lowercase();
        let article = article_for(&next);
        let cased = apply_first_cap(&words[index].core, article);
        push_core_edit(&mut words[index], cased, edits);
    }
}

fn starts_with_digit(raw: &str) -> bool {
    raw.chars()
        .find(|c| c.is_alphanumeric())
        .is_some_and(|c| c.is_ascii_digit())
}

fn article_for(next: &str) -> &'static str {
    if matches!(next, "hour" | "honest" | "honor" | "honour" | "heir") {
        return "an";
    }
    if matches!(next, "one" | "once")
        || next.starts_with("uni")
        || next.starts_with("use")
        || next.starts_with("euro")
    {
        return "a";
    }
    match next.chars().next() {
        Some(c) if matches!(c, 'a' | 'e' | 'i' | 'o' | 'u') => "an",
        _ => "a",
    }
}

/// Deterministic punctuation and capitalization, then the judge's grammar
/// messages. The first problem wins. Nothing here is stored as a pair.
pub(crate) fn sent_line_finding(sent: &str, judge_grammar: &[String]) -> Option<String> {
    if let Some(reason) = punctuation_reason(sent) {
        return Some(reason.to_string());
    }
    if let Some(reason) = capitalization_reason(sent) {
        return Some(reason.to_string());
    }
    judge_grammar
        .iter()
        .find(|message| !message.trim().is_empty())
        .cloned()
}

enum CorrectionKind {
    Spelling,
    Grammar,
    Capitalization,
}

fn correction_kind(kind: &str) -> Option<CorrectionKind> {
    if kind.eq_ignore_ascii_case("spelling") {
        Some(CorrectionKind::Spelling)
    } else if kind.eq_ignore_ascii_case("grammar") {
        Some(CorrectionKind::Grammar)
    } else if kind.eq_ignore_ascii_case("capitalization") {
        Some(CorrectionKind::Capitalization)
    } else {
        None
    }
}

fn glossary_names_path() -> PathBuf {
    if let Ok(path) = std::env::var("WHISPER_OVERLAY_GLOSSARY") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return path;
        }
    }
    let config = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
        });
    config.join("whisper-overlay").join("glossary.txt")
}

fn preferred_is_glossary_name(preferred: &str) -> bool {
    let Some(core) = letter_core(preferred) else {
        return false;
    };
    let Ok(text) = fs::read_to_string(glossary_names_path()) else {
        return false;
    };
    text.lines().any(|line| {
        let line = line.trim();
        !line.is_empty()
            && !line.starts_with('#')
            && line.split_whitespace().count() == 1
            && line.len() >= 4
            && line.chars().all(|c| c.is_ascii_alphabetic())
            && line.eq_ignore_ascii_case(core)
    })
}

fn judge_pair(original: &str, preferred: &str, kind: &str, now_ms: u64) -> PairFate {
    let Some(kind) = correction_kind(kind) else {
        return PairFate::Drop;
    };
    let original = original.trim();
    let preferred = preferred.trim();
    if preferred.is_empty() {
        return PairFate::Quarantine("Correction cannot be empty");
    }
    // No letter core: not a correction and not a quarantine row.
    if !original.chars().any(|c| c.is_alphabetic()) {
        return PairFate::Drop;
    }
    if let Some(reason) = punctuation_reason(preferred) {
        return PairFate::Quarantine(reason);
    }
    if !matches!(kind, CorrectionKind::Spelling) {
        if let Some(reason) = capitalization_reason(preferred) {
            return PairFate::Quarantine(reason);
        }
        return PairFate::Accept;
    }
    let left = normalize_token(original);
    let right = normalize_token(preferred);
    if left == right || letter_cores_equal(original, preferred) {
        return PairFate::Drop;
    }
    if left.chars().count() < MIN_TOKEN_LEN || right.chars().count() < MIN_TOKEN_LEN {
        return PairFate::Quarantine("short-token-spelling-pair");
    }
    if preferred_is_glossary_name(preferred) {
        return PairFate::Accept;
    }
    let score = similarity(&left, &right);
    let (chain, burst) = note_spelling_attempt(now_ms, &left, &right);
    if score < MIN_SIMILARITY {
        return PairFate::Quarantine("low-similarity-token-shift");
    }
    if chain && score < CHAIN_SIMILARITY {
        return PairFate::Quarantine("sequential-token-shift");
    }
    if burst && score < CHAIN_SIMILARITY {
        return PairFate::Quarantine("burst-learning-window");
    }
    PairFate::Accept
}

fn capitalization_reason(preferred: &str) -> Option<&'static str> {
    let standalone_i = |token: &str| {
        let core = letter_core(token).unwrap_or(token);
        core.eq_ignore_ascii_case("i") && core != "I"
    };
    if preferred.split_whitespace().any(standalone_i) {
        Some("\"I\" must always be capitalized")
    } else {
        None
    }
}

fn punctuation_reason(preferred: &str) -> Option<&'static str> {
    if has_modal_of(preferred) {
        return Some("Use \"have\" not \"of\" after modal verbs");
    }
    if missing_space_after_comma(preferred) {
        return Some("Missing space after comma");
    }
    if period_glued_to_capital(preferred) {
        return Some("Missing space after period before new sentence");
    }
    if has_excessive_spaces(preferred) {
        return Some("Correction contains excessive spaces");
    }
    None
}

fn has_modal_of(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    words.windows(2).any(|pair| {
        matches!(pair[0], "should" | "could" | "would" | "might" | "must") && pair[1] == "of"
    })
}

fn missing_space_after_comma(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars
        .windows(2)
        .any(|pair| pair[0] == ',' && !pair[1].is_whitespace() && !pair[1].is_ascii_digit())
}

fn period_glued_to_capital(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars
        .windows(2)
        .any(|pair| pair[0] == '.' && pair[1].is_uppercase())
}

fn has_excessive_spaces(text: &str) -> bool {
    let mut run = 0usize;
    for c in text.chars() {
        if c.is_whitespace() {
            run += 1;
            if run >= 3 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

fn add_custom_words(decision: &mut LessonDecision, known: &mut BTreeSet<String>, preferred: &str) {
    for token in preferred.split_whitespace() {
        let Some(core) = letter_core(token) else {
            continue;
        };
        let lower = core.to_lowercase();
        if known.contains(&lower) {
            continue;
        }
        known.insert(lower.clone());
        decision.custom_words.push(lower);
    }
}

fn letters_only(token: &str) -> bool {
    let token = token.trim();
    !token.is_empty() && token.chars().all(|c| c.is_alphabetic())
}

fn loaded_words(file: &LearningFile) -> BTreeSet<String> {
    let mut known = BTreeSet::new();
    for word in &file.custom_words {
        insert_known(&mut known, word);
    }
    for pattern in global_patterns(file) {
        insert_known(&mut known, &pattern.surface);
    }
    known
}

fn insert_known(known: &mut BTreeSet<String>, text: &str) {
    let lower = text.trim().to_lowercase();
    if !lower.is_empty() {
        known.insert(lower);
    }
    for token in text.split_whitespace() {
        if let Some(core) = letter_core(token) {
            known.insert(core.to_lowercase());
        }
    }
}

pub(crate) fn correction_type_name(kind: &str) -> &'static str {
    if kind.trim().eq_ignore_ascii_case("grammar") {
        "grammar"
    } else if kind.trim().eq_ignore_ascii_case("capitalization") {
        "capitalization"
    } else {
        "spelling"
    }
}

fn push_pattern(decision: &mut LessonDecision, key: String, surface: String, kind: &str) {
    if key.is_empty() || surface.is_empty() {
        return;
    }
    let kind = correction_type_name(kind).to_string();
    if decision.patterns.iter().any(|pattern| {
        pattern.key.eq_ignore_ascii_case(&key) && pattern.surface == surface && pattern.kind == kind
    }) {
        return;
    }
    decision.patterns.push(Pattern { key, surface, kind });
}

fn pattern_key(token: &str) -> String {
    match alphanumeric_core(token) {
        Some((_, core, _)) => core.to_lowercase(),
        None => token.to_lowercase(),
    }
}

/// Preferred casing of the alphanumeric core. Surrounding punctuation stays off
/// the surface so the next replace does not copy it (`Grok,` must not become `Grok,,`).
fn pattern_surface(token: &str) -> String {
    match alphanumeric_core(token) {
        Some((_, core, _)) => core.to_string(),
        None => token.to_string(),
    }
}

fn letter_core(token: &str) -> Option<&str> {
    let (_, core, _) = alphanumeric_core(token)?;
    if letters_only(core) {
        Some(core)
    } else {
        None
    }
}

/// One letter core is a strict prefix of the other (case-insensitive). Same
/// length or non-letters are not a match.
pub(crate) fn letter_cores_strict_prefix_extension(left: &str, right: &str) -> bool {
    let (Some(left), Some(right)) = (
        letter_core(left).map(|core| core.to_ascii_lowercase()),
        letter_core(right).map(|core| core.to_ascii_lowercase()),
    ) else {
        return false;
    };
    if left.len() == right.len() {
        return false;
    }
    if left.len() < right.len() {
        right.starts_with(&left)
    } else {
        left.starts_with(&right)
    }
}

/// Folds EOS/EOUS-style endings so Bonsai dropping internal letters lines up.
fn letter_core_acoustic_fold(core: &str) -> Option<String> {
    let lower = letter_core(core)?.to_ascii_lowercase();
    if lower.len() >= 4 && lower.ends_with("ous") {
        let mut folded = lower[..lower.len() - 3].to_string();
        folded.push_str("os");
        Some(folded)
    } else {
        Some(lower)
    }
}

/// True when the heard and preferred forms differ only by prefix extension or
/// an EOS/EOUS-style folded spelling, not a full rewrite like grock→grok.
pub(crate) fn letter_cores_hearing_guard(left: &str, right: &str) -> bool {
    if letter_cores_strict_prefix_extension(left, right) {
        return true;
    }
    let (Some(fold_left), Some(fold_right)) =
        (letter_core_acoustic_fold(left), letter_core_acoustic_fold(right))
    else {
        return false;
    };
    fold_left == fold_right
        && !letter_core(left)
            .zip(letter_core(right))
            .is_some_and(|(l, r)| l.eq_ignore_ascii_case(r))
}

fn note_spelling_attempt(now_ms: u64, original: &str, preferred: &str) -> (bool, bool) {
    // `now_ms == 0` is the test clock. Those attempts never enter the shared
    // window, so they cannot chain or burst into a later call.
    if now_ms == 0 {
        return (false, false);
    }
    let mut recent = RECENT_SPELLING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let earliest = now_ms.saturating_sub(BURST_WINDOW_MS);
    recent.retain(|attempt| attempt.at_ms != 0 && attempt.at_ms >= earliest);
    let chain = recent
        .iter()
        .any(|attempt| attempt.original == preferred || attempt.preferred == original);
    let burst = recent.len() + 1 >= BURST_MAX_EVENTS;
    recent.push(SpellingAttempt {
        at_ms: now_ms,
        original: original.to_string(),
        preferred: preferred.to_string(),
    });
    (chain, burst)
}

fn normalize_token(token: &str) -> String {
    token
        .trim()
        .to_lowercase()
        .replace('’', "'")
        .replace('`', "'")
}

fn similarity(left: &str, right: &str) -> f64 {
    if left == right {
        return 1.0;
    }
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let max_len = left.len().max(right.len());
    if max_len == 0 {
        return 1.0;
    }
    1.0 - (levenshtein(&left, &right) as f64 / max_len as f64)
}

fn levenshtein(left: &[char], right: &[char]) -> usize {
    let mut costs: Vec<usize> = (0..=right.len()).collect();
    for (i, &ca) in left.iter().enumerate() {
        let mut last = i + 1;
        let mut prev_diag = i;
        for (j, &cb) in right.iter().enumerate() {
            let old = costs[j + 1];
            let cost = if ca == cb { 0 } else { 1 };
            costs[j + 1] = (costs[j + 1] + 1).min(last + 1).min(prev_diag + cost);
            prev_diag = old;
            last = costs[j + 1];
        }
    }
    costs[right.len()]
}

pub(crate) fn align_tokens<'a>(typed: &[&'a str], sent: &[&'a str]) -> Vec<AlignOp<'a>> {
    let typed_norm: Vec<String> = typed.iter().copied().map(normalize_token).collect();
    let sent_norm: Vec<String> = sent.iter().copied().map(normalize_token).collect();
    let n = typed.len();
    let m = sent.len();
    let mut cost = vec![vec![0.0f64; m + 1]; n + 1];
    let mut step = vec![vec![Step::Sub; m + 1]; n + 1];
    for i in 1..=n {
        cost[i][0] = i as f64;
        step[i][0] = Step::Del;
    }
    for j in 1..=m {
        cost[0][j] = j as f64;
        step[0][j] = Step::Ins;
    }
    for i in 1..=n {
        for j in 1..=m {
            let same = typed_norm[i - 1] == sent_norm[j - 1];
            let score = if same {
                1.0
            } else {
                similarity(&typed_norm[i - 1], &sent_norm[j - 1])
            };
            let sub = cost[i - 1][j - 1] + if same { 0.0 } else { 1.0 - score };
            let del = cost[i - 1][j] + 1.0;
            let ins = cost[i][j - 1] + 1.0;
            let (best, chosen) = choose_step(sub, del, ins, same || score >= MIN_SIMILARITY);
            cost[i][j] = best;
            step[i][j] = chosen;
        }
    }

    let mut ops = Vec::new();
    let mut i = n;
    let mut j = m;
    while i > 0 || j > 0 {
        match step[i][j] {
            Step::Sub => {
                if typed_norm[i - 1] == sent_norm[j - 1] {
                    ops.push(AlignOp::Same);
                } else {
                    ops.push(AlignOp::Sub(typed[i - 1], sent[j - 1]));
                }
                i -= 1;
                j -= 1;
            }
            Step::Del => {
                ops.push(AlignOp::Del);
                i -= 1;
            }
            Step::Ins => {
                ops.push(AlignOp::Ins);
                j -= 1;
            }
        }
    }
    ops.reverse();
    ops
}

fn choose_step(sub: f64, del: f64, ins: f64, prefer_sub: bool) -> (f64, Step) {
    let sub_rank = if prefer_sub { 0 } else { 2 };
    let ins_rank = if prefer_sub { 2 } else { 0 };
    let mut best_cost = sub;
    let mut best = Step::Sub;
    let mut best_rank = sub_rank;
    for (cost, step, rank) in [(del, Step::Del, 1u8), (ins, Step::Ins, ins_rank)] {
        let cheaper = cost < best_cost - 1e-9;
        let tie = (cost - best_cost).abs() <= 1e-9;
        if cheaper || (tie && rank < best_rank) {
            best_cost = cost;
            best = step;
            best_rank = rank;
        }
    }
    (best_cost, best)
}

pub(crate) fn neighbor_core<'a>(
    cores: &[Option<&'a str>],
    index: usize,
    step: isize,
) -> Option<&'a str> {
    let mut cursor = index as isize;
    loop {
        cursor += step;
        if cursor < 0 || cursor >= cores.len() as isize {
            return None;
        }
        if let Some(core) = cores[cursor as usize] {
            return Some(core);
        }
    }
}

/// Global `grock` → `Grok` is quarantined. Contextual `grock` does not match
/// hey/there. Contextual `teh` (prev `in`, next `terminal`) wins over the
/// global pattern `tea`.
#[cfg(test)]
pub(crate) fn sample_file_quarantine_grock_global_and_contextual_grok() -> LearningFile {
    let mut patterns = BTreeMap::new();
    patterns.insert("grock".into(), "Grok".into());
    patterns.insert("teh".into(), "tea".into());
    LearningFile {
        corrections: vec![
            Correction {
                original: "grock".into(),
                preferred: "grok".into(),
                surface: Some("Grok".into()),
                kind: "spelling".into(),
                scope: "global".into(),
                surrounding_context: None,
                usage_count: 2,
                last_used: 2,
            },
            Correction {
                original: "grock".into(),
                preferred: "grok".into(),
                surface: Some("Grok".into()),
                kind: "spelling".into(),
                scope: "contextual".into(),
                surrounding_context: Some(Surrounding {
                    prev: Some("ask".into()),
                    next: Some("please".into()),
                }),
                usage_count: 1,
                last_used: 3,
            },
            Correction {
                original: "teh".into(),
                preferred: "the".into(),
                surface: Some("the".into()),
                kind: "spelling".into(),
                scope: "contextual".into(),
                surrounding_context: Some(Surrounding {
                    prev: Some("in".into()),
                    next: Some("terminal".into()),
                }),
                usage_count: 1,
                last_used: 4,
            },
        ],
        patterns,
        quarantine: vec![QuarantineEntry {
            key: "spelling|grock=>grok".into(),
            original: "grock".into(),
            preferred: "grok".into(),
            kind: "spelling".into(),
            reason: String::new(),
        }],
        custom_words: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letter_cores_eos_eous_use_hearing_guard() {
        assert!(letter_cores_hearing_guard("EOS", "eous"));
        assert!(letter_cores_hearing_guard("EOUS", "EOS"));
        assert!(!letter_cores_hearing_guard("grock", "Grok"));
    }

    #[test]
    fn prefix_surface_eos_to_eous_does_not_apply_on_eos() {
        let mut patterns = BTreeMap::new();
        patterns.insert("eos".into(), "eous".into());
        let file = LearningFile {
            patterns,
            ..LearningFile::default()
        };
        assert_eq!(
            apply_token_surfaces("Restart EOS now", &file),
            "Restart EOS now"
        );
    }

    #[test]
    fn non_prefix_spelling_surface_still_applies() {
        let file = sample_file_quarantine_grock_global_and_contextual_grok();
        assert_eq!(apply_token_surfaces("fix teh cup", &file), "fix tea cup");
    }

    #[test]
    fn replaces_grock_and_not_grocking() {
        let patterns = vec![Pattern {
            key: "grock".into(),
            surface: "Grok".into(),
            kind: "spelling".into(),
        }];
        assert_eq!(
            apply_patterns("Grock said grocking", &patterns),
            "Grok said grocking"
        );
        assert_eq!(glossary_suffix(&patterns), "Grok");
    }

    fn point_at_empty_learning_file() {
        use std::sync::Once;
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let path = std::env::temp_dir().join("whisper-overlay-empty-learning.json");
            std::fs::write(&path, "{}\n").expect("empty learning file");
            std::env::set_var("STRATACORRECT_LEARNING_FILE", &path);
        });
    }

    #[test]
    fn grock_to_grok_keeps_audio_and_surface() {
        point_at_empty_learning_file();
        let d = decide_lesson("Grock", "Grok", 0);
        assert_eq!(d.patterns[0].surface, "Grok");
        assert_eq!(d.patterns[0].kind, "spelling");
        assert_eq!(d.custom_words, vec!["grok".to_string()]);
        assert!(d.keep_audio);
    }

    #[test]
    fn rewrite_keeps_the_close_pair_and_drops_audio() {
        point_at_empty_learning_file();
        let d = decide_lesson("Grock ship it", "Grok please write the release notes", 0);
        assert_eq!(d.patterns[0].surface, "Grok");
        assert!(!d.keep_audio);
    }

    #[test]
    fn garbage_judge_does_not_erase_the_aligner() {
        point_at_empty_learning_file();
        let mut d = decide_lesson("Grock", "Grok", 0);
        apply_judge(&mut d, parse_judge("not json"), false);
        assert_eq!(d.patterns[0].surface, "Grok");
        assert!(parse_judge("not json").grammar.is_empty());
    }

    #[test]
    fn small_edit_ignores_judge_pairs_and_keeps_grammar() {
        point_at_empty_learning_file();
        let mut d = decide_lesson("Grock", "Grok", 0);
        let reply = parse_judge(
            r#"{"pairs":[{"original":"hello","preferred":"should of","type":"spelling"}],"grammar":[{"message":"they was"}]}"#,
        );
        apply_judge(&mut d, reply, false);
        assert_eq!(d.patterns.len(), 1);
        assert_eq!(d.patterns[0].surface, "Grok");
        assert_eq!(d.grammar, vec!["they was".to_string()]);
    }

    #[test]
    fn punctuated_swap_keeps_the_letter_surface() {
        point_at_empty_learning_file();
        let d = decide_lesson("Grock,", "Grok,", 0);
        assert_eq!(d.patterns[0].key, "grock");
        assert_eq!(d.patterns[0].surface, "Grok");
        assert_eq!(d.custom_words, vec!["grok".to_string()]);
        assert_eq!(apply_patterns("grock, grock", &d.patterns), "Grok, Grok");
    }

    #[test]
    fn unchanged_lesson_does_not_keep_audio() {
        point_at_empty_learning_file();
        let decision = decide_lesson("leave this line", "leave this line", 0);
        assert!(decision.patterns.is_empty());
        assert!(
            !decision.keep_audio,
            "an unchanged sent line teaches nothing and keeps no hearing audio"
        );
    }

    #[test]
    fn reverted_word_does_not_keep_audio() {
        point_at_empty_learning_file();
        let mut decision = decide_lesson("send", "sand", 0);
        assert!(decision.keep_audio);
        omit_reverted_pairs(&mut decision, "sand", "send", "sand");
        assert!(decision.patterns.is_empty());
        assert!(!decision.keep_audio);
    }

    #[test]
    fn stored_should_of_is_not_returned_and_stays_in_the_file() {
        let dir = std::env::temp_dir().join(format!(
            "whisper-should-of-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("learning-data.json");
        let body = r#"{"corrections":[{"original":"should","preferred":"should of","surface":"should of","type":"spelling","scope":"global","usageCount":2,"lastUsed":4},{"original":"hello","preferred":"hello.world","surface":"Hello.World","type":"spelling","scope":"global","usageCount":1,"lastUsed":3},{"original":"gap","preferred":"a   b","surface":"a   b","type":"spelling","scope":"global","usageCount":1,"lastUsed":2}],"patterns":{"should":"should of","hello":"Hello.World","gap":"a   b"},"quarantine":[],"customWords":[]}"#;
        std::fs::write(&path, body).unwrap();
        let file = load_learning_file(&path);
        assert!(
            surface_for_token("should", None, None, &file).is_none(),
            "modal of must not be typed"
        );
        assert!(surface_for_token("hello", None, None, &file).is_none());
        assert!(surface_for_token("gap", None, None, &file).is_none());
        let patterns = load_global_patterns(&path);
        let suffix = glossary_suffix(&patterns);
        assert!(!suffix.contains("should of"));
        assert!(!suffix.contains("Hello.World"));
        assert!(!suffix.contains("a   b"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_clock_does_not_poison_a_later_lesson() {
        point_at_empty_learning_file();
        for _ in 0..12 {
            let blocked = decide_lesson("ship", "please", 0);
            assert!(blocked.patterns.is_empty());
        }
        let d = decide_lesson("abcdef", "abxyef", 0);
        assert_eq!(d.patterns[0].surface, "abxyef");
        assert!(d.keep_audio);
    }

    #[test]
    fn judge_rejects_unknown_types_and_lowercase_i() {
        point_at_empty_learning_file();
        let mut d = decide_lesson("Grock", "Grok", 0);
        let reply = parse_judge(
            r#"{"pairs":[{"original":"hello","preferred":"world","type":"note"},{"original":"i","preferred":"i","type":"capitalization"},{"original":"mcdonald","preferred":"McDonald","type":"capitalization"}],"grammar":[]}"#,
        );
        apply_judge(&mut d, reply, true);
        assert!(d.patterns.iter().all(|pattern| pattern.key != "hello"));
        assert!(d.patterns.iter().all(|pattern| pattern.surface != "i"));
        assert!(d.patterns.iter().any(|pattern| {
            pattern.key == "mcdonald"
                && pattern.surface == "McDonald"
                && pattern.kind == "capitalization"
        }));
        assert!(d.quarantined.iter().any(|entry| {
            entry.reason == "\"I\" must always be capitalized"
                && entry.kind == "capitalization"
                && entry.key == "capitalization|i=>i"
        }));
    }

    /// `sand`, `send`, `was`, `were`, and `i` are known. `grock` is not.
    /// Cleared before the process continues.
    fn with_dictation_word_list(body: impl FnOnce()) {
        let _guard = lock_dictation_word_list();
        let path = std::env::temp_dir().join("whisper-overlay-dictation-word-list.txt");
        std::fs::write(&path, "sand\nsend\nwas\nwere\ni\n").expect("dictation word list");
        std::env::set_var("DICTATION_WORD_LIST", &path);
        body();
        std::env::remove_var("DICTATION_WORD_LIST");
    }

    #[test]
    fn word_list_reloads_when_the_path_changes() {
        let _guard = lock_dictation_word_list();
        let dir = std::env::temp_dir().join(format!(
            "whisper-word-list-reload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("sand.txt");
        let second = dir.join("pebble.txt");
        std::fs::write(&first, "sand\n").unwrap();
        std::fs::write(&second, "pebble\n").unwrap();
        std::env::set_var("DICTATION_WORD_LIST", &first);
        assert!(with_known_words(|words| both_known_words(
            "sand", "sand", words
        )));
        assert!(!with_known_words(|words| both_known_words(
            "pebble", "pebble", words
        )));
        std::env::set_var("DICTATION_WORD_LIST", &second);
        assert!(with_known_words(|words| both_known_words(
            "pebble", "pebble", words
        )));
        assert!(!with_known_words(|words| both_known_words(
            "sand", "sand", words
        )));
        std::env::remove_var("DICTATION_WORD_LIST");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sand_send_file() -> LearningFile {
        let mut patterns = BTreeMap::new();
        patterns.insert("sand".into(), "send".into());
        LearningFile {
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
            patterns,
            ..LearningFile::default()
        }
    }

    #[test]
    fn known_word_pair_does_not_replace_without_neighbors() {
        with_dictation_word_list(|| {
            let file = sand_send_file();
            assert_eq!(
                surface_for_token("sand", Some("on"), Some("the"), &file).as_deref(),
                None
            );
            assert_eq!(
                surface_for_token("sand", Some("the"), None, &file).as_deref(),
                Some("send")
            );
            assert_eq!(
                surface_for_token("sand", Some("the"), Some("on"), &file).as_deref(),
                None
            );
        });
    }

    #[test]
    fn unknown_word_stays_global() {
        with_dictation_word_list(|| {
            let mut patterns = BTreeMap::new();
            patterns.insert("grock".into(), "Grok".into());
            let file = LearningFile {
                patterns,
                ..LearningFile::default()
            };
            assert_eq!(
                surface_for_token("Grock", None, None, &file).as_deref(),
                Some("Grok")
            );
        });
    }

    #[test]
    fn grammar_pattern_of_known_words_still_applies() {
        with_dictation_word_list(|| {
            let mut patterns = BTreeMap::new();
            patterns.insert("was".into(), "were".into());
            patterns.insert("sand".into(), "send".into());
            let file = LearningFile {
                corrections: vec![Correction {
                    original: "was".into(),
                    preferred: "were".into(),
                    surface: Some("were".into()),
                    kind: "grammar".into(),
                    scope: "global".into(),
                    usage_count: 2,
                    last_used: 2,
                    ..Correction::default()
                }],
                patterns,
                ..LearningFile::default()
            };
            assert_eq!(
                surface_for_token("was", None, None, &file).as_deref(),
                Some("were")
            );
            assert_eq!(
                surface_for_token("sand", None, None, &file).as_deref(),
                None
            );
        });
    }

    #[test]
    fn clear_grammar_thats_is_contraction() {
        let (text, _) = apply_clear_grammar("thats the problem");
        assert_eq!(text, "that's the problem");
        let (kept, note) = apply_clear_grammar("that is the problem");
        assert_eq!(kept, "that is the problem");
        assert!(note.is_none());
        let (capped, _) = apply_clear_grammar("Thats,");
        assert_eq!(capped, "That's,");
    }

    #[test]
    fn clear_grammar_subject_not_complement() {
        let (text, _) = apply_clear_grammar("that arent the problems");
        assert_eq!(text, "that isn't the problems");
        let (text, _) = apply_clear_grammar("those isn't the problem");
        assert_eq!(text, "those aren't the problem");
        let (text, _) = apply_clear_grammar("those aren't the problems");
        assert_eq!(text, "those aren't the problems");
        let (text, _) = apply_clear_grammar("that isn't the problem");
        assert_eq!(text, "that isn't the problem");
    }

    #[test]
    fn clear_grammar_relative_nearest_noun() {
        let (text, _) = apply_clear_grammar("the files that isn't uploading");
        assert_eq!(text, "the files that aren't uploading");
        let (text, _) = apply_clear_grammar("the file that aren't uploading");
        assert_eq!(text, "the file that isn't uploading");
        let (text, _) = apply_clear_grammar("if it were true");
        assert_eq!(text, "if it were true");
        let (text, _) = apply_clear_grammar("he knows that isn't ready");
        assert_eq!(text, "he knows that isn't ready");
        let (text, _) = apply_clear_grammar("the files is broken");
        assert_eq!(text, "the files are broken");
        let (text, _) = apply_clear_grammar("the file are broken");
        assert_eq!(text, "the file is broken");
        let (text, _) = apply_clear_grammar("if the file were ready");
        assert_eq!(text, "if the file were ready");
    }

    #[test]
    fn clear_grammar_its_their_anan() {
        let (text, _) = apply_clear_grammar("its the bug");
        assert_eq!(text, "it's the bug");
        let (text, _) = apply_clear_grammar("its name");
        assert_eq!(text, "its name");
        let (text, _) = apply_clear_grammar("their is a bug");
        assert_eq!(text, "there is a bug");
        let (text, _) = apply_clear_grammar("there going home");
        assert_eq!(text, "they're going home");
        let (text, _) = apply_clear_grammar("a apple");
        assert_eq!(text, "an apple");
        let (text, _) = apply_clear_grammar("an bug");
        assert_eq!(text, "a bug");
    }

    #[test]
    fn clear_grammar_short_line_and_hedge() {
        let (text, _) = apply_clear_grammar("thats");
        assert_eq!(text, "that's");
        let (text, _) = apply_clear_grammar("maybe thats fine");
        assert_eq!(text, "maybe that's fine");
    }

    #[test]
    fn clear_grammar_there_should_be_comparative() {
        let (text, _) = apply_clear_grammar(
            "There should be a lot smarter with learning as it goes on.",
        );
        assert_eq!(
            text,
            "It should be a lot smarter with learning as it goes on."
        );
        let (text, _) = apply_clear_grammar("Their should be a lot smarter with practice.");
        assert_eq!(text, "It should be a lot smarter with practice.");
        let (text, _) = apply_clear_grammar("There should be a better way.");
        assert_eq!(text, "There should be a better way.");
    }

    #[test]
    fn glossary_name_correction_is_kept_when_letters_differ() {
        let dir = std::env::temp_dir().join(format!(
            "whisper-glossary-name-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let glossary = dir.join("glossary.txt");
        std::fs::write(&glossary, "Grok\nEOUS\n").unwrap();
        std::env::set_var("WHISPER_OVERLAY_GLOSSARY", &glossary);
        let decision = decide_lesson("say xxxx please", "say Grok please", 1);
        assert!(decision.patterns.iter().any(|pattern| {
            pattern.key.eq_ignore_ascii_case("xxxx") && pattern.surface == "Grok"
        }));
        std::env::remove_var("WHISPER_OVERLAY_GLOSSARY");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_grammar_note_names_the_edit() {
        let (_, note) = apply_clear_grammar("thats the problem");
        let note = note.expect("edit note");
        assert!(note.contains("thats → that's"));
        let (_, note) = apply_clear_grammar("that's the problem");
        assert!(note.is_none());
    }
}
