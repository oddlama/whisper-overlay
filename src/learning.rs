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
