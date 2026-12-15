//! A new backup storage for an org's disaster-recovery copy, made from the console: on the
//! org's Edit page or while creating the org.
//!
//! The copy holds the org's secrets, so the storage must be reachable without them: Amazon S3
//! (or an S3-compatible endpoint) through a profile in `~/.aws`, never keys kept in the org,
//! or a folder (a local disk or a mounted share). Steps: an ikit `aws` profile pointing at the
//! `~/.aws` one (reused when the org has one), `ikit storage add`, then
//! `ikit org set --backup-storage`, which makes the first copy. If a step fails, what the
//! earlier ones made is removed again.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::jobs::Ctx;
use crate::pages::{arr, st};

/// The form's fields. `kind` is `s3` or `folder`; empty means no new storage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, Hash)]
#[serde(default, rename_all = "camelCase")]
pub struct NewBackupStorage {
    pub kind: String,
    /// The storage's name in ikit, e.g. `dr`.
    pub name: String,
    pub bucket: String,
    /// Key prefix inside the bucket; copies go under `<prefix>/dr/<org>/`.
    pub prefix: String,
    /// A profile in `~/.aws`; empty uses the default AWS credentials.
    pub aws_profile: String,
    pub region: String,
    /// S3-compatible endpoint (MinIO, R2, …); empty for AWS.
    pub endpoint: String,
    /// The folder, for `folder`.
    pub root: String,
}

/// The job's step names for adding one.
pub const STEPS: [&str; 2] = ["Add backup storage", "First copy"];

fn slug_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Text that is safe as one argument: no line breaks, not an option, not too long.
fn plain(s: &str) -> bool {
    s.len() <= 512 && !s.starts_with('-') && !s.chars().any(char::is_control)
}

impl NewBackupStorage {
    /// From a form's flat `bsKind`, `bsName`, … fields.
    pub fn from_form(b: &serde_json::Value) -> Self {
        let f = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        Self {
            kind: f("bsKind"),
            name: f("bsName"),
            bucket: f("bsBucket"),
            prefix: f("bsPrefix"),
            aws_profile: f("bsAwsProfile"),
            region: f("bsRegion"),
            endpoint: f("bsEndpoint"),
            root: f("bsRoot"),
        }
    }

    pub fn wanted(&self) -> bool {
        !self.kind.trim().is_empty()
    }

    /// What's wrong with the form, for the person to fix.
    pub fn check(&self) -> std::result::Result<(), &'static str> {
        if !slug_ok(self.name.trim()) {
            return Err("name the backup storage: lowercase letters, digits and -, e.g. dr");
        }
        for f in [
            &self.bucket,
            &self.prefix,
            &self.aws_profile,
            &self.region,
            &self.endpoint,
            &self.root,
        ] {
            if !plain(f.trim()) {
                return Err("a backup storage field has line breaks or starts with -");
            }
        }
        match self.kind.as_str() {
            "s3" => {
                if self.bucket.trim().is_empty() {
                    return Err("enter the bucket for the disaster-recovery copy");
                }
                if self.region.trim().is_empty() {
                    return Err("pick the bucket's region");
                }
                let e = self.endpoint.trim();
                if !e.is_empty() && !(e.starts_with("https://") || e.starts_with("http://")) {
                    return Err("the endpoint is an http:// or https:// address");
                }
                Ok(())
            }
            "folder" => {
                if !self.root.trim().starts_with('/') {
                    return Err("the folder is a full path, e.g. /mnt/backups");
                }
                Ok(())
            }
            _ => Err("pick Amazon S3 or a folder for the backup storage"),
        }
    }
}

/// The org's `aws` profile pointing at `~/.aws` profile `aws_profile` with no keys of its
/// own, else a new one. Returns its name and whether it was made here.
async fn aws_profile(ctx: &Ctx, org: &str, n: &NewBackupStorage) -> Result<(String, bool)> {
    let wanted = n.aws_profile.trim();
    let profiles = ctx.ikit_json(&["--org", org, "profile", "list"]).await?;
    let all = arr(&profiles);
    if let Some(p) = all.iter().find(|p| {
        p["kind"] == "aws"
            && st(&p["config"]["aws_profile"]) == wanted
            && arr(&p["secret_keys"]).is_empty()
    }) {
        return Ok((st(&p["name"]), false));
    }
    let base: String = format!(
        "backup-{}",
        if wanted.is_empty() { "default" } else { wanted }
    )
    .to_ascii_lowercase()
    .chars()
    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
    .collect();
    let taken = |name: &str| all.iter().any(|p| p["kind"] == "aws" && p["name"] == name);
    let name = (1..)
        .map(|i| {
            if i == 1 {
                base.clone()
            } else {
                format!("{base}-{i}")
            }
        })
        .find(|n| !taken(n))
        .expect("a free name");
    let region = format!("region={}", n.region.trim());
    let mut args = vec![
        "--org",
        org,
        "profile",
        "add",
        "aws",
        name.as_str(),
        "--set",
        region.as_str(),
    ];
    let linked = format!("aws_profile={wanted}");
    if !wanted.is_empty() {
        args.extend(["--set", linked.as_str()]);
    }
    ctx.ikit(&args).await?;
    Ok((name, true))
}

