//! `ikit svc deploy`: put one exact, digest-pinned version of a service on a workload,
//! registering the version first if CI just built it, and rolling back if the deploy fails.
//!
//! The registry is the source of truth for what a version is: once `svc@1.4.0` has a
//! digest, a request for 1.4.0 with another digest (a moved tag) is refused, so UAT and prod
//! run the same bytes.

use ikit_core::{RegistryVersion, VersionConstraint};
use semver::Version;
use serde::Serialize;

use crate::deploy::ApplyReport;
use crate::registry::AddVersion;
use crate::registry_edit::VersionChanges;
use crate::{App, AppError, Result};

/// What `svc deploy` is asked to put on the workload.
#[derive(Debug, Clone)]
pub struct VersionDeploy {
    pub service: String,
    pub version: Version,
    /// The image for a version the registry does not have yet. Defaults to the service's
    /// current image repository tagged with the version, e.g. `ghcr.io/acme/web:1.4.0`.
    pub image: Option<String>,
    /// The image's digest (`sha256:…`), as CI reports it. Without one, a new version is
    /// pinned to what the tag points at now.
    pub digest: Option<String>,
    /// Roll back to the previous version when the deploy fails.
    pub rollback: bool,
}

/// A version made ready for a workload by [`App::release_prepare`].
#[derive(Debug, Clone, Serialize)]
pub struct PreparedVersion {
    pub service: String,
    pub registry_service: String,
    pub previous: Version,
    pub version: Version,
    pub image: String,
    pub digest: Option<String>,
    /// The version was added to the registry by this call.
    pub registered: bool,
    /// Its digest was stored by this call.
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionDeployReport {
    #[serde(flatten)]
    pub prepared: PreparedVersion,
    /// `None` when the workload already ran this version, so nothing was applied.
    pub apply: Option<ApplyReport>,
}

/// `repo` of `repo:tag` or `repo@sha256:…` (a port in the registry host is kept).
pub(crate) fn image_repository(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or(image);
    match image.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => repo,
        _ => image,
    }
}

fn valid_digest(d: &str) -> bool {
    d.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
}

impl App {
    /// Makes `req.version` of the workload's service exist in the registry with a digest:
    /// registers it (spec copied from the version the service runs now), refuses a digest or
    /// image that differs from what the registry already has, and pins it where needed.
    pub async fn release_prepare(
        &self,
        workload: &str,
        req: &VersionDeploy,
    ) -> Result<PreparedVersion> {
        if let Some(d) = &req.digest
            && !valid_digest(d)
        {
            return Err(AppError::Invalid(format!(
                "digest `{d}` is not of the form sha256:<64 hex characters>"
            )));
        }
        let (svc, current) = self.service_show(workload, &req.service).await?;
        let registry_service = svc.registry_service.clone();
        let entry = self.registry_show(&registry_service).await?;
        let mut registered = false;
        let mut pinned = false;
        let version: RegistryVersion = match entry.version(&req.version) {
            Some(existing) => {
                if let Some(image) = &req.image
                    && image != &existing.image
                {
                    return Err(AppError::Invalid(format!(
                        "{registry_service}@{} is already registered with image {}, not {image}; a version never changes its image (release a new version instead)",
                        req.version, existing.image
                    )));
                }
                match (&existing.digest, &req.digest) {
                    (Some(have), Some(want)) if have != want => {
                        return Err(AppError::Invalid(format!(
                            "{registry_service}@{} is pinned to {have}, but this request says {want}: the tag was pushed again. A version must never move; release a new version instead",
                            req.version
                        )));
                    }
                    (None, Some(want)) => {
                        let changes = VersionChanges {
                            digest: Some(Some(want.clone())),
                            ..Default::default()
                        };
                        self.registry_version_update(&registry_service, &req.version, changes)
                            .await?;
                        pinned = true;
                    }
                    _ => {}
                }
                existing.clone()
            }
            None => {
                let image = req.image.clone().unwrap_or_else(|| {
                    format!("{}:{}", image_repository(&current.image), req.version)
                });
                let add = AddVersion {
                    version: req.version.clone(),
                    image,
                    digest: req.digest.clone(),
                    release_notes: Some(format!(
                        "Deployed with `ikit svc deploy`; spec copied from {}.",
                        current.version
                    )),
                    spec: None,
                    copy_from: Some(current.version.clone()),
                };
                registered = true;
                pinned = req.digest.is_some();
                self.registry_version_add(&registry_service, add).await?
            }
        };
        // Every version this command deploys is pinned, so it can be promoted unchanged.
        let digest = match self
            .registry_show(&registry_service)
            .await?
            .version(&req.version)
            .and_then(|v| v.digest.clone())
        {
            Some(d) => Some(d),
            None => {
                pinned = true;
                Some(self.registry_pin(&registry_service, &req.version).await?)
            }
        };
        Ok(PreparedVersion {
            service: req.service.clone(),
            registry_service,
            previous: svc.version,
            version: version.version,
            image: version.image,
            digest,
            registered,
            pinned,
        })
    }

