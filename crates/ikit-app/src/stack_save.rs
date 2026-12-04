//! Save as stack: a workload (and the workloads it links to) written down as a stack folder
//! that `ikit up` deploys again, anywhere, on the same versions:
//!
//! - `recipe.yaml`: a role per workload, every service pinned (`core@1.4.2`), the hooks
//!   people added, the values a deploy can't do without (required, no default) and an ask
//!   for each required secret ikit doesn't generate;
//! - `registry.yaml`: those services at exactly those versions, so another org has them;
//! - `scripts/`: the library scripts its hooks run, attached ones included.
//!
//! Optional values (`LOG_LEVEL=warn`) stay with each environment: they're set there.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ikit_core::recipe::{Ask, AskKind, AskScope, Recipe, RecipeHook, RecipeWorkload};
use ikit_core::registry::{Category, RegistryFile};
use ikit_core::{HookAction, Script};
use serde::Serialize;

use crate::{App, AppError, Result};

/// A stack worked out from workloads, before it is written.
#[derive(Debug, Clone, Serialize)]
pub struct SavedStack {
    pub recipe: Recipe,
    pub registry: RegistryFile,
    /// `(file under the stack folder, body)`.
    pub scripts: Vec<(String, String)>,
    /// What couldn't go into the stack, and why.
    pub skipped: Vec<String>,
    /// `service@version`s on a moving image tag (`:latest`) with no digest: a deploy gets
    /// whatever the tag points to then.
    pub moving: Vec<String>,
    /// `service@version`s pinned to their image's current digest while saving.
    pub pinned_now: Vec<String>,
}

impl SavedStack {
    /// `(file, text)` of everything the folder holds.
    pub fn files(&self) -> Result<Vec<(String, String)>> {
        let bad = |e: serde_yaml_ng::Error| AppError::Invalid(e.to_string());
        let mut out = vec![
            (
                "recipe.yaml".to_owned(),
                serde_yaml_ng::to_string(&self.recipe).map_err(bad)?,
            ),
            (
                "registry.yaml".to_owned(),
                serde_yaml_ng::to_string(&self.registry).map_err(bad)?,
            ),
        ];
        out.extend(self.scripts.iter().cloned());
        Ok(out)
    }

    /// Writes the folder; refuses one that already has a recipe unless `replace`.
    pub fn write(&self, dir: &Path, replace: bool) -> Result<Vec<PathBuf>> {
        if dir.join("recipe.yaml").exists() && !replace {
            return Err(AppError::Invalid(format!(
                "{} already holds a stack; pick another name or replace it",
                dir.display()
            )));
        }
        let io = |e: std::io::Error| AppError::Invalid(format!("{}: {e}", dir.display()));
        let mut written = Vec::new();
        for (file, text) in self.files()? {
            let path = dir.join(&file);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            std::fs::write(&path, text).map_err(io)?;
            written.push(path);
        }
        Ok(written)
    }
}

/// A role for a workload: its main kind of service (app, platform, data), unique.
fn role_of(services: &[ikit_core::ServiceInstance], taken: &[String]) -> String {
    let base = [Category::App, Category::Platform, Category::Data]
        .into_iter()
        .find(|c| services.iter().any(|s| s.group == *c))
        .map_or("main".to_owned(), |c| c.to_string());
    let mut role = base.clone();
    let mut n = 2;
    while taken.contains(&role) {
        role = format!("{base}-{n}");
        n += 1;
    }
    role
}

