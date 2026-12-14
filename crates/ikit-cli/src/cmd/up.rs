//! `ikit up`: a whole env from a recipe, asking only for what ikit cannot work out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::bail;
use clap::Args;
use ikit_app::{
    App, DeployPlan, UpAnswers, UpHost, UpQuestion, UpQuestionKind, UpRun, load_recipe,
};
use ikit_core::{Connection, Recipe, TlsMode, WorkloadStatus};
use ikit_provider::compose::Change;
use inquire::{Password, PasswordDisplayMode, Select, Text};

use super::deploy::{actor, print_outcomes, print_plan};
use crate::output::{Output, print_json};
use crate::{Ctx, warn};

#[derive(Debug, Args)]
pub struct UpArgs {
    /// A recipe file, a folder with a recipe.yaml, or the name of a stack saved in the org
    /// (`ikit stack list`) (default: the last one used in the org).
    recipe: Option<PathBuf>,
    /// Env to bring up (default: the org's only one, else asked).
    #[arg(long)]
    env: Option<String>,
    /// Answer a question up front, or change an earlier answer: ui_domain=..., tenant=...,
    /// target.<role>=<target>. Secrets come from a prompt or IKIT_SECRET_<NAME>.
    #[arg(long, value_name = "NAME=VALUE", value_parser = parse_pair)]
    set: Vec<(String, String)>,
    /// Use this workload for a role, when ikit cannot tell which it is.
    #[arg(long, value_name = "ROLE=WORKLOAD", value_parser = parse_pair)]
    workload: Vec<(String, String)>,
    /// How the domains are served (default: what the env uses, else acme).
    #[arg(long)]
    tls: Option<TlsMode>,
    /// Show what would change, and stop.
    #[arg(long)]
    dry_run: bool,
    /// Skip the confirmation.
    #[arg(long, short)]
    yes: bool,
}

/// `path`, or the org's saved stack of that name when no such file or folder is here.
fn org_stack(app: &ikit_app::App, path: PathBuf) -> PathBuf {
    if path.exists() {
        return path;
    }
    match path.to_str().map(|n| app.stack_dir(n)) {
        Some(Ok(dir)) if dir.join("recipe.yaml").is_file() => dir,
        _ => path,
    }
}

fn parse_pair(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) if !k.is_empty() => Ok((k.to_owned(), v.to_owned())),
        _ => Err(format!("`{s}` is not NAME=VALUE")),
    }
}

