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

/// How many fields the page can show (`in0`…`in11` in `ui/screens/stack.yaml`).
pub const SLOTS: usize = 12;

/// The stack with its own guided page.
const GUIDED: &str = "regere";

/// What the console reads of a recipe. `ikit up` validates the whole file.
#[derive(Debug, Clone, Deserialize)]
struct RecipeHead {
    name: String,
    #[serde(default)]
    description: String,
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
}

#[derive(Debug, Clone)]
pub struct Stack {
    /// The folder's name: the stack's address in the console.
    pub id: String,
    pub dir: PathBuf,
    recipe: RecipeHead,
}

/// One form field, in slot order.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Field {
    /// `target.<role>`, an ask's name, or `acme_email`.
    pub name: String,
    /// target, domain, text, secret or email.
    pub kind: String,
    pub label: String,
    pub help: String,
    pub placeholder: String,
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

/// Every stack in `dir`, by name. A folder whose recipe can't be read is left out.
pub fn list_in(dir: &Path) -> Vec<Stack> {
    let mut out: Vec<Stack> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_str()?.to_string();
            let dir = e.path();
            let text = std::fs::read_to_string(dir.join("recipe.yaml")).ok()?;
            match serde_yaml_ng::from_str::<RecipeHead>(&text) {
                Ok(recipe) => Some(Stack { id, dir, recipe }),
                Err(e) => {
                    tracing::warn!("{}/recipe.yaml: {e}", dir.display());
                    None
                }
            }
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn list() -> Vec<Stack> {
    list_in(&dir())
}

/// A stack by its folder name; only names that `list` returns, so never a path.
pub fn get(id: &str) -> Option<Stack> {
    list().into_iter().find(|s| s.id == id)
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
            }
        };
        out.extend(
            self.recipe
                .asks
                .iter()
                .filter(|a| a.default.is_none())
                .map(ask),
        );
        if self.has_routes() {
            out.push(Field {
                name: "acme_email".into(),
                kind: "email".into(),
                label: "Email for HTTPS certificates".into(),
                help: "Let's Encrypt sends expiry notices here. Leave empty to use the org's."
                    .into(),
                placeholder: "ops@example.com".into(),
            });
        }
        out.extend(
            self.recipe
                .asks
                .iter()
                .filter(|a| a.default.is_some())
                .map(ask),
        );
        out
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

/// The stacks page: one card per stack.
pub async fn index(wanted: Option<&str>) -> Result<Json> {
    let org = current_org(wanted).await;
    let stacks: Vec<Json> = list()
        .iter()
        .map(|s| {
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
                "href": s.href(&org),
            })
        })
        .collect();
    Ok(json!({
        "org": org,
        "stacks": stacks,
        "dir": dir().display().to_string(),
    }))
}

/// One stack's form.
pub async fn page(id: &str, wanted: Option<&str>) -> Result<Json> {
    let stack = get(id).ok_or_else(|| anyhow!("no stack `{id}` in {}", dir().display()))?;
    let orgs = json_or(&["org", "list"], json!([])).await;
    let list: Vec<Json> = orgs.as_array().cloned().unwrap_or_default();
    let org = current_org(wanted).await;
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
        "existingCsv": format!(",{},", list().iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(",")),
        "crumbs": [
            { "label": "Workloads", "href": "/workloads" },
            { "label": "Launch a stack", "href": format!("/stacks?org={org}") },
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
    let name = wl
        .split_once('-')
        .map_or(wl.as_str(), |(_, rest)| rest)
        .to_string();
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
                rows.push(json!({
                    "key": format!("{}/{service}", w.role),
                    "role": w.role,
                    "group": group,
                    "service": service,
                    "version": version,
                    "moving": moving.contains(s),
                }));
            }
        }
    }
    d["name"] = json!(name);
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
}

/// Starts the save job (`ikit wl save-stack` into the stacks folder); its id.
pub fn save_start(jobs: &crate::jobs::Jobs, key: u64, r: SaveRequest) -> Result<u64> {
    if !ikit_core::is_slug(&r.name) {
        bail!("name it with lowercase letters, digits and dashes, e.g. orders-1-4");
    }
    if r.description.len() > 200 || r.description.contains(['\n', '\r']) {
        bail!("keep the description to one short line");
    }
    let target = dir().join(&r.name);
    if target.join("recipe.yaml").exists() && !r.replace {
        bail!(
            "there's already a stack called {}: pick another name, or replace it",
            r.name
        );
    }
    let title = format!("Save {} as the stack {}", r.wl, r.name);
    let step = format!("ikit wl save-stack {}", r.name);
    Ok(jobs.start(
        key,
        &title,
        "stack",
        &[step.as_str()],
        move |ctx| async move {
            ctx.step(&format!("ikit wl save-stack {}", r.name));
            let target = target.display().to_string();
            let mut args = vec![
                "--org",
                r.org.as_str(),
                "--wl",
                r.wl.as_str(),
                "wl",
                "save-stack",
                r.name.as_str(),
                "--dir",
                target.as_str(),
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
            ctx.ikit(&args).await?;
            ctx.fact("Stack", r.name.clone());
            ctx.fact("Folder", target);
            ctx.link("Launch it", format!("/stacks/{}?org={}", r.name, r.org));
            ctx.link("All stacks", format!("/stacks?org={}", r.org));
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
                "platform_gw_key",
                "sockudo_url",
                "smtp_pass",
                "acme_email",
                "tenant",
                "tenant_name",
                "logo_url",
            ]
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
        values[4] = "pgw_secret".into();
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
