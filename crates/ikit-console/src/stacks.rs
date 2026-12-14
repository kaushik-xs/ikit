//! Predefined stacks: every folder with a `recipe.yaml` in the stacks folder
//! (`IKIT_STACKS_DIR`, else the folder that holds `deploy/regere`).
//!
//! A stack is launched with `ikit up <folder>`, the same as from a terminal. Its form comes
//! from the recipe: a server per role, then the recipe's `asks`. Answers go in `--set`,
//! secrets in `IKIT_SECRET_<NAME>`. Check runs `ikit up --dry-run`, which says what is still
//! missing (logins, an AWS profile, ...) or what it would change.
//!
//! The regere stack keeps its own guided page (`/new`): it also sets up servers, local
//! buckets and tunnels, which `ikit up` does not.

use crate::ikit::{self, json_or};
use crate::jobs::Ctx;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};

/// `IKIT_SECRET_<NAME>` variables for `ikit up`.
pub type SecretEnv = Vec<(String, String)>;

/// How many fields the page can show (`in0`…`in47` in `ui/screens/stack.yaml`).
// shortcut: fixed slots (the page's state keys are top-level only); raise SLOTS and the
// screen's in0…inN together if a stack ever asks more.
pub const SLOTS: usize = 48;

/// How many questions Save as stack lets you edit (`qp0`/`qs0`… in `stack-save.yaml`).
pub const QUESTION_SLOTS: usize = 24;

/// The stack with its own guided page.
const GUIDED: &str = "regere";

/// What the console reads of a recipe. `ikit up` validates the whole file.
#[derive(Debug, Clone, Deserialize)]
struct RecipeHead {
    name: String,
    #[serde(default)]
    description: String,
    /// The workload it was saved from (`ikit wl save-stack`).
    #[serde(default)]
    saved_from: Option<String>,
    #[serde(default)]
    asks: Vec<AskHead>,
    #[serde(default)]
    workloads: Vec<WorkloadHead>,
}

#[derive(Debug, Clone, Deserialize)]
struct AskHead {
    name: String,
    kind: String,
    prompt: String,
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    reuse: Vec<String>,
    /// A hint only (e.g. the value the stack was saved from), shown as the placeholder.
    #[serde(default)]
    example: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct WorkloadHead {
    role: String,
    #[serde(default)]
    groups: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default)]
    routes: Vec<serde_yaml_ng::Value>,
    /// `service -> VAR -> value`: which vars read an answer (`{{name}}`).
    #[serde(default)]
    env: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Clone)]
pub struct Stack {
    /// The folder's name: the stack's address in the console.
    pub id: String,
    pub dir: PathBuf,
    recipe: RecipeHead,
    /// Saved in the org (`ikit wl save-stack`), not one of the predefined folders.
    pub saved: bool,
}

/// One form field, in slot order.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Field {
    /// `target.<role>`, an ask's name, or `acme_email`.
    pub name: String,
    /// target, domain, text, secret or email.
    pub kind: String,
    pub label: String,
    pub help: String,
    pub placeholder: String,
    /// The heading above the first field of its group (Servers, Domains, Values, Secrets,
    /// Optional); empty on the others.
    pub group: String,
    #[serde(rename = "groupCount")]
    pub group_count: usize,
    #[serde(rename = "groupHelp")]
    pub group_help: String,
    /// `service.VAR`s that take this answer.
    pub uses: Vec<String>,
}

/// Groups in form order: (key, heading, help).
const GROUPS: &[(&str, &str, &str)] = &[
    ("target", "Servers", "Where each workload runs."),
    (
        "domain",
        "Domains",
        "One per route. Answer one and the rest are suggested.",
    ),
    (
        "text",
        "Values",
        "What a person supplies; a hint shows what the saved env had, nothing is copied.",
    ),
    (
        "secret",
        "Secrets",
        "Kept in the org's secret store. Ones the org already holds are filled in.",
    ),
    ("email", "Certificates", "For HTTPS on the domains above."),
    (
        "optional",
        "Optional",
        "These have a default; change one only if you need to.",
    ),
];

/// The `service.VAR`s of `recipe` whose value reads the answer `name`.
fn uses_in(recipe: &RecipeHead, name: &str) -> Vec<String> {
    let needle = format!("{{{{{name}}}}}");
    recipe
        .workloads
        .iter()
        .flat_map(|w| &w.env)
        .flat_map(|(svc, vars)| {
            vars.iter()
                .filter(|(_, v)| v.contains(&needle))
                .map(move |(var, _)| format!("{svc}.{var}"))
        })
        .collect()
}

/// The Summary's line for the form's questions, e.g. `9: 2 domains, 3 values, 4 secrets`.
fn questions(fields: &[Field]) -> String {
    let mut parts = Vec::new();
    let mut total = 0;
    for f in fields
        .iter()
        .filter(|f| !f.group.is_empty() && !["target", "email"].contains(&f.kind.as_str()))
    {
        total += f.group_count;
        parts.push(format!("{} {}", f.group_count, f.group.to_lowercase()));
    }
    match total {
        0 => "None".into(),
        _ => format!("{total}: {}", parts.join(", ")),
    }
}