pub async fn run(ctx: &Ctx, args: UpArgs) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    let env = pick_env(ctx, &app, args.env)?;
    let mut a = app.up_answers(&env)?;
    let path = match args.recipe.or_else(|| a.shared.recipe.clone()) {
        Some(p) => p,
        None => bail!("which recipe? e.g. `ikit up deploy/regere` (ikit remembers it)"),
    };
    let path = org_stack(&app, path);
    let (file, recipe) = load_recipe(&path)?;
    a.shared.recipe = Some(file.clone());
    if args.tls.is_some() {
        a.saved.tls = args.tls;
    }
    for (role, wl) in &args.workload {
        app.up_use_workload(&mut a, role, wl).await?;
    }
    for (name, value) in &args.set {
        if recipe
            .ask(name)
            .is_some_and(|x| x.kind == ikit_core::recipe::AskKind::Secret)
        {
            bail!(
                "`{name}` is a secret: set IKIT_SECRET_{} instead of --set",
                name.to_uppercase()
            );
        }
        app.up_answer(&recipe, &mut a, name, value).await?;
    }
    for ask in &recipe.asks {
        let var = format!("IKIT_SECRET_{}", ask.name.to_uppercase());
        if ask.kind == ikit_core::recipe::AskKind::Secret
            && let Ok(v) = std::env::var(&var)
            && !v.is_empty()
        {
            app.up_answer(&recipe, &mut a, &ask.name, &v).await?;
        }
    }
    ask_all(ctx, &app, &recipe, &mut a).await?;
    if !args.dry_run {
        app.up_save(&a)?;
    }

    // What would change, and what only the person can do, before anything is touched.
    let (plan, hosts) = loop {
        eprintln!("Checking the VMs, DNS and what is already there...");
        let hosts = app.up_hosts(&recipe, &a).await?;
        let plan = app
            .up_define(&file, &recipe, &mut a.clone(), &hosts, true)
            .await?;
        if ctx.output == Output::Table {
            print_run(&recipe, &a, &hosts, &plan);
        }
        if args.dry_run || plan.todo.is_empty() || !wait(ctx, &plan.todo)? {
            break (plan, hosts);
        }
    };
    if args.dry_run {
        if ctx.output == Output::Json {
            print_json(&serde_json::json!({ "env": env, "hosts": hosts, "plan": plan }))?;
        }
        return Ok(());
    }
    if !plan.changes.is_empty()
        && !ctx.confirm(&format!("Set up {} {env}?", recipe.name), args.yes)?
    {
        return Ok(());
    }
    for c in &plan.changes {
        tracing::debug!("{c}");
    }
    let made = app.up_define(&file, &recipe, &mut a, &hosts, false).await?;
    for w in &made.warnings {
        warn(w);
    }
    if !made.todo.is_empty() {
        bail!(
            "left to you, then run `ikit up` again:\n  {}",
            made.todo.join("\n  ")
        );
    }
    loop {
        let closed = app.up_unreachable(&recipe, &a, &hosts).await;
        if closed.is_empty() {
            break;
        }
        eprintln!("Left to you:");
        for t in &closed {
            eprintln!("  ! {t}");
        }
        if !wait(ctx, &closed)? {
            break;
        }
    }

    // Containers of a running env are only replaced after a look at which.
    let mut replaces = Vec::new();
    for wl in &made.workloads {
        let p = app.deploy_plan_for_apply(wl).await?;
        if replaces_running(&p) {
            replaces.push(p);
        }
    }
    if !replaces.is_empty() && !args.yes {
        for p in &replaces {
            print_plan(p);
        }
        if !ctx.confirm("These running containers are replaced. Deploy?", false)? {
            return Ok(());
        }
    }
    let mut applied = Vec::new();
    for wl in &made.workloads {
        let p = app.deploy_plan_for_apply(wl).await?;
        if let Some(b) = p.blockers.first() {
            bail!("{wl} cannot be deployed: {b}");
        }
        if !p.needs_apply() && !app.up_pending(&a, wl) {
            eprintln!("{wl} is up to date on {}.", p.target);
            continue;
        }
        eprintln!(
            "Deploying {wl} to {} (pulling images, waiting for health)...",
            p.target
        );
        let report = app.up_apply(&mut a, &p, &actor()).await?;
        if ctx.output == Output::Table {
            print_outcomes(&report.hooks_ran);
        }
        eprintln!("  {wl} is up: {} containers.", report.containers.len());
        applied.push(wl.clone());
    }

    eprintln!("Checking that it answers...");
    let checks = app.up_check(&recipe, &a).await?;
    let failed = checks.iter().filter(|(_, _, p)| p.is_some()).count();
    if ctx.output == Output::Json {
        let checks: Vec<_> = checks
            .iter()
            .map(|(name, url, p)| serde_json::json!({ "name": name, "url": url, "ok": p.is_none(), "problem": p }))
            .collect();
        print_json(&serde_json::json!({
            "env": env, "workloads": made.workloads, "applied": applied, "checks": checks,
        }))?;
    } else {
        for (name, url, problem) in &checks {
            match problem {
                None => println!("  ok    {name:<14} {url}"),
                Some(p) => println!("  FAIL  {name:<14} {url}  ({p})"),
            }
        }
    }
    if failed > 0 {
        bail!(
            "{failed} of {} checks failed; `ikit up` runs them again",
            checks.len()
        );
    }
    eprintln!("{} {env} is up.", recipe.name);
    Ok(())
}

fn pick_env(ctx: &Ctx, app: &App, given: Option<String>) -> anyhow::Result<String> {
    if let Some(e) = given {
        return Ok(e);
    }
    let envs = app.config()?.envs;
    match envs.as_slice() {
        [only] => Ok(only.clone()),
        _ if ctx.interactive => Ok(Select::new("Env:", envs).prompt()?),
        _ => bail!("pass --env (one of: {})", envs.join(", ")),
    }
}

async fn ask_all(ctx: &Ctx, app: &App, recipe: &Recipe, a: &mut UpAnswers) -> anyhow::Result<()> {
    let mut missing: Vec<UpQuestion> = Vec::new();
    let mut skip = BTreeSet::new();
    while let Some(q) = app.up_next_question(recipe, a, &skip).await? {
        if !ctx.interactive {
            // The only VM there is.
            if let (UpQuestionKind::Target, [only]) = (q.kind, q.options.as_slice()) {
                app.up_answer(recipe, a, &q.name, only).await?;
                continue;
            }
            skip.insert(q.name.clone());
            missing.push(q);
            continue;
        }
        loop {
            let value = match ask(app, &q).await {
                // Stored by the prompt itself.
                Ok(_) if q.kind == UpQuestionKind::Login => break,
                Ok(v) => v,
                // A VM that could not be attached is asked for again.
                Err(e) if e.downcast_ref::<inquire::InquireError>().is_none() => {
                    warn(format!("{e:#}"));
                    continue;
                }
                Err(e) => return Err(e),
            };
            match app.up_answer(recipe, a, &q.name, &value).await {
                Ok(()) => break,
                Err(e) => warn(e),
            }
        }
        // An interrupted run does not ask again.
        app.up_save(a)?;
    }
    if missing.is_empty() {
        return Ok(());
    }
    if ctx.output == Output::Json {
        print_json(&serde_json::json!({ "questions": missing }))?;
    }
    let list: Vec<String> = missing
        .iter()
        .map(|q| match q.kind {
            UpQuestionKind::Secret => {
                format!("IKIT_SECRET_{}=...  ({})", q.name.to_uppercase(), q.prompt)
            }
            UpQuestionKind::Login => {
                let host = q.name.trim_start_matches("login.");
                format!("ikit registry login {host} -u <user>  ({})", q.prompt)
            }
            _ => format!("--set {}=...  ({})", q.name, q.prompt),
        })
        .collect();
    bail!("needs answers:\n  {}", list.join("\n  "));
}

