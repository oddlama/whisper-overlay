use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub struct Pattern {
    pub key: String,
    pub surface: String,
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
        }];
        assert_eq!(
            apply_patterns("Grock said grocking", &patterns),
            "Grok said grocking"
        );
        assert_eq!(glossary_suffix(&patterns), "Grok");
    }
}
