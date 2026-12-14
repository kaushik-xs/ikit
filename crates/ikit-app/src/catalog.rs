//! The public image catalog (Docker Hub): finding images to put in the registry, their
//! logos, and the version tags an image has.

use std::time::Duration;

use ikit_core::Category;
use ikit_core::version::parse_version;
use semver::Version;
use serde::Serialize;
use serde_json::Value;

use crate::registry_ops::ImageRef;
use crate::{App, AppError, Result};

/// Docker Hub's catalog search (the one hub.docker.com uses).
const HUB_SEARCH: &str = "https://hub.docker.com/api/search/v3/catalog/search";

/// An image in the public catalog.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CatalogImage {
    /// What to pull: `postgres` for official images, `grafana/loki` otherwise.
    pub image: String,
    /// A registry name for it: the last part of the image, e.g. `loki`.
    pub name: String,
    pub title: String,
    pub description: String,
    /// A Docker Official Image.
    pub official: bool,
    /// From a verified publisher.
    pub verified: bool,
    pub stars: u64,
    /// Logo URL.
    pub logo: Option<String>,
    /// Docker Hub's categories, e.g. "Databases & storage".
    pub categories: Vec<String>,
    /// The ikit category it most likely belongs in.
    pub category: Category,
}

/// A version tag of an image, newest first in [`App::image_tags`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageTag {
    /// The tag as the image has it, e.g. `v3.2.3`.
    pub tag: String,
    /// The registry version it makes, e.g. `3.2.3`.
    pub version: Version,
    /// The full reference, e.g. `traefik:v3.2.3`.
    pub image: String,
}

/// Docker Hub's category for browsing an ikit category; `None` browses everything.
fn hub_category(c: Category) -> Option<&'static str> {
    match c {
        Category::Data => Some("databases-and-storage"),
        Category::Platform => Some("web-servers"),
        Category::App => None,
    }
}

/// The ikit category for Docker Hub's categories: databases, storage and queues are data;
/// web servers, networking, gateways and monitoring are platform; the rest are apps.
fn guess_category(categories: &[String]) -> Category {
    let has = |words: &[&str]| {
        categories.iter().any(|c| {
            let c = c.to_ascii_lowercase();
            words.iter().any(|w| c.contains(w))
        })
    };
    if has(&["database", "storage", "message queue", "message-queue"]) {
        Category::Data
    } else if has(&[
        "web server",
        "web-server",
        "networking",
        "api management",
        "api-management",
        "monitoring",
        "observability",
        "security",
    ]) {
        Category::Platform
    } else {
        Category::App
    }
}

