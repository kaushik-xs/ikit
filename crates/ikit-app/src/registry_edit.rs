//! In-place edits of registry services and versions (`ikit registry set` / `version set`).

use std::collections::{BTreeMap, BTreeSet};

use ikit_core::registry::{EnvVar, Port, ServiceDef, VersionDef, Volume};
use ikit_core::{Category, Dependency, Need, RegistryEntry, RegistryVersion};
use semver::Version;
use serde::Serialize;

use crate::services::split_env;
use crate::{App, AppError, Result};

/// Changes to a service's metadata. `None` leaves a field alone; `Some(None)` clears it.
#[derive(Debug, Clone, Default)]
pub struct ServiceChanges {
    pub display_name: Option<Option<String>>,
    pub description: Option<Option<String>>,
    pub owner: Option<Option<String>>,
    pub homepage: Option<Option<String>>,
    /// Logo URL; `Some(None)` clears it.
    pub icon: Option<Option<String>>,
    pub category: Option<Category>,
    /// Replaces all tags.
    pub tags: Option<Vec<String>>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
}

impl ServiceChanges {
    pub fn is_empty(&self) -> bool {
        self.display_name.is_none()
            && self.description.is_none()
            && self.owner.is_none()
            && self.homepage.is_none()
            && self.icon.is_none()
            && self.category.is_none()
            && self.tags.is_none()
            && self.add_tags.is_empty()
            && self.remove_tags.is_empty()
    }
}

/// Changes to an existing version. Spec entries are upserted by key: env vars by name,
/// ports by container port, volumes by name, dependencies by service.
#[derive(Debug, Clone, Default)]
pub struct VersionChanges {
    pub image: Option<String>,
    /// `Some(None)` clears the digest.
    pub digest: Option<Option<String>>,
    pub release_notes: Option<Option<String>>,
    /// Hide from `latest` and ranges (pinned services keep working).
    pub deprecated: Option<bool>,
    pub ports: Vec<Port>,
    pub env: Vec<EnvVar>,
    pub volumes: Vec<Volume>,
    pub depends_on: Vec<Dependency>,
    /// Resources, upserted by name.
    pub needs: Vec<Need>,
    /// `Some(vec![])` clears the command override.
    pub command: Option<Vec<String>>,
    /// `Some(None)` clears the replica count.
    pub replicas: Option<Option<u32>>,
    pub remove_ports: Vec<u16>,
    pub remove_env: Vec<String>,
    /// Env vars to mark (true) or unmark as left alone by `ikit registry wire`
    /// ([`ikit_core::EnvVar::keep`]); a var the version lacks is skipped.
    pub keep: Vec<(String, bool)>,
    pub remove_volumes: Vec<String>,
    pub remove_depends_on: Vec<String>,
    pub remove_needs: Vec<String>,
    /// Env var descriptions by name; "" clears one. The var must be there after `env`.
    pub env_descriptions: BTreeMap<String, String>,
}

