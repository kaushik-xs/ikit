//! The container packages on GHCR (ghcr.io) that the org's `ghcr.io` login can see, private
//! ones included. GHCR has no OCI catalog (`/v2/_catalog`), so they come from the GitHub
//! REST API, which needs a classic token with `read:packages`.
//!
//! The owners listed are the login's user, the owners of the registry's GHCR images, and any
//! GitHub user or org added with [`App::ghcr_add_owner`], all with the one `ghcr.io` login.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::registry::RegistryFilter;
use crate::registry_ops::{ImageRef, next_link};
use crate::{App, AppError, Result};

const GHCR: &str = "ghcr.io";
const GITHUB_API: &str = "https://api.github.com";
/// Safety limit when following pagination, per owner (100 packages a page).
const MAX_PAGES: usize = 20;

/// A container package on GHCR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GhcrPackage {
    /// The user or org that owns it.
    pub owner: String,
    /// e.g. `orders-api`.
    pub name: String,
    /// What to pull, without a tag: `ghcr.io/acme/orders-api`.
    pub image: String,
    /// `private`, `internal` or `public`.
    pub visibility: String,
    pub updated_at: Option<String>,
    /// Its page on github.com.
    pub html_url: Option<String>,
    /// The repository it's linked to, e.g. `acme/orders-api`.
    pub repository: Option<String>,
    /// The registry service whose versions use this image, if any.
    pub service: Option<String>,
}

/// What [`App::ghcr_packages`] found.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GhcrReport {
    /// The `ghcr.io` login's username, when the org has one.
    pub username: Option<String>,
    /// The owners looked at: the login's user, the owners of the registry's GHCR images, and
    /// the added ones.
    pub owners: Vec<String>,
    /// The owners added with `ikit registry ghcr add-owner`, which can be removed.
    pub added_owners: Vec<String>,
    /// Sorted by owner, then name.
    pub packages: Vec<GhcrPackage>,
    /// What couldn't be listed and why (a missing login, a token without `read:packages`, …).
    pub problems: Vec<String>,
}

#[derive(Deserialize)]
struct ApiPackage {
    name: String,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    owner: Option<ApiOwner>,
    #[serde(default)]
    repository: Option<ApiRepo>,
}

#[derive(Deserialize)]
struct ApiOwner {
    login: String,
}

#[derive(Deserialize)]
struct ApiRepo {
    full_name: String,
}

/// Why GitHub refused to list `owner`'s packages, in words a user can act on.
fn refusal(owner: &str, status: StatusCode, headers: &HeaderMap) -> String {
    if let Some(sso) = headers.get("x-github-sso").and_then(|v| v.to_str().ok()) {
        let url = sso
            .split(';')
            .find_map(|p| p.trim().strip_prefix("url="))
            .unwrap_or("github.com/settings/tokens");
        return format!(
            "{owner}: the ghcr.io token isn't authorized for this org's SSO; authorize it at {url}"
        );
    }
    match status {
        StatusCode::UNAUTHORIZED => format!(
            "{owner}: GitHub rejected the ghcr.io token; run `ikit registry login ghcr.io` with a valid one"
        ),
        StatusCode::FORBIDDEN => format!(
            "{owner}: the ghcr.io token can't list packages; it must be a classic token with the read:packages scope"
        ),
        StatusCode::NOT_FOUND => format!("{owner}: no such GitHub user or org"),
        s => format!("{owner}: GitHub answered {s}"),
    }
}

/// A GitHub user or org name, lowercased: letters, digits and single hyphens, not at either
/// end, at most 39 characters.
fn github_owner(owner: &str) -> Result<String> {
    let o = owner.trim().to_lowercase();
    let ok = !o.is_empty()
        && o.len() <= 39
        && !o.starts_with('-')
        && !o.ends_with('-')
        && !o.contains("--")
        && o.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok {
        Ok(o)
    } else {
        Err(AppError::Invalid(format!(
            "`{owner}` isn't a GitHub user or org name (e.g. regere-ai)"
        )))
    }
}

