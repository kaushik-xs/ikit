//! Env vars a shell script sets itself (`DATABASE_URL=`, `export DB_PASSWORD=s3cret`) that
//! ikit should set instead, and the rewrite that hands them to ikit: a `NAME: source` param in
//! the `# ikit:` header, and the body line replaced by `: "${NAME:?...}"`. ikit exports
//! params before the body runs, so a body line setting the var would undo them.

/// A top-level `NAME=value` or `export NAME=value` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Assignment {
    /// 1-based.
    pub line: usize,
    pub name: String,
    /// The text after `=`, as written (quotes kept).
    pub value: String,
}

fn is_env_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Unindented assignments to UPPER_CASE names, outside the leading comments. Lines whose value
/// reads the var itself (`X=${X:-d}`) already respect what ikit sets and are left out, as are
/// values that open a quote they don't close (multi-line).
pub(crate) fn assignments(body: &str) -> Vec<Assignment> {
    let mut out = Vec::new();
    for (i, line) in body.lines().enumerate() {
        let rest = line.strip_prefix("export ").unwrap_or(line);
        let Some((name, value)) = rest.split_once('=') else {
            continue;
        };
        if !is_env_name(name) {
            continue;
        }
        let value = value.trim_end();
        if value.contains(&format!("${name}")) || value.contains(&format!("${{{name}")) {
            continue;
        }
        let open = |q: char| value.starts_with(q) && (value.len() < 2 || !value.ends_with(q));
        if open('"') || open('\'') {
            continue;
        }
        out.push(Assignment {
            line: i + 1,
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
    out
}

/// Whether `value` looks like a password written into the file: a non-empty literal for a
/// password-like name, or a URL with `user:password@`.
pub(crate) fn literal_secret(name: &str, value: &str) -> bool {
    let v = value.trim_matches(['"', '\'']);
    if v.is_empty() || v.starts_with('$') {
        return false;
    }
    let secret_name = ["PASS", "SECRET", "TOKEN", "KEY"]
        .iter()
        .any(|w| name.contains(w));
    let url_password = v.split_once("://").is_some_and(|(_, rest)| {
        rest.split_once('@')
            .is_some_and(|(auth, _)| auth.contains(':') && !auth.contains('/'))
    });
    secret_name || url_password
}

/// `body` with each `(name, source)` declared as a header param (a header is added after the
/// `#!` line if there is none) and each `lines` entry (1-based) replaced by a check that
/// fails the run when ikit left the var unset.
pub(crate) fn rewrite(
    body: &str,
    params: &[(String, String)],
    lines: &[(usize, String)],
) -> Result<String, String> {
    let mut out: Vec<String> = body.lines().map(str::to_owned).collect();
    for (n, name) in lines {
        let slot = out
            .get_mut(n - 1)
            .ok_or_else(|| format!("line {n} is past the end"))?;
        *slot = format!(": \"${{{name}:?set by ikit (a param in the # ikit: header)}}\"");
    }
    if !params.is_empty() {
        let start = out
            .iter()
            .position(|l| matches!(l.trim(), "# ikit:" | "#ikit:"));
        match start {
            None => {
                let at = usize::from(out.first().is_some_and(|l| l.starts_with("#!")));
                let mut block = vec!["# ikit:".to_owned(), "#   params:".to_owned()];
                block.extend(params.iter().map(|(n, s)| format!("#     {n}: {s}")));
                out.splice(at..at, block);
            }
            Some(start) => {
                // The header runs while lines are `#` followed by indented or empty text.
                let in_header = |l: &str| {
                    l.trim_start().strip_prefix('#').is_some_and(|t| {
                        let t = t.strip_prefix(' ').unwrap_or(t);
                        t.is_empty() || t.starts_with([' ', '\t'])
                    })
                };
                let end = (start + 1..out.len())
                    .find(|&i| !in_header(&out[i]))
                    .unwrap_or(out.len());
                let text = |l: &str| {
                    l.trim_start()[1..]
                        .strip_prefix(' ')
                        .unwrap_or("")
                        .to_owned()
                };
                let params_at =
                    (start + 1..end).find(|&i| text(&out[i]).trim_start().starts_with("params:"));
                match params_at {
                    None => {
                        let mut block = vec!["#   params:".to_owned()];
                        block.extend(params.iter().map(|(n, s)| format!("#     {n}: {s}")));
                        out.splice(start + 1..start + 1, block);
                    }
                    Some(p) => {
                        let key = text(&out[p]);
                        if key.trim() != "params:" {
                            return Err(format!(
                                "the header's params are written inline (`{}`); add them as one `NAME: source` per line",
                                key.trim()
                            ));
                        }
                        let indent = key.len() - key.trim_start().len();
                        let deeper = |i: usize| {
                            let t = text(&out[i]);
                            !t.trim().is_empty() && t.len() - t.trim_start().len() > indent
                        };
                        let mut last = p;
                        while last + 1 < end && deeper(last + 1) {
                            last += 1;
                        }
                        let child = if last > p {
                            let t = text(&out[p + 1]);
                            t.len() - t.trim_start().len()
                        } else {
                            indent + 2
                        };
                        let pad = " ".repeat(child);
                        let block: Vec<String> = params
                            .iter()
                            .map(|(n, s)| format!("# {pad}{n}: {s}"))
                            .collect();
                        out.splice(last + 1..last + 1, block);
                    }
                }
            }
        }
    }
    let mut new = out.join("\n");
    if body.ends_with('\n') {
        new.push('\n');
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: &str = "#!/usr/bin/env bash\n# ikit:\n#   name: seed\n#   runs_on: target\n#   params:\n#     PGUSER: service.postgres.env.POSTGRES_USER\n#   timeout: 60\n#\n# Seeds app users.\nset -euo pipefail\nDATABASE_URL=\nexport ADMIN_PASSWORD='hunter2'\nHOME_DIR=${HOME_DIR:-/x}\n  INDENTED=1\nlower=1\n";

    #[test]
    fn finds_top_level_assignments_only() {
        let names: Vec<_> = assignments(SEED)
            .into_iter()
            .map(|a| (a.line, a.name))
            .collect();
        assert_eq!(
            names,
            [
                (11, "DATABASE_URL".to_owned()),
                (12, "ADMIN_PASSWORD".to_owned())
            ]
        );
    }

    #[test]
    fn spots_literal_secrets() {
        assert!(literal_secret("ADMIN_PASSWORD", "'hunter2'"));
        assert!(literal_secret("DATABASE_URL", "postgres://u:p@db/x"));
        assert!(!literal_secret("DATABASE_URL", ""));
        assert!(!literal_secret("DATABASE_URL", "postgres://db/x"));
        assert!(!literal_secret("DB_PASSWORD", "\"$OTHER\""));
    }

    #[test]
    fn rewrite_adds_params_under_the_existing_ones_and_checks_the_line() {
        let new = rewrite(
            SEED,
            &[(
                "DATABASE_URL".into(),
                "service.core.env.DATABASE_URL".into(),
            )],
            &[(11, "DATABASE_URL".into())],
        )
        .unwrap();
        assert!(new.contains("#     PGUSER: service.postgres.env.POSTGRES_USER\n#     DATABASE_URL: service.core.env.DATABASE_URL\n#   timeout: 60\n"), "{new}");
        assert!(new.contains("\n: \"${DATABASE_URL:?set by ikit"), "{new}");
        let h = crate::scripts::front_matter::parse(&new).unwrap().unwrap();
        let p = h.params.iter().find(|p| p.name == "DATABASE_URL").unwrap();
        assert_eq!(
            p.from.as_ref().unwrap().to_string(),
            "service.core.env.DATABASE_URL"
        );
        assert_eq!(h.timeout, Some(60));
    }

    #[test]
    fn rewrite_adds_a_header_or_a_params_key() {
        let p = [("X_URL".to_owned(), "service.core.env.X_URL".to_owned())];
        let bare = rewrite("#!/bin/sh\nX_URL=\n", &p, &[(2, "X_URL".into())]).unwrap();
        let h = crate::scripts::front_matter::parse(&bare).unwrap().unwrap();
        assert_eq!(h.params.len(), 1, "{bare}");
        let no_params = rewrite("#!/bin/sh\n# ikit:\n#   name: a\n# hi\n", &p, &[]).unwrap();
        let h = crate::scripts::front_matter::parse(&no_params)
            .unwrap()
            .unwrap();
        assert_eq!(
            (h.name.as_deref(), h.params.len()),
            (Some("a"), 1),
            "{no_params}"
        );
        let inline = rewrite("# ikit:\n#   params: { A: org }\n", &p, &[]);
        assert!(inline.is_err());
    }
}
