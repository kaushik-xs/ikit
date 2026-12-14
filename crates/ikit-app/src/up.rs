//! `ikit up`: brings a whole env to what a recipe describes. It asks only for what it cannot
//! work out, remembers every answer in the org's secret store, and only changes what differs,
//! so running it again repairs, resumes or updates the env.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ikit_core::recipe::{
    AskKind, AskScope, Generated, Placeholder, RecipeWorkload, suggest_domain,
};
use ikit_core::registry::{ImportMode, RegistryFile};
use ikit_core::template::{Part, parse_template};
use ikit_core::{
    AcmeCa, BackendOptions, Category, Connection, EdgeKind, HookAction, ProfileKind, Recipe,
    ResourceApi, ResourceProvider, ServiceInstance, TlsMode, VersionConstraint,
};
use serde::{Deserialize, Serialize};

use crate::services::generate_vapid;
use crate::targets::ssh_args;
use crate::{
    AddProfile, App, AppError, DeployPlan, EdgeInstallRequest, HookRequest, NewBackendRequest,
    NewHookRequest, Result, RouteRequest, ScriptAddRequest, ServiceRequest,
};

/// Where Docker's bridge networks are: how callers on the same host appear.
const DOCKER_NETS: &str = "172.16.0.0/12,192.168.0.0/16";
const PROBE: Duration = Duration::from_secs(30);
const CONNECT: Duration = Duration::from_secs(5);
/// How long certificates and first requests get after a deploy.
const SETTLE: Duration = Duration::from_secs(90);

/// Keys of everything `ikit up` may have stored for an org.
pub(crate) fn secret_keys(org: &str, envs: &[String]) -> Vec<String> {
    std::iter::once(format!("org/{org}/up/shared"))
        .chain(envs.iter().map(|e| format!("org/{org}/up/env/{e}")))
        .collect()
}

/// Answers and choices, by scope. Holds secrets: it lives in the org's secret store only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpSaved {
    /// The recipe file of the last run.
    pub recipe: Option<PathBuf>,
    pub answers: BTreeMap<String, String>,
    /// role -> workload
    pub workloads: BTreeMap<String, String>,
    /// role -> target, until the workload exists
    pub targets: BTreeMap<String, String>,
    /// Generated key halves, `vapid.private`.
    pub generated: BTreeMap<String, String>,
    /// role -> `host/path`s this command routed, so a changed domain replaces the old one.
    pub routes: BTreeMap<String, BTreeSet<String>>,
    /// Workloads whose hooks must run again although nothing else changed.
    pub pending: BTreeSet<String>,
    pub tls: Option<TlsMode>,
}

/// Answers for one run: the org's and the env's.
#[derive(Debug, Clone, Default)]
pub struct UpAnswers {
    pub env: String,
    pub shared: UpSaved,
    pub saved: UpSaved,
}

impl UpAnswers {
    fn get(&self, name: &str) -> Option<&String> {
        self.saved
            .answers
            .get(name)
            .or_else(|| self.shared.answers.get(name))
    }

    pub fn tls(&self) -> TlsMode {
        self.saved.tls.unwrap_or(TlsMode::Acme)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpQuestionKind {
    Domain,
    Secret,
    Text,
    /// A VM to run a role on.
    Target,
    /// Credentials for a private image registry: `login.<host>`.
    Login,
    /// A profile in `~/.aws` to use.
    Aws,
}

/// Something still to ask.
#[derive(Debug, Clone, Serialize)]
pub struct UpQuestion {
    pub name: String,
    pub kind: UpQuestionKind,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    /// A hint only, never the answer: e.g. what the env the stack was saved from had.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// A role's host as found on the network.
#[derive(Debug, Clone, Serialize)]
pub struct UpHost {
    pub target: String,
    /// The public address it calls out from.
    pub public_ip: Option<Ipv4Addr>,
    /// Addresses on its own interfaces.
    pub local_ips: BTreeSet<Ipv4Addr>,
    /// What DNS should point to.
    pub address: Option<Ipv4Addr>,
}

/// One pass over the recipe: what it changed (or would), and what stands in the way.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UpRun {
    pub changes: Vec<String>,
    /// Only the person can do these; nothing is deployed until they are done.
    pub todo: Vec<String>,
    pub warnings: Vec<String>,
    /// In deploy order.
    pub workloads: Vec<String>,
    #[serde(skip)]
    dry: bool,
}

impl UpRun {
    /// Notes a change; whether to make it.
    fn change(&mut self, what: impl Into<String>) -> bool {
        self.changes.push(what.into());
        !self.dry
    }
}

struct Values<'a> {
    answers: &'a UpAnswers,
    egress: BTreeMap<String, String>,
    /// role -> workload, for the roles that exist.
    workloads: BTreeMap<String, String>,
}

/// Reads a recipe: a file, or a folder with a `recipe.yaml`.
pub fn load_recipe(path: &Path) -> Result<(PathBuf, Recipe)> {
    // Typed into a prompt or a console form, no shell has expanded it.
    let expanded = path
        .strip_prefix("~")
        .ok()
        .and_then(|rest| Some(dirs::home_dir()?.join(rest)));
    let path = expanded.as_deref().unwrap_or(path);
    let file = if path.is_dir() {
        path.join("recipe.yaml")
    } else {
        path.to_owned()
    };
    let file = std::fs::canonicalize(&file)
        .map_err(|e| AppError::Invalid(format!("cannot read {}: {e}", file.display())))?;
    let yaml = std::fs::read_to_string(&file)
        .map_err(|e| AppError::Invalid(format!("cannot read {}: {e}", file.display())))?;
    let recipe =
        Recipe::parse(&yaml).map_err(|e| AppError::Invalid(format!("{}: {e}", file.display())))?;
    Ok((file, recipe))
}

fn read_registry(path: &Path) -> Result<RegistryFile> {
    let bad = |e: String| AppError::Invalid(format!("{}: {e}", path.display()));
    let yaml = std::fs::read_to_string(path).map_err(|e| bad(e.to_string()))?;
    serde_yaml_ng::from_str(&yaml).map_err(|e| bad(e.to_string()))
}

/// What the recipe's services need resources from: per need, the APIs it can be on (one of
/// them is enough), without repeats.
fn needed_apis(recipe: &Recipe, registry: &RegistryFile) -> Vec<Vec<ResourceApi>> {
    let mut sets: Vec<Vec<ResourceApi>> = Vec::new();
    for (_, _, s, _) in recipe.workloads.iter().flat_map(Recipe::entries) {
        let def = registry.services.iter().find(|x| x.name == s);
        for v in def.into_iter().flat_map(|d| &d.versions) {
            for apis in v.spec().needs.iter().map(|n| n.apis()) {
                if !apis.is_empty() && !sets.contains(&apis) {
                    sets.push(apis);
                }
            }
        }
    }
    sets
}

/// The API to set a backend up for, for a need that speaks `apis`: one the org already has
/// a backend for, else the first the aws provider can create (not amqp).
fn api_to_set_up(apis: &[ResourceApi], backends: &[ikit_core::Backend]) -> Option<ResourceApi> {
    apis.iter()
        .find(|a| backends.iter().any(|b| b.api == **a))
        .or_else(|| apis.iter().find(|a| **a != ResourceApi::Amqp))
        .copied()
}

fn is_public(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || (o[0] == 100 && (64..128).contains(&o[1])))
}

