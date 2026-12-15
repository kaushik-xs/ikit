//! Disaster-recovery copies: the org's state, written to its backup storage (`config.yaml`'s
//! `backup_storage`) at `<storage prefix>/dr/<org>/`.
//!
//! The layout is the remote state's own (`HEAD.json`, `snapshots/`, `history/`), and any copy
//! is recovered with `ikit org recover <url> [--copy N]` as a local-only org. (Not with
//! `ikit org clone`: that would make the DR location a shared remote, pruned and written to.)
//! It is kept apart from the shared state: another location, its own retention (`--keep`, else every
//! copy), and credentials that work without the org's secrets, which are inside the copy.
//!
//! Its catalog is the storage itself, never the org's `state.db`: a record of the copies
//! inside what was lost would be lost with it.

use chrono::Utc;
use ikit_core::{Head, RemoteSpec};
use serde::Serialize;

use super::{
    HistoryEntry, Remote, RemoteOverrides, build_bundle, compress, new_head, org_clone, remote_rm,
    remote_spec, restore_into,
};
use crate::hooks_sql::checksum_bytes;
use crate::orgs::org_config;
use crate::{App, AppError, Paths, Result};

/// The folder under a storage's prefix that holds DR copies, one subfolder per org.
pub(crate) const DR_AREA: &str = "dr";

/// What `ikit org backup run` did.
#[derive(Debug, Clone, Serialize)]
pub struct OrgBackupReport {
    pub org: String,
    pub storage: String,
    /// Where the copies are, e.g. `s3://dr-bucket/ikit/dr/acme`: what `org recover` takes.
    pub location: String,
    /// The newest copy (a new one, or the last one when nothing had changed).
    pub head: Head,
    /// Whether a new copy was written; `false` when the state equals the newest copy.
    pub written: bool,
    /// Older copies deleted by `keep`.
    pub pruned: usize,
}

/// Where the org's DR copies go and the newest one.
#[derive(Debug, Clone, Serialize)]
pub struct OrgBackupStatus {
    pub org: String,
    /// `None` when the org has no backup storage.
    pub storage: Option<String>,
    pub location: Option<String>,
    /// The newest copy; `None` when none was made yet.
    pub head: Option<Head>,
}

impl App {
    /// The DR location in storage `name`. Refused when that storage is not reachable
    /// without the org's secrets, since recovering must work without them.
    pub async fn org_backup_check(&self, name: &str) -> Result<RemoteSpec> {
        self.spec_from_storage(name, DR_AREA, RemoteOverrides::default())
            .await
    }

    /// The backup storage to use: `storage`, else the org's `backup_storage`.
    async fn backup_location(&self, storage: Option<&str>) -> Result<(String, Remote)> {
        let name = match storage {
            Some(s) => s.to_owned(),
            None => org_config(&self.paths, &self.org.name)?
                .backup_storage
                .ok_or_else(|| {
                    AppError::Invalid(format!(
                        "org `{}` has no backup storage; set one with \
                         `ikit org set --backup-storage <name>`",
                        self.org.name
                    ))
                })?,
        };
        let spec = self.org_backup_check(&name).await?;
        Ok((name, Remote::open(&spec)?))
    }

    /// Writes the org's current state as a new DR copy, unless it equals the newest copy.
    /// With `keep`, then deletes all but the newest `keep` copies.
    pub async fn org_backup_run(
        &self,
        storage: Option<&str>,
        keep: Option<u64>,
        command: &str,
    ) -> Result<OrgBackupReport> {
        if keep == Some(0) {
            return Err(AppError::Invalid("--keep must be at least 1".to_owned()));
        }
        let (name, remote) = self.backup_location(storage).await?;
        dr_write(&remote, &self.org, &name, keep, command).await
    }

    /// Where the org's DR copies go and the newest one. Without a backup storage (and no
    /// `storage`), reports none rather than failing.
    pub async fn org_backup_status(&self, storage: Option<&str>) -> Result<OrgBackupStatus> {
        let configured = org_config(&self.paths, &self.org.name)?.backup_storage;
        if storage.is_none() && configured.is_none() {
            return Ok(OrgBackupStatus {
                org: self.org.name.clone(),
                storage: None,
                location: None,
                head: None,
            });
        }
        let (name, remote) = self.backup_location(storage).await?;
        Ok(OrgBackupStatus {
            org: self.org.name.clone(),
            storage: Some(name),
            location: Some(remote.describe.clone()),
            head: remote.head().await?.map(|(h, _)| h),
        })
    }