/// The GHCR owners of the registry's images, lowercased: `ghcr.io/acme/api:1` gives `acme`.
fn catalog_owners<'a>(images: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    images
        .into_iter()
        .map(ImageRef::parse)
        .filter(|r| r.registry == GHCR)
        .filter_map(|r| r.repository.split('/').next().map(str::to_lowercase))
        .filter(|o| !o.is_empty())
        .collect()
}

impl App {
    /// The GitHub users and orgs added to the GHCR listing, sorted.
    pub async fn ghcr_owners(&self) -> Result<Vec<String>> {
        Ok(self.store.registry().ghcr_owners().await?)
    }

    /// Lists `owner`'s GHCR packages too, with the org's `ghcr.io` login. Returns the name as
    /// stored (lowercase) and whether it was new.
    pub async fn ghcr_add_owner(&self, owner: &str) -> Result<(String, bool)> {
        let o = github_owner(owner)?;
        let added = self.store.registry().add_ghcr_owner(&o).await?;
        Ok((o, added))
    }

    pub async fn ghcr_remove_owner(&self, owner: &str) -> Result<String> {
        let o = owner.trim().to_lowercase();
        if !self.store.registry().remove_ghcr_owner(&o).await? {
            return Err(AppError::NotFound(format!("GHCR owner {o}")));
        }
        Ok(o)
    }