/// An ask's name for `service.VAR`: a-z, 0-9 and `_`.
fn ask_name(service: &str, var: &str) -> String {
    format!("{service}_{var}")
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn script_file(s: &Script) -> String {
    format!("scripts/{}.{}", s.name, s.interpreter.extension())
}

impl App {
    /// The stack `name` made from `workload` and, with `with_links`, the workloads it
    /// links to (deployed first).
    pub async fn stack_from_workload(
        &self,
        workload: &str,
        name: &str,
        description: &str,
        with_links: bool,
        pin_digests: bool,
    ) -> Result<SavedStack> {
        if !ikit_core::is_slug(name) {
            return Err(AppError::Invalid(format!(
                "stack name `{name}`: use {}",
                ikit_core::SLUG_RULE
            )));
        }
        let mut order = Vec::new();
        if with_links {
            order.extend(self.workload_links(workload).await?.links_to);
        }
        order.push(workload.to_owned());

        let mut skipped = Vec::new();
        let mut workloads = Vec::new();
        let mut asks: Vec<Ask> = Vec::new();
        let mut pinned: BTreeMap<String, BTreeSet<semver::Version>> = BTreeMap::new();
        let mut scripts: BTreeSet<String> = BTreeSet::new();
        let mut roles: Vec<String> = Vec::new();
        for wl in &order {
            let services = self.services_list(wl).await?;
            let role = role_of(&services, &roles);
            roles.push(role.clone());
            let mut groups: BTreeMap<Category, Vec<String>> = BTreeMap::new();
            let mut env: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
            for s in &services {
                if s.name != s.registry_service {
                    skipped.push(format!(
                        "{wl}: {} (an instance of {}: stacks run each service once)",
                        s.name, s.registry_service
                    ));
                    continue;
                }
                groups
                    .entry(s.group)
                    .or_default()
                    .push(format!("{}@{}", s.name, s.version));
                pinned
                    .entry(s.registry_service.clone())
                    .or_default()
                    .insert(s.version.clone());
                let (_, version) = self.service_show(wl, &s.name).await?;
                for var in &version.spec.env {
                    let needed = var.required
                        && var.default.is_none()
                        && var.from.is_none()
                        && var.generate.is_none();
                    if !needed {
                        continue;
                    }
                    let value = if var.secret {
                        let ask = ask_name(&s.name, &var.name);
                        if !asks.iter().any(|a| a.name == ask) {
                            asks.push(Ask {
                                name: ask.clone(),
                                kind: AskKind::Secret,
                                prompt: format!("{} {}", s.name, var.name),
                                scope: AskScope::Env,
                                default: None,
                                role: None,
                                label: None,
                                reuse: vec![format!("{}.{}", s.name, var.name)],
                            });
                        }
                        format!("{{{{{ask}}}}}")
                    } else if let Some(v) = s.env.get(&var.name) {
                        v.clone()
                    } else {
                        continue;
                    };
                    env.entry(s.name.clone())
                        .or_default()
                        .insert(var.name.clone(), value);
                }
            }
            let mut hooks = Vec::new();
            for h in self.hook_list(wl).await? {
                match &h.action {
                    HookAction::Script(a) => {
                        scripts.insert(a.script.clone());
                        // An attached hook attaches itself again where the stack runs.
                        if h.auto.is_none() {
                            hooks.push(RecipeHook {
                                name: h.name.clone(),
                                script: a.script.clone(),
                                phase: h.phase,
                                params: a.params.clone(),
                            });
                        }
                    }
                    _ => skipped.push(format!(
                        "{wl}: hook {} (only library-script hooks go into a stack)",
                        h.name
                    )),
                }
            }
            workloads.push(RecipeWorkload {
                role,
                groups,
                env,
                hooks,
                routes: Vec::new(),
            });
        }

        // A version on `:latest` without a digest isn't pinned: pin it to the image as it
        // is now, or say so.
        let (mut moving, mut pinned_now) = (Vec::new(), Vec::new());
        for (service, versions) in &pinned {
            let entry = self.registry_show(service).await?;
            for v in versions {
                let Some(rv) = entry.version(v) else { continue };
                if rv.digest.is_some() || !ikit_core::registry::is_moving_tag(&rv.image) {
                    continue;
                }
                let id = format!("{service}@{v}");
                if !pin_digests {
                    moving.push(id);
                    continue;
                }
                match self.registry_pin(service, v).await {
                    Ok(_) => pinned_now.push(id),
                    Err(e) => {
                        skipped.push(format!("{id}: couldn't pin its image ({e})"));
                        moving.push(id);
                    }
                }
            }
        }
        let mut registry = self.registry_export().await?;
        registry.services.retain(|s| pinned.contains_key(&s.name));
        for s in &mut registry.services {
            let keep = &pinned[&s.name];
            s.versions.retain(|v| keep.contains(&v.version));
        }
        let hosts: BTreeSet<String> = self
            .registry_logins()
            .await?
            .into_iter()
            .map(|l| l.host)
            .collect();
        let logins: Vec<String> = registry
            .services
            .iter()
            .flat_map(|s| &s.versions)
            .filter_map(|v| v.image.split_once('/').map(|(h, _)| h.to_owned()))
            .filter(|h| hosts.contains(h))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut files = Vec::new();
        for name in &scripts {
            let s = self.script_show(name).await?;
            files.push((script_file(&s), s.body));
        }
        let recipe = Recipe {
            name: name.to_owned(),
            description: if description.is_empty() {
                format!("Saved from {workload}")
            } else {
                description.to_owned()
            },
            registry: Some("registry.yaml".into()),
            scripts: files.iter().map(|(f, _)| f.clone()).collect(),
            logins,
            asks,
            generate: Vec::new(),
            workloads,
            checks: Vec::new(),
        };
        // What `ikit up` will read back.
        let text =
            serde_yaml_ng::to_string(&recipe).map_err(|e| AppError::Invalid(e.to_string()))?;
        Recipe::parse(&text).map_err(|e| AppError::Invalid(format!("the stack: {e}")))?;
        Ok(SavedStack {
            recipe,
            registry,
            scripts: files,
            skipped,
            moving,
            pinned_now,
        })
    }
}

#[cfg(test)]
mod tests {
    use ikit_core::Connection;
    use ikit_core::registry::Category;

    use crate::ServiceRequest;
    use crate::testing::app;

    fn req(registry: &str, env: &[(&str, &str)]) -> ServiceRequest {
        ServiceRequest {
            name: None,
            registry: registry.into(),
            constraint: "*".parse().unwrap(),
            group: Category::Data,
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            backends: Vec::new(),
        }
    }

    #[tokio::test]
    async fn pins_every_service_and_reads_back() {
        let (dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.services_add(wl, vec![req("redis", &[])]).await.unwrap();
        let s = app
            .stack_from_workload(wl, "demo", "", false, false)
            .await
            .unwrap();
        let w = &s.recipe.workloads[0];
        assert_eq!(w.role, "data");
        let redis = app.services_list(wl).await.unwrap()[0].version.to_string();
        assert_eq!(w.groups[&Category::Data], [format!("redis@{redis}")]);
        assert_eq!(s.registry.services.len(), 1, "only what it runs");
        assert_eq!(
            s.registry.services[0].versions.len(),
            1,
            "only that version"
        );

        let out = dir.path().join("stacks/demo");
        let files = s.write(&out, false).unwrap();
        assert!(files.iter().any(|f| f.ends_with("recipe.yaml")));
        let back = ikit_core::recipe::Recipe::parse(
            &std::fs::read_to_string(out.join("recipe.yaml")).unwrap(),
        )
        .unwrap();
        assert_eq!(back.workloads[0].groups, w.groups);
        assert!(s.write(&out, false).is_err(), "no overwrite by default");
        assert!(s.write(&out, true).is_ok());
        assert!(
            app.stack_from_workload(wl, "Bad Name", "", false, false)
                .await
                .is_err()
        );
    }
}
