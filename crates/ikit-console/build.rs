//! Stamps the binary with the git commit it was built from and when, so the console can
//! tell that the `ikit` it runs is another build (`ikit version`, the console's top bar).
//! The same file is in ikit-cli and ikit-console (each is published on its own, so neither
//! can read the other's): change both.
//!
//! Sets `IKIT_BUILD_COMMIT` (short hash, `-dirty` when tracked files had changes; `unknown`
//! outside git; `IKIT_BUILD_COMMIT` in the environment wins, for builds from a tarball),
//! `IKIT_BUILD_DATE` (`2026-12-03 14:02 UTC`) and `IKIT_BUILD_UNIX` (seconds).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `y-m-d H:M` (UTC) of a Unix time, without a date crate.
fn utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    println!("cargo:rerun-if-env-changed=IKIT_BUILD_COMMIT");
    let commit = match std::env::var("IKIT_BUILD_COMMIT") {
        Ok(c) if !c.trim().is_empty() => c.trim().to_string(),
        _ => match git(&manifest, &["rev-parse", "--short=7", "HEAD"]) {
            Some(hash) => {
                // Any source change in the workspace can make the build dirty: watch the
                // crates and git's record of HEAD and the index.
                println!("cargo:rerun-if-changed={}", manifest.join("..").display());
                if let Some(dir) = git(&manifest, &["rev-parse", "--absolute-git-dir"]) {
                    let dir = PathBuf::from(dir);
                    println!("cargo:rerun-if-changed={}", dir.join("HEAD").display());
                    println!("cargo:rerun-if-changed={}", dir.join("index").display());
                    if let Some(r) = git(&manifest, &["symbolic-ref", "-q", "HEAD"]) {
                        println!("cargo:rerun-if-changed={}", dir.join(r).display());
                    }
                }
                let dirty = git(
                    &manifest,
                    &["status", "--porcelain", "--untracked-files=no"],
                )
                .is_some_and(|s| !s.is_empty());
                if dirty { format!("{hash}-dirty") } else { hash }
            }
            None => "unknown".to_string(),
        },
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=IKIT_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=IKIT_BUILD_DATE={}", utc(now));
    println!("cargo:rustc-env=IKIT_BUILD_UNIX={now}");
}
