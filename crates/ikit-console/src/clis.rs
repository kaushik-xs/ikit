//! The cloud CLIs on this machine (the AWS CLI and gcloud): the version of each, and whether
//! a newer one is out, for the top bar.
//!
//! The installed versions are read every 30 minutes (`aws --version`, `gcloud version`); the
//! newest releases every 6 hours, from where each CLI publishes them: the AWS CLI v2's
//! `awscli/__init__.py` on GitHub, and the Google Cloud CLI's release channel file (what
//! `gcloud components update` reads). Nothing about this machine is sent. When either can't
//! be reached, the version is shown without a verdict.

use serde_json::{Value as Json, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AWS_NEWEST: &str = "https://raw.githubusercontent.com/aws/aws-cli/v2/awscli/__init__.py";
const GCLOUD_NEWEST: &str = "https://dl.google.com/dl/cloudsdk/channels/rapid/components-2.json";
const AWS_INSTALL: &str =
    "https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html";

#[derive(Default)]
struct Inner {
    aws: Option<Installed>,
    gcloud: Option<Installed>,
    aws_newest: Option<String>,
    gcloud_newest: Option<String>,
    newest_at: Option<Instant>,
    /// The first look is done.
    ready: bool,
}

/// An installed CLI: its version, and how it was installed (for the upgrade command).
#[derive(Clone, Debug, PartialEq)]
struct Installed {
    version: String,
    how: How,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Homebrew,
    /// The AWS CLI's own installer (macOS .pkg, Linux zip) or the gcloud SDK's tarball:
    /// the CLI updates itself or is reinstalled the same way.
    Own,
    /// A system package (apt, dnf, snap): the package manager upgrades it.
    Package,
}

#[derive(Clone, Default)]
pub struct Clis {
    inner: Arc<Mutex<Inner>>,
}

impl Clis {
    pub fn spawn(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.round().await;
                tokio::time::sleep(Duration::from_secs(30 * 60)).await;
            }
        });
    }

    async fn round(&self) {
        let (aws, gcloud) = tokio::join!(aws_installed(), gcloud_installed());
        let stale = self
            .inner
            .lock()
            .unwrap()
            .newest_at
            .is_none_or(|t| t.elapsed() > Duration::from_secs(6 * 3600));
        let newest = if stale {
            Some(tokio::join!(aws_newest(), gcloud_newest()))
        } else {
            None
        };
        let mut i = self.inner.lock().unwrap();
        i.aws = aws;
        i.gcloud = gcloud;
        if let Some((a, g)) = newest {
            // A failed look keeps what was known; both failing tries again next round.
            if a.is_some() || g.is_some() {
                i.newest_at = Some(Instant::now());
            }
            i.aws_newest = a.or(i.aws_newest.take());
            i.gcloud_newest = g.or(i.gcloud_newest.take());
        }
        i.ready = true;
    }

    /// One row per CLI for the top bar: `text`, `tone` (ok, warn, bad, mut) and `tip`.
    pub fn status(&self) -> Json {
        let i = self.inner.lock().unwrap();
        if !i.ready {
            return json!([]);
        }
        json!([
            row(
                "aws",
                i.aws.as_ref(),
                i.aws_newest.as_deref(),
                aws_upgrade,
                "The AWS CLI isn't installed. ikit's AWS buckets use the profiles in ~/.aws; install the AWS CLI v2 to manage them."
            ),
            row(
                "gcloud",
                i.gcloud.as_ref(),
                i.gcloud_newest.as_deref(),
                gcloud_upgrade,
                "The Google Cloud CLI (gcloud) isn't installed."
            ),
        ])
    }
}

fn row(
    name: &str,
    have: Option<&Installed>,
    newest: Option<&str>,
    upgrade: fn(How) -> String,
    missing: &str,
) -> Json {
    let Some(have) = have else {
        return json!({ "text": format!("{name} not installed"), "tone": "mut", "tip": missing });
    };
    let v = &have.version;
    if name == "aws" && v.starts_with("1.") {
        return json!({
            "text": format!("{name} {v} · upgrade required"),
            "tone": "bad",
            "tip": format!("AWS CLI v1 is in maintenance and nearing end of support: install v2. {}", upgrade(have.how)),
        });
    }
    match newest {
        Some(n) if newer(n, v) => json!({
            "text": format!("{name} {v} → {n}"),
            "tone": "warn",
            "tip": format!("{name} {n} is out (this machine has {v}). {}", upgrade(have.how)),
        }),
        Some(_) => json!({
            "text": format!("{name} {v} ✓"),
            "tone": "ok",
            "tip": format!("{name} {v} is the newest."),
        }),
        None => json!({
            "text": format!("{name} {v}"),
            "tone": "mut",
            "tip": "Couldn't check for a newer version (offline?).",
        }),
    }
}

/// `a` is a later version than `b` (semver when both parse, else numbers part by part).
fn newer(a: &str, b: &str) -> bool {
    if let (Ok(a), Ok(b)) = (a.parse::<semver::Version>(), b.parse::<semver::Version>()) {
        return a > b;
    }
    let parts = |s: &str| -> Vec<u64> { s.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a) > parts(b)
}