/// The stacks folder: `IKIT_STACKS_DIR`, else the parent of the regere deploy folder.
pub fn dir() -> PathBuf {
    if let Ok(d) = std::env::var("IKIT_STACKS_DIR")
        && !d.is_empty()
    {
        return PathBuf::from(d);
    }
    let regere = crate::launch::deploy_dir();
    regere
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("deploy"))
}

/// The stack in folder `dir`, if it has a recipe the console can read.
fn read(dir: PathBuf) -> Option<Stack> {
    let id = dir.file_name()?.to_str()?.to_string();
    let text = std::fs::read_to_string(dir.join("recipe.yaml")).ok()?;
    match serde_yaml_ng::from_str::<RecipeHead>(&text) {
        Ok(recipe) => Some(Stack {
            id,
            dir,
            recipe,
            saved: false,
        }),
        Err(e) => {
            tracing::warn!("{}/recipe.yaml: {e}", dir.display());
            None
        }
    }
}

/// Every stack in `dir`, by name. A folder whose recipe can't be read is left out.
pub fn list_in(dir: &Path) -> Vec<Stack> {
    let mut out: Vec<Stack> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| read(e.path()))
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The stacks saved in `org` (`ikit stack list`), then the predefined ones, by name. A
/// saved stack hides a predefined one of the same name.
pub async fn list(org: &str) -> Vec<Stack> {
    let saved = json_or(&["--org", org, "stack", "list"], json!([])).await;
    let mut out: Vec<Stack> = saved
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| read(PathBuf::from(s["dir"].as_str()?)))
        .map(|s| Stack { saved: true, ..s })
        .collect();
    for s in list_in(&dir()) {
        if !out.iter().any(|o| o.id == s.id) {
            out.push(s);
        }
    }
    out
}

/// A stack by its name; only names that `list` returns, so never a path.
pub async fn get(id: &str, org: &str) -> Option<Stack> {
    list(org).await.into_iter().find(|s| s.id == id)
}

impl Stack {
    fn guided(&self) -> bool {
        self.recipe.name == GUIDED
    }

    fn roles(&self) -> Vec<&str> {
        self.recipe
            .workloads
            .iter()
            .map(|w| w.role.as_str())
            .collect()
    }

    fn services(&self) -> usize {
        self.recipe
            .workloads
            .iter()
            .flat_map(|w| w.groups.values())
            .map(Vec::len)
            .sum()
    }

    fn has_routes(&self) -> bool {
        self.recipe.workloads.iter().any(|w| !w.routes.is_empty())
    }

    /// Save it again from the workload it was saved from (replacing it), if it says which.
    fn update_href(&self, org: &str) -> String {
        match (&self.recipe.saved_from, self.saved) {
            (Some(wl), true) => {
                format!("/stacks/save?org={org}&wl={wl}&name={}&replace=1", self.id)
            }
            _ => String::new(),
        }
    }

    fn href(&self, org: &str) -> String {
        match self.guided() {
            true => format!("/new?org={org}"),
            false => format!("/stacks/{}?org={org}", self.id),
        }
    }

    /// The form: a server per role, the asks without a default, the certificate email, then
    /// the asks with one. Leaving a field empty keeps what `ikit up` has or works out.
    pub fn fields(&self) -> Vec<Field> {
        let mut out: Vec<Field> = self
            .recipe
            .workloads
            .iter()
            .map(|w| Field {
                name: format!("target.{}", w.role),
                kind: "target".into(),
                label: format!("Server for {}", w.role),
                help: format!(
                    "Runs {}. Leave it on Automatic when the org has one server, or the {} workload already exists.",
                    w.groups.values().flatten().cloned().collect::<Vec<_>>().join(", "),
                    w.role
                ),
                placeholder: String::new(),
                ..Field::default()
            })
            .collect();
        let ask = |a: &AskHead| {
            let mut help = Vec::new();
            if let Some(d) = &a.default {
                help.push(format!("Default: {d}."));
            }
            if !a.reuse.is_empty() {
                help.push("Taken from an existing workload of the org when one has it.".into());
            }
            if a.kind == "secret" {
                help.push(
                    "Kept in the org's secret store; leave empty to keep the stored one.".into(),
                );
            } else if a.default.is_none() {
                help.push("Leave empty to keep the last answer.".into());
            }
            if a.scope.as_deref() == Some("org") {
                help.push("Used by every env of the org.".into());
            }
            Field {
                name: a.name.clone(),
                kind: match a.kind.as_str() {
                    "domain" | "secret" => a.kind.clone(),
                    _ => "text".into(),
                },
                label: a.prompt.clone(),
                help: help.join(" "),
                placeholder: a.default.clone().or(a.example.clone()).unwrap_or_default(),
                uses: self.uses(&a.name),
                ..Field::default()
            }
        };
        let needed: Vec<Field> = self
            .recipe
            .asks
            .iter()
            .filter(|a| a.default.is_none())
            .map(ask)
            .collect();
        for kind in ["domain", "text", "secret"] {
            out.extend(needed.iter().filter(|f| f.kind == kind).cloned());
        }
        if self.has_routes() {
            out.push(Field {
                name: "acme_email".into(),
                kind: "email".into(),
                label: "Email for HTTPS certificates".into(),
                help: "Let's Encrypt sends expiry notices here. Leave empty to use the org's."
                    .into(),
                placeholder: "ops@example.com".into(),
                ..Field::default()
            });
        }
        let optional = out.len();
        out.extend(
            self.recipe
                .asks
                .iter()
                .filter(|a| a.default.is_some())
                .map(ask),
        );
        // Headings: the first field of each group carries its group's name and size.
        let group_of = |i: usize, f: &Field| {
            if i >= optional {
                "optional"
            } else {
                f.kind.as_str()
            }
            .to_owned()
        };
        let keys: Vec<String> = out
            .iter()
            .enumerate()
            .map(|(i, f)| group_of(i, f))
            .collect();
        for (i, f) in out.iter_mut().enumerate() {
            if i > 0 && keys[i - 1] == keys[i] {
                continue;
            }
            if let Some((_, heading, help)) = GROUPS.iter().find(|g| g.0 == keys[i]) {
                f.group = (*heading).to_owned();
                f.group_help = (*help).to_owned();
                f.group_count = keys.iter().filter(|k| **k == keys[i]).count();
            }
        }
        out
    }