/// Images from a catalog search response: official images first, then verified ones, then
/// by stars. Docker Hardened Images (`dhi/…`) are left out: they come from another registry
/// and need a subscription.
pub fn parse_search(json: &Value) -> Vec<CatalogImage> {
    let mut out: Vec<CatalogImage> = json["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["type"] != "dhi" && !r["id"].as_str().unwrap_or("").starts_with("dhi/"))
        .filter_map(|r| {
            let id = r["id"].as_str()?;
            let official = r["source"] == "store" || id.starts_with("library/");
            let image = id.strip_prefix("library/").unwrap_or(id).to_owned();
            let categories: Vec<String> = r["categories"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["name"].as_str().or(c["slug"].as_str()).map(String::from))
                .collect();
            let logo = r["logo_url"]["large"]
                .as_str()
                .or(r["logo_url"]["small"].as_str())
                .filter(|u| u.starts_with("https://") && !u.contains("gravatar.com"))
                .map(String::from);
            let name = image
                .rsplit('/')
                .next()
                .unwrap_or(&image)
                .to_ascii_lowercase()
                .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-");
            Some(CatalogImage {
                name,
                title: r["name"].as_str().unwrap_or(&image).to_owned(),
                description: r["short_description"].as_str().unwrap_or("").to_owned(),
                official,
                verified: r["source"] == "verified_publisher",
                stars: r["star_count"].as_u64().unwrap_or(0),
                logo,
                category: guess_category(&categories),
                categories,
                image,
            })
        })
        .collect();
    out.sort_by_key(|i| std::cmp::Reverse((i.official, i.verified, i.stars)));
    out
}

/// Plain version tags (`17.2`, `v1.4.2`, and `1.4.2-rc.1` with `pre`), as versions; not
/// variants such as `17-alpine` or `1.4.2_build`, and not moving tags: `1` or `1.27` is
/// left out when a longer version starts with it (`1.27.3`), since it follows the newest.
pub fn version_tags(tags: &[String], pre: bool) -> Vec<(Version, String)> {
    let plain: Vec<(&String, Version)> = tags
        .iter()
        .filter(|t| !t.contains('_'))
        .filter_map(|t| parse_version(t).ok().map(|v| (t, v)))
        .filter(|(_, v)| v.build.is_empty() && (v.pre.is_empty() || pre))
        .collect();
    let bare = |t: &str| t.strip_prefix('v').unwrap_or(t).to_owned();
    let names: Vec<String> = plain.iter().map(|(t, _)| bare(t)).collect();
    let mut out: Vec<(Version, String)> = Vec::new();
    for (tag, v) in &plain {
        let b = bare(tag);
        let moving = b.split('.').count() < 3
            && !b.contains('-')
            && names.iter().any(|n| n.starts_with(&format!("{b}.")));
        if moving {
            continue;
        }
        // `17.2` and `17.2.0` can both be tags of one version; keep the most specific.
        match out.iter_mut().find(|(f, _)| f == v) {
            Some(existing) if tag.len() > existing.1.len() => existing.1 = (*tag).clone(),
            Some(_) => {}
            None => out.push((v.clone(), (*tag).clone())),
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out
}

impl App {
    /// Searches the public image catalog (Docker Hub). Without a query, browses the official
    /// images of `category` (all categories when `None`).
    pub async fn catalog_search(
        &self,
        query: &str,
        category: Option<Category>,
        limit: usize,
    ) -> Result<Vec<CatalogImage>> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("ikit/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        // Ask for more than wanted: hardened images are dropped after.
        let size = (limit * 2).clamp(10, 100).to_string();
        let mut params: Vec<(&str, &str)> = vec![
            ("query", query.trim()),
            ("from", "0"),
            ("size", &size),
            ("type", "image"),
        ];
        if query.trim().is_empty() {
            params.push(("badges", "official"));
            if let Some(c) = category.and_then(hub_category) {
                params.push(("categories", c));
            }
        }
        let http = |e: reqwest::Error| {
            AppError::Invalid(format!("searching Docker Hub: {}", e.without_url()))
        };
        let json: Value = client
            .get(HUB_SEARCH)
            .query(&params)
            .send()
            .await
            .map_err(http)?
            .error_for_status()
            .map_err(http)?
            .json()
            .await
            .map_err(http)?;
        let mut found = parse_search(&json);
        if !query.trim().is_empty()
            && let Some(c) = category
        {
            found.retain(|i| i.category == c);
        }
        found.truncate(limit);
        Ok(found)
    }

    /// The version tags of an image, newest first (all of them, or the newest `limit`):
    /// from its registry's tag list (Docker Hub, GHCR, any OCI registry; with the stored
    /// login for private ones).
    pub async fn image_tags(
        &self,
        image: &str,
        pre: bool,
        limit: Option<usize>,
    ) -> Result<Vec<ImageTag>> {
        let r = ImageRef::parse(image);
        let tags = self.list_tags(&r).await?;
        Ok(version_tags(&tags, pre)
            .into_iter()
            .take(limit.unwrap_or(usize::MAX))
            .map(|(version, tag)| ImageTag {
                image: ImageRef::with_tag(image, &tag),
                tag,
                version,
            })
            .collect())
    }

    /// The catalog's logo for `image`, when the catalog has that exact image.
    pub async fn catalog_logo(&self, image: &str) -> Result<Option<String>> {
        let r = ImageRef::parse(image);
        if r.registry != "registry-1.docker.io" {
            return Ok(None);
        }
        let short = r
            .repository
            .strip_prefix("library/")
            .unwrap_or(&r.repository)
            .to_owned();
        let found = self.catalog_search(&short, None, 25).await?;
        Ok(found
            .into_iter()
            .find(|i| i.image == short)
            .and_then(|i| i.logo))
    }

    /// Fills in the icon of every registry service that has none, from the catalog logo of
    /// its newest image. Returns (service, icon) for those it found one for.
    pub async fn registry_fill_icons(&self) -> Result<Vec<(String, String)>> {
        let mut set = Vec::new();
        for entry in self.registry_list(&Default::default()).await? {
            if entry.service.icon.is_some() {
                continue;
            }
            let Some(newest) = entry.versions.first() else {
                continue;
            };
            let Ok(Some(logo)) = self.catalog_logo(&newest.image).await else {
                continue;
            };
            let changes = crate::ServiceChanges {
                icon: Some(Some(logo.clone())),
                ..Default::default()
            };
            self.registry_update(&entry.service.name, changes).await?;
            set.push((entry.service.name, logo));
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_results_put_official_images_first_and_skip_hardened_ones() {
        let json = serde_json::json!({ "results": [
            { "id": "dhi/postgres", "type": "dhi", "source": "verified_publisher", "name": "PostgreSQL",
              "star_count": 0, "logo_url": { "large": "https://cdn/dhi.png" },
              "categories": [ { "slug": "Databases & storage", "name": "Databases & storage" } ] },
            { "id": "cimg/postgres", "type": "image", "source": "verified_publisher", "name": "cimg/postgres",
              "star_count": 9, "logo_url": { "large": "https://www.gravatar.com/avatar/x" },
              "categories": [ { "slug": "databases-and-storage", "name": "Databases & storage" } ] },
            { "id": "library/postgres", "type": "image", "source": "store", "name": "postgres",
              "short_description": "The PostgreSQL database", "star_count": 15062,
              "logo_url": { "large": "https://cdn/postgres.png", "small": "https://cdn/s.png" },
              "categories": [ { "slug": "databases-and-storage", "name": "Databases & storage" } ] },
            { "id": "traefik", "type": "image", "source": "store", "name": "traefik", "star_count": 3000,
              "categories": [ { "slug": "web-servers", "name": "Web servers" } ] },
            { "id": "acme/My_App", "type": "image", "source": "community", "name": "acme/My_App",
              "star_count": 1 }
        ]});
        let found = parse_search(&json);
        let images: Vec<&str> = found.iter().map(|i| i.image.as_str()).collect();
        assert_eq!(
            images,
            ["postgres", "traefik", "cimg/postgres", "acme/My_App"]
        );
        let pg = &found[0];
        assert!(pg.official);
        assert_eq!(pg.name, "postgres");
        assert_eq!(pg.category, Category::Data);
        assert_eq!(pg.logo.as_deref(), Some("https://cdn/postgres.png"));
        assert_eq!(found[1].category, Category::Platform);
        assert_eq!(found[2].logo, None, "gravatar placeholders are not logos");
        assert_eq!(found[3].name, "my-app");
        assert_eq!(found[3].category, Category::App);
    }

    #[test]
    fn version_tags_are_plain_versions_newest_first() {
        let tags: Vec<String> = [
            "latest",
            "17",
            "17.2",
            "17-alpine",
            "16.6",
            "v3.2.3",
            "1.0.0-rc.1",
            "1.0_x",
            "16.6.0",
            "bookworm",
        ]
        .map(String::from)
        .to_vec();
        let got: Vec<(String, String)> = version_tags(&tags, false)
            .into_iter()
            .map(|(v, t)| (v.to_string(), t))
            .collect();
        // `17` follows 17.2 and `16.6` is 16.6.0: both are left out as moving tags.
        assert_eq!(
            got,
            [
                ("17.2.0".to_owned(), "17.2".to_owned()),
                ("16.6.0".to_owned(), "16.6.0".to_owned()),
                ("3.2.3".to_owned(), "v3.2.3".to_owned()),
            ]
        );
        // An image tagged only by major is kept as is.
        let only: Vec<String> = ["8", "9"].map(String::from).to_vec();
        assert_eq!(version_tags(&only, false).len(), 2);
        assert!(
            version_tags(&tags, true)
                .iter()
                .any(|(v, _)| v.to_string() == "1.0.0-rc.1")
        );
    }
}
