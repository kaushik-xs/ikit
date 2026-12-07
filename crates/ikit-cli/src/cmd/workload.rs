use anyhow::bail;
use clap::Subcommand;
use ikit_app::{ResourcePolicy, WorkloadDetail};
use inquire::Select;

use crate::output::{Output, print_json, table};
use crate::{Ctx, warn};

#[derive(Debug, Subcommand)]
pub enum WorkloadCmd {
    /// Create a workload on a target and select it.
    Create {
        /// Environment from config.yaml (dev, qa, stg, prod by default).
        #[arg(long)]
        env: Option<String>,
        /// Target to run on (see `ikit target list`).
        #[arg(long)]
        target: Option<String>,
        /// Its name, with any of {org}, {prefix}, {env}, {target} and {nnnnn} (the env's next
        /// number, 00001…), e.g. `api-{env}` [default: {env}-{prefix}-{nnnnn}].
        #[arg(long)]
        name: Option<String>,
    },
    /// List workloads; * marks the selected one.
    #[command(alias = "ls")]
    List {
        #[arg(long)]
        env: Option<String>,
        /// List workloads of every org.
        #[arg(long)]
        all_orgs: bool,
    },
    /// Show a workload and its services (default: the selected one).
    Show { name: Option<String> },
    /// Show the workload's apply and destroy history.
    Runs {
        name: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: i64,
    },
    /// Select the workload later commands act on; switches to its org if needed.
    Use { name: String },
    /// Remove a workload definition and its keychain secrets. Only for a workload with
    /// nothing deployed (never applied, or destroyed): run `ikit destroy` first. Containers
    /// are never torn down by this command.
    #[command(alias = "remove")]
    Rm {
        name: String,
        #[arg(long, short)]
        yes: bool,
        /// Also delete the buckets and queues ikit created for it (a bucket must be empty).
        #[arg(long, conflicts_with = "keep_resources")]
        delete_resources: bool,
        /// Leave the buckets and queues ikit created where they are, and forget them.
        #[arg(long)]
        keep_resources: bool,
        /// With --delete-resources: delete the files in its buckets first (permanently).
        #[arg(long, requires = "delete_resources")]
        empty_buckets: bool,
    },
    /// Let the selected workload (or --wl) reach another workload's app and platform
    /// services, e.g. an app workload its platform workload. Both must be on one target.
    Link {
        /// The workload to reach.
        provider: String,
    },
    /// Remove a link made with `wl link`.
    Unlink { provider: String },
    /// Show which workloads the selected one links to, and which link to it.
    Links { name: Option<String> },
    /// Promote: move the selected workload's services (or --wl's) to the versions `--from`
    /// runs, e.g. uat to what dev runs now, each pinned to that version. Values stay: each
    /// environment keeps its own. Deploy afterwards with `ikit apply`.
    Promote {
        /// The workload whose versions to take.
        #[arg(long)]
        from: String,
        /// Show what would change, and stop.
        #[arg(long)]
        dry_run: bool,
    },
    /// Save the selected workload as a stack: a folder `ikit up` deploys again, anywhere, on
    /// the same versions. Every service is pinned (`core@1.4.2`); the folder holds the
    /// recipe, those registry versions and the scripts its hooks run. Required secrets
    /// become questions; optional values stay with each environment.
    SaveStack {
        /// The stack's name (a slug, e.g. orders-1-4).
        name: String,
        /// Folder to write [default: the org's stacks, so `ikit up <name>` finds it and
        /// teammates get it with the org].
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        #[arg(long, default_value = "")]
        description: String,
        /// Also the workloads it links to (e.g. its platform workload), deployed first.
        #[arg(long)]
        with_links: bool,
        /// Replace a stack already in the folder.
        #[arg(long)]
        replace: bool,
        /// Show the stack without writing it.
        #[arg(long)]
        dry_run: bool,
        /// Pin versions on a moving image tag (`:latest`) to the image's current digest
        /// first, so the stack deploys exactly that image (`registry version pin`).
        #[arg(long)]
        pin_digests: bool,
        /// Ask a question with this prompt instead: `NAME=TEXT`, NAME as in the recipe's
        /// asks (repeatable).
        #[arg(long = "ask-prompt", value_name = "NAME=TEXT")]
        ask_prompts: Vec<String>,
        /// Ask a question once for every env of the org (`NAME=org`) or per env
        /// (`NAME=env`) (repeatable).
        #[arg(long = "ask-scope", value_name = "NAME=org|env")]
        ask_scopes: Vec<String>,
    },
}

