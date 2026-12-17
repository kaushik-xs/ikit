//! `.env` files: reading them into name/value pairs and writing pairs back out.
//!
//! The format is the common one (Docker Compose, dotenv): `NAME=value` per line, blank lines
//! and `#` comments skipped, an optional `export ` before the name. A value is taken as it
//! is, without its surrounding blanks, unless quoted: `'…'` is literal, `"…"` understands
//! `\n`, `\t`, `\"` and `\\` and may span lines. An unquoted value ends at ` #` (a comment).

use std::fmt;

/// A line of a `.env` that couldn't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotenvError {
    /// 1-based.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for DotenvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for DotenvError {}

/// An env var name ikit accepts: letters, digits and `_`, not starting with a digit.
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The pairs of a `.env`, in file order. A name given twice keeps its last value, in the
/// place of its first.
pub fn parse(text: &str) -> Result<Vec<(String, String)>, DotenvError> {
    let mut out: Vec<(String, String)> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let at = i + 1;
        let line = lines[i].trim_start_matches('\u{feff}').trim();
        i += 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(line);
        let err = |message: String| DotenvError { line: at, message };
        let Some((name, rest)) = line.split_once('=') else {
            return Err(err(format!("`{line}` isn't NAME=value")));
        };
        let name = name.trim();
        if !name_ok(name) {
            return Err(err(format!(
                "`{name}` isn't an env var name (letters, digits and _)"
            )));
        }
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => {
                // The value runs to the closing quote, on this line or a later one.
                let mut body = rest[1..].to_string();
                let closed = loop {
                    if let Some(end) = closing(&body, q) {
                        let after = body[end + 1..].trim();
                        if !after.is_empty() && !after.starts_with('#') {
                            return Err(err(format!("text after the closing {q}: `{after}`")));
                        }
                        body.truncate(end);
                        break true;
                    }
                    match lines.get(i) {
                        Some(next) => {
                            body.push('\n');
                            body.push_str(next);
                            i += 1;
                        }
                        None => break false,
                    }
                };
                if !closed {
                    return Err(err(format!("{name}'s value has no closing {q}")));
                }
                if q == '"' { unescape(&body) } else { body }
            }
            _ => match rest.find(" #") {
                Some(c) => rest[..c].trim_end().to_string(),
                None => rest.trim_end().to_string(),
            },
        };
        match out.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = value,
            None => out.push((name.to_string(), value)),
        }
    }
    Ok(out)
}

/// Where the quote `q` that closes `body` is: the first one not escaped by `\` (in `"…"`).
fn closing(body: &str, q: char) -> Option<usize> {
    let mut escaped = false;
    for (at, c) in body.char_indices() {
        match c {
            '\\' if q == '"' && !escaped => escaped = true,
            c if c == q && !escaped => return Some(at),
            _ => escaped = false,
        }
    }
    None
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// One `NAME=value` line, the value quoted when [`parse`] wouldn't read it back as it is.
pub fn line(name: &str, value: &str) -> String {
    let plain = !value.is_empty()
        && !value.contains([' ', '#', '"', '\'', '\\', '\n', '\r', '\t', '$', '`'])
        && value.trim() == value;
    if plain || value.is_empty() {
        return format!("{name}={value}");
    }
    let mut q = String::with_capacity(value.len() + 2);
    for c in value.chars() {
        match c {
            '"' => q.push_str("\\\""),
            '\\' => q.push_str("\\\\"),
            '\n' => q.push_str("\\n"),
            '\r' => q.push_str("\\r"),
            '\t' => q.push_str("\\t"),
            c => q.push(c),
        }
    }
    format!("{name}=\"{q}\"")
}

/// Whether a name reads like a secret's (a password, token, key …): a `.env` import ticks
/// these as secret to begin with, and the person decides.
pub fn looks_secret(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    [
        "PASS",
        "SECRET",
        "PRIVATE",
        "CREDENTIAL",
        "API_KEY",
        "APIKEY",
    ]
    .iter()
    .any(|w| n.contains(w))
        // A token word (`GH_TOKEN`, `ACCESSTOKEN`), not a count of them (`MAX_TOKENS`).
        || n.split('_').any(|w| w.ends_with("TOKEN"))
        // A seed keys are derived from (`APP_KEY_SEED`), not a count or a size.
        || n.split('_').any(|w| w == "SEED")
        || n.ends_with("_KEY")
        || n == "KEY"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(text: &str) -> Vec<(String, String)> {
        parse(text).unwrap()
    }

    fn p(n: &str, v: &str) -> (String, String) {
        (n.to_string(), v.to_string())
    }

    #[test]
    fn reads_the_common_forms() {
        let text = "\u{feff}# comment\n\nLOG_LEVEL=warn\nexport PORT = 8080\nEMPTY=\nURL=http://x/#frag # note\nSINGLE='a $b # c'\nDOUBLE=\"line\\nnext \\\"q\\\"\"\n";
        assert_eq!(
            pairs(text),
            vec![
                p("LOG_LEVEL", "warn"),
                p("PORT", "8080"),
                p("EMPTY", ""),
                p("URL", "http://x/#frag"),
                p("SINGLE", "a $b # c"),
                p("DOUBLE", "line\nnext \"q\""),
            ]
        );
    }

    #[test]
    fn a_quoted_value_may_span_lines() {
        let text = "KEY=\"-----BEGIN-----\nabc\n-----END-----\"\nNEXT=1";
        assert_eq!(
            pairs(text),
            vec![
                p("KEY", "-----BEGIN-----\nabc\n-----END-----"),
                p("NEXT", "1")
            ]
        );
    }

    #[test]
    fn the_last_value_of_a_repeated_name_wins() {
        assert_eq!(pairs("A=1\nB=2\nA=3"), vec![p("A", "3"), p("B", "2")]);
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        assert_eq!(parse("JUST_A_NAME").unwrap_err().line, 1);
        assert!(
            parse("A=1\n2BAD=x")
                .unwrap_err()
                .to_string()
                .starts_with("line 2")
        );
        assert!(
            parse("A=\"open")
                .unwrap_err()
                .message
                .contains("no closing")
        );
        assert!(parse("A='x' y").is_err());
    }

    #[test]
    fn lines_read_back_as_written() {
        for v in [
            "plain",
            "",
            "has space",
            "a#b",
            "q\"uote",
            "multi\nline",
            " pad ",
            "back\\slash",
            "$HOME",
        ] {
            let text = line("X", v);
            assert_eq!(pairs(&text), vec![p("X", v)], "{text}");
        }
    }

    #[test]
    fn names_that_read_like_secrets() {
        for n in [
            "DB_PASSWORD",
            "SMTP_PASS",
            "JWT_SECRET",
            "GH_TOKEN",
            "GITHUB_ACCESSTOKEN",
            "STRIPE_API_KEY",
            "AES_KEY",
            "APP_KEY_SEED",
        ] {
            assert!(looks_secret(n), "{n}");
        }
        for n in [
            "LOG_LEVEL",
            "KEYCLOAK_URL",
            "PORT",
            "MONKEY_COUNT",
            "GW_AI__DEFAULT_MAX_TOKENS",
            "SEEDER_URL",
        ] {
            assert!(!looks_secret(n), "{n}");
        }
    }
}
