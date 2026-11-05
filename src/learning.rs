use std::collections::{BTreeMap, BTreeSet};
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
pub fn glossary_suffix(patterns: &[Pattern]) -> String {
    let mut surfaces: Vec<&str> = Vec::new();
    for pattern in patterns {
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

    let mut tokens: Vec<(usize, usize)> = Vec::new();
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
        tokens.push((offset, offset + token_len));
        rest = &rest[token_len..];
        offset += token_len;
    }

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
                out.push_str(prefix);
                out.push_str(&surface);
                out.push_str(suffix);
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

/// Leading punctuation, one alphanumeric run, then trailing punctuation.
/// Internal punctuation means this token has no single core.
fn alphanumeric_core(token: &str) -> Option<(&str, &str, &str)> {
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
        if key.is_empty() || !has_text(surface) {
            continue;
        }
        if file
            .quarantine
            .iter()
            .any(|entry| entry_matches_pair(entry, key, surface))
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
    let mut best: Option<(u64, u64, &Correction)> = None;
    for correction in &file.corrections {
        if !is_global_spelling(correction) || !correction.original.eq_ignore_ascii_case(token) {
            continue;
        }
        if correction_quarantined(file, correction) {
            continue;
        }
        let rank = (correction.usage_count, correction.last_used);
        if best
            .as_ref()
            .map(|(usage, last, _)| rank > (*usage, *last))
            .unwrap_or(true)
        {
            best = Some((rank.0, rank.1, correction));
        }
    }
    if let Some((_, _, correction)) = best {
        if let Some(surface) = correction.surface.as_deref() {
            if has_text(surface) {
                return Some(surface.to_string());
            }
        }
        if let Some(surface) = unquarantined_pattern(token, file) {
            return Some(surface);
        }
        if has_text(&correction.preferred) {
            return Some(correction.preferred.clone());
        }
    }
    unquarantined_pattern(token, file)
}

fn unquarantined_pattern(token: &str, file: &LearningFile) -> Option<String> {
    for (key, surface) in &file.patterns {
        if key.eq_ignore_ascii_case(token)
            && has_text(surface)
            && !file
                .quarantine
                .iter()
                .any(|entry| entry_matches_pair(entry, key, surface))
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
            return Some(surface.to_string());
        }
    }
    if has_text(&correction.preferred) {
        Some(correction.preferred.clone())
    } else {
        None
    }
}

fn has_text(value: &str) -> bool {
    value.chars().any(|c| !c.is_whitespace())
}

fn correction_quarantined(file: &LearningFile, correction: &Correction) -> bool {
    if file
        .quarantine
        .iter()
        .any(|entry| entry_matches_pair(entry, &correction.original, &correction.preferred))
    {
        return true;
    }
    correction.surface.as_deref().is_some_and(|surface| {
        file.quarantine
            .iter()
            .any(|entry| entry_matches_pair(entry, &correction.original, surface))
    })
}

fn entry_matches_pair(entry: &QuarantineEntry, original: &str, preferred: &str) -> bool {
    if !entry.kind.is_empty() && !entry.kind.eq_ignore_ascii_case("spelling") {
        return false;
    }
    if !entry.original.is_empty() || !entry.preferred.is_empty() {
        return entry.original.eq_ignore_ascii_case(original)
            && entry.preferred.eq_ignore_ascii_case(preferred);
    }
    let Some((kind, rest)) = entry.key.split_once('|') else {
        return false;
    };
    let Some((key_original, key_preferred)) = rest.split_once("=>") else {
        return false;
    };
    (kind.is_empty() || kind.eq_ignore_ascii_case("spelling"))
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
    let Some(expected) = expected.map(str::trim).filter(|side| !side.is_empty()) else {
        return true;
    };
    actual
        .map(str::trim)
        .is_some_and(|side| side.eq_ignore_ascii_case(expected))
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
    pub(crate) quarantined: Vec<String>,
    pub(crate) grammar: Vec<String>,
    pub(crate) keep_audio: bool,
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

enum AlignOp<'a> {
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

/// Token alignment plus the spelling guard. `keep_audio` stays set only when
/// every change is an accepted spelling pair.
pub(crate) fn decide_lesson(typed: &str, sent: &str, now_ms: u64) -> LessonDecision {
    let file = load_learning_file(&learning_file_path());
    let mut known = loaded_words(&file);
    let mut decision = LessonDecision {
        patterns: Vec::new(),
        custom_words: Vec::new(),
        quarantined: Vec::new(),
        grammar: Vec::new(),
        keep_audio: true,
        now_ms,
    };
    let typed_tokens: Vec<&str> = typed.split_whitespace().collect();
    let sent_tokens: Vec<&str> = sent.split_whitespace().collect();
    for op in align_tokens(&typed_tokens, &sent_tokens) {
        match op {
            AlignOp::Same => {}
            AlignOp::Del | AlignOp::Ins => decision.keep_audio = false,
            AlignOp::Sub(original, preferred) => {
                if !take_pair(
                    &mut decision,
                    &mut known,
                    original,
                    preferred,
                    "spelling",
                    now_ms,
                ) {
                    decision.keep_audio = false;
                }
            }
        }
    }
    decision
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
) -> bool {
    match judge_pair(original, preferred, kind, now_ms) {
        PairFate::Accept => {
            let preferred = preferred.trim();
            push_pattern(
                decision,
                pattern_key(original.trim()),
                pattern_surface(preferred),
                kind,
            );
            add_custom_words(decision, known, preferred);
            true
        }
        PairFate::Drop => true,
        PairFate::Quarantine(reason) => {
            decision.quarantined.push(reason.to_string());
            false
        }
    }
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

fn judge_pair(original: &str, preferred: &str, kind: &str, now_ms: u64) -> PairFate {
    let Some(kind) = correction_kind(kind) else {
        return PairFate::Drop;
    };
    let original = original.trim();
    let preferred = preferred.trim();
    if preferred.is_empty() {
        return PairFate::Quarantine("Correction cannot be empty");
    }
    if normalize_token(original).is_empty() {
        return PairFate::Quarantine("empty-normalized-token");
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
    if left == right {
        return PairFate::Drop;
    }
    if left.chars().count() < MIN_TOKEN_LEN || right.chars().count() < MIN_TOKEN_LEN {
        return PairFate::Quarantine("short-token-spelling-pair");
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

fn align_tokens<'a>(typed: &[&'a str], sent: &[&'a str]) -> Vec<AlignOp<'a>> {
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

fn neighbor_core<'a>(cores: &[Option<&'a str>], index: usize, step: isize) -> Option<&'a str> {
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
        }],
        custom_words: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(d
            .quarantined
            .iter()
            .any(|reason| reason == "\"I\" must always be capitalized"));
    }
}