/// What [`create`] made, for [`undo`] when a later step fails.
pub struct Made {
    pub storage: String,
    profile: Option<String>,
}

/// Adds the storage (and the `aws` profile it needs, unless the org has one). If adding the
/// storage fails, removes the profile it made.
pub async fn create(ctx: &Ctx, org: &str, n: &NewBackupStorage) -> Result<Made> {
    if let Err(e) = n.check() {
        bail!("{e}");
    }
    let name = n.name.trim();
    let prefix = n.prefix.trim().trim_matches('/');
    let mut made = Made {
        storage: name.to_owned(),
        profile: None,
    };
    let mut args: Vec<String> = vec![
        "--org".into(),
        org.into(),
        "storage".into(),
        "add".into(),
        name.into(),
    ];
    match n.kind.as_str() {
        "s3" => {
            let (profile, new) = aws_profile(ctx, org, n).await?;
            if new {
                made.profile = Some(profile.clone());
            }
            args.extend([
                "--provider".into(),
                "s3".into(),
                "--bucket".into(),
                n.bucket.trim().into(),
                "--region".into(),
                n.region.trim().into(),
                "--profile".into(),
                profile,
            ]);
            if !n.endpoint.trim().is_empty() {
                args.extend(["--endpoint".into(), n.endpoint.trim().into()]);
            }
        }
        _ => args.extend([
            "--provider".into(),
            "local".into(),
            "--root".into(),
            n.root.trim().into(),
        ]),
    }
    if !prefix.is_empty() {
        args.push(format!("--prefix={prefix}"));
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(e) = ctx.ikit(&refs).await {
        if let Some(p) = &made.profile {
            let _ = ctx
                .ikit(&["--org", org, "profile", "rm", "aws", p, "--yes"])
                .await;
        }
        return Err(e);
    }
    Ok(made)
}

/// Removes what [`create`] made.
pub async fn undo(ctx: &Ctx, org: &str, made: &Made) {
    let _ = ctx
        .ikit(&["--org", org, "storage", "rm", &made.storage, "--yes"])
        .await;
    if let Some(p) = &made.profile {
        let _ = ctx
            .ikit(&["--org", org, "profile", "rm", "aws", p, "--yes"])
            .await;
    }
}

/// Adds the storage and makes it the org's backup storage (its first copy included), as
/// the job's [`STEPS`]. On failure, removes what it made.
pub async fn add(ctx: &Ctx, org: &str, n: &NewBackupStorage) -> Result<()> {
    ctx.step(STEPS[0]);
    let made = create(ctx, org, n).await?;
    ctx.step(STEPS[1]);
    let set = format!("--backup-storage={}", made.storage);
    if let Err(e) = ctx.ikit(&["--org", org, "org", "set", org, &set]).await {
        undo(ctx, org, &made).await;
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s3() -> NewBackupStorage {
        NewBackupStorage {
            kind: "s3".into(),
            name: "dr".into(),
            bucket: "acme-dr".into(),
            prefix: "ikit".into(),
            aws_profile: "rg2k".into(),
            region: "eu-west-1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn checks_the_form() {
        assert!(s3().check().is_ok());
        assert!(!NewBackupStorage::default().wanted());
        let bad = |f: fn(&mut NewBackupStorage)| {
            let mut n = s3();
            f(&mut n);
            n.check().is_err()
        };
        assert!(bad(|n| n.name = "DR".into()));
        assert!(bad(|n| n.name = "-x".into()));
        assert!(bad(|n| n.bucket.clear()));
        assert!(bad(|n| n.region.clear()));
        assert!(bad(|n| n.endpoint = "minio:9000".into()));
        assert!(bad(|n| n.bucket = "--root=/".into()));
        assert!(bad(|n| n.prefix = "a\nb".into()));
        assert!(bad(|n| n.kind = "azure".into()));
        let folder = NewBackupStorage {
            kind: "folder".into(),
            name: "nas".into(),
            root: "/mnt/backups".into(),
            ..Default::default()
        };
        assert!(folder.check().is_ok());
        assert!(
            NewBackupStorage {
                root: "backups".into(),
                ..folder
            }
            .check()
            .is_err()
        );
    }
}