    /// The `service.VAR`s whose value reads the answer `name`.
    fn uses(&self, name: &str) -> Vec<String> {
        uses_in(&self.recipe, name)
    }

    fn is_secret(&self, name: &str) -> bool {
        self.recipe
            .asks
            .iter()
            .any(|a| a.name == name && a.kind == "secret")
    }

    /// `ikit up` for these answers: its arguments and the secrets' environment.
    pub fn up_args(&self, a: &Answers, apply: bool) -> Result<(Vec<String>, SecretEnv)> {
        let fields = self.fields();
        if a.values.len() > fields.len().max(SLOTS) {
            bail!("too many values");
        }
        let mut args: Vec<String> = ["--org", &a.org, "up"].map(String::from).to_vec();
        args.push(self.dir.to_string_lossy().into_owned());
        args.extend(["--env".into(), a.env.clone()]);
        let mut env = Vec::new();
        for (f, v) in fields.iter().zip(&a.values) {
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            if v.contains(['\n', '\r', '\0']) {
                bail!("{}: one line only", f.label);
            }
            if self.is_secret(&f.name) {
                env.push((
                    format!("IKIT_SECRET_{}", f.name.to_uppercase()),
                    v.to_string(),
                ));
            } else {
                args.extend(["--set".into(), format!("{}={v}", f.name)]);
            }
        }
        if apply {
            args.push("--yes".into());
        } else {
            args.extend(["--dry-run".into(), "-o".into(), "json".into()]);
        }
        Ok((args, env))
    }
}

/// What the form sends: values in field order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Answers {
    /// The stack's id (its folder's name).
    pub stack: String,
    pub org: String,
    pub env: String,
    pub values: Vec<String>,
}