    /// The org's DR copies, newest first.
    pub async fn org_backup_history(
        &self,
        storage: Option<&str>,
        limit: usize,
    ) -> Result<(String, Vec<super::HistoryEntry>)> {
        let (_, remote) = self.backup_location(storage).await?;
        if remote.head().await?.is_none() {
            return Ok((remote.describe.clone(), vec![]));
        }
        Ok((remote.describe.clone(), remote.history(limit).await?))
    }

    /// A crontab line that makes a DR copy on a schedule.
    pub fn org_backup_cron_line(&self, cron: &str, keep: Option<u64>) -> Result<String> {
        if cron.split_whitespace().count() != 5 {
            return Err(AppError::Invalid(format!(
                "`{cron}` is not a 5-field cron expression (e.g. \"0 3 * * *\")"
            )));
        }
        let exe = std::env::current_exe()?;
        let keep = keep.map(|k| format!(" --keep {k}")).unwrap_or_default();
        Ok(format!(
            "{cron} {} --home {} --org {} org backup run{keep} --no-input",
            exe.display(),
            self.paths.home.display(),
            self.org.name
        ))
    }
}

/// [`App::org_backup_run`] against `remote`.
pub(crate) async fn dr_write(
    remote: &Remote,
    org: &crate::OrgPaths,
    storage: &str,
    keep: Option<u64>,
    command: &str,
) -> Result<OrgBackupReport> {
    let tar = build_bundle(org).await?;
    let content = checksum_bytes(&tar);
    let current = remote.head().await?;
    if let Some((head, _)) = &current
        && head.org != org.name
    {
        return Err(AppError::Invalid(format!(
            "{} holds DR copies of org `{}`, not `{}`",
            remote.describe, head.org, org.name
        )));
    }
    let report = |head: Head, written: bool, pruned: usize| OrgBackupReport {
        org: org.name.clone(),
        storage: storage.to_owned(),
        location: remote.describe.clone(),
        head,
        written,
        pruned,
    };
    let (head, written) = match current {
        Some((head, _)) if head.content_sha256 == content => (head, false),
        current => {
            let generation = current.as_ref().map_or(1, |(h, _)| h.generation + 1);
            let compressed = compress(&tar)?;
            let head = new_head(&org.name, generation, &compressed, content, command);
            remote
                .commit(current.as_ref().map(|(_, v)| v), &head, compressed)
                .await?;
            (head, true)
        }
    };
    let pruned = match keep {
        Some(n) => remote.prune(&head, n, Utc::now()).await?,
        None => 0,
    };
    Ok(report(head, written, pruned))
}

/// What `ikit org recover` did.
#[derive(Debug, Clone, Serialize)]
pub struct RecoverReport {
    pub org: String,
    /// The copy the org now holds.
    pub copy: u64,
    /// The newest copy there was.
    pub newest: Head,
    /// Secrets and who can read them came from `copy`; otherwise from the newest copy.
    pub secrets_from_copy: bool,
}

/// The DR copies at `spec`, newest first, for choosing one to recover.
pub async fn org_backup_copies(spec: &RemoteSpec, limit: usize) -> Result<Vec<HistoryEntry>> {
    Remote::open(spec)?.history(limit).await
}

/// Creates a local-only org from the DR copies at `spec`: the newest, or `copy`. The org's
/// name comes from the copies. An older copy keeps the newest copy's secrets and who can
/// read them unless `with_secrets` (an old copy may still let revoked keys in). It records
/// no shared state: share it again with `ikit org remote set`.
pub async fn org_recover(
    paths: &Paths,
    spec: RemoteSpec,
    copy: Option<u64>,
    with_secrets: bool,
) -> Result<RecoverReport> {
    let remote = Remote::open(&spec)?;
    let (name, newest) = org_clone(paths, spec).await?;
    let org = paths.org(&name);
    let recovered = async {
        let copy = match copy {
            Some(n) if n != newest.generation => {
                restore_into(&remote, &org, n, with_secrets).await?;
                n
            }
            _ => newest.generation,
        };
        if remote_spec(paths, &name)?.is_some() {
            remote_rm(paths, &name)?;
        }
        Ok::<_, AppError>(copy)
    }
    .await;
    match recovered {
        Ok(copy) => Ok(RecoverReport {
            org: name,
            copy,
            secrets_from_copy: copy == newest.generation || with_secrets,
            newest,
        }),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&org.dir);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests;
