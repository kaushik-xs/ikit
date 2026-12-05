//! `ikit env`: whole environments (an app workload and the platform workload it uses), made
//! by a recipe folder's `env-up.sh` (e.g. deploy/regere). Each step is an ikit command of
//! its own, so remote locking and syncing stay those commands'.
//!
//! What `env new` made is remembered in `<org>/environments/<name>.json` as it goes, so it
//! can be tried again or undone. It holds no secrets.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, bail};
use clap::Subcommand;
use ikit_app::{WorkloadHealth, platform_of};
use inquire::{Password, PasswordDisplayMode, Select, Text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::Ctx;
use crate::output::{Output, print_json, table};

#[derive(Debug, Subcommand)]
pub enum EnvCmd {
    /// Show each env's hardening profile, or set one: off, baseline (no-new-privileges, a
    /// pids limit, log rotation), restricted (also every capability dropped, a read-only
    /// root, memory and CPU limits) or custom (config.yaml `hardening.custom`). Services
    /// change on their next apply; `ikit plan` shows each field.
    Hardening {
        env: Option<String>,
        profile: Option<ikit_core::hardening::Profile>,
    },
    /// List environments: each app with its platform, state and address, and launches that
    /// didn't finish.
    #[command(alias = "ls")]
    List,
    /// Check what a new environment needs, without changing anything. Exits 2 when
    /// something stops it.
    Check(NewArgs),
    /// Create an environment on one machine, reachable from that machine: checks, then both
    /// workloads, secrets, hooks, ports and deploys. The email password comes from SMTP_PASS
    /// or a prompt and can wait.
    New(NewArgs),
    /// Point an app at a platform on the same target, and deploy. Data is kept.
    Connect {
        /// The app's workload.
        app: String,
        /// The platform's workload (default: picked from a list; the only one there is).
        #[arg(long)]
        platform: Option<String>,
        /// Recipe folder (default: the last one used).
        #[arg(long, env = "IKIT_ENV_RECIPE", value_name = "DIR")]
        recipe: Option<PathBuf>,
        #[arg(long, short)]
        yes: bool,
    },
    /// Try a launch that didn't finish again: from the deploys if it got that far, else from
    /// the start (what it made is removed first).
    Retry {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove what `env new` made: both workloads with their data, buckets and queues. The
    /// name stays in the org.
    Undo {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Clone, clap::Args)]
pub struct NewArgs {
    /// What it's called: lowercase letters and digits. Added to the org's environments.
    pub name: Option<String>,
    /// Where it runs: a target, or `local` for this machine (attached if needed).
    #[arg(long)]
    pub target: Option<String>,
    /// Recipe folder holding env.yaml and env-up.sh (default: the last one used, or
    /// deploy/regere under the current folder).
    #[arg(long, env = "IKIT_ENV_RECIPE", value_name = "DIR")]
    pub recipe: Option<PathBuf>,
}

/// `env.yaml` in a recipe folder.
#[derive(Debug, Deserialize)]
struct Recipe {
    #[serde(default)]
    services: Vec<String>,
    #[serde(default)]
    scripts: Vec<String>,
    #[serde(default)]
    image_registries: Vec<String>,
    /// The service whose port opens it.
    #[serde(default)]
    open: String,
    #[serde(default)]
    login: String,
}

/// What `env new` made so far.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Journal {
    name: String,
    target: String,
    recipe: PathBuf,
    /// Platform, then app.
    workloads: Vec<String>,
    /// `running`, `failed`, `ready`.
    status: String,
    /// Both are set up; only deploying is left.
    #[serde(default)]
    deploying: bool,
    #[serde(default)]
    error: String,
    pid: u32,
}

/// This executable, for one org.
pub struct Ikit {
    exe: PathBuf,
    base: Vec<String>,
    org: String,
    home: PathBuf,
}

impl Ikit {
    pub fn new(ctx: &Ctx, org: &str) -> anyhow::Result<Self> {
        Ok(Self {
            exe: std::env::current_exe()?,
            base: ctx.forward.clone(),
            org: org.to_owned(),
            home: ctx
                .paths
                .orgs_dir()
                .parent()
                .context("ikit home")?
                .to_path_buf(),
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.exe);
        c.args(&self.base)
            .args(["--no-input", "--org", &self.org])
            .args(args)
            .env("IKIT_HOME", &self.home)
            .env_remove("IKIT_WL")
            .stdin(Stdio::null());
        c
    }

    /// Runs a command whose output is shown.
    async fn run(&self, args: &[&str]) -> anyhow::Result<()> {
        eprintln!("+ ikit {}", args.join(" "));
        let status = self
            .command(args)
            .stdout(std::io::stderr())
            .status()
            .await?;
        if !status.success() {
            bail!("ikit {} failed", args.join(" "));
        }
        Ok(())
    }

    /// Runs a command and reads its JSON.
    pub async fn json(&self, args: &[&str]) -> anyhow::Result<Value> {
        let out = self.command(args).args(["-o", "json"]).output().await?;
        if out.stdout.is_empty() {
            bail!(
                "ikit {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        serde_json::from_slice(&out.stdout).with_context(|| format!("ikit {}", args.join(" ")))
    }
}

pub async fn run(ctx: &Ctx, cmd: EnvCmd) -> anyhow::Result<()> {
    match cmd {
        EnvCmd::List => list(ctx).await,
        EnvCmd::Hardening { env, profile } => hardening(ctx, env, profile).await,
        EnvCmd::Check(args) => check_cmd(ctx, args).await,
        EnvCmd::New(args) => new(ctx, args).await,
        EnvCmd::Connect {
            app,
            platform,
            recipe,
            yes,
        } => connect(ctx, &app, platform, recipe, yes).await,
        EnvCmd::Retry { name, yes } => retry(ctx, &name, yes).await,
        EnvCmd::Undo { name, yes } => undo(ctx, &name, yes).await,
    }
}

async fn hardening(
    ctx: &Ctx,
    env: Option<String>,
    profile: Option<ikit_core::hardening::Profile>,
) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    if let (Some(env), Some(p)) = (&env, profile) {
        app.hardening_set_profile(env, p)?;
        println!("`{env}` now uses the {p} profile. Run `ikit plan` on its workloads to review.");
        return Ok(());
    }
    let config = app.config()?;
    let envs: Vec<&String> = config
        .envs
        .iter()
        .filter(|e| env.as_ref().is_none_or(|x| x == *e))
        .collect();
    if ctx.output == Output::Json {
        let rows: Vec<serde_json::Value> = envs
            .iter()
            .map(|e| {
                serde_json::json!({
                    "env": e,
                    "profile": config.hardening.profile(e),
                    "locked": config.hardening.locked.contains(e),
                    "settings": config.hardening.for_env(e),
                })
            })
            .collect();
        return print_json(&rows);
    }
    let rows: Vec<(String, String)> = envs
        .iter()
        .map(|e| {
            let locked = if config.hardening.locked.contains(e) {
                " (locked)"
            } else {
                ""
            };
            (
                (*e).clone(),
                format!("{}{locked}", config.hardening.profile(e)),
            )
        })
        .collect();
    let mut t = table(&["ENV", "PROFILE"]);
    for (e, p) in rows {
        t.add_row(vec![e, p]);
    }
    println!("{t}");
    Ok(())
}

fn org_of(ctx: &Ctx) -> anyhow::Result<String> {
    Ok(ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?)
}

// ── journals ──────────────────────────────────────────────────────────────────────────────

fn journal_dir(ctx: &Ctx, org: &str) -> PathBuf {
    ctx.paths.org(org).dir.join("environments")
}

fn save(ctx: &Ctx, org: &str, j: &Journal) -> anyhow::Result<()> {
    let dir = journal_dir(ctx, org);
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("{}.json.tmp", j.name));
    fs::write(&tmp, serde_json::to_vec_pretty(j)?)?;
    fs::rename(tmp, dir.join(format!("{}.json", j.name)))?;
    Ok(())
}

fn read_journal(path: &Path) -> Option<Journal> {
    let mut j: Journal = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    if j.status == "running" && !alive(j.pid) {
        j.status = "failed".into();
        j.error = "interrupted".into();
    }
    Some(j)
}

fn journals(ctx: &Ctx, org: &str) -> Vec<Journal> {
    let mut out: Vec<Journal> = fs::read_dir(journal_dir(ctx, org))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| read_journal(&e.path()))
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn journal(ctx: &Ctx, org: &str, name: &str) -> anyhow::Result<Journal> {
    // A name from the command line names a file: only plain ones.
    if !ikit_core::workload::is_env(name) {
        bail!("`{name}` is not an environment name");
    }
    journals(ctx, org)
        .into_iter()
        .find(|j| j.name == name)
        .with_context(|| format!("`ikit env new` made no environment `{name}` in {org}"))
}

fn forget(ctx: &Ctx, org: &str, name: &str) -> anyhow::Result<()> {
    fs::remove_file(journal_dir(ctx, org).join(format!("{name}.json")))?;
    Ok(())
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|p| p > 0 && unsafe { libc::kill(p, 0) } == 0)
}

#[cfg(not(unix))]
fn alive(_pid: u32) -> bool {
    true
}

// ── the recipe ────────────────────────────────────────────────────────────────────────────

/// The recipe folder: given, or the last one used, or deploy/regere here.
fn recipe_dir(ctx: &Ctx, org: &str, given: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let last = journal_dir(ctx, org).join("recipe");
    let found = given
        .or_else(|| {
            fs::read_to_string(&last)
                .ok()
                .map(|s| PathBuf::from(s.trim()))
        })
        .or_else(|| Some(PathBuf::from("deploy/regere")))
        .filter(|d| d.join("env-up.sh").is_file());
    let Some(dir) = found else {
        bail!(
            "no recipe folder: pass --recipe DIR (it holds env.yaml and env-up.sh, e.g. deploy/regere)"
        );
    };
    let dir = fs::canonicalize(&dir)?;
    Ok(dir)
}

fn remember_recipe(ctx: &Ctx, org: &str, dir: &Path) -> anyhow::Result<()> {
    let d = journal_dir(ctx, org);
    fs::create_dir_all(&d)?;
    fs::write(d.join("recipe"), dir.display().to_string())?;
    Ok(())
}

fn read_recipe(dir: &Path) -> anyhow::Result<Recipe> {
    let file = dir.join("env.yaml");
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    serde_yaml_ng::from_str(&text).with_context(|| file.display().to_string())
}

/// Names of the services a registry.yaml defines.
fn recipe_services(dir: &Path) -> Vec<String> {
    let text = fs::read_to_string(dir.join("registry.yaml")).unwrap_or_default();
    let v: Value = serde_yaml_ng::from_str(&text).unwrap_or(Value::Null);
    names(&v["services"])
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["name"].as_str().map(String::from))
        .collect()
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

// ── checks ────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
struct Check {
    what: &'static str,
    value: String,
    /// `ok`, `note` or `stop`.
    level: &'static str,
    help: String,
}

struct Checked {
    checks: Vec<Check>,
    /// The target's name; none yet for a machine to attach.
    target: Option<String>,
    import: bool,
    add_env: bool,
    bind: Option<(String, String)>,
}

impl Checked {
    fn stop(&self) -> Option<&Check> {
        self.checks.iter().find(|c| c.level == "stop")
    }
}

async fn which(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

fn docker_login(host: &str) -> bool {
    let dir = std::env::var("DOCKER_CONFIG")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".docker")));
    let v: Value = dir
        .ok()
        .and_then(|d| fs::read(d.join("config.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    v["auths"].get(host).is_some() || v["credHelpers"].get(host).is_some()
}

async fn check(ik: &Ikit, name: &str, target: &str, dir: &Path) -> anyhow::Result<Checked> {
    let recipe = read_recipe(dir)?;
    let mut checks = Vec::new();
    let mut add = |what, level, value: String, help: &str| {
        checks.push(Check {
            what,
            value,
            level,
            help: help.to_owned(),
        })
    };
    let show = ik.json(&["org", "show"]).await?;
    let envs: Vec<String> = show["envs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().map(String::from))
        .collect();
    let config = PathBuf::from(text(&show, "dir")).join("config.yaml");
    let config: ikit_core::Config = fs::read_to_string(config)
        .ok()
        .and_then(|s| serde_yaml_ng::from_str(&s).ok())
        .unwrap_or_default();
    let add_env = !envs.iter().any(|e| e == name);
    if !ikit_core::workload::is_env(name) {
        add(
            "name",
            "stop",
            name.into(),
            "lowercase letters and digits only, up to 16, starting with a letter",
        );
    } else if config.require_digest_envs.iter().any(|e| e == name) {
        add(
            "name",
            "stop",
            name.into(),
            "this environment takes pinned releases only",
        );
    } else {
        add(
            "name",
            "ok",
            if add_env {
                format!("{name} (new)")
            } else {
                name.into()
            },
            "",
        );
    }
    for (tool, why) in [
        ("bash", "env-up.sh needs it"),
        ("jq", "env-up.sh needs it"),
        ("docker", "makes the web push keys"),
    ] {
        if !which(tool).await {
            add("tools", "stop", format!("no {tool}"), why);
        }
    }
    // Where it runs.
    let targets = ik.json(&["target", "list"]).await?;
    let all = targets.as_array().cloned().unwrap_or_default();
    let found = all.iter().find(|t| {
        if target == "local" {
            t["connection"]["type"] == "local"
        } else {
            t["name"] == target
        }
    });
    match (found, target) {
        (Some(t), _) => {
            let n = text(t, "name");
            match ik
                .command(&["target", "test", &n])
                .stdout(Stdio::null())
                .output()
                .await
            {
                Ok(o) if o.status.success() => add("where", "ok", format!("{n} answers"), ""),
                _ => add(
                    "where",
                    "stop",
                    format!("{n} is not answering"),
                    "start it, or pick another target",
                ),
            }
        }
        (None, "local") => add("where", "ok", "this machine (will be attached)".into(), ""),
        (None, t) => add(
            "where",
            "stop",
            format!("no target {t}"),
            "see `ikit target list`; `local` is this machine",
        ),
    }
    let target_name = found.map(|t| text(t, "name"));
    let is_local = target == "local" || found.is_some_and(|t| t["connection"]["type"] == "local");
    // Images.
    let logins = ik.json(&["registry", "logins"]).await?;
    for host in &recipe.image_registries {
        let login = logins
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| l["host"] == host.as_str());
        match login {
            Some(l) => add(
                "images",
                "ok",
                format!("{host}, signed in as {}", text(l, "username")),
                "",
            ),
            None if is_local && docker_login(host) => {
                add("images", "ok", format!("{host}, Docker is signed in"), "")
            }
            None => add(
                "images",
                "stop",
                format!("{host}: not signed in"),
                "run `ikit registry login` for it",
            ),
        }
    }
    // Services and scripts: what the org has stays as it is.
    let have = names(&ik.json(&["registry", "list"]).await?);
    let missing: Vec<&String> = recipe
        .services
        .iter()
        .filter(|s| !have.contains(s))
        .collect();
    let offered = recipe_services(dir);
    let lost: Vec<String> = missing
        .iter()
        .filter(|s| !offered.contains(s))
        .map(|s| s.to_string())
        .collect();
    let import = !missing.is_empty();
    if !lost.is_empty() {
        add(
            "services",
            "stop",
            format!("no {}", lost.join(", ")),
            "neither the org's registry nor the recipe's registry.yaml has them",
        );
    } else if import {
        add(
            "services",
            "ok",
            format!("{} will be imported", missing.len()),
            "",
        );
    } else {
        add(
            "services",
            "ok",
            format!("all {} found", recipe.services.len()),
            "",
        );
    }
    let no_script: Vec<&String> = recipe
        .scripts
        .iter()
        .filter(|s| !dir.join("scripts").join(format!("{s}.sh")).is_file())
        .collect();
    if let Some(s) = no_script.first() {
        add(
            "scripts",
            "stop",
            format!("no {s}.sh"),
            "the recipe's scripts folder should have it",
        );
    }
    // Buckets.
    let b = ik.json(&["res", "backend", "list"]).await?;
    let bound = |api: &str| {
        b["bindings"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| x["env"] == name && x["api"] == api)
    };
    let backend = |api: &str| {
        b["backends"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|x| x["api"] == api)
            .map(|x| text(x, "name"))
    };
    let mut bind = None;
    if bound("s3") && bound("sqs") {
        add("buckets", "ok", "ready".into(), "");
    } else if let (Some(s3), Some(sqs)) = (backend("s3"), backend("sqs")) {
        add(
            "buckets",
            "ok",
            format!("{s3} and {sqs} (new buckets are made there)"),
            "",
        );
        bind = Some((s3, sqs));
    } else {
        add(
            "buckets",
            "stop",
            "not set".into(),
            "add S3 and SQS backends with `ikit res backend add`",
        );
    }
    if std::env::var("SMTP_PASS").is_ok_and(|p| !p.is_empty()) {
        add("email password", "ok", "given".into(), "");
    } else {
        add(
            "email password",
            "note",
            "later".into(),
            "emails fail until it is set",
        );
    }
    Ok(Checked {
        checks,
        target: target_name,
        import,
        add_env,
        bind,
    })
}

fn print_checks(c: &Checked) {
    for x in &c.checks {
        let mark = match x.level {
            "ok" => "✓",
            "note" => "·",
            _ => "✗",
        };
        let help = if x.help.is_empty() {
            String::new()
        } else {
            format!("  ({})", x.help)
        };
        eprintln!("{mark} {}: {}{help}", x.what, x.value);
    }
}

/// The name and target, asked for when missing.
async fn answers(ctx: &Ctx, ik: &Ikit, args: &NewArgs) -> anyhow::Result<(String, String)> {
    let name = match &args.name {
        Some(n) => n.clone(),
        None if ctx.interactive => Text::new("What is it called?")
            .with_placeholder("demo")
            .prompt()?,
        None => bail!("a name is required"),
    };
    let target = match &args.target {
        Some(t) => t.clone(),
        None if ctx.interactive => {
            let mut choices = vec!["local (this machine)".to_owned()];
            let list = ik.json(&["target", "list"]).await?;
            choices.extend(
                list.as_array()
                    .into_iter()
                    .flatten()
                    .filter(|t| t["connection"]["type"] != "local")
                    .map(|t| text(t, "name")),
            );
            let t = Select::new("Where should it run?", choices).prompt()?;
            t.split(' ').next().unwrap_or("local").to_owned()
        }
        None => "local".into(),
    };
    Ok((name.trim().to_owned(), target))
}

async fn check_cmd(ctx: &Ctx, args: NewArgs) -> anyhow::Result<()> {
    let org = org_of(ctx)?;
    let ik = Ikit::new(ctx, &org)?;
    let dir = recipe_dir(ctx, &org, args.recipe.clone())?;
    let (name, target) = answers(ctx, &ik, &args).await?;
    let c = check(&ik, &name, &target, &dir).await?;
    if ctx.output == Output::Json {
        print_json(&c.checks)?;
    } else {
        print_checks(&c);
    }
    if c.stop().is_some() {
        std::process::exit(2);
    }
    Ok(())
}

// ── new, retry, undo ──────────────────────────────────────────────────────────────────────

async fn new(ctx: &Ctx, args: NewArgs) -> anyhow::Result<()> {
    let org = org_of(ctx)?;
    let ik = Ikit::new(ctx, &org)?;
    let dir = recipe_dir(ctx, &org, args.recipe.clone())?;
    let (name, target) = answers(ctx, &ik, &args).await?;
    if let Some(j) = journals(ctx, &org).into_iter().find(|j| j.name == name) {
        match j.status.as_str() {
            "failed" => bail!(
                "the last try of `{name}` didn't finish: `ikit env retry {name}` or `ikit env undo {name}`"
            ),
            "running" => bail!("`{name}` is being created (process {})", j.pid),
            _ => bail!("`{name}` was created already; pick another name"),
        }
    }
    let smtp = match std::env::var("SMTP_PASS") {
        Ok(p) => p,
        Err(_) if ctx.interactive => Password::new("Email (SMTP) password, empty for later:")
            .with_display_mode(PasswordDisplayMode::Masked)
            .without_confirmation()
            .prompt()?,
        Err(_) => String::new(),
    };
    create(ctx, &ik, &name, &target, &dir, &smtp).await
}

async fn create(
    ctx: &Ctx,
    ik: &Ikit,
    name: &str,
    target: &str,
    dir: &Path,
    smtp: &str,
) -> anyhow::Result<()> {
    let c = check(ik, name, target, dir).await?;
    print_checks(&c);
    if let Some(s) = c.stop() {
        bail!("{}: {}. Nothing was changed.", s.what, s.value);
    }
    let org = ik.org.clone();
    remember_recipe(ctx, &org, dir)?;
    let mut j = Journal {
        name: name.to_owned(),
        target: target.to_owned(),
        recipe: dir.to_path_buf(),
        workloads: vec![],
        status: "running".into(),
        deploying: false,
        error: String::new(),
        pid: std::process::id(),
    };
    save(ctx, &org, &j)?;
    let result = build(ctx, ik, &mut j, &c, smtp).await;
    finish(ctx, &org, &mut j, result)
}

/// Records how it ended and says what can be done about it.
fn finish(ctx: &Ctx, org: &str, j: &mut Journal, result: anyhow::Result<()>) -> anyhow::Result<()> {
    match &result {
        Ok(()) => j.status = "ready".into(),
        Err(e) => {
            j.status = "failed".into();
            j.error = format!("{e:#}").chars().take(500).collect();
        }
    }
    save(ctx, org, j)?;
    let name = &j.name;
    result.map_err(|e| {
        e.context(format!(
            "{name} didn't finish. `ikit env retry {name}` tries again{}, `ikit env undo {name}` removes it",
            if j.deploying { " from here" } else { "" }
        ))
    })
}

async fn build(
    ctx: &Ctx,
    ik: &Ikit,
    j: &mut Journal,
    c: &Checked,
    smtp: &str,
) -> anyhow::Result<()> {
    let org = ik.org.clone();
    if c.add_env {
        ik.run(&["org", "add-env", &j.name]).await?;
    }
    let target = match &c.target {
        Some(t) => t.clone(),
        None => {
            let taken = names(&ik.json(&["target", "list"]).await?);
            let name = if taken.iter().any(|t| t == "laptop") {
                "this-machine"
            } else {
                "laptop"
            };
            ik.run(&["target", "attach", "vm", name, "--local"]).await?;
            name.to_owned()
        }
    };
    j.target = target.clone();
    if c.import {
        let file = j.recipe.join("registry.yaml").display().to_string();
        ik.run(&["registry", "import", &file]).await?;
    }
    if let Some((s3, sqs)) = &c.bind {
        ik.run(&["res", "backend", "bind", &j.name, s3, sqs])
            .await?;
    }
    // Made here, not by the script, so they're known at once and can be undone.
    for _ in 0..2 {
        let w = ik
            .json(&["wl", "create", "--env", &j.name, "--target", &target])
            .await?;
        j.workloads.push(text(&w, "name"));
        save(ctx, &org, j)?;
    }
    let (pf, app) = (j.workloads[0].clone(), j.workloads[1].clone());
    let mut args = vec![
        "--env",
        &j.name,
        "--target",
        &target,
        "--platform",
        &pf,
        "--app",
        &app,
    ]
    .into_iter()
    .map(String::from)
    .collect::<Vec<_>>();
    if smtp.is_empty() {
        args.push("--smtp-later".into());
    }
    // Saved the moment deploying starts, so even a killed launch is retried from there.
    let dir = j.recipe.clone();
    script(ik, &dir, "env-up.sh", &args, smtp, || {
        j.deploying = true;
        save(ctx, &org, j)
    })
    .await?;
    ready(ik, j).await
}

/// Runs a recipe script, showing its output; `deploying` is called when it first deploys.
async fn script(
    ik: &Ikit,
    dir: &Path,
    file: &str,
    args: &[String],
    smtp: &str,
    mut deploying: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut cmd = Command::new("bash");
    cmd.arg(dir.join(file))
        .args(args)
        .env("IKIT", &ik.exe)
        .env("IKIT_HOME", &ik.home)
        .env("IKIT_ORG", &ik.org)
        .env_remove("IKIT_WL")
        .stdin(Stdio::null())
        // Each step is named on stderr; the tables its commands print are noise here.
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(i) = ik.base.iter().position(|a| a == "--identity-file") {
        cmd.env("IKIT_IDENTITY_FILE", &ik.base[i + 1]);
    }
    if !smtp.is_empty() {
        cmd.env("SMTP_PASS", smtp);
    }
    let mut child = cmd.spawn().context("running bash")?;
    let mut lines = BufReader::new(child.stderr.take().expect("piped")).lines();
    let (mut last, mut told) = (String::new(), false);
    while let Some(l) = lines.next_line().await? {
        eprintln!("{l}");
        if !told && l.starts_with("+ ikit apply") {
            told = true;
            deploying()?;
        }
        if !l.trim().is_empty() {
            last = l;
        }
    }
    if !child.wait().await?.success() {
        bail!("{}", last.trim_start_matches("Error: "));
    }
    Ok(())
}

/// Says where to open it.
async fn ready(ik: &Ikit, j: &Journal) -> anyhow::Result<()> {
    let recipe = read_recipe(&j.recipe)?;
    let app = j.workloads.last().context("no app workload")?;
    let svcs = ik.json(&["--wl", app, "svc", "list"]).await?;
    let port = svcs
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["name"] == recipe.open.as_str())
        .and_then(|s| s["publish"][0]["host"].as_u64());
    println!("{} is ready.", j.name);
    if let Some(p) = port {
        println!("  Open:  http://localhost:{p}");
    }
    if !recipe.login.is_empty() {
        println!("  Login: {} (--wl {app})", recipe.login);
    }
    Ok(())
}

async fn retry(ctx: &Ctx, name: &str, yes: bool) -> anyhow::Result<()> {
    let org = org_of(ctx)?;
    let ik = Ikit::new(ctx, &org)?;
    let mut j = journal(ctx, &org, name)?;
    if j.status != "failed" {
        bail!(
            "`{name}` is {}; only a launch that failed is tried again",
            j.status
        );
    }
    if j.deploying && j.workloads.len() == 2 {
        j.status = "running".into();
        j.pid = std::process::id();
        save(ctx, &org, &j)?;
        let result = async {
            for wl in &j.workloads {
                ik.run(&["--wl", wl, "apply", "-y"]).await?;
            }
            ready(&ik, &j).await
        }
        .await;
        return finish(ctx, &org, &mut j, result);
    }
    if !j.workloads.is_empty()
        && !ctx.confirm(
            &format!(
                "Remove {} and start {name} over?",
                j.workloads.join(" and ")
            ),
            yes,
        )?
    {
        return Ok(());
    }
    remove_all(&ik, ctx, &org, &mut j).await?;
    let smtp = std::env::var("SMTP_PASS").unwrap_or_default();
    create(ctx, &ik, name, &j.target, &j.recipe, &smtp).await
}

async fn remove_all(ik: &Ikit, ctx: &Ctx, org: &str, j: &mut Journal) -> anyhow::Result<()> {
    while let Some(wl) = j.workloads.last().cloned() {
        // Never deployed is fine (destroy then does nothing). A destroy that fails is not:
        // removing the workload would leave its containers running with nothing to find them.
        ik.run(&["--wl", &wl, "destroy", "--volumes", "-y"]).await?;
        ik.run(&["wl", "rm", &wl, "--delete-resources", "-y"])
            .await?;
        j.workloads.pop();
        save(ctx, org, j)?;
    }
    Ok(())
}

async fn undo(ctx: &Ctx, name: &str, yes: bool) -> anyhow::Result<()> {
    let org = org_of(ctx)?;
    let ik = Ikit::new(ctx, &org)?;
    let mut j = journal(ctx, &org, name)?;
    if j.status == "running" {
        bail!(
            "`{name}` is still being created (process {}); stop it first",
            j.pid
        );
    }
    let what = if j.workloads.is_empty() {
        "nothing".into()
    } else {
        j.workloads.join(" and ")
    };
    if !ctx.confirm(
        &format!("Remove {what} with all their data, buckets and queues?"),
        yes,
    )? {
        return Ok(());
    }
    remove_all(&ik, ctx, &org, &mut j).await?;
    forget(ctx, &org, name)?;
    println!("Removed {name}.");
    Ok(())
}

// ── list, connect ─────────────────────────────────────────────────────────────────────────

/// One line per environment.
fn rows(all: &[WorkloadHealth], journals: &[Journal]) -> Vec<Value> {
    // The number of a generated name in its env; another name is shown whole.
    let num = |w: &WorkloadHealth| {
        let (name, env) = (&w.workload.name, &w.workload.env);
        match name.parse::<ikit_core::WorkloadName>() {
            Ok(n) if &n.env == env => name.rsplit('-').next().unwrap_or(name).to_owned(),
            _ => name.clone(),
        }
    };
    let mut used = Vec::new();
    let mut out = Vec::new();
    let launch = |names: &[&str]| {
        journals
            .iter()
            .find(|j| j.workloads.iter().any(|w| names.contains(&w.as_str())))
    };
    for a in all.iter().filter(|w| w.is_app()) {
        let p = platform_of(a, all);
        used.push(a.workload.name.as_str());
        used.extend(p.map(|p| p.workload.name.as_str()));
        let j = launch(&[&a.workload.name]);
        let unfinished = j.filter(|j| j.status != "ready");
        let state = match (unfinished, p) {
            (Some(j), _) if j.status == "running" => "being created".into(),
            (Some(_), _) => "didn't finish".into(),
            // The worse of the two.
            (None, Some(p))
                if a.word().starts_with("running") && !p.word().starts_with("running") =>
            {
                format!("platform: {}", p.word())
            }
            (None, _) => a.word(),
        };
        let url = a
            .services
            .iter()
            .flat_map(|s| &s.publish)
            .filter(|p| p.bind.as_deref() == Some("127.0.0.1"))
            .map(|p| p.host)
            .min()
            .map(|p| format!("http://localhost:{p}"))
            .unwrap_or_default();
        out.push(json!({
            "name": format!("{} {}", a.workload.env, num(a)),
            "app": a.workload.name,
            "platform": p.map(|p| p.workload.name.as_str()).unwrap_or(""),
            "target": a.workload.target,
            "state": state,
            "url": url,
            "launch": j.map(|j| j.name.as_str()).unwrap_or(""),
            "error": unfinished.map(|j| j.error.as_str()).unwrap_or(""),
        }));
    }
    for w in all
        .iter()
        .filter(|w| !used.contains(&w.workload.name.as_str()))
    {
        let j = launch(&[&w.workload.name]);
        // An unfinished launch is one line, not one per workload.
        if let Some(j) = j
            && out.iter().any(|r| r["launch"] == j.name.as_str())
        {
            continue;
        }
        let unfinished = j.filter(|j| j.status == "failed");
        out.push(json!({
            "name": format!("{} {}", w.workload.env, num(w)),
            "app": "",
            "platform": if w.is_platform() { w.workload.name.as_str() } else { "" },
            "target": w.workload.target,
            "state": if unfinished.is_some() { "didn't finish".into() } else { w.word() },
            "url": "",
            "launch": j.map(|j| j.name.as_str()).unwrap_or(""),
            "error": unfinished.map(|j| j.error.as_str()).unwrap_or(""),
        }));
    }
    // Launches that failed before they made a workload.
    for j in journals
        .iter()
        .filter(|j| j.status != "ready" && j.workloads.is_empty())
    {
        out.push(json!({
            "name": j.name, "app": "", "platform": "", "target": j.target,
            "state": if j.status == "running" { "being created" } else { "didn't finish" },
            "url": "", "launch": j.name, "error": j.error,
        }));
    }
    out
}

async fn list(ctx: &Ctx) -> anyhow::Result<()> {
    let org = org_of(ctx)?;
    let all = ctx.app().await?.workload_health().await?;
    let rows = rows(&all, &journals(ctx, &org));
    if ctx.output == Output::Json {
        return print_json(&rows);
    }
    if rows.is_empty() {
        println!("No environments. Create one with `ikit env new`.");
        return Ok(());
    }
    let mut t = table(&["NAME", "APP", "PLATFORM", "TARGET", "STATE", "OPEN"]);
    for r in &rows {
        t.add_row(["name", "app", "platform", "target", "state", "url"].map(|k| text(r, k)));
    }
    println!("{t}");
    for r in rows.iter().filter(|r| !text(r, "error").is_empty()) {
        println!("{}: {}", text(r, "launch"), text(r, "error"));
    }
    Ok(())
}

async fn connect(
    ctx: &Ctx,
    app: &str,
    platform: Option<String>,
    recipe: Option<PathBuf>,
    yes: bool,
) -> anyhow::Result<()> {
    let org = org_of(ctx)?;
    let ik = Ikit::new(ctx, &org)?;
    let dir = recipe_dir(ctx, &org, recipe)?;
    if !dir.join("env-connect.sh").is_file() {
        bail!("{} has no env-connect.sh", dir.display());
    }
    let all = ctx.app().await?.workload_health().await?;
    let a = all
        .iter()
        .find(|w| w.workload.name == app)
        .with_context(|| format!("no workload `{app}` in {org}"))?;
    if !a.is_app() {
        bail!("{app} has no app services");
    }
    let choices: Vec<String> = all
        .iter()
        .filter(|w| w.is_platform() && w.workload.target == a.workload.target)
        .map(|w| w.workload.name.clone())
        .collect();
    let pf = match platform {
        Some(p) if choices.contains(&p) => p,
        Some(p) => bail!("{p} isn't a platform on {}", a.workload.target),
        None if choices.is_empty() => bail!("there is no platform on {}", a.workload.target),
        None if choices.len() == 1 => choices[0].clone(),
        None if ctx.interactive => {
            Select::new("Which platform should it use?", choices).prompt()?
        }
        None => bail!(
            "several platforms are on {}: pass --platform ({})",
            a.workload.target,
            choices.join(", ")
        ),
    };
    if !ctx.confirm(
        &format!("Connect {app} to {pf} and deploy ({pf} too if its gateway must be opened)?"),
        yes,
    )? {
        return Ok(());
    }
    remember_recipe(ctx, &org, &dir)?;
    let args = ["--app", app, "--platform", &pf].map(String::from);
    script(&ik, &dir, "env-connect.sh", &args, "", || Ok(())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal(name: &str, status: &str, workloads: &[&str]) -> Journal {
        Journal {
            name: name.into(),
            target: "laptop".into(),
            recipe: "/r".into(),
            workloads: workloads.iter().map(|s| s.to_string()).collect(),
            status: status.into(),
            deploying: false,
            error: "why".into(),
            pid: 1,
        }
    }

    #[test]
    fn launches_without_workloads_are_listed_until_undone() {
        let r = rows(
            &[],
            &[journal("demo", "failed", &[]), journal("ok", "ready", &[])],
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["state"], "didn't finish");
        assert_eq!(r[0]["launch"], "demo");
    }

    #[test]
    fn a_launch_whose_process_is_gone_has_failed() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("demo.json");
        let mut j = journal("demo", "running", &[]);
        j.pid = std::process::id();
        fs::write(&f, serde_json::to_vec(&j).unwrap()).unwrap();
        assert_eq!(read_journal(&f).unwrap().status, "running");
        j.pid = u32::MAX;
        fs::write(&f, serde_json::to_vec(&j).unwrap()).unwrap();
        assert_eq!(read_journal(&f).unwrap().error, "interrupted");
    }

    #[test]
    fn the_regere_recipe_covers_itself() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/regere");
        let r = read_recipe(&dir).unwrap();
        let offered = recipe_services(&dir);
        let missing: Vec<_> = r.services.iter().filter(|s| !offered.contains(s)).collect();
        assert!(missing.is_empty(), "{missing:?}");
        for s in &r.scripts {
            assert!(dir.join("scripts").join(format!("{s}.sh")).is_file(), "{s}");
        }
    }
}