/// The egress allowlist for callers on `caller`: its addresses, plus Docker's networks when
/// both ends are one host.
fn egress(caller: &UpHost, same_host: bool) -> String {
    let mut ips: BTreeSet<String> = caller.local_ips.iter().map(|i| i.to_string()).collect();
    ips.extend(caller.public_ip.map(|i| i.to_string()));
    let mut out: Vec<String> = ips.into_iter().collect();
    if same_host {
        out.extend(DOCKER_NETS.split(',').map(str::to_owned));
    }
    out.join(",")
}

fn route_key(host: &str, path: Option<&str>) -> String {
    format!("{host}{}", path.unwrap_or(""))
}

impl App {
    fn up_key(&self, env: Option<&str>) -> String {
        let org = &self.org.name;
        match env {
            Some(e) => format!("org/{org}/up/env/{e}"),
            None => format!("org/{org}/up/shared"),
        }
    }

    /// Stored answers, for moving the org's secrets between stores.
    pub(crate) fn up_secret_keys(&self) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for key in secret_keys(&self.org.name, &self.config()?.envs) {
            if self.secrets.get(&key)?.is_some() {
                found.push(key);
            }
        }
        Ok(found)
    }

    fn up_load(&self, env: Option<&str>) -> Result<UpSaved> {
        let key = self.up_key(env);
        match self.secrets.get(&key)? {
            None => Ok(UpSaved::default()),
            Some(json) => serde_json::from_str(&json)
                .map_err(|e| AppError::Invalid(format!("stored answers {key}: {e}"))),
        }
    }

    pub fn up_answers(&self, env: &str) -> Result<UpAnswers> {
        if !self.config()?.envs.iter().any(|e| e == env) {
            return Err(AppError::Invalid(format!(
                "unknown env `{env}` (this org's envs: {})",
                self.config()?.envs.join(", ")
            )));
        }
        Ok(UpAnswers {
            env: env.to_owned(),
            shared: self.up_load(None)?,
            saved: self.up_load(Some(env))?,
        })
    }

    /// Remembers the answers, when they differ from what is stored.
    pub fn up_save(&self, a: &UpAnswers) -> Result<()> {
        for (env, s) in [(None, &a.shared), (Some(a.env.as_str()), &a.saved)] {
            if self.up_load(env)? != *s {
                let json = serde_json::to_string(s).expect("answers serialize");
                self.secrets.set(&self.up_key(env), &json)?;
            }
        }
        Ok(())
    }

    /// Takes an answer, checked, into the right scope.
    pub async fn up_answer(
        &self,
        recipe: &Recipe,
        a: &mut UpAnswers,
        name: &str,
        value: &str,
    ) -> Result<()> {
        let value = value.trim();
        if let Some(role) = name.strip_prefix("target.") {
            if !recipe.workloads.iter().any(|w| w.role == role) {
                return Err(AppError::Invalid(format!(
                    "the recipe has no role `{role}`"
                )));
            }
            self.target_show(value).await?;
            a.saved.targets.insert(role.to_owned(), value.to_owned());
            return Ok(());
        }
        if name == "aws_profile" {
            crate::aws_shared::load(value)?;
            let values = BTreeMap::from([("aws_profile".to_owned(), value.to_owned())]);
            self.profile_add(AddProfile {
                kind: ProfileKind::Aws,
                name: "aws".into(),
                values,
            })
            .await?;
            return Ok(());
        }
        if name == "acme_email" {
            if !ikit_core::edge::is_email(value) {
                return Err(AppError::Invalid(format!("invalid email `{value}`")));
            }
            a.shared.answers.insert(name.to_owned(), value.to_owned());
            return Ok(());
        }
        let ask = recipe.ask(name).ok_or_else(|| {
            let names: Vec<&str> = recipe.asks.iter().map(|a| a.name.as_str()).collect();
            AppError::Invalid(format!(
                "the recipe does not ask for `{name}` (it asks for: {})",
                names.join(", ")
            ))
        })?;
        if value.is_empty() || value.contains(['\n', '\r', '\0']) {
            return Err(AppError::Invalid(format!(
                "`{name}` needs a one-line value"
            )));
        }
        let mut value = value.to_owned();
        if ask.kind == AskKind::Domain {
            value = value
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .to_ascii_lowercase();
            if !ikit_core::edge::is_hostname(&value) {
                return Err(AppError::Invalid(format!("`{value}` is not a domain name")));
            }
            for other in recipe.asks.iter().filter(|o| o.name != name) {
                if other.kind == AskKind::Domain && a.get(&other.name) == Some(&value) {
                    return Err(AppError::Invalid(format!(
                        "{value} is already used for `{}`",
                        other.name
                    )));
                }
            }
        }
        match ask.scope {
            AskScope::Org => a.shared.answers.insert(name.to_owned(), value),
            AskScope::Env => a.saved.answers.insert(name.to_owned(), value),
        };
        Ok(())
    }

    /// Fills in whatever can be worked out (defaults, secrets the org already holds, existing
    /// workloads, the only VM) and returns the first thing left to ask.
    /// Questions in `skip` are passed over, to list everything that is missing.
    pub async fn up_next_question(
        &self,
        recipe: &Recipe,
        a: &mut UpAnswers,
        skip: &BTreeSet<String>,
    ) -> Result<Option<UpQuestion>> {
        self.up_find_workloads(recipe, a).await?;
        let targets: Vec<String> = self
            .target_list()
            .await?
            .into_iter()
            .filter(|t| !matches!(t.connection, Connection::K8s { .. }))
            .map(|t| t.name)
            .collect();
        for w in &recipe.workloads {
            let role = &w.role;
            if a.saved.workloads.contains_key(role) || skip.contains(&format!("target.{role}")) {
                continue;
            }
            if let Some(t) = a.saved.targets.get(role)
                && targets.contains(t)
            {
                continue;
            }
            // `acme-app` says it is for the app; a lone VM could be meant for either role.
            let named: Vec<&String> = targets
                .iter()
                .filter(|t| t.split('-').any(|p| p == role))
                .collect();
            if let ([one], 2..) = (named.as_slice(), targets.len()) {
                a.saved.targets.insert(role.clone(), (*one).clone());
                continue;
            }
            let suggestion = match targets.as_slice() {
                [only] => Some(only.clone()),
                _ => named.first().map(|t| (*t).clone()),
            };
            return Ok(Some(UpQuestion {
                name: format!("target.{role}"),
                kind: UpQuestionKind::Target,
                prompt: format!("VM for the {role} services"),
                suggestion,
                example: None,
                options: targets,
            }));
        }
        for ask in &recipe.asks {
            if a.get(&ask.name).is_some() || skip.contains(&ask.name) {
                continue;
            }
            if let Some(v) = self.up_reuse(a, &ask.reuse).await? {
                self.up_answer(recipe, a, &ask.name, &v).await?;
                continue;
            }
            if let Some(d) = &ask.default {
                self.up_answer(recipe, a, &ask.name, &d.clone()).await?;
                continue;
            }
            return Ok(Some(UpQuestion {
                name: ask.name.clone(),
                kind: match ask.kind {
                    AskKind::Domain => UpQuestionKind::Domain,
                    AskKind::Secret => UpQuestionKind::Secret,
                    AskKind::Text => UpQuestionKind::Text,
                },
                prompt: ask.prompt.clone(),
                suggestion: self.up_suggest(recipe, a, &ask.name)?,
                example: ask.example.clone(),
                options: Vec::new(),
            }));
        }
        let logins = self.registry_logins().await?;
        for host in &recipe.logins {
            let name = format!("login.{host}");
            if !skip.contains(&name) && !logins.iter().any(|l| l.host == *host) {
                return Ok(Some(UpQuestion {
                    name,
                    kind: UpQuestionKind::Login,
                    prompt: format!("Login for {host} (private images)"),
                    suggestion: None,
                    example: None,
                    options: Vec::new(),
                }));
            }
        }
        if self.up_needs_aws(recipe, a).await? && !skip.contains("aws_profile") {
            return Ok(Some(UpQuestion {
                name: "aws_profile".into(),
                kind: UpQuestionKind::Aws,
                prompt: "AWS profile for buckets and queues".into(),
                suggestion: None,
                example: None,
                options: crate::aws_shared::names(),
            }));
        }
        let has_routes = recipe.workloads.iter().any(|w| !w.routes.is_empty());
        let email = a.get("acme_email").is_some() || skip.contains("acme_email");
        if has_routes && a.tls() == TlsMode::Acme && !email {
            match self.config()?.edge.acme_email {
                Some(e) => {
                    a.shared.answers.insert("acme_email".into(), e);
                }
                None => {
                    return Ok(Some(UpQuestion {
                        name: "acme_email".into(),
                        kind: UpQuestionKind::Text,
                        prompt: "Email for HTTPS certificates (expiry notices)".into(),
                        suggestion: None,
                        example: None,
                        options: Vec::new(),
                    }));
                }
            }
        }
        Ok(None)
    }

    /// Whether services need buckets or queues and nothing says where they go.
    async fn up_needs_aws(&self, recipe: &Recipe, a: &UpAnswers) -> Result<bool> {
        let Some(file) = &a.shared.recipe else {
            return Ok(false);
        };
        let dir = file.parent().unwrap_or(Path::new("."));
        let registry = match &recipe.registry {
            Some(r) => read_registry(&dir.join(r))?,
            None => self.registry_export().await?,
        };
        let bound = self.resource_bindings().await?;
        let backends = self.resource_backend_list().await?;
        Ok(needed_apis(recipe, &registry).into_iter().any(|apis| {
            !apis.iter().any(|api| {
                bound.iter().any(|b| b.env == a.env && b.api == *api)
                    || backends.iter().any(|b| b.api == *api)
            })
        }) && self.profile_list(Some(ProfileKind::Aws)).await?.is_empty())
    }

    fn up_suggest(&self, recipe: &Recipe, a: &UpAnswers, name: &str) -> Result<Option<String>> {
        let Some(label) = recipe.ask(name).and_then(|x| x.label.as_deref()) else {
            return Ok(None);
        };
        for other in &recipe.asks {
            if let (Some(l), Some(v)) = (&other.label, a.get(&other.name)) {
                return Ok(suggest_domain(v, l, label));
            }
        }
        let base = self.config()?.edge.base_domain;
        Ok(base.map(|b| format!("{}-{label}.{b}", a.env)))
    }

    /// The first of `service.VAR`s that one of the org's workloads holds, this env's first.
    async fn up_reuse(&self, a: &UpAnswers, from: &[String]) -> Result<Option<String>> {
        if from.is_empty() {
            return Ok(None);
        }
        let mut workloads = self.workload_list(None).await?;
        workloads.sort_by_key(|w| w.env != a.env);
        for w in workloads {
            let services = self.services_list(&w.name).await?;
            for f in from {
                let Some((service, var)) = f.split_once('.') else {
                    continue;
                };
                for s in services.iter().filter(|s| s.name == service) {
                    if let Some(v) = self.up_current(&w.name, s, var).await?
                        && !v.is_empty()
                    {
                        return Ok(Some(v));
                    }
                }
            }
        }
        Ok(None)
    }

    /// A service's stored value for `var`, secret or not.
    async fn up_current(
        &self,
        workload: &str,
        s: &ServiceInstance,
        var: &str,
    ) -> Result<Option<String>> {
        if s.secret_env.iter().any(|k| k == var) {
            return match self.service_secret_value(workload, &s.name, var).await {
                Ok(v) => Ok(Some(v)),
                Err(AppError::NotFound(_)) => Ok(None),
                Err(e) => Err(e),
            };
        }
        Ok(s.env.get(var).cloned())
    }

    /// Matches each role with the workload it already has in the env.
    async fn up_find_workloads(&self, recipe: &Recipe, a: &mut UpAnswers) -> Result<()> {
        let all = self.workload_list(Some(&a.env)).await?;
        a.saved
            .workloads
            .retain(|_, name| all.iter().any(|w| w.name == *name));
        for w in &recipe.workloads {
            if a.saved.workloads.contains_key(&w.role) {
                continue;
            }
            let known_by = recipe.distinctive(&w.role);
            let mut found = Vec::new();
            for wl in &all {
                let taken = a.saved.workloads.values().any(|n| *n == wl.name);
                let services = self.services_list(&wl.name).await?;
                if !taken && services.iter().any(|s| known_by.contains(s.name.as_str())) {
                    found.push(wl.name.clone());
                }
            }
            match found.as_slice() {
                [] => {}
                [one] => {
                    a.saved.workloads.insert(w.role.clone(), one.clone());
                }
                many => {
                    return Err(AppError::Invalid(format!(
                        "{} could each be the {} workload of {}; say which with --workload {}=<name>",
                        many.join(" and "),
                        w.role,
                        a.env,
                        w.role
                    )));
                }
            }
        }
        Ok(())
    }

    /// Uses an existing workload for a role.
    pub async fn up_use_workload(&self, a: &mut UpAnswers, role: &str, name: &str) -> Result<()> {
        let wl = self.workload_get(name).await?;
        if wl.env != a.env {
            return Err(AppError::Invalid(format!(
                "{name} is in env {}, not {}",
                wl.env, a.env
            )));
        }
        a.saved.workloads.insert(role.to_owned(), wl.name);
        Ok(())
    }

    /// Each role's target and its addresses.
    pub async fn up_hosts(
        &self,
        recipe: &Recipe,
        a: &UpAnswers,
    ) -> Result<BTreeMap<String, UpHost>> {
        let mut by_target: BTreeMap<String, UpHost> = BTreeMap::new();
        let mut out = BTreeMap::new();
        for w in &recipe.workloads {
            let target = match a.saved.workloads.get(&w.role) {
                Some(wl) => self.workload_get(wl).await?.target,
                None => a.saved.targets.get(&w.role).cloned().ok_or_else(|| {
                    AppError::Invalid(format!("no VM chosen for the {} services", w.role))
                })?,
            };
            if !by_target.contains_key(&target) {
                let h = self.up_probe(&target).await?;
                by_target.insert(target.clone(), h);
            }
            out.insert(w.role.clone(), by_target[&target].clone());
        }
        Ok(out)
    }

    pub(crate) async fn up_probe(&self, target: &str) -> Result<UpHost> {
        let t = self.target_show(target).await?;
        // Addresses on the default route's interface only: not Docker's bridges.
        let script = "ip -4 -o addr show dev \"$(ip -4 route show default | \
             awk '{for(i=1;i<NF;i++) if($i==\"dev\"){print $(i+1); exit}}')\" 2>/dev/null \
             | awk '{split($4,a,\"/\"); print \"local \" a[1]}'; \
             ip=$(curl -fsS --max-time 8 https://checkip.amazonaws.com 2>/dev/null) && echo \"public $ip\"; true";
        let (program, args) = match &t.connection {
            Connection::Local => ("sh", vec!["-c".to_owned(), script.to_owned()]),
            c @ Connection::Ssh { .. } => {
                let mut args = ssh_args(c);
                args.push(script.to_owned());
                ("ssh", args)
            }
            Connection::K8s { .. } => {
                return Err(AppError::Invalid(format!(
                    "target `{target}` is a Kubernetes cluster; `ikit up` deploys to VMs"
                )));
            }
        };
        let out = self.exec.run(program, &args, None, PROBE).await?;
        if !out.success() {
            return Err(AppError::Invalid(format!(
                "cannot reach `{target}`: {} (is the VM running, and does its firewall allow SSH from here?)",
                out.failure_detail()
            )));
        }
        let mut host = UpHost {
            target: target.to_owned(),
            public_ip: None,
            local_ips: BTreeSet::new(),
            address: None,
        };
        for line in out.stdout.lines() {
            match line.split_once(' ').map(|(k, v)| (k, v.trim().parse())) {
                Some(("local", Ok(ip))) => {
                    host.local_ips.insert(ip);
                }
                Some(("public", Ok(ip))) => host.public_ip = Some(ip),
                _ => {}
            }
        }
        // Where ssh connects is where it can be reached; behind ~/.ssh/config or a private
        // network, fall back to the address it calls from.
        let reached = match &t.connection {
            Connection::Ssh { host: h, .. } => self.up_ssh_host(h).await,
            _ => None,
        };
        host.address = reached
            .filter(|ip| is_public(*ip))
            .or(host.public_ip)
            .or(reached);
        if host.public_ip.is_none() && host.local_ips.is_empty() {
            return Err(AppError::Invalid(format!(
                "could not find the addresses of `{target}`; it needs `ip` or `curl`"
            )));
        }
        Ok(host)
    }

    async fn up_ssh_host(&self, host: &str) -> Option<Ipv4Addr> {
        let args = vec!["-G".to_owned(), host.to_owned()];
        let out = self.exec.run("ssh", &args, None, PROBE).await.ok()?;
        let name = out
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("hostname "))
            .unwrap_or(host)
            .trim()
            .to_owned();
        match name.parse() {
            Ok(ip) => Some(ip),
            Err(_) => resolve(&name).await.into_iter().next(),
        }
    }

    /// Brings the env's definition in line with the recipe, or with `dry` only tells what
    /// would change. Nothing is deployed.
    pub async fn up_define(
        &self,
        file: &Path,
        recipe: &Recipe,
        a: &mut UpAnswers,
        hosts: &BTreeMap<String, UpHost>,
        dry: bool,
    ) -> Result<UpRun> {
        let mut run = UpRun {
            dry,
            ..UpRun::default()
        };
        a.shared.recipe = Some(file.to_owned());
        let dir = file.parent().unwrap_or(Path::new("."));
        let registry = self.up_registry(dir, recipe, &mut run).await?;
        let changed_scripts = self.up_scripts(dir, recipe, &mut run).await?;
        self.up_backends(recipe, a, &registry, &mut run).await?;
        for g in &recipe.generate {
            self.up_generate(a, g, &mut run).await?;
        }
        self.up_dns(recipe, a, hosts, &mut run).await?;

        // Every workload first: env values and allowlists are about all of them.
        for w in &recipe.workloads {
            if a.saved.workloads.contains_key(&w.role) {
                continue;
            }
            let target = &hosts[&w.role].target;
            if run.change(format!("create the {} workload on {target}", w.role)) {
                let wl = self.workload_create(&a.env, target, None).await?;
                a.saved.workloads.insert(w.role.clone(), wl.name);
                self.up_save(a)?;
            }
        }
        let egress = hosts
            .iter()
            .map(|(role, h)| {
                let same = hosts.iter().any(|(r, o)| r != role && o.target == h.target);
                (role.clone(), egress(h, same))
            })
            .collect::<BTreeMap<_, _>>();
        for w in &recipe.workloads {
            let frozen = a.clone();
            let values = Values {
                answers: &frozen,
                egress: egress.clone(),
                workloads: a.saved.workloads.clone(),
            };
            let name = a.saved.workloads.get(&w.role).cloned();
            self.up_services(w, name.as_deref(), &values, &mut run)
                .await?;
            let hooks = self.up_hooks(w, name.as_deref(), &values, &mut run).await?;
            if hooks || w.hooks.iter().any(|h| changed_scripts.contains(&h.script)) {
                a.saved.pending.insert(w.role.clone());
            }
            if !w.routes.is_empty() {
                self.up_edge(&hosts[&w.role].target, a, &mut run).await?;
                self.up_routes(w, name.as_deref(), a, &values, &mut run)
                    .await?;
            }
            run.workloads.extend(name);
            if !dry {
                self.up_save(a)?;
            }
        }
        Ok(run)
    }

    async fn up_registry(
        &self,
        dir: &Path,
        recipe: &Recipe,
        run: &mut UpRun,
    ) -> Result<RegistryFile> {
        let current = self.registry_export().await?;
        let Some(path) = &recipe.registry else {
            return Ok(current);
        };
        let file = read_registry(&dir.join(path))?;
        // Compared as values: what merging would add or replace.
        let version = |f: &RegistryFile, s: &str, v: &semver::Version| {
            f.services
                .iter()
                .find(|x| x.name == s)
                .and_then(|x| x.versions.iter().find(|y| y.version == *v))
                .and_then(|y| serde_json::to_value(y).ok())
        };
        let changed: Vec<&str> = file
            .services
            .iter()
            .filter(|s| {
                s.versions
                    .iter()
                    .any(|v| version(&current, &s.name, &v.version) != serde_json::to_value(v).ok())
            })
            .map(|s| s.name.as_str())
            .collect();
        if !changed.is_empty()
            && run.change(format!("registry: add or update {}", changed.join(", ")))
        {
            self.registry_import(&file, ImportMode::Merge).await?;
        }
        Ok(file)
    }

    async fn up_scripts(
        &self,
        dir: &Path,
        recipe: &Recipe,
        run: &mut UpRun,
    ) -> Result<BTreeSet<String>> {
        let known = self.script_list().await?;
        let mut changed = BTreeSet::new();
        for s in &recipe.scripts {
            let file = dir.join(s);
            let body = std::fs::read_to_string(&file)
                .map_err(|e| AppError::Invalid(format!("cannot read {}: {e}", file.display())))?;
            let stem = file.file_stem().unwrap_or_default().to_string_lossy();
            if known.iter().any(|k| k.body == body) {
                continue;
            }
            if run.change(format!("script {stem}: add or update")) {
                let report = self
                    .script_add(ScriptAddRequest {
                        file,
                        name: None,
                        runs_on: None,
                        interpreter: None,
                        description: None,
                        params: BTreeMap::new(),
                    })
                    .await?;
                changed.insert(report.script.name);
            }
        }
        Ok(changed)
    }

    /// A backend for each API the services need, from the org's AWS profile.
    async fn up_backends(
        &self,
        recipe: &Recipe,
        a: &UpAnswers,
        registry: &RegistryFile,
        run: &mut UpRun,
    ) -> Result<()> {
        let bound = self.resource_bindings().await?;
        let backends = self.resource_backend_list().await?;
        // APIs set up earlier in this loop: `bound` and `backends` were read before it.
        let mut done: Vec<ResourceApi> = Vec::new();
        for apis in needed_apis(recipe, registry) {
            if apis.iter().any(|api| {
                done.contains(api) || bound.iter().any(|b| b.env == a.env && b.api == *api)
            }) {
                continue;
            }
            let Some(api) = api_to_set_up(&apis, &backends) else {
                let list: Vec<&str> = apis.iter().map(|a| a.as_str()).collect();
                run.todo.push(format!(
                    "say where {} resources go in {}: ikit res backend add, then ikit res backend bind {}",
                    list.join("|"),
                    a.env,
                    a.env
                ));
                continue;
            };
            let name = api.as_str();
            let of_api: Vec<&str> = backends
                .iter()
                .filter(|b| b.api == api)
                .map(|b| b.name.as_str())
                .collect();
            let backend = match of_api.as_slice() {
                [one] => (*one).to_owned(),
                [] => {
                    let profiles = self.profile_list(Some(ProfileKind::Aws)).await?;
                    let [profile] = profiles.as_slice() else {
                        run.todo.push(format!(
                            "say where {name} resources go in {}: ikit res backend add, then ikit res backend bind {}",
                            a.env, a.env
                        ));
                        continue;
                    };
                    let new = format!("aws-{name}");
                    if run.change(format!("backend {new} on AWS profile {}", profile.name)) {
                        self.resource_backend_add(NewBackendRequest {
                            name: new.clone(),
                            api,
                            provider: ResourceProvider::Aws,
                            profile: Some(profile.name.clone()),
                            options: BackendOptions::default(),
                        })
                        .await?;
                    }
                    new
                }
                many => {
                    run.todo.push(format!(
                        "choose the {name} backend for {}: ikit res backend bind {} <{}>",
                        a.env,
                        a.env,
                        many.join("|")
                    ));
                    continue;
                }
            };
            if run.change(format!("{} uses backend {backend}", a.env)) {
                self.resource_bind_env(&a.env, &backend).await?;
            }
            done.push(api);
        }
        Ok(())
    }

    async fn up_generate(&self, a: &mut UpAnswers, g: &Generated, run: &mut UpRun) -> Result<()> {
        let (private, public) = (format!("{}.private", g.name), format!("{}.public", g.name));
        if a.saved.generated.contains_key(&private) && a.saved.generated.contains_key(&public) {
            return Ok(());
        }
        // Only this env's own pair: another env's would let one sign for the other.
        let mut pair = None;
        for w in self.workload_list(Some(&a.env)).await? {
            let services = self.services_list(&w.name).await?;
            let read = async |path: &str| -> Result<Option<String>> {
                let Some((service, var)) = path.split_once('.') else {
                    return Ok(None);
                };
                match services.iter().find(|s| s.name == service) {
                    Some(s) => self.up_current(&w.name, s, var).await,
                    None => Ok(None),
                }
            };
            if let (Some(k), Some(p)) = (read(&g.private).await?, read(&g.public).await?) {
                pair = Some((k, p));
                break;
            }
        }
        let (k, p) = match pair {
            Some(kept) => kept,
            None => {
                run.change(format!("generate the {} keys", g.name));
                if run.dry {
                    return Ok(());
                }
                generate_vapid()
            }
        };
        a.saved.generated.insert(private, k);
        a.saved.generated.insert(public, p);
        if !run.dry {
            self.up_save(a)?;
        }
        Ok(())
    }

    /// Every domain must point to its role's host. Missing records are added in Route 53 when
    /// the org's AWS profile may; otherwise they are the person's to add.
    async fn up_dns(
        &self,
        recipe: &Recipe,
        a: &UpAnswers,
        hosts: &BTreeMap<String, UpHost>,
        run: &mut UpRun,
    ) -> Result<()> {
        for ask in recipe.asks.iter().filter(|x| x.kind == AskKind::Domain) {
            let (Some(domain), Some(host)) = (
                a.get(&ask.name),
                ask.role.as_ref().and_then(|r| hosts.get(r)),
            ) else {
                continue;
            };
            let found = resolve(domain).await;
            let ours = |ip: &Ipv4Addr| {
                Some(*ip) == host.address
                    || Some(*ip) == host.public_ip
                    || host.local_ips.contains(ip)
            };
            if found.iter().any(ours) {
                continue;
            }
            let Some(ip) = host.address else {
                run.todo.push(format!("point {domain} to {}", host.target));
                continue;
            };
            if !found.is_empty() {
                let now: Vec<String> = found.iter().map(|i| i.to_string()).collect();
                run.todo.push(format!(
                    "DNS: {domain} points to {}, not to {} ({ip}); change its A record",
                    now.join(", "),
                    host.target
                ));
                continue;
            }
            match self.dns_zone(domain).await {
                Some((id, zone)) => {
                    let zone = zone.trim_end_matches('.');
                    if run.change(format!("DNS: add {domain} A {ip} (Route 53, {zone})"))
                        && let Err(e) = self.dns_add(&id, domain, &ip.to_string()).await
                    {
                        let e = e.to_string();
                        if e.contains("already exists") {
                            run.warnings
                                .push(format!("{domain} has a record that is not visible yet"));
                            continue;
                        }
                        run.warnings.push(e);
                        run.todo
                            .push(format!("DNS: add an A record {domain} -> {ip}"));
                    }
                }
                None => run
                    .todo
                    .push(format!("DNS: add an A record {domain} -> {ip}")),
            }
        }
        Ok(())
    }

    async fn up_services(
        &self,
        w: &RecipeWorkload,
        workload: Option<&str>,
        values: &Values<'_>,
        run: &mut UpRun,
    ) -> Result<()> {
        let existing = match workload {
            Some(wl) => self.services_list(wl).await?,
            None => Vec::new(),
        };
        let mut add: BTreeMap<Category, Vec<ServiceRequest>> = BTreeMap::new();
        for (group, service, registry, pin) in Recipe::entries(w) {
            let constraint: Option<VersionConstraint> =
                match pin {
                    Some(v) => Some(v.parse().map_err(|e| {
                        AppError::Invalid(format!("{}: {service}@{v}: {e}", w.role))
                    })?),
                    None => None,
                };
            let mut wanted = BTreeMap::new();
            for (var, template) in w.env.get(service).into_iter().flatten() {
                if let Some(v) = self.up_ready(template, values, run.dry).await? {
                    wanted.insert(var.clone(), v);
                }
            }
            let Some(s) = existing.iter().find(|s| s.name == service) else {
                add.entry(group).or_default().push(ServiceRequest {
                    name: (service != registry).then(|| service.to_owned()),
                    registry: registry.to_owned(),
                    constraint: constraint.unwrap_or(VersionConstraint::Latest),
                    group,
                    env: wanted,
                    backends: Vec::new(),
                });
                continue;
            };
            let wl = workload.expect("it has services");
            // A pinned service moves to its pin when the workload runs another version.
            if let Some(c) = constraint
                && (s.constraint != c || !c.matches(&s.version))
                && run.change(format!(
                    "{}: pin {service} to {} (now {} on {})",
                    w.role,
                    pin.unwrap_or_default(),
                    s.version,
                    s.constraint
                ))
            {
                self.service_upgrade(wl, service, Some(c)).await?;
            }
            let mut set = BTreeMap::new();
            for (var, v) in wanted {
                if self.up_current(wl, s, &var).await?.as_deref() != Some(v.as_str()) {
                    set.insert(var, v);
                }
            }
            if !set.is_empty() {
                let names: Vec<&str> = set.keys().map(String::as_str).collect();
                if run.change(format!("{}: set {service} {}", w.role, names.join(", "))) {
                    self.service_set_env(wl, service, set, &[]).await?;
                }
            }
        }
        for (group, requests) in add {
            let names: Vec<&str> = requests
                .iter()
                .map(|r| r.name.as_deref().unwrap_or(&r.registry))
                .collect();
            let what = format!("{}: add {group} services {}", w.role, names.join(", "));
            if run.change(what) {
                self.services_add(workload.expect("created above"), requests)
                    .await?;
            }
        }
        Ok(())
    }

    /// Whether a hook was added or changed.
    async fn up_hooks(
        &self,
        w: &RecipeWorkload,
        workload: Option<&str>,
        values: &Values<'_>,
        run: &mut UpRun,
    ) -> Result<bool> {
        let existing = match workload {
            Some(wl) => self.hook_list(wl).await?,
            None => Vec::new(),
        };
        let mut changed = false;
        for h in &w.hooks {
            let mut params = BTreeMap::new();
            for (k, template) in &h.params {
                if let Some(v) = self.up_ready(template, values, run.dry).await? {
                    params.insert(k.clone(), v);
                }
            }
            let old = existing.iter().find(|x| x.name == h.name);
            if let Some(old) = old
                && old.phase == h.phase
                && matches!(&old.action, HookAction::Script(s) if s.script == h.script && s.params == params)
            {
                continue;
            }
            let verb = if old.is_some() { "update" } else { "add" };
            if run.change(format!("{}: {verb} hook {} ({})", w.role, h.name, h.phase)) {
                changed = true;
                let wl = workload.expect("created above");
                if old.is_some() {
                    self.hook_remove(wl, &h.name).await?;
                }
                self.hook_add(
                    wl,
                    NewHookRequest {
                        name: h.name.clone(),
                        phase: h.phase,
                        fail_on_error: None,
                        action: HookRequest::Script {
                            script: h.script.clone(),
                            params,
                        },
                    },
                )
                .await?;
            }
        }
        Ok(changed)
    }

    async fn up_edge(&self, target: &str, a: &UpAnswers, run: &mut UpRun) -> Result<()> {
        // Set up here, and still on the host: a rebuilt VM has lost it.
        if self.target_show(target).await?.edge.is_some()
            && self.edge_probe(target).await?.manifest.is_some()
        {
            return Ok(());
        }
        let what = format!("reverse proxy (Caddy) on {target}");
        if run.dry && run.changes.contains(&what) {
            return Ok(());
        }
        if run.change(what) {
            self.edge_install(
                target,
                EdgeInstallRequest {
                    kind: EdgeKind::Caddy,
                    email: a.get("acme_email").cloned(),
                    ca: AcmeCa::Production,
                    version: None,
                    exclusive: false,
                    open_firewall: true,
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn up_routes(
        &self,
        w: &RecipeWorkload,
        workload: Option<&str>,
        a: &mut UpAnswers,
        values: &Values<'_>,
        run: &mut UpRun,
    ) -> Result<()> {
        let tls = a.tls();
        let existing = match workload {
            Some(wl) => self.route_list(wl).await?.routes,
            None => Vec::new(),
        };
        let mut kept = BTreeSet::new();
        for r in &w.routes {
            let Some(host) = self.up_ready(&r.host, values, run.dry).await? else {
                continue;
            };
            let key = route_key(&host, r.path.as_deref());
            kept.insert(key.clone());
            let old = existing.iter().find(|x| x.host == host && x.path == r.path);
            if let Some(o) = old
                && o.service == r.service
                && o.tls == tls
                && o.keep_prefix == r.path.is_some()
            {
                continue;
            }
            if run.change(format!("{}: route {key} to {}", w.role, r.service)) {
                let wl = workload.expect("created above");
                if old.is_some() {
                    self.route_remove(wl, &key).await?;
                }
                self.route_add(
                    wl,
                    RouteRequest {
                        service: r.service.clone(),
                        port: r.port.clone(),
                        host: Some(host),
                        path: r.path.clone(),
                        tls: Some(tls),
                        keep_prefix: r.path.is_some(),
                        ..RouteRequest::default()
                    },
                )
                .await?;
            }
        }
        // Only routes this command made.
        let mine = a.saved.routes.get(&w.role).cloned().unwrap_or_default();
        for gone in mine.difference(&kept) {
            let still = existing
                .iter()
                .any(|x| route_key(&x.host, x.path.as_deref()) == *gone);
            if still && run.change(format!("{}: remove the old route {gone}", w.role)) {
                self.route_remove(workload.expect("has routes"), gone)
                    .await?;
            }
        }
        if !run.dry {
            a.saved.routes.insert(w.role.clone(), kept);
        }
        Ok(())
    }

    /// [`App::up_value`], which must have a value unless this is a dry run.
    async fn up_ready(
        &self,
        template: &str,
        values: &Values<'_>,
        dry: bool,
    ) -> Result<Option<String>> {
        match self.up_value(template, values).await? {
            None if !dry => Err(AppError::Invalid(format!("`{template}` has no value"))),
            v => Ok(v),
        }
    }

    /// `template` with its placeholders filled in; `None` when one is not there yet (only in
    /// a dry run, before its workload exists).
    async fn up_value(&self, template: &str, values: &Values<'_>) -> Result<Option<String>> {
        let mut out = String::new();
        for part in parse_template(template).map_err(AppError::Invalid)? {
            let r = match part {
                Part::Text(t) => {
                    out.push_str(t);
                    continue;
                }
                Part::Ref(r) => r,
            };
            let value = match Placeholder::parse(r).map_err(AppError::Invalid)? {
                Placeholder::Name(n @ ("scheme" | "port" | "secure")) => {
                    let on = values.answers.tls() != TlsMode::Off;
                    let v = match n {
                        "scheme" => ["http", "https"],
                        "port" => ["80", "443"],
                        _ => ["false", "true"],
                    };
                    Some(v[usize::from(on)].to_owned())
                }
                Placeholder::Name(n) => match n.split_once('.') {
                    Some(("egress", role)) => values.egress.get(role).cloned(),
                    Some(_) => values.answers.saved.generated.get(n).cloned(),
                    None => values.answers.get(n).cloned(),
                },
                Placeholder::Env {
                    role,
                    service,
                    var,
                    slice,
                } => {
                    let full = match values.workloads.get(role) {
                        None => None,
                        Some(wl) => {
                            let services = self.services_list(wl).await?;
                            match services.iter().find(|s| s.name == service) {
                                Some(s) => self.up_current(wl, s, var).await?,
                                None => None,
                            }
                        }
                    };
                    match (full, slice) {
                        (Some(v), Some((from, to))) => {
                            Some(v.get(from..to).map(str::to_owned).ok_or_else(|| {
                                AppError::Invalid(format!(
                                    "{role}'s {service} {var} is shorter than {to} characters"
                                ))
                            })?)
                        }
                        (v, _) => v,
                    }
                }
            };
            match value {
                Some(v) => out.push_str(&v),
                None => return Ok(None),
            }
        }
        Ok(Some(out))
    }

    /// Whether the domains' ports can be reached from here: without 80 and 443, certificates
    /// fail and Let's Encrypt starts limiting retries.
    pub async fn up_unreachable(
        &self,
        recipe: &Recipe,
        a: &UpAnswers,
        hosts: &BTreeMap<String, UpHost>,
    ) -> Vec<String> {
        let ports: &[u16] = match a.tls() {
            TlsMode::Off => &[80],
            TlsMode::Internal => &[443],
            TlsMode::Acme => &[80, 443],
        };
        let mut todo = Vec::new();
        let mut seen = BTreeSet::new();
        for ask in recipe.asks.iter().filter(|x| x.kind == AskKind::Domain) {
            let (Some(domain), Some(h)) = (
                a.get(&ask.name),
                ask.role.as_ref().and_then(|r| hosts.get(r)),
            ) else {
                continue;
            };
            let Some(ip) = resolve(domain).await.into_iter().next() else {
                continue;
            };
            if !seen.insert(ip) {
                continue;
            }
            let mut closed = Vec::new();
            for port in ports {
                let to = std::net::SocketAddr::from((ip, *port));
                let open = tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect(to)).await;
                match open {
                    Ok(Ok(_)) => {}
                    // Refused means the firewall let it through: Caddy opens 443 with its
                    // first HTTPS site.
                    Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                    _ => closed.push(port.to_string()),
                }
            }
            if !closed.is_empty() {
                todo.push(format!(
                    "firewall: allow TCP {} from anywhere to {} ({ip}), e.g. in its AWS security group",
                    closed.join(" and "),
                    h.target
                ));
            }
        }
        todo
    }

    /// Whether a workload must be applied although its plan is empty.
    pub fn up_pending(&self, a: &UpAnswers, workload: &str) -> bool {
        a.saved
            .pending
            .iter()
            .any(|role| a.saved.workloads.get(role).is_some_and(|w| w == workload))
    }

    /// Applies one workload of the env.
    pub async fn up_apply(
        &self,
        a: &mut UpAnswers,
        plan: &DeployPlan,
        actor: &str,
    ) -> Result<crate::ApplyReport> {
        let report = self.deploy_apply(plan, actor, true).await?;
        let done: Vec<String> = a
            .saved
            .workloads
            .iter()
            .filter(|(_, w)| **w == plan.workload)
            .map(|(r, _)| r.clone())
            .collect();
        for role in done {
            a.saved.pending.remove(&role);
        }
        self.up_save(a)?;
        Ok(report)
    }

    /// Requests each check's URL until it answers as expected; returns (name, URL, problem).
    pub async fn up_check(
        &self,
        recipe: &Recipe,
        a: &UpAnswers,
    ) -> Result<Vec<(String, String, Option<String>)>> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            // Private certificates cannot be verified from here.
            .danger_accept_invalid_certs(a.tls() == TlsMode::Internal)
            .build()
            .map_err(|e| AppError::Invalid(e.to_string()))?;
        let values = Values {
            answers: a,
            egress: BTreeMap::new(),
            workloads: BTreeMap::new(),
        };
        let deadline = tokio::time::Instant::now() + SETTLE;
        let mut out = Vec::new();
        for c in &recipe.checks {
            let Some(url) = self.up_value(&c.url, &values).await? else {
                continue;
            };
            let problem = loop {
                let problem = match client.get(&url).send().await {
                    Ok(r) if c.expect.contains(&r.status().as_u16()) => break None,
                    Ok(r) => format!("answered {}, expected {:?}", r.status(), c.expect),
                    Err(e) => {
                        let mut text = e.to_string();
                        let mut source = std::error::Error::source(&e);
                        while let Some(s) = source {
                            text = s.to_string();
                            source = s.source();
                        }
                        text
                    }
                };
                if tokio::time::Instant::now() >= deadline {
                    break Some(problem);
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            };
            out.push((c.name.clone(), url, problem));
        }
        Ok(out)
    }
}

pub(crate) async fn resolve(host: &str) -> Vec<Ipv4Addr> {
    match tokio::net::lookup_host((host, 80)).await {
        Ok(addrs) => addrs
            .filter_map(|a| match a.ip() {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_need_with_several_apis_sets_up_one() {
        use ikit_core::ResourceApi::{Amqp, S3, Sqs};
        let backend = |api| ikit_core::Backend {
            id: 1,
            name: "b".into(),
            api,
            provider: ikit_core::ResourceProvider::Aws,
            profile: None,
            options: Default::default(),
            created_at: chrono::Utc::now(),
        };
        // amqp first, but nothing can create it: sqs.
        assert_eq!(super::api_to_set_up(&[Amqp, Sqs], &[]), Some(Sqs));
        // One the org already has a backend for wins.
        assert_eq!(super::api_to_set_up(&[S3], &[backend(S3)]), Some(S3));
        assert_eq!(super::api_to_set_up(&[Amqp], &[]), None);
        assert_eq!(super::api_to_set_up(&[Amqp], &[backend(Amqp)]), Some(Amqp));
    }

    use std::io;

    use async_trait::async_trait;
    use ikit_core::RouteOrigin;

    use super::*;
    use crate::exec::{Exec, ExecOutput};
    use crate::testing::app;

    /// Answers every probe like a VM with one address.
    struct FakeHost;

    #[async_trait]
    impl Exec for FakeHost {
        async fn run(
            &self,
            _: &str,
            args: &[String],
            _: Option<&[u8]>,
            _: Duration,
        ) -> io::Result<ExecOutput> {
            let stdout = if args.iter().any(|a| a.contains("checkip")) {
                "local 10.0.0.5\npublic 127.0.0.1\n".to_owned()
            } else if args.iter().any(|a| a.contains("@@host")) {
                "@@host\n{\"kind\":\"caddy\",\"installed_by\":\"acme\",\"orgs\":[\"acme\"],\
                 \"installed_at\":\"2026-01-01T00:00:00Z\"}\n@@end\n"
                    .to_owned()
            } else {
                "hostname 127.0.0.1\n".to_owned()
            };
            Ok(ExecOutput {
                code: Some(0),
                stdout,
                ..ExecOutput::default()
            })
        }
    }

    const RECIPE: &str = "
name: demo
registry: registry.yaml
asks:
- {name: ui, kind: domain, prompt: UI, role: app, label: ui}
- {name: api, kind: domain, prompt: API, role: app, label: api}
- {name: pass, kind: secret, prompt: Pass, scope: org, reuse: [gw.PASS]}
- {name: tenant, kind: text, prompt: Tenant, default: acme}
generate:
- {name: vapid, kind: vapid, private: gw.PRIV, public: gw.PUB}
workloads:
- role: platform
  groups: {platform: [gw]}
  env: {gw: {PASS: '{{pass}}', PRIV: '{{vapid.private}}', PUB: '{{vapid.public}}', IPS: '{{egress.app}}'}}
- role: app
  groups: {app: [web]}
  env: {web: {KEY: 'k_{{platform/gw.SEED[0..8]}}', URL: '{{scheme}}://{{ui}}'}}
  routes: [{service: web, host: '{{ui}}'}]
";
    const REGISTRY: &str = "
services:
- name: gw
  category: platform
  versions:
  - version: 1.0.0
    image: gw:1.0.0
    env:
    - {name: PASS, secret: true, required: true}
    - {name: PRIV, secret: true, required: true}
    - {name: PUB, required: true}
    - {name: IPS}
    - {name: SEED, secret: true, generate: hex32}
- name: web
  category: app
  versions:
  - version: 1.0.0
    image: web:1.0.0
    ports: [{container: 80, name: http}]
    env: [{name: KEY, secret: true, required: true}, {name: URL, required: true}]
";

    async fn setup() -> (tempfile::TempDir, App, PathBuf, Recipe) {
        let (dir, app, _) = app().await;
        let app = app.with_exec(std::sync::Arc::new(FakeHost));
        std::fs::write(dir.path().join("recipe.yaml"), RECIPE).unwrap();
        std::fs::write(dir.path().join("registry.yaml"), REGISTRY).unwrap();
        let (file, recipe) = load_recipe(dir.path()).unwrap();
        app.target_attach("vm", Connection::Local).await.unwrap();
        // The edge is another module's business.
        let edge = ikit_core::EdgeConfig {
            kind: EdgeKind::Caddy,
            email: None,
            ca: AcmeCa::Production,
            version: None,
        };
        app.store
            .targets()
            .set_edge("vm", Some(&edge))
            .await
            .unwrap();
        (dir, app, file, recipe)
    }

    async fn answered(app: &App, recipe: &Recipe) -> (UpAnswers, Vec<UpQuestion>) {
        let mut a = app.up_answers("dev").unwrap();
        let mut asked = Vec::new();
        while let Some(q) = app
            .up_next_question(recipe, &mut a, &BTreeSet::new())
            .await
            .unwrap()
        {
            let v = match q.name.as_str() {
                "ui" => "ui.localhost",
                "api" => "api.localhost",
                "acme_email" => "ops@acme.dev",
                "target.platform" | "target.app" => "vm",
                _ => "s3cret",
            };
            app.up_answer(recipe, &mut a, &q.name, v).await.unwrap();
            asked.push(q);
        }
        (a, asked)
    }

    #[tokio::test]
    async fn asks_once_then_converges() {
        let (_dir, app, file, recipe) = setup().await;
        let (mut a, asked) = answered(&app, &recipe).await;
        let names: Vec<&str> = asked.iter().map(|q| q.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "target.platform",
                "target.app",
                "ui",
                "api",
                "pass",
                "acme_email"
            ]
        );
        assert_eq!(asked[0].suggestion.as_deref(), Some("vm"));
        assert_eq!(asked[3].suggestion.as_deref(), Some("api.localhost"));

        let hosts = app.up_hosts(&recipe, &a).await.unwrap();
        let dry = app
            .up_define(&file, &recipe, &mut a.clone(), &hosts, true)
            .await
            .unwrap();
        assert!(dry.todo.is_empty(), "{:?}", dry.todo);
        assert!(app.workload_list(None).await.unwrap().is_empty());

        let run = app
            .up_define(&file, &recipe, &mut a, &hosts, false)
            .await
            .unwrap();
        assert_eq!(run.workloads.len(), 2);
        let [pf, ap] = [&run.workloads[0], &run.workloads[1]];
        let seed = app.service_secret_value(pf, "gw", "SEED").await.unwrap();
        assert_eq!(
            app.service_secret_value(ap, "web", "KEY").await.unwrap(),
            format!("k_{}", &seed[..8])
        );
        let (gw, _) = app.service_show(pf, "gw").await.unwrap();
        // Both roles share the host, so Docker's networks may call too.
        assert_eq!(gw.env["IPS"], format!("10.0.0.5,127.0.0.1,{DOCKER_NETS}"));
        assert_eq!(gw.env["PUB"].len(), 87);

        // A second run asks nothing and changes nothing.
        let (mut b, asked) = answered(&app, &recipe).await;
        assert!(asked.is_empty());
        let again = app
            .up_define(&file, &recipe, &mut b, &hosts, true)
            .await
            .unwrap();
        assert!(again.changes.is_empty(), "{:?}", again.changes);
    }

    #[tokio::test]
    async fn a_new_domain_replaces_the_old_route_and_urls() {
        let (_dir, app, file, recipe) = setup().await;
        let (mut a, _) = answered(&app, &recipe).await;
        let hosts = app.up_hosts(&recipe, &a).await.unwrap();
        let run = app
            .up_define(&file, &recipe, &mut a, &hosts, false)
            .await
            .unwrap();
        // A route someone else made stays.
        let wl = &run.workloads[1];
        app.route_add(
            wl,
            RouteRequest {
                service: "web".into(),
                host: Some("mine.localhost".into()),
                ..RouteRequest::default()
            },
        )
        .await
        .unwrap();
        app.up_answer(&recipe, &mut a, "ui", "https://New.localhost/")
            .await
            .unwrap();
        app.up_define(&file, &recipe, &mut a, &hosts, false)
            .await
            .unwrap();
        let mut routes: Vec<String> = app
            .route_list(wl)
            .await
            .unwrap()
            .routes
            .into_iter()
            .inspect(|r| assert_eq!(r.origin, RouteOrigin::Manual))
            .map(|r| r.host)
            .collect();
        routes.sort();
        assert_eq!(routes, ["mine.localhost", "new.localhost"]);
        let (web, _) = app.service_show(wl, "web").await.unwrap();
        assert_eq!(web.env["URL"], "https://new.localhost");
    }

    #[tokio::test]
    async fn adopts_a_running_env_and_reuses_its_secrets() {
        let (_dir, app, file, recipe) = setup().await;
        let (mut a, _) = answered(&app, &recipe).await;
        let hosts = app.up_hosts(&recipe, &a).await.unwrap();
        let run = app
            .up_define(&file, &recipe, &mut a, &hosts, false)
            .await
            .unwrap();
        let pf = &run.workloads[0];
        let before = app.service_secret_value(pf, "gw", "PRIV").await.unwrap();
        // As if the env had been set up by hand.
        for key in secret_keys("acme", &app.config().unwrap().envs) {
            app.secrets.delete(&key).unwrap();
        }
        let (mut b, asked) = answered(&app, &recipe).await;
        assert!(
            asked.iter().all(|q| q.name != "pass"),
            "the password is reused"
        );
        assert_eq!(b.saved.workloads, a.saved.workloads);
        let again = app
            .up_define(&file, &recipe, &mut b, &hosts, false)
            .await
            .unwrap();
        assert!(again.changes.is_empty(), "{:?}", again.changes);
        let after = app.service_secret_value(pf, "gw", "PRIV").await.unwrap();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn refuses_bad_and_repeated_domains() {
        let (_dir, app, _, recipe) = setup().await;
        let mut a = app.up_answers("dev").unwrap();
        for bad in ["", "not a domain", "a.dev/path"] {
            assert!(
                app.up_answer(&recipe, &mut a, "ui", bad).await.is_err(),
                "{bad}"
            );
        }
        app.up_answer(&recipe, &mut a, "ui", "ui.acme.dev")
            .await
            .unwrap();
        assert!(
            app.up_answer(&recipe, &mut a, "api", "ui.acme.dev")
                .await
                .is_err()
        );
        assert!(app.up_answers("nope").is_err());
    }

    #[tokio::test]
    async fn a_domain_pointing_elsewhere_is_left_to_the_person() {
        let (_dir, app, file, recipe) = setup().await;
        let (mut a, _) = answered(&app, &recipe).await;
        let mut hosts = app.up_hosts(&recipe, &a).await.unwrap();
        for h in hosts.values_mut() {
            h.public_ip = None;
            h.local_ips.clear();
            h.address = Some(Ipv4Addr::new(203, 0, 113, 9));
        }
        let run = app
            .up_define(&file, &recipe, &mut a, &hosts, true)
            .await
            .unwrap();
        assert_eq!(run.todo.len(), 2, "{:?}", run.todo);
        assert!(run.todo[0].contains("203.0.113.9"));
    }

    #[test]
    fn vapid_pairs_are_p256_points() {
        let (k, p) = generate_vapid();
        assert_eq!((k.len(), p.len()), (43, 87));
        assert!(p.starts_with('B'));
        assert_ne!(generate_vapid().0, k);
    }
}
