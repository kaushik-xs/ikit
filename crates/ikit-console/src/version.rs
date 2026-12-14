//! Which build is running: this console's (stamped by `crates/build_stamp.rs`) and the
//! `ikit` it runs (`ikit version -o json`). The top bar shows both and warns when they
//! differ, e.g. after `ikit` was reinstalled but the console wasn't restarted, or the
//! other way round. `/api/version` answers the same.

use serde_json::{Value as Json, json};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COMMIT: &str = env!("IKIT_BUILD_COMMIT");
pub const BUILT: &str = env!("IKIT_BUILD_DATE");

/// Whether two builds are the same code. Unknown commits (built outside git) can't be
/// compared, so they are taken as the same only when the releases match.
fn same(console: (&str, &str), ikit: (&str, &str)) -> bool {
    if console.1 == "unknown" || ikit.1 == "unknown" {
        return console.0 == ikit.0;
    }
    console.1 == ikit.1
}

/// The builds, from what `ikit version -o json` answered (`None` when it failed: an ikit
/// from before the command, or none at all).
pub fn describe(ikit: Option<&Json>) -> Json {
    let console = json!({ "version": VERSION, "commit": COMMIT, "built": BUILT });
    let Some(ik) = ikit.filter(|v| v["commit"].is_string()) else {
        return json!({
            "console": console,
            "ikit": null,
            "mismatch": true,
            "text": format!("Console {COMMIT} · ikit: older build"),
            "title": format!(
                "This console is {VERSION} ({COMMIT}, built {BUILT}). The ikit it runs ({}) has no `ikit version`, so it is from an older build: reinstall ikit from the same commit.",
                crate::ikit::bin()
            ),
        });
    };
    let s = |k: &str| ik[k].as_str().unwrap_or("").to_string();
    let (iv, ic, ib) = (s("version"), s("commit"), s("built"));
    let mismatch = !same((VERSION, COMMIT), (&iv, &ic));
    let text = if mismatch {
        format!("Console {COMMIT} · ikit {ic} differ")
    } else {
        format!("Build {COMMIT}")
    };
    let title = format!(
        "Console {VERSION} ({COMMIT}, built {BUILT}) · ikit {iv} ({ic}, built {ib}){}",
        if mismatch {
            ". They are different builds: install both from the same commit and restart the console."
        } else {
            ""
        }
    );
    json!({
        "console": console,
        "ikit": { "version": iv, "commit": ic, "built": ib },
        "mismatch": mismatch,
        "text": text,
        "title": title,
    })
}

/// The builds now. `ikit version` is cached like any read, for a few seconds.
pub async fn current() -> Json {
    describe(crate::ikit::json(&["version"]).await.ok().as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_commit_is_the_same_build() {
        let ikit = json!({ "version": VERSION, "commit": COMMIT, "built": "x" });
        let d = describe(Some(&ikit));
        assert_eq!(d["mismatch"], false, "{d}");
        assert!(d["text"].as_str().unwrap().starts_with("Build "));
    }

    #[test]
    fn another_commit_or_no_version_command_is_flagged() {
        let other = json!({ "version": VERSION, "commit": "0000000", "built": "x" });
        assert_eq!(describe(Some(&other))["mismatch"], true);
        let d = describe(None);
        assert_eq!(d["mismatch"], true);
        assert!(d["text"].as_str().unwrap().contains("older build"));
    }

    #[test]
    fn unknown_commits_fall_back_to_the_release() {
        assert!(same(("0.3.0", "unknown"), ("0.3.0", "abc1234")));
        assert!(!same(("0.3.0", "unknown"), ("0.2.0", "abc1234")));
    }
}