    /// Switches the workload's service to `prepared.version` and applies. If the apply fails
    /// and `rollback` is set, switches back to the previous version and applies again; the
    /// error then says whether that worked.
    pub async fn release_deploy(
        &self,
        workload: &str,
        prepared: PreparedVersion,
        actor: &str,
        rollback: bool,
    ) -> Result<VersionDeployReport> {
        let exact = |v: &Version| Some(VersionConstraint::Exact(v.clone()));
        self.service_upgrade(workload, &prepared.service, exact(&prepared.version))
            .await?;
        let plan = self.deploy_plan(workload).await?;
        if !plan.needs_apply() {
            return Ok(VersionDeployReport {
                prepared,
                apply: None,
            });
        }
        match self.deploy_apply(&plan, actor, false).await {
            Ok(report) => Ok(VersionDeployReport {
                prepared,
                apply: Some(report),
            }),
            Err(e) if rollback && prepared.previous != prepared.version => {
                let back = async {
                    self.service_upgrade(workload, &prepared.service, exact(&prepared.previous))
                        .await?;
                    let plan = self.deploy_plan(workload).await?;
                    self.deploy_apply(&plan, actor, false).await
                }
                .await;
                let outcome = match back {
                    Ok(r) => {
                        // A version this call registered goes again, so a corrected retry
                        // (say, the right digest) is not refused as a moved tag.
                        let forgot = prepared.registered
                            && self
                                .registry_version_remove(
                                    &prepared.registry_service,
                                    &prepared.version,
                                )
                                .await
                                .is_ok();
                        format!(
                            "rolled back to {} (run {}){}",
                            prepared.previous,
                            r.run_id,
                            if forgot {
                                format!(
                                    "; {} was removed from the registry again",
                                    prepared.version
                                )
                            } else {
                                String::new()
                            }
                        )
                    }
                    Err(b) => format!("rolling back to {} failed too: {b}", prepared.previous),
                };
                Err(AppError::Invalid(format!(
                    "deploying {}@{} to {workload} failed: {e}; {outcome}",
                    prepared.service, prepared.version
                )))
            }
            Err(e) => Err(e),
        }
    }

    /// [`App::release_prepare`] then [`App::release_deploy`].
    pub async fn service_deploy_version(
        &self,
        workload: &str,
        req: &VersionDeploy,
        actor: &str,
    ) -> Result<VersionDeployReport> {
        let prepared = self.release_prepare(workload, req).await?;
        self.release_deploy(workload, prepared, actor, req.rollback)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_repository_strips_tag_and_digest() {
        assert_eq!(
            image_repository("ghcr.io/acme/web:latest"),
            "ghcr.io/acme/web"
        );
        assert_eq!(
            image_repository("ghcr.io/acme/web:1.2@sha256:abc"),
            "ghcr.io/acme/web"
        );
        assert_eq!(image_repository("localhost:5000/web"), "localhost:5000/web");
        assert_eq!(
            image_repository("localhost:5000/web:2"),
            "localhost:5000/web"
        );
        assert_eq!(image_repository("redis"), "redis");
    }

    #[test]
    fn digests_are_checked() {
        assert!(valid_digest(&format!("sha256:{}", "a".repeat(64))));
        assert!(!valid_digest("sha256:abc"));
        assert!(!valid_digest(&"a".repeat(71)));
    }
}
