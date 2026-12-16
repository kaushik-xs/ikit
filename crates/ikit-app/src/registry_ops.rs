//! Registry operations that talk to image registries: pinning a version to its image digest,
//! and syncing versions from an image's tags (OCI distribution API).

use std::time::Duration;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::registry::AddVersion;
use crate::{App, AppError, Result, VersionChanges};

const INSPECT_TIMEOUT: Duration = Duration::from_secs(120);
/// Safety limit when following tag-list pagination.
const MAX_TAG_PAGES: usize = 20;

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub repository: String,
    pub tags_seen: usize,
    /// Versions newer than the newest one in the registry, newest first: (version, image).
    pub new_versions: Vec<(Version, String)>,
    pub added: bool,
}

/// An image reference split into registry, repository and tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    /// API host, e.g. `registry-1.docker.io` or `ghcr.io`.
    pub registry: String,
    /// e.g. `library/postgres`, `acme/orders-api`.
    pub repository: String,
    pub tag: Option<String>,
}

impl ImageRef {
    pub fn parse(image: &str) -> Self {
        let without_digest = image.split('@').next().unwrap_or(image);
        let (name, tag) = match without_digest.rsplit_once(':') {
            Some((n, t)) if !t.contains('/') => (n, Some(t.to_owned())),
            _ => (without_digest, None),
        };
        let (registry, repo) = match name.split_once('/') {
            Some((first, rest))
                if first.contains('.') || first.contains(':') || first == "localhost" =>
            {
                (first.to_owned(), rest.to_owned())
            }
            _ => ("docker.io".to_owned(), name.to_owned()),
        };
        if registry == "docker.io" {
            let repo = if repo.contains('/') {
                repo
            } else {
                format!("library/{repo}")
            };
            return Self {
                registry: "registry-1.docker.io".into(),
                repository: repo,
                tag,
            };
        }
        Self {
            registry,
            repository: repo,
            tag,
        }
    }

    /// `repo:tag` as users write it (`postgres:17.3`, `ghcr.io/acme/api:1.5.0`).
    pub fn with_tag(original: &str, tag: &str) -> String {
        let name = original.split('@').next().unwrap_or(original);
        let base = match name.rsplit_once(':') {
            Some((n, t)) if !t.contains('/') => n,
            _ => name,
        };
        format!("{base}:{tag}")
    }
}

/// Parses `Bearer realm="…",service="…",scope="…"`.
fn parse_challenge(header: &str) -> Option<(String, Vec<(String, String)>)> {
    let rest = header.strip_prefix("Bearer ")?;
    let mut realm = None;
    let mut params = Vec::new();
    for part in rest.split(',') {
        let (k, v) = part.trim().split_once('=')?;
        let v = v.trim_matches('"').to_owned();
        if k == "realm" {
            realm = Some(v);
        } else {
            params.push((k.to_owned(), v));
        }
    }
    Some((realm?, params))
}

pub(crate) fn next_link(header: Option<&reqwest::header::HeaderValue>) -> Option<String> {
    let value = header?.to_str().ok()?;
    let start = value.find('<')? + 1;
    let end = value.find('>')?;
    value
        .contains("rel=\"next\"")
        .then(|| value[start..end].to_owned())
}

