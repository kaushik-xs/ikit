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

use ikit_core::RouteOrigin;
use ikit_core::recipe::{Ask, AskKind, AskScope, Recipe, RecipeHook, RecipeRoute, RecipeWorkload};
use ikit_core::registry::EnvVar;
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
    /// Changes how the question `name` is asked: its prompt and whether it's asked once for
    /// every env of the org. An unknown name is an error.
    pub fn edit_ask(
        &mut self,
        name: &str,
        prompt: Option<&str>,
        scope: Option<AskScope>,
    ) -> Result<()> {
        let ask = self
            .recipe
            .asks
            .iter_mut()
            .find(|a| a.name == name)
            .ok_or_else(|| AppError::NotFound(format!("question `{name}` in the stack")))?;
        if let Some(p) = prompt {
            let p = p.trim();
            if p.is_empty() || p.len() > 120 || p.contains(|c: char| c.is_control()) {
                return Err(AppError::Invalid(format!(
                    "question `{name}`: a prompt is one line of up to 120 characters"
                )));
            }
            ask.prompt = p.to_owned();
        }
        if let Some(s) = scope {
            ask.scope = s;
        }
        Ok(())
    }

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

/// Whether a saved stack asks for `var`: everything a person supplies (required without a
/// default, or marked with `ask`/`ask_key`), never copied, since a value from this env (a URL,
/// a host) would be wrong in the next. ikit fills `from:` and generated vars itself.
fn asked(var: &EnvVar) -> bool {
    if var.from.is_some() || var.generate.is_some() {
        return false;
    }
    // `ask_key` alone also marks one: `ask` would put it on the console's First login form.
    (var.required && var.default.is_none()) || var.ask.is_some() || var.ask_key.is_some()
}

/// The question for `service`'s `var`: its registry `ask_key` (shared by every var that takes
/// the same answer), else `<service>_<var>`. Kept a valid, non-reserved ask name.
fn ask_name_for(service: &str, var: &EnvVar) -> String {
    let name = match &var.ask_key {
        Some(k) => ask_name(k, "").trim_end_matches('_').to_owned(),
        None => ask_name(service, &var.name),
    };
    let name = match name.starts_with(|c: char| c.is_ascii_lowercase()) {
        true => name,
        false => format!("v_{name}"),
    };
    match ["scheme", "port", "secure", "egress"].contains(&name.as_str()) {
        true => format!("{name}_value"),
        false => name,
    }
}

/// The word in `host` that names this domain, used to suggest the others from one answer:
/// `ui` for `qa-ui.acme.dev`, `api` for `api.acme.dev`; else the service.
fn domain_label(host: &str, service: &str) -> String {
    host.split('.')
        .next()
        .and_then(|first| first.rsplit('-').next())
        .filter(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or(service)
        .to_ascii_lowercase()
}

fn script_file(s: &Script) -> String {
    format!("scripts/{}.{}", s.name, s.interpreter.extension())
}

/// A stack saved in the org (`stacks/<name>/`), as `ikit stack list` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct OrgStack {
    pub name: String,
    pub description: String,
    /// The workload it was saved from, when the recipe says.
    pub saved_from: Option<String>,
    /// The folder `ikit up` takes.
    pub dir: PathBuf,
    pub roles: Vec<String>,
    /// `service@version`s, every workload's.
    pub services: Vec<String>,
}

impl App {
    /// The folder of the org's stack `name` (which may not exist yet).
    pub fn stack_dir(&self, name: &str) -> Result<PathBuf> {
        if !ikit_core::is_slug(name) {
            return Err(AppError::Invalid(format!(
                "stack name `{name}`: use {}",
                ikit_core::SLUG_RULE
            )));
        }
        Ok(self.org().stacks_dir().join(name))
    }

