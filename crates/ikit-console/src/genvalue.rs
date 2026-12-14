//! Values generated on request, for a field a person would otherwise type: the Values
//! step of Create a workload. `genvalue.sh` does it with the tools of this machine
//! (`tr -dc` on /dev/urandom as `pass generate` does, `openssl rand`, `uuidgen`); the
//! strategies here are the only ones the console offers or runs.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value as Json, json};
use tokio::process::Command;

const SCRIPT: &str = include_str!("genvalue.sh");

/// `(id, kind, length, label)`: `id` is what the page sends back.
pub const STRATEGIES: &[(&str, &str, u32, &str)] = &[
    (
        "pass-25",
        "pass",
        25,
        "pass generate: 25 letters, digits and symbols",
    ),
    (
        "pass-n-25",
        "pass-no-symbols",
        25,
        "pass generate -n: 25 letters and digits",
    ),
    (
        "alnum-32",
        "alnum",
        32,
        "tr -dc '[:alnum:]' < /dev/urandom: 32 characters",
    ),
    (
        "alnum-16",
        "alnum",
        16,
        "tr -dc '[:alnum:]' < /dev/urandom: 16 characters",
    ),
    (
        "digits-6",
        "digits",
        6,
        "tr -dc '[:digit:]' < /dev/urandom: 6 digits",
    ),
    ("hex-16", "hex", 16, "openssl rand -hex 16: 32 hex digits"),
    ("hex-32", "hex", 32, "openssl rand -hex 32: 64 hex digits"),
    ("base64-32", "base64", 32, "openssl rand -base64 32"),
    (
        "base64url-32",
        "base64url",
        32,
        "openssl rand -base64 32, URL-safe, no padding",
    ),
    ("uuid", "uuid", 0, "uuidgen: a random UUID"),
];

/// The page's choices: `[{ value, label }]`.
pub fn options() -> Json {
    json!(
        STRATEGIES
            .iter()
            .map(|(id, _, _, label)| json!({ "value": id, "label": label }))
            .collect::<Vec<_>>()
    )
}

/// One value made with the strategy `id`.
pub async fn generate(id: &str) -> Result<String> {
    let Some((_, kind, len, _)) = STRATEGIES.iter().find(|s| s.0 == id) else {
        bail!("pick how to generate it");
    };
    let len = (*len).max(1).to_string();
    let out = Command::new("bash")
        .args(["-c", SCRIPT, "genvalue.sh", kind, &len])
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| anyhow!("could not run bash: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        bail!(
            "{}",
            if why.is_empty() {
                "generating failed".into()
            } else {
                why
            }
        );
    }
    let v = String::from_utf8(out.stdout).map_err(|_| anyhow!("generated value is not text"))?;
    if v.is_empty() {
        bail!("generating gave nothing");
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_strategy_has_its_shape() {
        for (id, kind, len, _) in STRATEGIES {
            let v = match generate(id).await {
                Ok(v) => v,
                // A machine without openssl or uuidgen says so; the rest must work.
                Err(e)
                    if e.to_string().contains("not installed")
                        || e.to_string().contains("neither") =>
                {
                    continue;
                }
                Err(e) => panic!("{id}: {e}"),
            };
            let n = *len as usize;
            match *kind {
                "pass" => assert_eq!(v.chars().count(), n, "{id}"),
                "pass-no-symbols" | "alnum" => {
                    assert_eq!(v.len(), n, "{id}");
                    assert!(v.chars().all(|c| c.is_ascii_alphanumeric()), "{id}: {v}");
                }
                "digits" => assert!(
                    v.len() == n && v.chars().all(|c| c.is_ascii_digit()),
                    "{id}: {v}"
                ),
                "hex" => assert!(
                    v.len() == 2 * n && v.chars().all(|c| c.is_ascii_hexdigit()),
                    "{id}: {v}"
                ),
                "base64" => assert_eq!(v.len(), n.div_ceil(3) * 4, "{id}"),
                "base64url" => assert!(!v.contains(['+', '/', '=', '\n']), "{id}: {v}"),
                "uuid" => assert_eq!(v.len(), 36, "{id}"),
                _ => unreachable!(),
            }
        }
        assert_ne!(
            generate("alnum-32").await.unwrap(),
            generate("alnum-32").await.unwrap()
        );
        assert!(generate("nope").await.is_err());
        assert!(generate("").await.is_err());
    }
}