fn aws_upgrade(how: How) -> String {
    match how {
        How::Homebrew => "Upgrade: brew upgrade awscli".into(),
        How::Package => "Upgrade it with the package manager that installed it.".into(),
        How::Own if cfg!(target_os = "macos") => "Upgrade: curl -o /tmp/AWSCLIV2.pkg https://awscli.amazonaws.com/AWSCLIV2.pkg && sudo installer -pkg /tmp/AWSCLIV2.pkg -target /".into(),
        How::Own => format!("Upgrade: download the installer again and run sudo ./aws/install --update ({AWS_INSTALL})."),
    }
}

fn gcloud_upgrade(how: How) -> String {
    match how {
        How::Homebrew => "Upgrade: brew upgrade --cask gcloud-cli".into(),
        How::Package => {
            "Upgrade it with the package manager that installed it (apt, dnf or snap).".into()
        }
        How::Own => "Upgrade: gcloud components update".into(),
    }
}

async fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(20),
        tokio::process::Command::new(program)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    // v1 of the AWS CLI prints its version on stderr.
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(s)
}

/// Where `program` on PATH really lives, links followed.
fn resolved(program: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
}

fn how_installed(path: Option<&std::path::Path>) -> How {
    let p = path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if p.contains("/Cellar/")
        || p.contains("/Caskroom/")
        || p.starts_with("/opt/homebrew/")
        || p.contains("/linuxbrew/")
    {
        How::Homebrew
    } else if p.starts_with("/usr/bin/") || p.starts_with("/usr/lib/") || p.starts_with("/snap/") {
        How::Package
    } else {
        How::Own
    }
}

async fn aws_installed() -> Option<Installed> {
    let out = run("aws", &["--version"]).await?;
    Some(Installed {
        version: parse_aws_version(&out)?,
        how: how_installed(resolved("aws").as_deref()),
    })
}

async fn gcloud_installed() -> Option<Installed> {
    let out = run("gcloud", &["version", "--format=json"]).await?;
    let v: Json = serde_json::from_str(&out[..out.rfind('}')? + 1]).ok()?;
    Some(Installed {
        version: v["Google Cloud SDK"].as_str()?.to_string(),
        how: how_installed(resolved("gcloud").as_deref()),
    })
}

/// `aws-cli/2.34.32 Python/3.14.4 Darwin/25.1.0 exe/arm64` → `2.34.32`.
fn parse_aws_version(s: &str) -> Option<String> {
    let v = s
        .split_whitespace()
        .find_map(|w| w.strip_prefix("aws-cli/"))?;
    v.chars()
        .all(|c| c.is_ascii_digit() || c == '.')
        .then(|| v.to_string())
}

/// `__version__ = '2.43.1'` → `2.43.1`.
fn parse_py_version(s: &str) -> Option<String> {
    let line = s
        .lines()
        .find(|l| l.trim_start().starts_with("__version__"))?;
    let v = line.split(['\'', '"']).nth(1)?;
    (!v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.')).then(|| v.to_string())
}

async fn fetch(url: &str) -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .ok()?;
    let r = client.get(url).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.text().await.ok()
}

async fn aws_newest() -> Option<String> {
    parse_py_version(&fetch(AWS_NEWEST).await?)
}

async fn gcloud_newest() -> Option<String> {
    let v: Json = serde_json::from_str(&fetch(GCLOUD_NEWEST).await?).ok()?;
    v["version"].as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(
            parse_aws_version("aws-cli/2.34.32 Python/3.14.4 Darwin/25.1.0 exe/arm64\n").as_deref(),
            Some("2.34.32")
        );
        assert_eq!(
            parse_aws_version("aws-cli/1.29.0 Python/3.9 Linux/5 botocore/1.31.0").as_deref(),
            Some("1.29.0")
        );
        assert_eq!(parse_aws_version("command not found"), None);
        assert_eq!(
            parse_py_version("# c\n__version__ = '2.43.1'\nx = 1").as_deref(),
            Some("2.43.1")
        );
        assert!(newer("2.43.1", "2.34.32"));
        assert!(!newer("2.34.32", "2.34.32"));
        assert!(newer("594.0.1", "565.0.0"));
        assert!(newer("2.10", "2.9"));
    }

    #[test]
    fn rows() {
        let have = |v: &str| Installed {
            version: v.into(),
            how: How::Own,
        };
        let r = row(
            "aws",
            Some(&have("2.34.32")),
            Some("2.43.1"),
            aws_upgrade,
            "",
        );
        assert_eq!(r["tone"], "warn");
        assert_eq!(r["text"], "aws 2.34.32 → 2.43.1");
        let r = row(
            "aws",
            Some(&have("1.29.0")),
            Some("2.43.1"),
            aws_upgrade,
            "",
        );
        assert_eq!(r["tone"], "bad");
        let r = row(
            "gcloud",
            Some(&have("594.0.1")),
            Some("594.0.1"),
            gcloud_upgrade,
            "",
        );
        assert_eq!(r["tone"], "ok");
        let r = row("gcloud", Some(&have("565.0.0")), None, gcloud_upgrade, "");
        assert_eq!(r["tone"], "mut");
        let r = row("gcloud", None, Some("594.0.1"), gcloud_upgrade, "missing");
        assert_eq!(r["text"], "gcloud not installed");
        assert_eq!(
            how_installed(Some(std::path::Path::new(
                "/opt/homebrew/Cellar/awscli/2.1/bin/aws"
            ))),
            How::Homebrew
        );
        assert_eq!(
            how_installed(Some(std::path::Path::new("/usr/local/aws-cli/aws"))),
            How::Own
        );
        assert_eq!(
            how_installed(Some(std::path::Path::new("/usr/bin/gcloud"))),
            How::Package
        );
    }
}