    /// The stacks saved in the org, by name. A folder whose recipe can't be read is left
    /// out (and logged).
    pub fn stacks(&self) -> Result<Vec<OrgStack>> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(self.org().stacks_dir()) else {
            return Ok(out);
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let file = e.path().join("recipe.yaml");
            if !ikit_core::is_slug(&name) || !file.is_file() {
                continue;
            }
            let recipe = match std::fs::read_to_string(&file)
                .map_err(|e| e.to_string())
                .and_then(|t| Recipe::parse(&t).map_err(|e| e.to_string()))
            {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!("{}: {err}", file.display());
                    continue;
                }
            };
            out.push(OrgStack {
                name,
                description: recipe.description.clone(),
                saved_from: recipe.saved_from.clone(),
                dir: e.path(),
                roles: recipe.workloads.iter().map(|w| w.role.clone()).collect(),
                services: recipe
                    .workloads
                    .iter()
                    .flat_map(|w| w.groups.values().flatten().cloned())
                    .collect(),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Copies the stack folder `src` (e.g. one saved with `--dir`) into the org's stacks,
    /// under its recipe's name. Only what a saved stack holds is taken: `recipe.yaml`,
    /// `registry.yaml` and `scripts/<name>.<sh|py|sql>`; a recipe that points anywhere else
    /// is refused, as is a name the org already has unless `replace`.
    pub fn import_stack(&self, src: &Path, replace: bool) -> Result<OrgStack> {
        let bad = |m: String| AppError::Invalid(format!("{}: {m}", src.display()));
        let text = std::fs::read_to_string(src.join("recipe.yaml"))
            .map_err(|e| bad(format!("recipe.yaml: {e}")))?;
        let recipe = Recipe::parse(&text).map_err(|e| bad(e.to_string()))?;
        let dir = self.stack_dir(&recipe.name)?;
        if dir.join("recipe.yaml").exists() && !replace {
            return Err(AppError::Invalid(format!(
                "the org already has a stack called {}; pass --replace to replace it",
                recipe.name
            )));
        }
        let mut files = vec!["recipe.yaml".to_owned()];
        match recipe.registry.as_deref() {
            None => {}
            Some("registry.yaml") => files.push("registry.yaml".into()),
            Some(other) => return Err(bad(format!("registry `{other}`: use registry.yaml"))),
        }
        for s in &recipe.scripts {
            let ok = s
                .strip_prefix("scripts/")
                .and_then(|f| f.rsplit_once('.'))
                .is_some_and(|(n, ext)| {
                    ikit_core::is_slug(n) && matches!(ext, "sh" | "py" | "sql")
                });
            if !ok {
                return Err(bad(format!("script `{s}`: use scripts/<name>.<sh|py|sql>")));
            }
            files.push(s.clone());
        }
        // Read everything first, so a missing file leaves the org as it was.
        let bodies = files
            .iter()
            .map(|f| std::fs::read(src.join(f)).map_err(|e| bad(format!("{f}: {e}"))))
            .collect::<Result<Vec<_>>>()?;
        let io = |e: std::io::Error| AppError::Invalid(format!("{}: {e}", dir.display()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(io)?;
        }
        for (f, body) in files.iter().zip(bodies) {
            let path = dir.join(f);
            std::fs::create_dir_all(path.parent().expect("in the stack folder")).map_err(io)?;
            std::fs::write(path, body).map_err(io)?;
        }
        self.stacks()?
            .into_iter()
            .find(|s| s.name == recipe.name)
            .ok_or_else(|| AppError::NotFound(format!("stack `{}`", recipe.name)))
    }

    /// Deletes the org's stack `name`. Workloads launched from it are not touched.
    pub fn remove_stack(&self, name: &str) -> Result<()> {
        let dir = self.stack_dir(name)?;
        if !dir.join("recipe.yaml").is_file() {
            return Err(AppError::NotFound(format!("stack `{name}`")));
        }
        std::fs::remove_dir_all(&dir)
            .map_err(|e| AppError::Invalid(format!("{}: {e}", dir.display())))
    }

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
                // A second copy runs under its own name: `web-admin=web@1.4.2`.
                let entry = match s.name == s.registry_service {
                    true => format!("{}@{}", s.name, s.version),
                    false => format!("{}={}@{}", s.name, s.registry_service, s.version),
                };
                groups.entry(s.group).or_default().push(entry);
                pinned
                    .entry(s.registry_service.clone())
                    .or_default()
                    .insert(s.version.clone());
                let (_, version) = self.service_show(wl, &s.name).await?;
                for var in &version.spec.env {
                    if !asked(var) {
                        continue;
                    }
                    let name = ask_name_for(&s.name, var);
                    let used = format!("{}.{}", s.name, var.name);
                    let current = s.env.get(&var.name).filter(|v| !v.is_empty());
                    match asks.iter_mut().find(|a| a.name == name) {
                        Some(a) => {
                            if var.secret {
                                a.kind = AskKind::Secret;
                                a.example = None;
                            }
                            // The var that says how to ask wins over one that doesn't.
                            if let Some(p) = &var.ask {
                                a.prompt = p.clone();
                            }
                            if let Some(scope) = var.ask_scope {
                                a.scope = scope;
                            }
                            a.reuse.push(used);
                        }
                        None => asks.push(Ask {
                            name: name.clone(),
                            kind: if var.secret {
                                AskKind::Secret
                            } else {
                                AskKind::Text
                            },
                            prompt: var
                                .ask
                                .clone()
                                .unwrap_or_else(|| format!("{} {}", s.name, var.name)),
                            scope: var.ask_scope.unwrap_or_default(),
                            default: None,
                            role: None,
                            label: None,
                            reuse: vec![used],
                            example: current.filter(|_| !var.secret).cloned(),
                        }),
                    }
                    env.entry(s.name.clone())
                        .or_default()
                        .insert(var.name.clone(), format!("{{{{{name}}}}}"));
                }
            }
            // Each domain becomes a question; the routes read the answer.
            let mut routes = Vec::new();
            let mut hosts: BTreeMap<String, String> = BTreeMap::new();
            for r in self.route_list(wl).await?.routes {
                let what = format!("{wl}: route {}{}", r.host, r.path.as_deref().unwrap_or(""));
                if !r.is_service() {
                    skipped.push(format!("{what} (only routes to a service go into a stack)"));
                    continue;
                }
                if r.origin == RouteOrigin::Auto {
                    skipped.push(format!(
                        "{what} (made by `ikit route auto`; turn that on where the stack runs)"
                    ));
                    continue;
                }
                if r.path.is_some() && !r.keep_prefix {
                    skipped.push(format!(
                        "{what} (strips its path; a stack's path routes pass it on)"
                    ));
                    continue;
                }
                let name = match hosts.get(&r.host) {
                    Some(n) => n.clone(),
                    None => {
                        let label = domain_label(&r.host, &r.service);
                        let mut name = ask_name(&label, "domain");
                        let mut n = 2;
                        while asks.iter().any(|a| a.name == name) {
                            name = format!("{}_{n}", ask_name(&label, "domain"));
                            n += 1;
                        }
                        asks.push(Ask {
                            name: name.clone(),
                            kind: AskKind::Domain,
                            prompt: format!("Domain for {}", r.service),
                            scope: AskScope::Env,
                            default: None,
                            role: Some(role.clone()),
                            label: Some(label),
                            reuse: Vec::new(),
                            example: Some(r.host.clone()),
                        });
                        hosts.insert(r.host.clone(), name.clone());
                        name
                    }
                };
                routes.push(RecipeRoute {
                    service: r.service.clone(),
                    host: format!("{{{{{name}}}}}"),
                    path: r.path.clone(),
                    port: Some(r.port.to_string()),
                });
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
                routes,
            });
        }