async fn ask(app: &App, q: &UpQuestion) -> anyhow::Result<String> {
    let prompt = format!("{}:", q.prompt);
    Ok(match q.kind {
        UpQuestionKind::Secret => Password::new(&prompt)
            .with_display_mode(PasswordDisplayMode::Masked)
            .without_confirmation()
            .with_help_message("kept in the org's secret store; not asked again")
            .prompt()?,
        UpQuestionKind::Login => {
            let host = q.name.trim_start_matches("login.");
            println!("{}", q.prompt);
            let user = Text::new("Username:").prompt()?;
            let token = Password::new("Token:")
                .with_display_mode(PasswordDisplayMode::Masked)
                .without_confirmation()
                .with_help_message("for ghcr.io: a token with read:packages; not asked again")
                .prompt()?;
            app.registry_login(host, &user, &token).await?;
            String::new()
        }
        UpQuestionKind::Aws if !q.options.is_empty() => {
            Select::new(&prompt, q.options.clone()).prompt()?
        }
        UpQuestionKind::Target => {
            const NEW: &str = "another VM...";
            let mut options = q.options.clone();
            let start = q
                .suggestion
                .as_ref()
                .and_then(|s| options.iter().position(|o| o == s))
                .unwrap_or(0);
            options.push(NEW.to_owned());
            let picked = Select::new(&prompt, options)
                .with_starting_cursor(start)
                .prompt()?;
            if picked != NEW {
                return Ok(picked);
            }
            let dest = Text::new("SSH destination:")
                .with_help_message("user@host[:port], or a name from ~/.ssh/config")
                .prompt()?;
            let (user, host, port) =
                ikit_core::target::parse_ssh_destination(&dest).map_err(anyhow::Error::msg)?;
            let role = q.name.trim_start_matches("target.");
            let name = Text::new("Name for it:").with_default(role).prompt()?;
            let connection = Connection::Ssh {
                host,
                user,
                port,
                identity_file: None,
                zerotier: None,
            };
            app.target_attach(&name, connection).await?;
            let t = app.target_test(&name).await?;
            for c in t.last_checks.iter().filter(|c| !c.ok) {
                warn(format!("{name}: {}: {}", c.name, c.detail));
            }
            name
        }
        UpQuestionKind::Aws | UpQuestionKind::Domain | UpQuestionKind::Text => {
            let mut t = Text::new(&prompt);
            if let Some(s) = &q.suggestion {
                t = t.with_default(s);
            }
            if let Some(e) = &q.example {
                t = t.with_placeholder(e);
            }
            t.prompt()?
        }
    })
}

/// Waits for the person to do `todo`; false to go on, an error without someone to ask.
fn wait(ctx: &Ctx, todo: &[String]) -> anyhow::Result<bool> {
    if !ctx.interactive {
        bail!("left to you, then run this again:\n  {}", todo.join("\n  "));
    }
    let what = if todo.len() == 1 {
        "that is"
    } else {
        "those are"
    };
    Text::new(&format!("Press Enter when {what} done (Esc stops):")).prompt()?;
    Ok(true)
}

fn print_run(recipe: &Recipe, a: &UpAnswers, hosts: &BTreeMap<String, UpHost>, run: &UpRun) {
    println!("{} {}:", recipe.name, a.env);
    for (role, h) in hosts {
        let wl = a.saved.workloads.get(role).map_or("new", String::as_str);
        let ip = h.address.map(|i| format!(" ({i})")).unwrap_or_default();
        println!("  {role:<10} {wl} on {}{ip}", h.target);
    }
    if run.changes.is_empty() {
        println!("  nothing to change in its definition");
    }
    for c in &run.changes {
        println!("  + {c}");
    }
    for w in &run.warnings {
        warn(w);
    }
    if !run.todo.is_empty() {
        println!("Left to you:");
        for t in &run.todo {
            println!("  ! {t}");
        }
    }
}

fn replaces_running(p: &DeployPlan) -> bool {
    p.status == WorkloadStatus::Applied
        && p.plan
            .changes
            .iter()
            .any(|c| !matches!(c, Change::Add { .. }))
}