/// The ports an image declares (`EXPOSE`), from `docker buildx imagetools inspect --format
/// '{{json .Image}}'` (one config, or one per platform: the first is read). When the image
/// exposes one port and `env` sets the app's port (`PORT`, `SERVER_PORT`, `HTTP_PORT`,
/// `APP_PORT` with a number for default), that number wins: it is where the app listens.
pub fn image_ports(
    inspect: &serde_json::Value,
    env: &[ikit_core::registry::EnvVar],
) -> Vec<ikit_core::registry::Port> {
    use ikit_core::registry::{Port, Protocol};
    let Some(config) = image_config(inspect) else {
        return vec![];
    };
    let mut ports: Vec<Port> = config["config"]["ExposedPorts"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .filter_map(|k| {
            let (n, proto) = k.split_once('/').unwrap_or((k, "tcp"));
            Some(Port {
                container: n.parse().ok()?,
                name: None,
                protocol: if proto == "udp" {
                    Protocol::Udp
                } else {
                    Protocol::Tcp
                },
                public: false,
            })
        })
        .collect();
    ports.sort_by_key(|p| p.container);
    let set_port = env
        .iter()
        .filter(|e| {
            matches!(
                e.name.as_str(),
                "PORT" | "SERVER_PORT" | "HTTP_PORT" | "APP_PORT"
            )
        })
        .find_map(|e| e.default.as_deref()?.parse::<u16>().ok());
    if let ([only], Some(p)) = (ports.as_mut_slice(), set_port) {
        only.container = p;
    }
    ports
}

/// The image config of an inspect: the object itself, or the first platform's.
fn image_config(inspect: &serde_json::Value) -> Option<&serde_json::Value> {
    if inspect.get("config").is_some() {
        Some(inspect)
    } else {
        inspect.as_object()?.values().next()
    }
}

/// The volumes an image declares (`VOLUME`), as named volumes so the data outlives the
/// container: one is called `data`, several are named after their last path part
/// (`/data/db` → `db`). Without a name docker gives each a random one that a re-deploy loses.
pub fn image_volumes(inspect: &serde_json::Value) -> Vec<ikit_core::registry::Volume> {
    let mut paths: Vec<&String> = image_config(inspect)
        .and_then(|c| c["config"]["Volumes"].as_object())
        .map(|m| m.keys().filter(|p| p.starts_with('/')).collect())
        .unwrap_or_default();
    // Sorted, so the names don't depend on the JSON map's order.
    paths.sort();
    named_volumes(&paths)
}

fn named_volumes(paths: &[&String]) -> Vec<ikit_core::registry::Volume> {
    let mut out: Vec<ikit_core::registry::Volume> = Vec::new();
    for path in paths {
        let base = if paths.len() == 1 {
            "data".to_owned()
        } else {
            let slug: String = path
                .rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or("data")
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let slug = slug.trim_matches('-').chars().take(56).collect::<String>();
            if slug.is_empty() {
                "data".to_owned()
            } else {
                slug
            }
        };
        let mut name = base.clone();
        let mut n = 2;
        while out.iter().any(|v| v.name == name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        out.push(ikit_core::registry::Volume {
            name,
            path: (*path).clone(),
        });
    }
    out
}

/// `postgres`, `library/postgres` and `docker.io/library/postgres` are one image.
fn short_repository(image: &str) -> &str {
    let repo = crate::release::image_repository(image);
    let repo = repo.strip_prefix("docker.io/").unwrap_or(repo);
    repo.strip_prefix("library/").unwrap_or(repo)
}

/// Data images that keep their data in a directory without declaring a `VOLUME`, and have
/// no built-in service.
/// shortcut: a fixed list, grow it when another data image declares no VOLUME.
const KNOWN_DATA_DIRS: &[(&str, &str)] = &[("redis", "/data")];

/// The volumes of the built-in service with `image`'s repository (see `ikit registry
/// builtin`), else of a known data image, for images that declare none themselves
/// (valkey and redis 8 keep their data in /data without a `VOLUME`).
pub fn builtin_volumes(image: &str) -> Vec<ikit_core::registry::Volume> {
    let repo = short_repository(image);
    crate::registry::seeds()
        .services
        .iter()
        .flat_map(|s| &s.versions)
        .find(|v| short_repository(&v.image) == repo)
        .map(|v| v.spec().volumes)
        .or_else(|| {
            KNOWN_DATA_DIRS
                .iter()
                .find(|(r, _)| *r == repo)
                .map(|(_, path)| {
                    vec![ikit_core::registry::Volume {
                        name: "data".into(),
                        path: (*path).into(),
                    }]
                })
        })
        .unwrap_or_default()
}

/// The volumes a new version of `image` gets: the ones it declares, else the built-in
/// service's.
pub fn default_volumes(
    image: &str,
    inspect: Option<&serde_json::Value>,
) -> Vec<ikit_core::registry::Volume> {
    let declared = inspect.map(image_volumes).unwrap_or_default();
    if declared.is_empty() {
        builtin_volumes(image)
    } else {
        declared
    }
}

impl App {
    /// `image`'s config, read from its registry with `docker buildx imagetools inspect
    /// --format '{{json .Image}}'` (docker's own logins), for [`image_ports`] and
    /// [`default_volumes`].
    pub async fn registry_image_inspect(&self, image: &str) -> Result<serde_json::Value> {
        let args: Vec<String> = [
            "buildx",
            "imagetools",
            "inspect",
            image,
            "--format",
            "{{json .Image}}",
        ]
        .map(str::to_owned)
        .to_vec();
        let out = self
            .exec
            .run("docker", &args, None, INSPECT_TIMEOUT)
            .await?;
        if !out.success() {
            return Err(AppError::Invalid(format!(
                "inspecting {image} failed: {}",
                out.failure_detail()
            )));
        }
        let json: serde_json::Value = serde_json::from_str(out.stdout.trim()).map_err(|e| {
            AppError::Invalid(format!(
                "unexpected output from docker buildx imagetools: {e}"
            ))
        })?;
        Ok(json)
    }

    /// Resolves the image digest of `service@version` with `docker buildx imagetools` and
    /// stores it, so deploys use `image@digest`.
    pub async fn registry_pin(&self, service: &str, version: &Version) -> Result<String> {
        let entry = self.registry_show(service).await?;
        let v = entry
            .version(version)
            .ok_or_else(|| AppError::NotFound(format!("{service}@{version}")))?;
        let args: Vec<String> = [
            "buildx",
            "imagetools",
            "inspect",
            &v.image,
            "--format",
            "{{json .Manifest}}",
        ]
        .map(str::to_owned)
        .to_vec();
        let out = self
            .exec
            .run("docker", &args, None, INSPECT_TIMEOUT)
            .await?;
        if !out.success() {
            return Err(AppError::Invalid(format!(
                "inspecting {} failed: {}",
                v.image,
                out.failure_detail()
            )));
        }
        #[derive(Deserialize)]
        struct Manifest {
            digest: String,
        }
        let manifest: Manifest = serde_json::from_str(out.stdout.trim()).map_err(|e| {
            AppError::Invalid(format!(
                "unexpected output from docker buildx imagetools: {e}"
            ))
        })?;
        if !manifest.digest.starts_with("sha256:") {
            return Err(AppError::Invalid(format!(
                "unexpected digest `{}`",
                manifest.digest
            )));
        }
        let changes = VersionChanges {
            digest: Some(Some(manifest.digest.clone())),
            ..Default::default()
        };
        self.registry_version_update(service, version, changes)
            .await?;
        Ok(manifest.digest)
    }

    /// Clears the stored digest of every version of `service` but `keep`, so `keep` is its
    /// one pinned version, and returns the versions unpinned. A version with the digest
    /// written into its image (`image@sha256:…`) isn't touched.
    pub async fn registry_unpin_others(
        &self,
        service: &str,
        keep: &Version,
    ) -> Result<Vec<Version>> {
        let entry = self.registry_show(service).await?;
        let mut unpinned = Vec::new();
        for v in entry
            .versions
            .iter()
            .filter(|v| &v.version != keep && v.digest.is_some())
        {
            let changes = VersionChanges {
                digest: Some(None),
                ..Default::default()
            };
            self.registry_version_update(service, &v.version, changes)
                .await?;
            unpinned.push(v.version.clone());
        }
        Ok(unpinned)
    }

    /// Services of `workload` that must be pinned before deploying (its env is in the org's
    /// `require_digest_envs`) but are not.
    pub(crate) async fn unpinned_for_env(&self, workload: &str) -> Result<Vec<String>> {
        let wl = self.workload_get(workload).await?;
        if !self.config()?.require_digest_envs.contains(&wl.env) {
            return Ok(vec![]);
        }
        Ok(self
            .services_list(workload)
            .await?
            .into_iter()
            .filter(|s| s.digest.is_none() && !s.image.contains('@'))
            .map(|s| format!("{} ({}@{})", s.name, s.registry_service, s.version))
            .collect())
    }

    /// Tags of an image repository, via the OCI distribution API (anonymous, or with the
    /// stored registry login).
    pub(crate) async fn list_tags(&self, image: &ImageRef) -> Result<Vec<String>> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("ikit/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        let login_host = if image.registry == "registry-1.docker.io" {
            "docker.io"
        } else {
            image.registry.as_str()
        };
        let login = self
            .registry_logins()
            .await?
            .into_iter()
            .find(|l| l.host == login_host);
        let basic = match &login {
            Some(l) => Some((l.username.clone(), self.registry_password(&l.host)?)),
            None => None,
        };
        let http = |e: reqwest::Error| {
            AppError::Invalid(format!(
                "talking to {}: {}",
                image.registry,
                e.without_url()
            ))
        };

        let mut url = format!(
            "https://{}/v2/{}/tags/list?n=1000",
            image.registry, image.repository
        );
        let mut token: Option<String> = None;
        let mut tags = Vec::new();
        for _ in 0..MAX_TAG_PAGES {
            let mut req = client.get(&url);
            if let Some(t) = &token {
                req = req.bearer_auth(t);
            }
            let resp = req.send().await.map_err(http)?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED && token.is_none() {
                let challenge = resp
                    .headers()
                    .get("www-authenticate")
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_challenge)
                    .ok_or_else(|| {
                        AppError::Invalid(format!(
                            "{} wants authentication ikit cannot do",
                            image.registry
                        ))
                    })?;
                let (realm, params) = challenge;
                let mut treq = client.get(&realm).query(&params);
                if let Some((user, pass)) = &basic {
                    treq = treq.basic_auth(user, Some(pass));
                }
                // Docker Hub sends both `token` and `access_token`; others send one of them.
                #[derive(Deserialize)]
                struct Token {
                    token: Option<String>,
                    access_token: Option<String>,
                }
                let t: Token = treq
                    .send()
                    .await
                    .map_err(http)?
                    .error_for_status()
                    .map_err(http)?
                    .json()
                    .await
                    .map_err(http)?;
                token = Some(t.token.or(t.access_token).ok_or_else(|| {
                    AppError::Invalid(format!("{} returned no token", image.registry))
                })?);
                continue;
            }
            let resp = resp.error_for_status().map_err(http)?;
            let next = next_link(resp.headers().get("link"));
            #[derive(Deserialize)]
            struct TagList {
                #[serde(default)]
                tags: Option<Vec<String>>,
            }
            let page: TagList = resp.json().await.map_err(http)?;
            tags.extend(page.tags.unwrap_or_default());
            match next {
                Some(path) if path.starts_with('/') => {
                    url = format!("https://{}{path}", image.registry)
                }
                Some(full) => url = full,
                None => break,
            }
        }
        Ok(tags)
    }

    /// Finds image tags newer than the newest registry version of `service` (semver-looking
    /// tags only; prereleases with `include_pre`). With `add`, adds them as versions that copy
    /// the newest version's spec.
    pub async fn registry_sync(
        &self,
        service: &str,
        add: bool,
        include_pre: bool,
    ) -> Result<SyncReport> {
        let entry = self.registry_show(service).await?;
        let newest = entry
            .versions
            .first()
            .ok_or_else(|| AppError::Invalid(format!("{service} has no versions")))?;
        let image = ImageRef::parse(&newest.image);
        let tags = self.list_tags(&image).await?;
        // Only plain version tags: `17.2`, `v1.4.2`, `1.4.2-rc.1`; not `17-alpine`.
        let found: Vec<(Version, String)> = crate::catalog::version_tags(&tags, include_pre)
            .into_iter()
            .filter(|(v, _)| *v > newest.version && entry.version(v).is_none())
            .map(|(v, tag)| (v, ImageRef::with_tag(&newest.image, &tag)))
            .collect();
        if add {
            for (version, img) in found.iter().rev() {
                let req = AddVersion {
                    version: version.clone(),
                    image: img.clone(),
                    digest: None,
                    release_notes: Some("added by `ikit registry sync`".into()),
                    spec: None,
                    copy_from: Some(newest.version.clone()),
                };
                self.registry_version_add(service, req).await?;
            }
        }
        Ok(SyncReport {
            repository: format!("{}/{}", image.registry, image.repository),
            tags_seen: tags.len(),
            new_versions: found,
            added: add,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_images_ports_and_where_the_app_listens() {
        let multi = serde_json::json!({
            "linux/amd64": { "config": { "ExposedPorts": { "9090/tcp": {}, "8080/tcp": {} } } },
            "linux/arm64": { "config": { "ExposedPorts": { "9090/tcp": {}, "8080/tcp": {} } } }
        });
        let ports: Vec<u16> = image_ports(&multi, &[])
            .iter()
            .map(|p| p.container)
            .collect();
        assert_eq!(ports, [8080, 9090]);
        let single = serde_json::json!({ "config": { "ExposedPorts": { "3000/tcp": {} } } });
        let port = |name: &str, v: &str| {
            let env = [ikit_core::registry::EnvVar {
                name: name.into(),
                default: Some(v.into()),
                ..Default::default()
            }];
            image_ports(&single, &env)[0].container
        };
        assert_eq!(port("PORT", "4000"), 4000);
        assert_eq!(port("LOG_LEVEL", "4000"), 3000);
        assert!(image_ports(&serde_json::json!({ "config": {} }), &[]).is_empty());
    }

    #[test]
    fn names_the_volumes_an_image_declares() {
        let vols = |inspect: serde_json::Value| -> Vec<(String, String)> {
            image_volumes(&inspect)
                .into_iter()
                .map(|v| (v.name, v.path))
                .collect()
        };
        let one = serde_json::json!({ "linux/amd64": { "config": { "Volumes": { "/var/lib/postgresql": {} } } } });
        assert_eq!(vols(one), [("data".into(), "/var/lib/postgresql".into())]);
        let two = serde_json::json!({ "config": { "Volumes": { "/data/db": {}, "/data/configdb": {} } } });
        assert_eq!(
            vols(two),
            [
                ("configdb".into(), "/data/configdb".into()),
                ("db".into(), "/data/db".into())
            ]
        );
        let clash = serde_json::json!({ "config": { "Volumes": { "/a/Data_Dir/": {}, "/b/data-dir": {} } } });
        assert_eq!(
            vols(clash),
            [
                ("data-dir".into(), "/a/Data_Dir/".into()),
                ("data-dir-2".into(), "/b/data-dir".into())
            ]
        );
        assert!(vols(serde_json::json!({ "config": {} })).is_empty());
        for v in image_volumes(
            &serde_json::json!({ "config": { "Volumes": { "/x/Ünï": {}, "/y/__": {} } } }),
        ) {
            assert!(ikit_core::is_slug(&v.name), "{}", v.name);
        }
    }

    #[test]
    fn falls_back_to_the_builtins_volumes() {
        let none = serde_json::json!({ "config": {} });
        // valkey declares no VOLUME; its built-in keeps /data.
        let valkey = default_volumes("docker.io/valkey/valkey:9.2.2", Some(&none));
        assert_eq!(valkey[0].path, "/data");
        assert_eq!(
            default_volumes("library/postgres:19.0", None)[0].path,
            "/var/lib/postgresql"
        );
        // What the image declares wins over the built-in.
        let declared = serde_json::json!({ "config": { "Volumes": { "/srv/pg": {} } } });
        assert_eq!(
            default_volumes("postgres:19.0", Some(&declared))[0].path,
            "/srv/pg"
        );
        assert_eq!(
            default_volumes("redis:8.12.2", Some(&none))[0].path,
            "/data"
        );
        assert!(default_volumes("sockudo/sockudo:5.3.0", Some(&none)).is_empty());
    }

    #[test]
    fn parses_image_references() {
        let r = ImageRef::parse("postgres:16.6");
        assert_eq!(
            (r.registry.as_str(), r.repository.as_str(), r.tag.as_deref()),
            ("registry-1.docker.io", "library/postgres", Some("16.6"))
        );
        let r = ImageRef::parse("minio/minio:RELEASE.2024");
        assert_eq!(r.repository, "minio/minio");
        let r = ImageRef::parse("ghcr.io/acme/orders-api:1.4.2@sha256:abc");
        assert_eq!(
            (r.registry.as_str(), r.repository.as_str(), r.tag.as_deref()),
            ("ghcr.io", "acme/orders-api", Some("1.4.2"))
        );
        let r = ImageRef::parse("localhost:5000/api");
        assert_eq!((r.registry.as_str(), r.tag), ("localhost:5000", None));
        assert_eq!(
            ImageRef::with_tag("localhost:5000/api:1", "2"),
            "localhost:5000/api:2"
        );
        assert_eq!(ImageRef::with_tag("postgres", "17"), "postgres:17");
    }

    #[test]
    fn parses_auth_challenges_and_links() {
        let (realm, params) = parse_challenge(
            r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/postgres:pull""#,
        )
        .unwrap();
        assert_eq!(realm, "https://auth.docker.io/token");
        assert_eq!(
            params[1],
            (
                "scope".to_owned(),
                "repository:library/postgres:pull".to_owned()
            )
        );
        let link = reqwest::header::HeaderValue::from_static(
            r#"</v2/library/postgres/tags/list?last=17&n=1000>; rel="next""#,
        );
        assert_eq!(
            next_link(Some(&link)).as_deref(),
            Some("/v2/library/postgres/tags/list?last=17&n=1000")
        );
    }
}