        // `ikit up` fills an ask with `reuse` from any env's workloads: fine for a shared
        // secret, wrong for a URL or host, which differs per env.
        for a in asks.iter_mut().filter(|a| a.kind != AskKind::Secret) {
            a.reuse.clear();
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
            saved_from: Some(workload.to_owned()),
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
    use ikit_core::recipe::{AskKind, AskScope};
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

    const APPS: &str = r#"
services:
  - name: web
    category: app
    versions:
      - version: 1.0.0
        image: ghcr.io/acme/web:1.0.0
        ports: [{container: 3000, name: http}]
        env:
          - {name: GW_URL, required: true}
          - {name: SMTP_PASS, required: true, secret: true, ask: SMTP password, ask_key: smtp_pass, ask_scope: org}
          - {name: LOG_LEVEL, default: info}
          - {name: TOKEN, secret: true, generate: password}
  - name: mail
    category: app
    versions:
      - version: 1.0.0
        image: ghcr.io/acme/mail:1.0.0
        env:
          - {name: MAIL_PASSWORD, required: true, secret: true, ask_key: smtp_pass}
"#;

    #[tokio::test]
    async fn asks_for_what_a_person_supplies_and_each_domain() {
        let (_dir, app, _) = app().await;
        let file: ikit_core::registry::RegistryFile = serde_yaml_ng::from_str(APPS).unwrap();
        app.registry_import(&file, ikit_core::registry::ImportMode::Merge)
            .await
            .unwrap();
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let wl = "dev-wl-acme-00001";
        let mut web = req(
            "web",
            &[
                ("GW_URL", "https://gw.dev.acme.io"),
                ("SMTP_PASS", "s3cret"),
            ],
        );
        web.group = Category::App;
        let mut mail = req("mail", &[("MAIL_PASSWORD", "s3cret")]);
        mail.group = Category::App;
        app.services_add(wl, vec![web, mail]).await.unwrap();
        app.route_add(
            wl,
            crate::RouteRequest {
                service: "web".into(),
                host: Some("dev-ui.acme.io".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let s = app
            .stack_from_workload(wl, "demo", "", false, false)
            .await
            .unwrap();
        let ask = |n: &str| {
            s.recipe
                .ask(n)
                .unwrap_or_else(|| panic!("no ask {n}: {:?}", s.recipe.asks))
        };
        let url = ask("web_gw_url");
        assert_eq!(url.kind, AskKind::Text);
        assert_eq!(
            url.example.as_deref(),
            Some("https://gw.dev.acme.io"),
            "a hint, not the value"
        );
        assert!(url.reuse.is_empty(), "never filled from another env");
        let smtp = ask("smtp_pass");
        assert_eq!(
            (smtp.kind, smtp.scope, smtp.prompt.as_str()),
            (AskKind::Secret, AskScope::Org, "SMTP password")
        );
        assert_eq!(
            smtp.reuse,
            ["mail.MAIL_PASSWORD", "web.SMTP_PASS"],
            "asked once for both"
        );
        assert_eq!(smtp.example, None);
        let domain = ask("ui_domain");
        assert_eq!(
            (domain.kind, domain.label.as_deref()),
            (AskKind::Domain, Some("ui"))
        );
        assert_eq!(domain.example.as_deref(), Some("dev-ui.acme.io"));
        assert_eq!(
            s.recipe.asks.len(),
            3,
            "LOG_LEVEL has a default, TOKEN is generated"
        );

        let w = &s.recipe.workloads[0];
        assert_eq!(w.env["web"]["GW_URL"], "{{web_gw_url}}");
        assert_eq!(w.env["mail"]["MAIL_PASSWORD"], "{{smtp_pass}}");
        let text = serde_yaml_ng::to_string(&s.recipe).unwrap();
        assert!(!text.contains("s3cret"), "{text}");
        assert_eq!(w.routes.len(), 1);
        assert_eq!(
            (w.routes[0].service.as_str(), w.routes[0].host.as_str()),
            ("web", "{{ui_domain}}")
        );
        assert_eq!(w.routes[0].port.as_deref(), Some("3000"));

        let mut s = s;
        s.edit_ask("web_gw_url", Some("Gateway URL"), Some(AskScope::Org))
            .unwrap();
        let a = s.recipe.ask("web_gw_url").unwrap();
        assert_eq!((a.prompt.as_str(), a.scope), ("Gateway URL", AskScope::Org));
        assert!(s.edit_ask("nope", Some("x"), None).is_err());
        assert!(s.edit_ask("web_gw_url", Some("two\nlines"), None).is_err());
        assert!(s.files().unwrap()[0].1.contains("Gateway URL"));
    }

    /// A second copy of a service goes in as an instance under its own name, its route
    /// with it (it was left out, so its route pointed at nothing and the stack was refused).
    #[tokio::test]
    async fn keeps_instances_and_their_routes() {
        let (_dir, app, _) = app().await;
        let file: ikit_core::registry::RegistryFile = serde_yaml_ng::from_str(APPS).unwrap();
        app.registry_import(&file, ikit_core::registry::ImportMode::Merge)
            .await
            .unwrap();
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let wl = "dev-wl-acme-00001";
        let mut web = req("web", &[("GW_URL", "https://gw"), ("SMTP_PASS", "x")]);
        web.group = Category::App;
        let mut admin = web.clone();
        admin.name = Some("web-admin".into());
        app.services_add(wl, vec![web, admin]).await.unwrap();
        app.route_add(
            wl,
            crate::RouteRequest {
                service: "web-admin".into(),
                host: Some("dev-admin.acme.io".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let s = app
            .stack_from_workload(wl, "demo", "", false, false)
            .await
            .unwrap();
        let w = &s.recipe.workloads[0];
        assert_eq!(
            w.groups[&Category::App],
            ["web@1.0.0", "web-admin=web@1.0.0"]
        );
        assert_eq!(w.routes.len(), 1);
        assert_eq!(w.routes[0].service, "web-admin");
        assert!(w.env.contains_key("web-admin"));
        assert!(s.skipped.is_empty(), "{:?}", s.skipped);
        assert_eq!(
            s.registry.services.len(),
            1,
            "one registry service, run twice"
        );
    }

    /// The hand-written regere-app stack: every value it asks a person for (not a domain,
    /// no default) is one a stack saved from those services asks for too, or ikit fills.
    #[test]
    fn saved_stacks_ask_what_regere_app_asks() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy");
        let reg: ikit_core::registry::RegistryFile = serde_yaml_ng::from_str(
            &std::fs::read_to_string(format!("{root}/regere/registry.yaml")).unwrap(),
        )
        .unwrap();
        let recipe = ikit_core::recipe::Recipe::parse(
            &std::fs::read_to_string(format!("{root}/regere-app/recipe.yaml")).unwrap(),
        )
        .unwrap();
        let mut missed = Vec::new();
        for w in &recipe.workloads {
            for (svc, vars) in &w.env {
                let entry = reg.services.iter().find(|s| &s.name == svc).unwrap();
                let spec = entry.versions.last().unwrap().spec();
                for (var, value) in vars {
                    let person = ikit_core::template::template_refs(value)
                        .unwrap()
                        .into_iter()
                        .filter_map(|r| recipe.ask(r))
                        .any(|a| a.kind != AskKind::Domain && a.default.is_none());
                    let Some(v) = spec.env.iter().find(|e| &e.name == var) else {
                        continue;
                    };
                    let filled = v.from.is_some() || v.generate.is_some();
                    if person && !filled && !super::asked(v) {
                        missed.push(format!("{svc}.{var}"));
                    }
                }
            }
        }
        assert!(
            missed.is_empty(),
            "a saved stack wouldn't ask for {missed:?}"
        );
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

        // Saved in the org: listed, then removed.
        assert!(app.stacks().unwrap().is_empty());
        s.write(&app.stack_dir("demo").unwrap(), false).unwrap();
        let listed = app.stacks().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "demo");
        assert_eq!(listed[0].saved_from.as_deref(), Some(wl));
        assert_eq!(listed[0].services, [format!("redis@{redis}")]);
        assert!(app.stack_dir("../x").is_err());
        app.remove_stack("demo").unwrap();
        // A folder saved elsewhere comes in under its recipe's name, once.
        let imported = app.import_stack(&out, false).unwrap();
        assert_eq!(imported.name, "demo");
        assert!(
            app.import_stack(&out, false).is_err(),
            "no overwrite by default"
        );
        assert!(app.import_stack(&out, true).is_ok());
        app.remove_stack("demo").unwrap();
        assert!(app.stacks().unwrap().is_empty());
        let odd = dir.path().join("odd");
        std::fs::create_dir_all(&odd).unwrap();
        std::fs::write(
            odd.join("recipe.yaml"),
            "name: odd\nregistry: ../../secrets.yaml\nworkloads: []\n",
        )
        .unwrap();
        assert!(app.import_stack(&odd, false).is_err(), "only registry.yaml");
        assert!(app.remove_stack("demo").is_err());
    }
}