impl Answers {
    fn check(&self) -> Result<()> {
        let ok = |s: &str| {
            !s.is_empty()
                && !s.starts_with('-')
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        if !ok(&self.org) {
            bail!("pick an org");
        }
        if !ok(&self.env) {
            bail!("pick an environment");
        }
        Ok(())
    }
}

/// The stacks page: the org's saved stacks, then the predefined ones; a tile each.
pub async fn index(wanted: Option<&str>) -> Result<Json> {
    let org = current_org(wanted).await;
    let all = list(&org).await;
    let tile = |s: &Stack| {
        let roles = s.roles();
        json!({
            "id": s.id,
            "name": s.recipe.name,
            "description": s.recipe.description,
            "roles": roles.join(", "),
            "sub": format!(
                "{} service{} · {} workload{}",
                s.services(),
                if s.services() == 1 { "" } else { "s" },
                roles.len(),
                if roles.len() == 1 { "" } else { "s" },
            ),
            "guided": s.guided(),
            "saved": s.saved,
            "savedFrom": s.recipe.saved_from.clone().unwrap_or_default(),
            "href": s.href(&org),
            "view": format!("/stacks/{}/view?org={org}", s.id),
            "update": s.update_href(&org),
        })
    };
    let saved: Vec<Json> = all.iter().filter(|s| s.saved).map(tile).collect();
    let predefined: Vec<Json> = all.iter().filter(|s| !s.saved).map(tile).collect();
    Ok(json!({
        "org": org,
        "saved": saved,
        "predefined": predefined,
        "dir": dir().display().to_string(),
    }))
}

/// One stack's form.
pub async fn page(id: &str, wanted: Option<&str>) -> Result<Json> {
    let org = current_org(wanted).await;
    let stack = get(id, &org)
        .await
        .ok_or_else(|| anyhow!("no stack `{id}` in {org} or {}", dir().display()))?;
    let orgs = json_or(&["org", "list"], json!([])).await;
    let list: Vec<Json> = orgs.as_array().cloned().unwrap_or_default();
    let (mut envs, mut targets) = (serde_json::Map::new(), serde_json::Map::new());
    for o in &list {
        let name = o["name"].as_str().unwrap_or_default().to_string();
        envs.insert(
            name.clone(),
            json!(
                o["envs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|e| json!({ "value": e, "label": e }))
                    .collect::<Vec<_>>()
            ),
        );
        let ts = json_or(&["--org", &name, "target", "list"], json!([])).await;
        targets.insert(
            name,
            json!(
                std::iter::once(json!({ "value": "", "label": "Automatic" }))
                    .chain(
                        ts.as_array()
                            .into_iter()
                            .flatten()
                            .filter(|t| t["connection"]["type"] != "k8s")
                            .map(|t| json!({ "value": t["name"], "label": t["name"] }))
                    )
                    .collect::<Vec<_>>()
            ),
        );
    }
    let fields = stack.fields();
    let first_env = envs
        .get(&org)
        .and_then(|e| e.as_array())
        .and_then(|e| e.first())
        .map(|e| e["value"].clone())
        .unwrap_or(json!(""));
    Ok(json!({
        "org": org,
        "orgOptions": list.iter().map(|o| json!({ "value": o["name"], "label": o["name"] })).collect::<Vec<_>>(),
        "envsByOrg": envs,
        "firstEnv": first_env,
        "targetsByOrg": targets,
        "stack": {
            "id": stack.id,
            "name": stack.recipe.name,
            "description": stack.recipe.description,
            "roles": stack.roles().join(", "),
            "dir": stack.dir.display().to_string(),
        },
        "count": fields.len(),
        "tooMany": fields.len() > SLOTS,
        "questions": questions(&fields),
        "fields": fields,
        "crumbs": [
            { "label": "Stacks", "href": format!("/stacks?org={org}") },
            { "label": stack.recipe.name },
        ],
    }))
}

pub async fn current_org(wanted: Option<&str>) -> String {
    let orgs = json_or(&["org", "list"], json!([])).await;
    let list = orgs.as_array().cloned().unwrap_or_default();
    let name = |o: &Json| o["name"].as_str().unwrap_or_default().to_string();
    wanted
        .filter(|w| list.iter().any(|o| o["name"] == *w))
        .map(String::from)
        .or_else(|| list.iter().find(|o| o["active"] == true).map(name))
        .or_else(|| list.first().map(name))
        .unwrap_or_default()
}

/// A dry run: what is still missing, or what `ikit up` would change.
pub async fn check(stack: &Stack, a: &Answers) -> Json {
    if let Err(e) = a.check() {
        return json!({ "ok": false, "error": e.to_string() });
    }
    let (args, env) = match stack.up_args(a, false) {
        Ok(x) => x,
        Err(e) => return json!({ "ok": false, "error": e.to_string() }),
    };
    let out = match ikit::stream(&args, &env, |_, _| {}).await {
        Ok(o) => o,
        Err(e) => return json!({ "ok": false, "error": format!("{e:#}") }),
    };
    read_check(&stack.fields(), out.ok, &out.stdout, &out.stderr)
}

/// Reads `ikit up --dry-run -o json`: `{questions}` (it then fails) or `{env, hosts, plan}`.
fn read_check(fields: &[Field], ok: bool, stdout: &str, stderr: &str) -> Json {
    let parsed: Option<Json> = serde_json::from_str(stdout.trim()).ok();
    if let Some(qs) = parsed.as_ref().and_then(|p| p["questions"].as_array()) {
        let missing: Vec<Json> = qs
            .iter()
            .map(|q| {
                let name = q["name"].as_str().unwrap_or_default();
                let hint = if let Some(f) = fields.iter().find(|f| f.name == name) {
                    format!("Fill in “{}” above.", f.label)
                } else if let Some(host) = name.strip_prefix("login.") {
                    format!("Add a login for {host} under Manage › Image registry logins, or run `ikit registry login {host}`.")
                } else if name == "aws_profile" {
                    "Run `ikit up` once in a terminal to pick a profile from ~/.aws (or pass --set aws_profile=<name>), or add a resource backend for the env.".into()
                } else {
                    format!("Run `ikit up` in a terminal to answer `{name}`.")
                };
                json!({ "name": name, "prompt": q["prompt"], "hint": hint })
            })
            .collect();
        return json!({ "ok": false, "missing": missing });
    }
    match parsed {
        Some(p) if ok && p.get("plan").is_some() => {
            let plan = &p["plan"];
            let hosts: Vec<Json> = p["hosts"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(role, h)| {
                    json!({
                        "role": role,
                        "target": h["target"],
                        "address": h["address"].as_str().unwrap_or("unknown address"),
                    })
                })
                .collect();
            json!({
                "ok": plan["todo"].as_array().is_none_or(|t| t.is_empty()),
                "changes": plan["changes"],
                "todo": plan["todo"],
                "warnings": plan["warnings"],
                "hosts": hosts,
            })
        }
        _ => json!({
            "ok": false,
            "error": match ikit::last_lines(stderr, 4) {
                e if e.is_empty() => "ikit up gave no answer".to_string(),
                e => e,
            },
        }),
    }
}

/// The launch job: `ikit up --yes`.
pub async fn run(ctx: Ctx, stack: Stack, a: Answers) -> Result<()> {
    a.check()?;
    let (args, env) = stack.up_args(&a, true)?;
    for (_, v) in &env {
        ctx.secret(v);
    }
    ctx.step(&format!("ikit up {}", stack.id));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    ctx.ikit_env(&refs, &env).await?;
    ctx.fact("Stack", stack.recipe.name.clone());
    ctx.fact("Environment", a.env.clone());
    ctx.link(
        &format!("Its workloads in {}", a.env),
        format!("/workloads?org={}&env={}", a.org, a.env),
    );
    Ok(())
}

/// Starts the launch job; its id.
pub fn start(jobs: &crate::jobs::Jobs, key: u64, stack: Stack, a: Answers) -> u64 {
    let title = format!("Launch {} in {}", stack.recipe.name, a.env);
    let step = format!("ikit up {}", stack.id);
    jobs.start(key, &title, "stack", &[step.as_str()], move |ctx| {
        run(ctx, stack, a)
    })
}

/// The Save as stack page: `wl` (else the org's first workload) written down as a stack
/// (`ikit wl save-stack --dry-run`), its services and the versions they're pinned to.
/// `links`: with the workloads it links to (default: when it has any).
pub async fn save_page(
    wanted: Option<&str>,
    wl: Option<&str>,
    links: Option<bool>,
    // Update: the stack's name, and replace it.
    name: Option<&str>,
    replace: bool,
) -> Result<Json> {
    let org = current_org(wanted).await;
    let wls = json_or(&["--org", &org, "wl", "list"], json!([])).await;
    let names: Vec<String> = wls
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w["name"].as_str().map(String::from))
        .collect();
    let wl = wl
        .filter(|w| names.iter().any(|n| n == w))
        .map(String::from)
        .or_else(|| names.first().cloned())
        .unwrap_or_default();
    let mut d = json!({
        "org": org,
        "wl": wl,
        "wlOptions": names.iter().map(|n| json!({ "value": n, "label": n })).collect::<Vec<_>>(),
        "dir": dir().display().to_string(),
        "existingCsv": format!(",{},", list(&org).await.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(",")),
        "crumbs": [
            { "label": "Stacks", "href": format!("/stacks?org={org}") },
            { "label": "Save as stack" },
        ],
    });
    if wl.is_empty() {
        return Ok(d);
    }
    let linked = json_or(&["--org", &org, "wl", "links", &wl], json!({})).await;
    let links_to: Vec<String> = linked["links_to"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(String::from))
        .collect();
    let with_links = links.unwrap_or(!links_to.is_empty()) && !links_to.is_empty();
    // A name the folder can take: the workload's without its env, e.g. wl-acme-00001.
    let name = name
        .filter(|n| ikit_core::is_slug(n))
        .map(String::from)
        .unwrap_or_else(|| {
            wl.split_once('-')
                .map_or(wl.as_str(), |(_, rest)| rest)
                .to_string()
        });
    let mut args = vec![
        "--org",
        org.as_str(),
        "--wl",
        wl.as_str(),
        "wl",
        "save-stack",
        name.as_str(),
        "--dry-run",
    ];
    if with_links {
        args.push("--with-links");
    }
    let preview = match ikit::json(&args).await {
        Ok(p) => p,
        Err(e) => {
            d["error"] = json!(e.to_string());
            return Ok(d);
        }
    };
    let files: Vec<Json> = preview["files"].as_array().cloned().unwrap_or_default();
    let recipe = files
        .iter()
        .find(|f| f["file"] == "recipe.yaml")
        .and_then(|f| f["text"].as_str())
        .unwrap_or_default();
    let head: RecipeHead = serde_yaml_ng::from_str(recipe)?;
    let moving: Vec<String> = preview["moving"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.as_str().map(String::from))
        .collect();
    let mut rows = Vec::new();
    for w in &head.workloads {
        for (group, services) in &w.groups {
            for s in services {
                let (service, version) = s.split_once('@').unwrap_or((s, ""));
                let (name, registry) = service.split_once('=').unwrap_or((service, service));
                rows.push(json!({
                    "key": format!("{}/{name}", w.role),
                    "role": w.role,
                    "group": group,
                    "service": shown(name, registry),
                    "version": version,
                    "moving": moving.contains(&format!("{registry}@{version}")),
                }));
            }
        }
    }
    d["name"] = json!(name);
    d["replaceDefault"] = json!(replace);
    d["linksTo"] = json!(links_to.join(", "));
    d["hasLinks"] = json!(!links_to.is_empty());
    d["withLinks"] = json!(with_links);
    d["rows"] = json!(rows);
    d["asks"] = json!(
        head.asks
            .iter()
            .map(|a| a.prompt.clone())
            .collect::<Vec<_>>()
            .join(", ")
    );
    // The questions it will ask, each editable (prompt, asked per env or once per org).
    let route_of = |name: &str| {
        let needle = format!("{{{{{name}}}}}");
        head.workloads
            .iter()
            .flat_map(|w| &w.routes)
            .filter(|r| r["host"].as_str().is_some_and(|h| h.contains(&needle)))
            .filter_map(|r| r["service"].as_str().map(|s| format!("route {s}")))
            .collect::<Vec<_>>()
    };
    let questions: Vec<Json> = head
        .asks
        .iter()
        .map(|a| {
            let mut uses = uses_in(&head, &a.name);
            uses.extend(route_of(&a.name));
            json!({
                "name": a.name,
                "kind": match a.kind.as_str() { "domain" => "Domain", "secret" => "Secret", _ => "Value" },
                "prompt": a.prompt,
                "scope": a.scope.as_deref().unwrap_or("env"),
                "uses": uses,
                "hint": a.example.clone().or(a.default.clone()).unwrap_or_default(),
            })
        })
        .collect();
    // State can only read top-level keys: each editable row's prompt and scope, flat.
    for (i, q) in questions.iter().take(QUESTION_SLOTS).enumerate() {
        d[format!("ip{i}")] = q["prompt"].clone();
        d[format!("is{i}")] = q["scope"].clone();
    }
    d["tooManyQuestions"] = json!(questions.len() > QUESTION_SLOTS);
    d["questions"] = json!(questions);
    d["files"] = json!(files);
    d["skipped"] = preview["skipped"].clone();
    d["moving"] = json!(moving.join(", "));
    d["movingCount"] = json!(moving.len());
    Ok(d)
}

/// What the Save as stack form sends.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveRequest {
    pub org: String,
    pub wl: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub with_links: bool,
    #[serde(default)]
    pub replace: bool,
    /// Pin versions on a moving image tag to the image's current digest first.
    #[serde(default)]
    pub pin_digests: bool,
    /// The Questions table: how each question is asked. Rows with no name are empty slots.
    #[serde(default)]
    pub asks: Vec<AskEdit>,
}