pub async fn run(ctx: &Ctx, cmd: WorkloadCmd) -> anyhow::Result<()> {
    match &cmd {
        WorkloadCmd::Use { name } => return use_workload(ctx, name).await,
        WorkloadCmd::List {
            env,
            all_orgs: true,
        } => return list_all_orgs(ctx, env.as_deref()).await,
        _ => {}
    }
    let app = ctx.app().await?;
    match cmd {
        WorkloadCmd::Create { env, target, name } => {
            let env = match env {
                Some(env) => env,
                None if ctx.interactive => {
                    Select::new("Environment:", app.config()?.envs).prompt()?
                }
                None => bail!("--env is required"),
            };
            let target = match target {
                Some(t) => t,
                None => {
                    let targets: Vec<String> = app
                        .target_list()
                        .await?
                        .into_iter()
                        .map(|t| t.name)
                        .collect();
                    if targets.is_empty() {
                        bail!(
                            "no targets yet; attach one with `ikit target attach vm <name> --local`"
                        );
                    }
                    if !ctx.interactive {
                        bail!("--target is required");
                    }
                    Select::new("Target:", targets).prompt()?
                }
            };
            let target_status = app.target_show(&target).await?.status;
            let workload = app.workload_create(&env, &target, name.as_deref()).await?;
            if ctx.output == Output::Json {
                return print_json(&workload);
            }
            println!(
                "Created {} on {} and selected it.",
                workload.name, workload.target
            );
            if target_status != ikit_core::TargetStatus::Ready {
                warn(format!(
                    "target {target} is {target_status}; run `ikit target test {target}`"
                ));
            }
            println!("Next: add services with `ikit svc add <service>...`.");
        }
        WorkloadCmd::List { env, .. } => {
            let workloads = app.workload_list(env.as_deref()).await?;
            if ctx.output == Output::Json {
                return print_json(&workloads);
            }
            if workloads.is_empty() {
                println!(
                    "No workloads. Create one with `ikit wl create --env dev --target <target>`."
                );
                return Ok(());
            }
            let current = app.current_workload()?;
            let mut t = table(&["", "NAME", "ENV", "TARGET", "STATUS", "SERVICES", "UPDATED"]);
            for w in &workloads {
                let services = app.services_list(&w.name).await?.len();
                t.add_row(vec![
                    if current.as_deref() == Some(w.name.as_str()) {
                        "*"
                    } else {
                        ""
                    }
                    .to_owned(),
                    w.name.clone(),
                    w.env.clone(),
                    format!("{} ({})", w.target, w.target_kind),
                    w.status.to_string(),
                    services.to_string(),
                    w.updated_at.format("%Y-%m-%d %H:%M").to_string(),
                ]);
            }
            println!("{t}");
        }
        WorkloadCmd::Show { name } => {
            let name = app.resolve_workload_name(name.as_deref().or(ctx.wl.as_deref()))?;
            let detail = app.workload_show(&name).await?;
            render(ctx, &detail)?;
            if ctx.output == Output::Table {
                for u in app.workload_unmet_dependencies(&name).await? {
                    warn(format!(
                        "{} depends on {}, which no service in {name} provides",
                        u.service, u.dependency
                    ));
                }
            }
        }
        WorkloadCmd::Use { .. } => unreachable!("handled above"),
        WorkloadCmd::Link { provider } => {
            let consumer = app.resolve_workload_name(ctx.wl.as_deref())?;
            let added = app.workload_link(&consumer, &provider).await?;
            if ctx.output == Output::Table {
                if added {
                    println!(
                        "{consumer} now reaches {provider}'s app and platform services as {provider}-<service>, from the next apply of each."
                    );
                    println!(
                        "References such as service:<name>.host find them when {consumer} has no service of that name."
                    );
                } else {
                    println!("{consumer} already links to {provider}.");
                }
            }
        }
        WorkloadCmd::Unlink { provider } => {
            let consumer = app.resolve_workload_name(ctx.wl.as_deref())?;
            let removed = app.workload_unlink(&consumer, &provider).await?;
            if ctx.output == Output::Table {
                if removed {
                    println!(
                        "{consumer} no longer links to {provider}, from the next apply of each."
                    );
                } else {
                    println!("{consumer} does not link to {provider}.");
                }
            }
        }
        WorkloadCmd::Promote { from, dry_run } => {
            let wl = app.resolve_workload_name(ctx.wl.as_deref())?;
            let plan = app.promote_plan(&from, &wl).await?;
            let changes = if dry_run {
                plan.clone()
            } else {
                app.promote(&from, &wl).await?
            };
            if ctx.output == Output::Json {
                return print_json(
                    &serde_json::json!({ "from": from, "to": wl, "plan": plan, "changed": !dry_run && changes.iter().any(|c| c.moves()) }),
                );
            }
            let mut t = table(&["SERVICE", from.as_str(), wl.as_str(), "CHANGE"]);
            for c in &plan {
                let change = match c.action.as_str() {
                    "missing" => format!("not in {wl}: add it with `ikit svc add`"),
                    "extra" => format!("only in {wl}: left as it is"),
                    a => a.to_owned(),
                };
                t.add_row(vec![
                    c.service.clone(),
                    c.from.clone().unwrap_or_else(|| "—".into()),
                    c.to.clone().unwrap_or_else(|| "—".into()),
                    change,
                ]);
            }
            println!("{t}");
            let moving = plan.iter().filter(|c| c.moves()).count();
            match (dry_run, moving) {
                (_, 0) => println!("{wl} already runs {from}'s versions."),
                (true, n) => {
                    println!("Promoting would move {n} service(s); values stay as they are.")
                }
                (false, n) => {
                    println!("Moved {n} service(s) in {wl}. Deploy with `ikit apply --wl {wl}`.")
                }
            }
        }
        WorkloadCmd::SaveStack {
            name,
            dir,
            description,
            with_links,
            replace,
            dry_run,
            pin_digests,
            ask_prompts,
            ask_scopes,
        } => {
            let wl = app.resolve_workload_name(ctx.wl.as_deref())?;
            let mut stack = app
                .stack_from_workload(
                    &wl,
                    &name,
                    &description,
                    with_links,
                    pin_digests && !dry_run,
                )
                .await?;
            for p in &ask_prompts {
                let (n, text) = p
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--ask-prompt {p}: use NAME=TEXT"))?;
                stack.edit_ask(n, Some(text), None)?;
            }
            for p in &ask_scopes {
                let scope = match p.split_once('=') {
                    Some((n, "org")) => (n, ikit_core::recipe::AskScope::Org),
                    Some((n, "env")) => (n, ikit_core::recipe::AskScope::Env),
                    _ => anyhow::bail!("--ask-scope {p}: use NAME=org or NAME=env"),
                };
                stack.edit_ask(scope.0, None, Some(scope.1))?;
            }
            let dir = match dir {
                Some(d) => d,
                None => app.stack_dir(&name)?,
            };
            let files = stack.files()?;
            if !dry_run {
                stack.write(&dir, replace)?;
            }
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({
                    "name": name,
                    "dir": dir,
                    "written": !dry_run,
                    "files": files.iter().map(|(f, t)| serde_json::json!({ "file": f, "text": t })).collect::<Vec<_>>(),
                    "skipped": stack.skipped,
                    "moving": stack.moving,
                    "pinned_now": stack.pinned_now,
                }));
            }
            if dry_run {
                println!("{}", files[0].1);
            }
            for s in &stack.pinned_now {
                println!("Pinned {s} to its image's current digest.");
            }
            for s in &stack.moving {
                warn(format!(
                    "{s} uses a moving image tag: the stack gets whatever it points to when deployed (--pin-digests pins it)"
                ));
            }
            for s in &stack.skipped {
                warn(format!("not in the stack: {s}"));
            }
            let verb = if dry_run { "Would write" } else { "Wrote" };
            // Saved in the org, `ikit up` finds it by name.
            let launch = if dir == app.stack_dir(&name)? {
                name.clone()
            } else {
                dir.display().to_string()
            };
            println!(
                "{verb} {} ({} files). Deploy it with `ikit up {launch}`.",
                dir.display(),
                files.len(),
            );
        }
        WorkloadCmd::Links { name } => {
            let name = app.resolve_workload_name(name.as_deref().or(ctx.wl.as_deref()))?;
            let links = app.workload_links(&name).await?;
            if ctx.output == Output::Json {
                return print_json(&links);
            }
            if links.links_to.is_empty() && links.linked_from.is_empty() {
                println!(
                    "{name} has no links. Add one with `ikit wl link <workload> --wl {name}`."
                );
                return Ok(());
            }
            let mut t = table(&["DIRECTION", "WORKLOAD", "NETWORK"]);
            for p in &links.links_to {
                t.add_row(vec!["links to".to_owned(), p.clone(), format!("{p}-link")]);
            }
            for c in &links.linked_from {
                t.add_row(vec![
                    "linked from".to_owned(),
                    c.clone(),
                    format!("{name}-link"),
                ]);
            }
            println!("{t}");
        }
        WorkloadCmd::Runs { name, limit } => {
            let ctx = Ctx {
                wl: name.or_else(|| ctx.wl.clone()),
                ..ctx.clone()
            };
            return super::deploy::runs(&ctx, limit).await;
        }
        WorkloadCmd::Rm {
            name,
            yes,
            delete_resources,
            keep_resources,
            empty_buckets,
        } => {
            let (policy, also) = if empty_buckets {
                (
                    ResourcePolicy::DeleteEmptyingBuckets,
                    ", and delete the buckets (with every file in them) and queues ikit created for it",
                )
            } else if delete_resources {
                (
                    ResourcePolicy::Delete,
                    ", and delete the buckets and queues ikit created for it",
                )
            } else if keep_resources {
                (ResourcePolicy::Keep, "")
            } else {
                (ResourcePolicy::Refuse, "")
            };
            if ctx.confirm(
                &format!("Remove workload {name}, its services and their secrets{also}?"),
                yes,
            )? {
                app.workload_remove(&name, policy).await?;
                if ctx.output == Output::Table {
                    println!("Removed {name}.");
                }
            }
        }
    }
    Ok(())
}