    /// Container packages on GHCR, private ones included, for the login's user, every owner
    /// of a GHCR image in the registry, and the added owners. Problems (no login, a token GitHub refuses, an
    /// owner it can't list) go in the report rather than failing it.
    pub async fn ghcr_packages(&self) -> Result<GhcrReport> {
        // Registry image (lowercase, no tag) → the service using it.
        let mut in_catalog: BTreeMap<String, String> = BTreeMap::new();
        for e in self.registry_list(&RegistryFilter::default()).await? {
            for v in &e.versions {
                let r = ImageRef::parse(&v.image);
                if r.registry == GHCR {
                    in_catalog
                        .entry(format!("{GHCR}/{}", r.repository).to_lowercase())
                        .or_insert_with(|| e.service.name.clone());
                }
            }
        }
        let mut owners = catalog_owners(in_catalog.keys().map(String::as_str));
        let added_owners = self.ghcr_owners().await?;
        owners.extend(added_owners.iter().cloned());

        let login = self
            .registry_logins()
            .await?
            .into_iter()
            .find(|l| l.host == GHCR);
        let mut report = GhcrReport {
            added_owners,
            ..GhcrReport::default()
        };
        let Some(login) = login else {
            if !owners.is_empty() {
                report.problems.push(
                    "No ghcr.io login: run `ikit registry login ghcr.io` with a classic token that has read:packages".into(),
                );
            }
            report.owners = owners.into_iter().collect();
            return Ok(report);
        };
        let me = login.username.to_lowercase();
        owners.insert(me.clone());
        report.username = Some(login.username.clone());
        report.owners = owners.iter().cloned().collect();
        let token = match self.registry_password(GHCR) {
            Ok(t) => t,
            Err(e) => {
                report.problems.push(e.to_string());
                return Ok(report);
            }
        };

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!("ikit/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        let mut found: BTreeMap<(String, String), GhcrPackage> = BTreeMap::new();
        for owner in &owners {
            // The token's own user: /user/packages is the only listing with its private ones.
            // Anyone else: try them as an org, then as a user (public packages only).
            let candidates = if *owner == me {
                vec![format!("{GITHUB_API}/user/packages")]
            } else {
                vec![
                    format!("{GITHUB_API}/orgs/{owner}/packages"),
                    format!("{GITHUB_API}/users/{owner}/packages"),
                ]
            };
            let mut last_problem = None;
            for base in candidates {
                match list_packages(&client, &token, owner, &base).await {
                    Ok(list) => {
                        last_problem = None;
                        for p in list {
                            let owner = p
                                .owner
                                .map(|o| o.login.to_lowercase())
                                .unwrap_or_else(|| owner.clone());
                            let image = format!("{GHCR}/{owner}/{}", p.name.to_lowercase());
                            let service = in_catalog.get(&image).cloned();
                            found.insert(
                                (owner.clone(), p.name.clone()),
                                GhcrPackage {
                                    owner,
                                    name: p.name,
                                    image,
                                    visibility: p.visibility.unwrap_or_else(|| "unknown".into()),
                                    updated_at: p.updated_at,
                                    html_url: p.html_url,
                                    repository: p.repository.map(|r| r.full_name),
                                    service,
                                },
                            );
                        }
                        break;
                    }
                    // Not an org: try it as a user.
                    Err((Some(StatusCode::NOT_FOUND), msg)) => last_problem = Some(msg),
                    Err((_, msg)) => {
                        last_problem = Some(msg);
                        break;
                    }
                }
            }
            report.problems.extend(last_problem);
        }
        report.packages = found.into_values().collect();
        Ok(report)
    }
}

/// Every container package at `base` (an `…/packages` endpoint), following pagination.
/// Errors carry GitHub's status (if it answered) and a message for the user.
async fn list_packages(
    client: &reqwest::Client,
    token: &str,
    owner: &str,
    base: &str,
) -> std::result::Result<Vec<ApiPackage>, (Option<StatusCode>, String)> {
    let mut url = format!("{base}?package_type=container&per_page=100");
    let mut all = Vec::new();
    for _ in 0..MAX_PAGES {
        let resp = client
            .get(&url)
            .bearer_auth(token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .send()
            .await
            .map_err(|e| {
                (
                    None,
                    format!("{owner}: talking to GitHub: {}", e.without_url()),
                )
            })?;
        let status = resp.status();
        if !status.is_success() {
            return Err((Some(status), refusal(owner, status, resp.headers())));
        }
        let next = next_link(resp.headers().get("link"));
        let page: Vec<ApiPackage> = resp.json().await.map_err(|e| {
            (
                None,
                format!("{owner}: GitHub's answer: {}", e.without_url()),
            )
        })?;
        all.extend(page);
        match next {
            Some(n) => url = n,
            None => break,
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn owners_come_from_ghcr_images_only() {
        let owners = catalog_owners([
            "ghcr.io/Acme/orders-api:1.4.2",
            "ghcr.io/regere-ai/message-flow@sha256:abc",
            "postgres:18",
            "quay.io/acme/thing:1",
        ]);
        assert_eq!(
            owners.into_iter().collect::<Vec<_>>(),
            vec!["acme".to_owned(), "regere-ai".to_owned()]
        );
    }

    #[test]
    fn owner_names_are_checked() {
        assert_eq!(github_owner(" Regere-AI ").unwrap(), "regere-ai");
        for bad in [
            "",
            "-acme",
            "acme-",
            "a--b",
            "acme/api",
            "a b",
            &"x".repeat(40),
        ] {
            assert!(github_owner(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn added_owners_are_listed() {
        let (_dir, app, _secrets) = crate::testing::app().await;
        assert_eq!(
            app.ghcr_add_owner("Acme").await.unwrap(),
            ("acme".into(), true)
        );
        assert!(!app.ghcr_add_owner("acme").await.unwrap().1);
        assert!(app.ghcr_add_owner("not/valid").await.is_err());
        // No ghcr.io login: nothing is fetched, but the owner is reported with what's missing.
        let report = app.ghcr_packages().await.unwrap();
        assert_eq!(report.owners, ["acme"]);
        assert_eq!(report.added_owners, ["acme"]);
        assert!(report.problems[0].contains("No ghcr.io login"));
        app.ghcr_remove_owner("ACME").await.unwrap();
        assert!(app.ghcr_remove_owner("acme").await.is_err());
        assert!(app.ghcr_owners().await.unwrap().is_empty());
    }

    #[test]
    fn refusals_say_what_to_do() {
        let none = HeaderMap::new();
        assert!(refusal("acme", StatusCode::FORBIDDEN, &none).contains("read:packages"));
        assert!(refusal("acme", StatusCode::UNAUTHORIZED, &none).contains("registry login"));
        let mut sso = HeaderMap::new();
        sso.insert(
            "x-github-sso",
            HeaderValue::from_static(
                "required; url=https://github.com/orgs/acme/sso?authorization_request=x",
            ),
        );
        let msg = refusal("acme", StatusCode::FORBIDDEN, &sso);
        assert!(msg.contains("SSO") && msg.contains("https://github.com/orgs/acme/sso"));
    }
}