/// One row of the Questions table.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AskEdit {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub prompt: String,
    /// `env` or `org`.
    #[serde(default)]
    pub scope: String,
}

/// `ikit wl save-stack` flags for the Questions table's rows.
fn ask_args(asks: &[AskEdit]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for a in asks.iter().filter(|a| !a.name.is_empty()) {
        let plain = a
            .name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !plain {
            bail!("question `{}`: not a question name", a.name);
        }
        // Empty: keep the prompt ikit made.
        let prompt = a.prompt.trim();
        if prompt.len() > 120 || prompt.contains(|c: char| c.is_control()) {
            bail!(
                "question `{}`: a prompt is one line of up to 120 characters",
                a.name
            );
        }
        if !prompt.is_empty() {
            out.push(format!("--ask-prompt={}={prompt}", a.name));
        }
        match a.scope.as_str() {
            "org" | "env" => out.push(format!("--ask-scope={}={}", a.name, a.scope)),
            "" => {}
            other => bail!("question `{}`: asked `{other}`? use env or org", a.name),
        }
    }
    Ok(out)
}

/// Starts the save job (`ikit wl save-stack` into the stacks folder); its id.
pub fn save_start(jobs: &crate::jobs::Jobs, key: u64, r: SaveRequest) -> Result<u64> {
    if !ikit_core::is_slug(&r.name) {
        bail!("name it with lowercase letters, digits and dashes, e.g. orders-1-4");
    }
    if r.description.len() > 200 || r.description.contains(['\n', '\r']) {
        bail!("keep the description to one short line");
    }
    let asks = ask_args(&r.asks)?;
    let title = format!("Save {} as the stack {}", r.wl, r.name);
    let step = format!("ikit wl save-stack {}", r.name);
    Ok(jobs.start(
        key,
        &title,
        "stack",
        &[step.as_str()],
        move |ctx| async move {
            ctx.step(&format!("ikit wl save-stack {}", r.name));
            // Into the org's stacks: `ikit wl save-stack` refuses a name taken there unless
            // replacing, and the stack travels with the org.
            let mut args = vec![
                "--org",
                r.org.as_str(),
                "--wl",
                r.wl.as_str(),
                "wl",
                "save-stack",
                r.name.as_str(),
            ];
            let description = format!("--description={}", r.description);
            if !r.description.is_empty() {
                args.push(&description);
            }
            if r.with_links {
                args.push("--with-links");
            }
            if r.replace {
                args.push("--replace");
            }
            if r.pin_digests {
                args.push("--pin-digests");
            }
            args.extend(asks.iter().map(String::as_str));
            ctx.ikit(&args).await?;
            ctx.fact("Stack", r.name.clone());
            ctx.link("Launch it", format!("/stacks/{}?org={}", r.name, r.org));
            ctx.link(
                "Open the stack",
                format!("/stacks/{}/view?org={}", r.name, r.org),
            );
            ctx.link("All stacks", format!("/stacks?org={}", r.org));
            Ok(())
        },
    ))
}