/// Selects `name`, in the org given by `--org`, else the one org with a workload of that
/// name or whose prefix matches it, else the active org. Makes that org active too.
async fn use_workload(ctx: &Ctx, name: &str) -> anyhow::Result<()> {
    let org = match &ctx.org {
        Some(org) => org.clone(),
        None => match ikit_app::find_org_for_workload(&ctx.paths, name)? {
            Some(org) => org,
            None => ikit_app::resolve_org(&ctx.paths, None)?,
        },
    };
    let app = ikit_app::App::open(&ctx.paths, &org, ctx.secrets(&org)?).await?;
    let workload = app.workload_use(name).await?;
    ikit_app::org_use(&ctx.paths, &org)?;
    if ctx.output == Output::Json {
        return print_json(&workload);
    }
    println!("Now using {} (org `{org}`).", workload.name);
    Ok(())
}

async fn list_all_orgs(ctx: &Ctx, env: Option<&str>) -> anyhow::Result<()> {
    let mut rows = Vec::new();
    for org in ikit_app::org_list(&ctx.paths).await? {
        let app = ikit_app::App::open(&ctx.paths, &org.name, ctx.secrets(&org.name)?).await?;
        for w in app.workload_list(env).await? {
            rows.push((org.name.clone(), w));
        }
    }
    if ctx.output == Output::Json {
        let json: Vec<_> = rows
            .iter()
            .map(|(org, w)| serde_json::json!({ "org": org, "workload": w }))
            .collect();
        return print_json(&json);
    }
    if rows.is_empty() {
        println!("No workloads in any org.");
        return Ok(());
    }
    let mut t = table(&["ORG", "NAME", "ENV", "TARGET", "STATUS", "UPDATED"]);
    for (org, w) in &rows {
        t.add_row(vec![
            org.clone(),
            w.name.clone(),
            w.env.clone(),
            format!("{} ({})", w.target, w.target_kind),
            w.status.to_string(),
            w.updated_at.format("%Y-%m-%d %H:%M").to_string(),
        ]);
    }
    println!("{t}");
    Ok(())
}

pub fn render(ctx: &Ctx, d: &WorkloadDetail) -> anyhow::Result<()> {
    if ctx.output == Output::Json {
        return print_json(d);
    }
    let w = &d.workload;
    let mut t = table(&[]);
    t.add_row(vec!["name".to_owned(), w.name.clone()]);
    t.add_row(vec!["org".to_owned(), d.org.clone()]);
    t.add_row(vec!["env".to_owned(), w.env.clone()]);
    t.add_row(vec![
        "target".to_owned(),
        format!("{} ({})", w.target, w.target_kind),
    ]);
    t.add_row(vec!["status".to_owned(), w.status.to_string()]);
    t.add_row(vec!["spec".to_owned(), d.spec_file.display().to_string()]);
    println!("{t}");
    if d.services.is_empty() {
        println!("No services yet. Add some with `ikit svc add <service>...`.");
        return Ok(());
    }
    super::service::print_table(&d.services);
    Ok(())
}