impl VersionChanges {
    /// Whether it changes nothing but env vars, which [`App::registry_env_update`] can
    /// carry on to later versions.
    pub fn env_only(&self) -> bool {
        Self {
            env: vec![],
            remove_env: vec![],
            env_descriptions: BTreeMap::new(),
            ..self.clone()
        }
        .is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.image.is_none()
            && self.digest.is_none()
            && self.release_notes.is_none()
            && self.deprecated.is_none()
            && self.command.is_none()
            && self.replicas.is_none()
            && self.ports.is_empty()
            && self.env.is_empty()
            && self.volumes.is_empty()
            && self.depends_on.is_empty()
            && self.remove_ports.is_empty()
            && self.remove_env.is_empty()
            && self.keep.is_empty()
            && self.remove_volumes.is_empty()
            && self.remove_depends_on.is_empty()
            && self.needs.is_empty()
            && self.remove_needs.is_empty()
            && self.env_descriptions.is_empty()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionUpdate {
    pub version: RegistryVersion,
    /// Workload services (`workload/service`) running this version; their specs were rewritten.
    pub affected: Vec<String>,
}

/// A version's new definition, checked and ready to write.
struct PlannedVersion {
    def: VersionDef,
    /// The env it declared before, for the history.
    old_env: Vec<ikit_core::registry::EnvVar>,
    affected: Vec<String>,
    workloads: BTreeSet<String>,
}

fn nothing_to_change() -> AppError {
    AppError::Invalid("nothing to change; pass at least one option (see --help)".to_owned())
}

/// Inserts `item`, replacing an existing one with the same key.
fn upsert<T, K: PartialEq>(items: &mut Vec<T>, item: T, key: impl Fn(&T) -> K) {
    match items.iter().position(|i| key(i) == key(&item)) {
        Some(i) => items[i] = item,
        None => items.push(item),
    }
}

/// Removes the items with `keys`; every key must match something.
fn remove<T, K: PartialEq + std::fmt::Display>(
    items: &mut Vec<T>,
    keys: &[K],
    what: &str,
    key: impl Fn(&T) -> K,
) -> Result<()> {
    for k in keys {
        let before = items.len();
        items.retain(|i| key(i) != *k);
        if items.len() == before {
            return Err(AppError::Invalid(format!("no {what} `{k}` to remove")));
        }
    }
    Ok(())
}

impl App {
    pub async fn registry_update(
        &self,
        name: &str,
        changes: ServiceChanges,
    ) -> Result<RegistryEntry> {
        if changes.is_empty() {
            return Err(nothing_to_change());
        }
        let entry = self.registry_show(name).await?;
        let mut def = ServiceDef::from(&entry);
        let ServiceChanges {
            display_name,
            description,
            owner,
            homepage,
            icon,
            category,
            tags,
            add_tags,
            remove_tags,
        } = changes;
        if let Some(v) = display_name {
            def.display_name = v;
        }
        if let Some(v) = description {
            def.description = v;
        }
        if let Some(v) = owner {
            def.owner = v;
        }
        if let Some(v) = icon {
            def.icon = v;
        }
        if let Some(v) = homepage {
            def.homepage = v;
        }
        if let Some(v) = category {
            def.category = v;
        }
        if let Some(v) = tags {
            def.tags = v;
        }
        def.tags.extend(add_tags);
        def.tags
            .retain(|t| !remove_tags.contains(t) && !t.trim().is_empty());
        let mut seen = BTreeSet::new();
        def.tags.retain(|t| seen.insert(t.clone()));

        def.validate()?;
        self.store.registry().update_service(&def).await?;
        self.registry_show(name).await
    }

    /// Edits an existing version in place. Refused if the result would no longer accept the
    /// env values of a workload service running this version.
    pub async fn registry_version_update(
        &self,
        name: &str,
        version: &Version,
        changes: VersionChanges,
    ) -> Result<VersionUpdate> {
        if changes.is_empty() {
            return Err(nothing_to_change());
        }
        let entry = self.registry_show(name).await?;
        let planned = self.plan_version(&entry, version, changes).await?;
        let mut done = self
            .commit_versions(name, vec![(version.clone(), planned)])
            .await?;
        Ok(done.remove(0))
    }

    /// Changes env vars of `version` and, with `onward`, of every later version too (by
    /// semver, deprecated ones included), so a var added now isn't lost on the next
    /// upgrade. Removing a var later versions don't have skips them. Every version is
    /// checked before any is written: a change one of them refuses changes none.
    pub async fn registry_env_update(
        &self,
        name: &str,
        version: &Version,
        changes: VersionChanges,
        onward: bool,
    ) -> Result<Vec<VersionUpdate>> {
        if changes.is_empty() {
            return Err(nothing_to_change());
        }
        if onward && !changes.env_only() {
            return Err(AppError::Invalid(
                "only env var changes can go to later versions too; change the rest one version at a time"
                    .to_owned(),
            ));
        }
        let entry = self.registry_show(name).await?;
        if entry.version(version).is_none() {
            return Err(AppError::NotFound(format!("{name}@{version}")));
        }
        let mut targets: Vec<&Version> = vec![version];
        if onward {
            let mut later: Vec<&Version> = entry
                .versions
                .iter()
                .map(|v| &v.version)
                .filter(|v| *v > version)
                .collect();
            later.sort();
            targets.extend(later);
        }
        let mut planned = Vec::new();
        for (i, v) in targets.into_iter().enumerate() {
            let mut c = changes.clone();
            if i > 0 {
                // Later versions take what applies to them: removals of vars they have,
                // descriptions of vars they end up with.
                let stored = entry.version(v).expect("listed above");
                c.remove_env.retain(|n| stored.spec.env_var(n).is_some());
                c.env_descriptions.retain(|n, _| {
                    stored.spec.env_var(n).is_some() || c.env.iter().any(|e| &e.name == n)
                });
                if c.is_empty() {
                    continue;
                }
            }
            let p = self.plan_version(&entry, v, c).await.map_err(|e| match e {
                AppError::Invalid(msg) if i > 0 => AppError::Invalid(format!("{name}@{v}: {msg}")),
                e => e,
            })?;
            planned.push((v.clone(), p));
        }
        self.commit_versions(name, planned).await
    }

    /// `version`'s definition after `changes`, checked against the services running it.
    async fn plan_version(
        &self,
        entry: &RegistryEntry,
        version: &Version,
        changes: VersionChanges,
    ) -> Result<PlannedVersion> {
        let name = entry.service.name.as_str();
        let stored = entry
            .version(version)
            .ok_or_else(|| AppError::NotFound(format!("{name}@{version}")))?;

        let mut def = VersionDef {
            digest: stored.digest.clone(),
            deprecated: stored.deprecated,
            release_notes: stored.release_notes.clone(),
            ..VersionDef::new(
                stored.version.clone(),
                stored.image.clone(),
                stored.spec.clone(),
            )
        };
        let c = changes;
        if let Some(image) = c.image {
            def.image = image;
        }
        if let Some(digest) = c.digest {
            def.digest = digest;
        }
        if let Some(notes) = c.release_notes {
            def.release_notes = notes;
        }
        if let Some(deprecated) = c.deprecated {
            def.deprecated = deprecated;
        }
        if let Some(command) = c.command {
            def.command = command;
        }
        if let Some(replicas) = c.replicas {
            def.replicas = replicas;
        }

        remove(&mut def.env, &c.remove_env, "env var", |e| e.name.clone())?;
        remove(&mut def.ports, &c.remove_ports, "port", |p| p.container)?;
        remove(&mut def.volumes, &c.remove_volumes, "volume", |v| {
            v.name.clone()
        })?;
        remove(
            &mut def.depends_on,
            &c.remove_depends_on,
            "dependency on",
            |d| d.name.clone(),
        )?;
        remove(&mut def.needs, &c.remove_needs, "resource", |n| {
            n.name.clone()
        })?;
        for n in c.needs {
            upsert(&mut def.needs, n, |n| n.name.clone());
        }
        for mut var in c.env {
            // Keep schema details the flags cannot express.
            if let Some(existing) = def.env.iter().find(|e| e.name == var.name) {
                var.description = var.description.or_else(|| existing.description.clone());
                var.from = var.from.or_else(|| existing.from.clone());
                if var.allowed.is_empty() {
                    var.allowed = existing.allowed.clone();
                }
                // A generated secret stays generated when its other details change.
                if var.secret {
                    var.generate = var.generate.or(existing.generate);
                }
                // Left alone by wiring until `keep` says otherwise.
                var.keep = var.keep || existing.keep;
            }
            upsert(&mut def.env, var, |e| e.name.clone());
        }
        for (var, on) in c.keep {
            if let Some(e) = def.env.iter_mut().find(|e| e.name == var) {
                e.keep = on;
            }
        }
        for (var, text) in c.env_descriptions {
            let Some(e) = def.env.iter_mut().find(|e| e.name == var) else {
                return Err(AppError::Invalid(format!(
                    "{name}@{version} has no env var `{var}` to describe"
                )));
            };
            let text = text.trim();
            e.description = (!text.is_empty()).then(|| text.to_owned());
        }
        for p in c.ports {
            upsert(&mut def.ports, p, |p| p.container);
        }
        for v in c.volumes {
            upsert(&mut def.volumes, v, |v| v.name.clone());
        }
        for d in c.depends_on {
            upsert(&mut def.depends_on, d, |d| d.name.clone());
        }

        let mut check = ServiceDef::from(entry);
        check.versions = vec![def.clone()];
        check.validate()?;

        // Every workload service on this version must still be valid under the new spec.
        let spec = def.spec();
        let mut affected = Vec::new();
        let mut broken = Vec::new();
        let mut workloads = BTreeSet::new();
        for usage in self
            .registry_usage(name)
            .await?
            .into_iter()
            .filter(|u| &u.version == version)
        {
            let services = self.services_list(&usage.workload).await?;
            let Some(instance) = services.iter().find(|s| s.name == usage.service) else {
                continue;
            };
            let mut env = instance.env.clone();
            for key in &instance.secret_env {
                env.insert(key.clone(), "<secret>".to_owned());
            }
            let label = format!("{}/{}", usage.workload, usage.service);
            if let Err(e) = split_env(&usage.service, &spec, env) {
                broken.push(format!("{label}: {e}"));
            }
            affected.push(label);
            workloads.insert(usage.workload);
        }
        if !broken.is_empty() {
            return Err(AppError::Invalid(format!(
                "this change would break services running {name}@{version}:\n  {}\nAdd a new version instead, or fix them with `ikit svc set` first",
                broken.join("\n  ")
            )));
        }
        Ok(PlannedVersion {
            def,
            old_env: stored.spec.env.clone(),
            affected,
            workloads,
        })
    }

    /// Writes planned versions, then rewrites the specs of the workloads running them.
    async fn commit_versions(
        &self,
        name: &str,
        planned: Vec<(Version, PlannedVersion)>,
    ) -> Result<Vec<VersionUpdate>> {
        let mut workloads = BTreeSet::new();
        let mut entries = Vec::new();
        for (version, p) in &planned {
            workloads.extend(p.workloads.iter().cloned());
            entries.extend(
                ikit_core::env_history::image_changes(&p.old_env, &p.def.env)
                    .into_iter()
                    .map(|d| ikit_core::env_history::EnvChangeEntry {
                        workload: None,
                        service: None,
                        registry: name.to_owned(),
                        version: version.to_string(),
                        name: d.name,
                        change: d.change,
                        secret: d.secret,
                        old_value: d.old_value,
                        new_value: d.new_value,
                        detail: d.detail,
                    }),
            );
        }
        // Every version at once, with its history: a failure writes none.
        let defs: Vec<VersionDef> = planned.iter().map(|(_, p)| p.def.clone()).collect();
        let batch = crate::env_history::batch_id();
        self.store
            .registry()
            .update_versions(
                name,
                &defs,
                (!entries.is_empty()).then_some(ikit_state::EnvHistoryWrite {
                    batch: &batch,
                    actor: self.actor(),
                    entries: &entries,
                }),
            )
            .await?;
        for wl in &workloads {
            self.write_spec(wl).await?;
            // The registry change is written; a secret that fails here is generated by apply.
            match self.fill_missing_generated(wl).await {
                Ok(made) if !made.is_empty() => {
                    tracing::info!("{wl}: generated {}", made.join(", "))
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("{wl}: generating new secrets: {e}"),
            }
        }
        let entry = self.registry_show(name).await?;
        planned
            .into_iter()
            .map(|(version, p)| {
                let version = entry
                    .version(&version)
                    .cloned()
                    .ok_or_else(|| AppError::NotFound(format!("{name}@{version}")))?;
                Ok(VersionUpdate {
                    version,
                    affected: p.affected,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ikit_core::Connection;

    use super::*;
    use crate::ServiceRequest;
    use crate::testing::app;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[tokio::test]
    async fn update_service_metadata_and_tags() {
        let (_dir, app, _) = app().await;
        let changes = ServiceChanges {
            description: Some(Some("Postgres, the database".into())),
            homepage: Some(None),
            add_tags: vec!["oltp".into(), "sql".into()],
            remove_tags: vec!["database".into()],
            ..Default::default()
        };
        let entry = app.registry_update("postgres", changes).await.unwrap();
        assert_eq!(
            entry.service.description.as_deref(),
            Some("Postgres, the database")
        );
        assert_eq!(entry.service.homepage, None);
        assert_eq!(entry.service.tags, ["sql", "oltp"]);
        assert!(matches!(
            app.registry_update("postgres", ServiceChanges::default())
                .await,
            Err(AppError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn icons_are_set_cleared_and_survive_export_and_import() {
        let (_dir, app, _) = app().await;
        let logo = "https://cdn.example/postgres.png";
        let set = ServiceChanges {
            icon: Some(Some(logo.into())),
            ..Default::default()
        };
        let entry = app.registry_update("postgres", set).await.unwrap();
        assert_eq!(entry.service.icon.as_deref(), Some(logo));

        // Exported YAML carries it, and importing that file into another org keeps it.
        let file = app.registry_export().await.unwrap();
        let yaml = serde_yaml_ng::to_string(&file).unwrap();
        assert!(yaml.contains(&format!("icon: {logo}")), "{yaml}");
        let (_dir2, other, _) = crate::testing::app().await;
        let back: ikit_core::registry::RegistryFile = serde_yaml_ng::from_str(&yaml).unwrap();
        other
            .registry_import(&back, ikit_core::registry::ImportMode::Merge)
            .await
            .unwrap();
        assert_eq!(
            other
                .registry_show("postgres")
                .await
                .unwrap()
                .service
                .icon
                .as_deref(),
            Some(logo)
        );

        let clear = ServiceChanges {
            icon: Some(None),
            ..Default::default()
        };
        let entry = app.registry_update("postgres", clear).await.unwrap();
        assert_eq!(entry.service.icon, None);
    }

    #[tokio::test]
    async fn update_version_upserts_spec_entries() {
        let (_dir, app, _) = app().await;
        let changes = VersionChanges {
            image: Some("postgres:16.6-alpine".into()),
            env: vec![EnvVar {
                name: "POSTGRES_DB".into(),
                default: Some("main".into()),
                ..Default::default()
            }],
            ports: vec![Port {
                container: 5433,
                name: Some("alt".into()),
                protocol: Default::default(),
                public: false,
            }],
            remove_volumes: vec!["data".into()],
            ..Default::default()
        };
        let update = app
            .registry_version_update("postgres", &v("16.6.0"), changes)
            .await
            .unwrap();
        let spec = &update.version.spec;
        assert_eq!(update.version.image, "postgres:16.6-alpine");
        assert_eq!(
            spec.env_var("POSTGRES_DB").unwrap().default.as_deref(),
            Some("main")
        );
        assert_eq!(spec.env.len(), 3, "replaced in place, not duplicated");
        assert_eq!(spec.ports.len(), 2);
        assert!(spec.volumes.is_empty());

        let deprecate = VersionChanges {
            deprecated: Some(true),
            ..Default::default()
        };
        let update = app
            .registry_version_update("postgres", &v("16.6.0"), deprecate)
            .await
            .unwrap();
        assert!(update.version.deprecated);
        assert_eq!(
            update.version.image, "postgres:16.6-alpine",
            "other fields untouched"
        );

        let missing = VersionChanges {
            remove_env: vec!["NOPE".into()],
            ..Default::default()
        };
        assert!(matches!(
            app.registry_version_update("postgres", &v("16.6.0"), missing)
                .await,
            Err(AppError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn version_update_protects_running_services() {
        let (_dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let env = BTreeMap::from([
            ("POSTGRES_PASSWORD".to_owned(), "pw".to_owned()),
            ("POSTGRES_DB".to_owned(), "orders".to_owned()),
        ]);
        let req = ServiceRequest {
            name: None,
            registry: "postgres".into(),
            constraint: "16".parse().unwrap(),
            group: Category::Data,
            env,
            backends: Vec::new(),
        };
        app.services_add("dev-wl-acme-00001", vec![req])
            .await
            .unwrap();

        // Removing a var the service sets, or adding a new required one, is refused.
        let remove_db = VersionChanges {
            remove_env: vec!["POSTGRES_DB".into()],
            ..Default::default()
        };
        let err = app
            .registry_version_update("postgres", &v("16.6.0"), remove_db)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("dev-wl-acme-00001/postgres"),
            "{err}"
        );
        let new_required = VersionChanges {
            env: vec![EnvVar {
                name: "PGTZ".into(),
                required: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(
            app.registry_version_update("postgres", &v("16.6.0"), new_required)
                .await
                .is_err()
        );

        // A compatible change goes through and rewrites the workload spec.
        let image = VersionChanges {
            image: Some("postgres:16.6-bookworm".into()),
            ..Default::default()
        };
        let update = app
            .registry_version_update("postgres", &v("16.6.0"), image)
            .await
            .unwrap();
        assert_eq!(update.affected, ["dev-wl-acme-00001/postgres"]);
        let spec = std::fs::read_to_string(app.org().workload_spec("dev-wl-acme-00001")).unwrap();
        assert!(spec.contains("postgres:16.6-bookworm"), "{spec}");
    }

    async fn with_versions(app: &App, versions: &[&str]) {
        for ver in versions {
            let add = crate::registry::AddVersion {
                version: v(ver),
                image: format!("redis:{ver}"),
                digest: None,
                release_notes: None,
                spec: None,
                copy_from: None,
            };
            app.registry_version_add("redis", add).await.unwrap();
        }
    }

    fn var(name: &str, default: Option<&str>) -> EnvVar {
        EnvVar {
            name: name.into(),
            default: default.map(Into::into),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn env_changes_carry_on_to_later_versions_only() {
        let (_dir, app, _) = app().await;
        let first = app.registry_show("redis").await.unwrap().versions[0]
            .version
            .clone();
        with_versions(&app, &["99.1.0", "99.2.0"]).await;
        let changes = VersionChanges {
            env: vec![var("LOG_LEVEL", Some("info"))],
            env_descriptions: BTreeMap::from([("LOG_LEVEL".into(), "How chatty".into())]),
            ..Default::default()
        };
        let done = app
            .registry_env_update("redis", &v("99.1.0"), changes, true)
            .await
            .unwrap();
        let changed: Vec<String> = done.iter().map(|u| u.version.version.to_string()).collect();
        assert_eq!(changed, ["99.1.0", "99.2.0"]);
        let entry = app.registry_show("redis").await.unwrap();
        for ver in ["99.1.0", "99.2.0"] {
            let e = entry
                .version(&v(ver))
                .unwrap()
                .spec
                .env_var("LOG_LEVEL")
                .cloned()
                .unwrap();
            assert_eq!(e.default.as_deref(), Some("info"));
            assert_eq!(e.description.as_deref(), Some("How chatty"));
        }
        assert!(
            entry
                .version(&first)
                .unwrap()
                .spec
                .env_var("LOG_LEVEL")
                .is_none(),
            "older untouched"
        );

        // Removing it from the first carries on too; a later version without it is skipped.
        let only_first = VersionChanges {
            remove_env: vec!["LOG_LEVEL".into()],
            ..Default::default()
        };
        app.registry_env_update("redis", &v("99.2.0"), only_first, false)
            .await
            .unwrap();
        let remove = VersionChanges {
            remove_env: vec!["LOG_LEVEL".into()],
            ..Default::default()
        };
        let done = app
            .registry_env_update("redis", &v("99.1.0"), remove, true)
            .await
            .unwrap();
        assert_eq!(done.len(), 1);

        // Only env changes carry on.
        let image = VersionChanges {
            image: Some("redis:x".into()),
            ..Default::default()
        };
        assert!(matches!(
            app.registry_env_update("redis", &v("99.1.0"), image, true)
                .await,
            Err(AppError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn a_refused_later_version_changes_none() {
        let (_dir, app, _) = app().await;
        with_versions(&app, &["99.1.0", "99.2.0"]).await;
        // A describing a var it doesn't have is refused outright.
        let nope = VersionChanges {
            env_descriptions: BTreeMap::from([("NOPE".into(), "x".into())]),
            ..Default::default()
        };
        assert!(
            app.registry_env_update("redis", &v("99.1.0"), nope, true)
                .await
                .is_err()
        );
        let changes = VersionChanges {
            env: vec![var("A", None)],
            ..Default::default()
        };
        app.registry_env_update("redis", &v("99.1.0"), changes, true)
            .await
            .unwrap();
        // A removal one version refuses (it has a service on it) stops all of them.
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let req = ServiceRequest {
            name: None,
            registry: "redis".into(),
            constraint: "=99.2.0".parse().unwrap(),
            group: Category::Data,
            env: BTreeMap::from([("A".to_owned(), "set".to_owned())]),
            backends: Vec::new(),
        };
        app.services_add("dev-wl-acme-00001", vec![req])
            .await
            .unwrap();
        let remove = VersionChanges {
            remove_env: vec!["A".into()],
            ..Default::default()
        };
        let err = app
            .registry_env_update("redis", &v("99.1.0"), remove, true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("99.2.0"), "{err}");
        let entry = app.registry_show("redis").await.unwrap();
        assert!(
            entry
                .version(&v("99.1.0"))
                .unwrap()
                .spec
                .env_var("A")
                .is_some(),
            "unchanged"
        );
    }

    #[tokio::test]
    async fn a_generated_secret_stays_generated() {
        let (_dir, app, _) = app().await;
        with_versions(&app, &["99.1.0"]).await;
        let gen_ = VersionChanges {
            env: vec![EnvVar {
                name: "TOKEN".into(),
                secret: true,
                generate: Some(ikit_core::Generate::Hex32),
                ask: None,
                ask_key: None,
                ask_scope: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        app.registry_env_update("redis", &v("99.1.0"), gen_, false)
            .await
            .unwrap();
        let edit = VersionChanges {
            env: vec![EnvVar {
                name: "TOKEN".into(),
                secret: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let done = app
            .registry_env_update("redis", &v("99.1.0"), edit, false)
            .await
            .unwrap();
        assert_eq!(
            done[0].version.spec.env_var("TOKEN").unwrap().generate,
            Some(ikit_core::Generate::Hex32)
        );
    }

    #[tokio::test]
    async fn pinning_one_version_unpins_the_others() {
        let (_dir, app, _) = app().await;
        with_versions(&app, &["7.2.0", "7.4.0", "8.0.0"]).await;
        let pin = |d: &str| VersionChanges {
            digest: Some(Some(format!("sha256:{d}"))),
            ..Default::default()
        };
        for (ver, d) in [("7.2.0", "aa"), ("7.4.0", "bb"), ("8.0.0", "cc")] {
            app.registry_version_update("redis", &v(ver), pin(d))
                .await
                .unwrap();
        }
        let unpinned = app
            .registry_unpin_others("redis", &v("8.0.0"))
            .await
            .unwrap();
        assert_eq!(unpinned, [v("7.4.0"), v("7.2.0")]);
        let entry = app.registry_show("redis").await.unwrap();
        let digests: Vec<_> = entry
            .versions
            .iter()
            .filter(|x| x.digest.is_some())
            .map(|x| x.version.to_string())
            .collect();
        assert_eq!(digests, ["8.0.0"]);
        // Nothing left to unpin the second time.
        assert!(
            app.registry_unpin_others("redis", &v("8.0.0"))
                .await
                .unwrap()
                .is_empty()
        );
    }
}