/// One stack's page: what it deploys (every service at its pinned version), what it asks
/// and its files, with Launch, Update from workload and Delete.
/// A stack's service as a row shows it: an instance with the service it runs.
fn shown(name: &str, registry: &str) -> String {
    match name == registry {
        true => name.to_owned(),
        false => format!("{name} ({registry})"),
    }
}

pub async fn view_page(id: &str, wanted: Option<&str>) -> Result<Json> {
    let org = current_org(wanted).await;
    let stack = get(id, &org)
        .await
        .ok_or_else(|| anyhow!("no stack `{id}` in {org} or {}", dir().display()))?;
    let mut rows = Vec::new();
    for w in &stack.recipe.workloads {
        for (group, services) in &w.groups {
            for s in services {
                let (service, version) = s.split_once('@').unwrap_or((s, "latest"));
                let (name, registry) = service.split_once('=').unwrap_or((service, service));
                rows.push(json!({
                    "key": format!("{}/{name}", w.role),
                    "role": w.role,
                    "group": group,
                    "service": shown(name, registry),
                    "version": version,
                }));
            }
        }
    }
    let questions: Vec<Json> = stack
        .recipe
        .asks
        .iter()
        .map(|a| json!({ "name": a.name, "kind": a.kind, "prompt": a.prompt }))
        .collect();
    // The files a saved stack holds (`ikit_app` syncs only these); a predefined folder may
    // hold more, which this page doesn't list.
    let mut files = vec!["recipe.yaml".to_string(), "registry.yaml".to_string()];
    if let Ok(scripts) = std::fs::read_dir(stack.dir.join("scripts")) {
        let mut names: Vec<String> = scripts
            .flatten()
            .map(|e| format!("scripts/{}", e.file_name().to_string_lossy()))
            .collect();
        names.sort();
        files.extend(names);
    }
    let files: Vec<Json> = files
        .into_iter()
        .filter_map(|f| {
            let text = std::fs::read_to_string(stack.dir.join(&f)).ok()?;
            Some(json!({ "file": f, "text": text }))
        })
        .collect();
    let roles = stack.roles().join(", ");
    Ok(json!({
        "org": org,
        "stack": {
            "id": stack.id,
            "name": stack.recipe.name,
            "description": stack.recipe.description,
            "savedFrom": stack.recipe.saved_from.clone().unwrap_or_default(),
            "saved": stack.saved,
            "roles": roles,
            "services": stack.services(),
            "launch": stack.href(&org),
            "update": stack.update_href(&org),
        },
        "rows": rows,
        "questions": questions,
        "files": files,
        "crumbs": [
            { "label": "Stacks", "href": format!("/stacks?org={org}") },
            { "label": stack.recipe.name },
        ],
    }))
}

/// Starts the job that deletes the org's stack `id` (`ikit stack rm`); its id. Only a
/// saved stack: the predefined folders aren't the console's to delete.
pub async fn delete_start(
    jobs: &crate::jobs::Jobs,
    key: u64,
    org: String,
    id: String,
) -> Result<u64> {
    match get(&id, &org).await {
        Some(s) if s.saved => {}
        Some(_) => bail!("{id} is a predefined stack: delete its folder instead"),
        None => bail!("no stack `{id}` in {org}"),
    }
    let title = format!("Delete the stack {id}");
    Ok(jobs.start(
        key,
        &title,
        "stack",
        &["ikit stack rm"],
        move |ctx| async move {
            ctx.step("ikit stack rm");
            ctx.ikit(&["--org", &org, "stack", "rm", &id, "--yes"])
                .await?;
            ctx.fact("Stack", id.clone());
            ctx.link("Stacks", format!("/stacks?org={org}"));
            Ok(())
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy")
    }

    #[test]
    fn question_edits_become_flags() {
        let row = |n: &str, p: &str, s: &str| AskEdit {
            name: n.into(),
            prompt: p.into(),
            scope: s.into(),
        };
        let args =
            ask_args(&[row("smtp_pass", " SMTP password ", "org"), row("", "", "")]).unwrap();
        assert_eq!(
            args,
            [
                "--ask-prompt=smtp_pass=SMTP password",
                "--ask-scope=smtp_pass=org"
            ]
        );
        assert!(ask_args(&[row("x", "two\nlines", "env")]).is_err());
        assert_eq!(
            ask_args(&[row("x", " ", "env")]).unwrap(),
            ["--ask-scope=x=env"],
            "empty keeps ikit's"
        );
        assert!(ask_args(&[row("x; rm", "p", "env")]).is_err());
        assert!(ask_args(&[row("x", "p", "everywhere")]).is_err());
    }

    #[test]
    fn repo_stacks_are_listed() {
        let stacks = list_in(&repo());
        let ids: Vec<&str> = stacks.iter().map(|s| s.id.as_str()).collect();
        assert!(
            ids.contains(&"regere") && ids.contains(&"regere-app"),
            "{ids:?}"
        );
        let regere = stacks.iter().find(|s| s.id == "regere").unwrap();
        assert!(regere.guided() && regere.href("acme") == "/new?org=acme");
        for s in &stacks {
            assert!(
                s.fields().len() <= SLOTS,
                "{} has more fields than the page shows",
                s.id
            );
        }
    }

    #[test]
    fn fields_follow_the_recipe() {
        let app = list_in(&repo())
            .into_iter()
            .find(|s| s.id == "regere-app")
            .unwrap();
        let names: Vec<String> = app.fields().into_iter().map(|f| f.name).collect();
        assert_eq!(
            names,
            [
                "target.app",
                "ui_domain",
                "api_domain",
                "platform_gw_url",
                "sockudo_url",
                "platform_gw_key",
                "smtp_pass",
                "acme_email",
                "tenant",
                "tenant_name",
                "logo_url",
            ]
        );
    }

    #[test]
    fn fields_are_grouped_with_what_uses_them() {
        let app = list_in(&repo())
            .into_iter()
            .find(|s| s.id == "regere-app")
            .unwrap();
        let f = app.fields();
        let heads: Vec<(&str, usize)> = f
            .iter()
            .filter(|f| !f.group.is_empty())
            .map(|f| (f.group.as_str(), f.group_count))
            .collect();
        assert_eq!(
            heads,
            [
                ("Servers", 1),
                ("Domains", 2),
                ("Values", 2),
                ("Secrets", 2),
                ("Certificates", 1),
                ("Optional", 3)
            ]
        );
        let smtp = f.iter().find(|f| f.name == "smtp_pass").unwrap();
        assert!(
            smtp.uses.contains(&"authrs.SMTP_PASS".to_owned()),
            "{:?}",
            smtp.uses
        );
        assert_eq!(
            super::questions(&f),
            "9: 2 domains, 2 values, 2 secrets, 3 optional"
        );
    }

    #[test]
    fn secrets_go_in_the_environment() {
        let app = list_in(&repo())
            .into_iter()
            .find(|s| s.id == "regere-app")
            .unwrap();
        let mut values = vec![String::new(); app.fields().len()];
        values[0] = "vm1".into();
        values[1] = "ui.acme.dev".into();
        let key = app
            .fields()
            .iter()
            .position(|f| f.name == "platform_gw_key")
            .unwrap();
        values[key] = "pgw_secret".into();
        let a = Answers {
            stack: "regere-app".into(),
            org: "acme".into(),
            env: "qa".into(),
            values,
        };
        let (args, env) = app.up_args(&a, true).unwrap();
        assert!(args.windows(2).any(|w| w == ["--set", "target.app=vm1"]));
        assert!(
            args.windows(2)
                .any(|w| w == ["--set", "ui_domain=ui.acme.dev"])
        );
        assert!(!args.iter().any(|x| x.contains("pgw_secret")));
        assert_eq!(
            env,
            [(
                "IKIT_SECRET_PLATFORM_GW_KEY".to_string(),
                "pgw_secret".to_string()
            )]
        );
        assert_eq!(args.last().unwrap(), "--yes");
        // Empty answers are left to ikit.
        assert!(!args.iter().any(|x| x.starts_with("tenant=")));
    }

    #[test]
    fn check_reads_questions_and_plans() {
        let fields = vec![Field {
            name: "ui_domain".into(),
            kind: "domain".into(),
            label: "Domain for the UI".into(),
            help: String::new(),
            placeholder: String::new(),
            ..Field::default()
        }];
        let q = r#"{"questions":[{"name":"ui_domain","kind":"domain","prompt":"Domain for the UI"},{"name":"login.ghcr.io","kind":"login","prompt":"Login"}]}"#;
        let r = read_check(&fields, false, q, "Error: needs answers");
        assert_eq!(r["ok"], false);
        assert_eq!(r["missing"].as_array().unwrap().len(), 2);
        assert!(
            r["missing"][1]["hint"]
                .as_str()
                .unwrap()
                .contains("ikit registry login ghcr.io")
        );

        let p = r#"{"env":"qa","hosts":{"app":{"target":"vm1","address":"1.2.3.4"}},"plan":{"changes":["create workload"],"todo":[],"warnings":[],"workloads":[]}}"#;
        let r = read_check(&fields, true, p, "");
        assert_eq!(r["ok"], true);
        assert_eq!(r["hosts"][0]["target"], "vm1");

        let r = read_check(&fields, false, "", "Error: unknown env `zz`");
        assert_eq!(r["error"], "Error: unknown env `zz`");
    }
}
