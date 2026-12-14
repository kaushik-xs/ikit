//! `ikit plan | apply | status | destroy | render`: deploying the selected workload.

use ikit_app::{App, ContainerStatus, DeployPlan, DriftReport};
use ikit_provider::compose::Change;
use ikit_provider::edge::EdgeChange;

use crate::output::{Output, print_json, table};
use crate::{Ctx, warn};

/// Who is acting, recorded on runs, locks and env changes: `IKIT_ACTOR` when a tool
/// running ikit says who it acts for (ikit-console: `console:<user>`), else `cli:<user>`.
pub fn actor() -> String {
    if let Ok(a) = std::env::var("IKIT_ACTOR")
        && !a.trim().is_empty()
    {
        return a.trim().chars().take(128).collect();
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into());
    format!("cli:{user}")
}

async fn workload(ctx: &Ctx) -> anyhow::Result<(App, String)> {
    let app = ctx.app().await?;
    let wl = app.resolve_workload_name(ctx.wl.as_deref())?;
    Ok((app, wl))
}

pub async fn render(ctx: &Ctx) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let rendered = app.render_workload(&wl).await?;
    if ctx.output == Output::Json {
        return print_json(
            &serde_json::json!({ "project": rendered.project, "compose": rendered.compose }),
        );
    }
    print!("{}", rendered.compose);
    if !rendered.secrets.is_empty() {
        eprintln!("(secret env values go to a separate owner-only file and are not shown)");
    }
    Ok(())
}

pub async fn open(ctx: &Ctx, bind: Option<&str>, status: bool) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let ports = if status {
        app.workload_open_status(&wl).await?
    } else {
        app.workload_open(&wl, bind).await?
    };
    if ctx.output == Output::Json {
        return print_json(&ports);
    }
    if ports.is_empty() {
        println!("Nothing in {wl} faces browsers (no port is `public: true` in the registry).");
        return Ok(());
    }
    let mut t = table(&["WORKLOAD", "SERVICE", "PORT", "OPEN AT"]);
    for p in &ports {
        t.add_row(vec![
            p.workload.clone(),
            p.service.clone(),
            p.container.to_string(),
            p.url.clone().unwrap_or_else(|| "not published".into()),
        ]);
    }
    println!("{t}");
    if !status {
        println!("Run `ikit apply` on each workload above to make it take effect.");
    }
    Ok(())
}

pub async fn plan(ctx: &Ctx) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let plan = app.deploy_plan(&wl).await?;
    if let Some(by) = &plan.locked_by {
        // The target is changing under another run: a plan now could say "up to date".
        if ctx.output == Output::Json {
            print_json(&plan)?;
        }
        eprintln!("{wl} is being changed by another run ({by}); plan again when it finishes.");
        std::process::exit(3);
    }
    if ctx.output == Output::Json {
        return print_json(&plan);
    }
    print_plan(&plan);
    if plan.needs_apply() {
        println!("Run `ikit apply` to make these changes.");
    }
    Ok(())
}

pub async fn apply(
    ctx: &Ctx,
    yes: bool,
    allow_changed: bool,
    force: bool,
    pull: Option<Vec<String>>,
) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    if let Some(services) = &pull {
        app.deploy_check_pull(&wl, services).await?;
    }
    let plan = app.deploy_plan_for_apply(&wl).await?;
    // A pull can change what a tag points at without any change to the plan.
    if !plan.needs_apply() && !force && pull.is_none() {
        if ctx.output == Output::Json {
            return print_json(&plan);
        }
        println!("{wl} is up to date on {}; nothing to apply.", plan.target);
        return Ok(());
    }
    if ctx.output == Output::Table {
        print_plan(&plan);
    }
    if !ctx.confirm(&format!("Apply to {}?", plan.target), yes)? {
        return Ok(());
    }
    if ctx.output == Output::Table {
        println!("Applying (pulling images and waiting for health checks)...");
    }
    let opts = ikit_app::ApplyOptions {
        allow_changed,
        pull: pull.clone(),
    };
    let report = app.deploy_apply_with(&plan, &actor(), &opts).await?;
    if ctx.output == Output::Json {
        return print_json(&report);
    }
    println!("Applied {wl} (run {}).", report.run_id);
    print_pulled(&report.pulled);
    print_containers(&report.containers);
    if let Some(m) = &report.zerotier {
        println!(
            "ZeroTier sidecar {} authorized; published ports are reachable at {}.",
            m.node_id,
            m.ips.join(", ")
        );
    }
    print_outcomes(&report.hooks_ran);
    let routes = app.route_list(&wl).await?.routes;
    if !routes.is_empty() {
        println!("Live at:");
        for r in &routes {
            println!("  {} → {}", r.url(), r.service);
        }
    }
    Ok(())
}

pub async fn status(ctx: &Ctx) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let w = app.workload_get(&wl).await?;
    let containers = app.deploy_status(&wl).await?;
    if ctx.output == Output::Json {
        return print_json(&serde_json::json!({ "workload": w, "containers": containers }));
    }
    println!("{wl} on {} is {}.", w.target, w.status);
    if containers.is_empty() {
        println!("Nothing is deployed. Run `ikit apply` to deploy it.");
    } else {
        print_containers(&containers);
    }
    Ok(())
}

/// Exits with status 2 when any workload drifted, so cron jobs and CI can alert on it.
pub async fn drift(ctx: &Ctx, all: bool) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    let reports = if all {
        app.deploy_drift_all().await?
    } else {
        let wl = app.resolve_workload_name(ctx.wl.as_deref())?;
        vec![app.deploy_drift(&wl).await?]
    };
    let drifted = reports.iter().any(DriftReport::drifted);
    if ctx.output == Output::Json {
        print_json(&reports)?;
    } else {
        if reports.is_empty() {
            println!("No applied workloads in this org.");
        }
        for r in &reports {
            print_drift(r);
        }
    }
    if drifted {
        std::process::exit(2);
    }
    Ok(())
}

fn print_drift(r: &DriftReport) {
    let pending = match r.unapplied {
        0 => String::new(),
        n => format!("; {n} definition change(s) not applied yet (see `ikit plan`)"),
    };
    if !r.drifted() {
        println!("{} on {}: no drift{pending}.", r.workload, r.target);
        return;
    }
    println!("{} on {}: drifted{pending}.", r.workload, r.target);
    let mut t = table(&["SERVICE", "DRIFT", "DETAIL"]);
    for i in &r.items {
        t.add_row(vec![
            i.service.clone(),
            i.kind.to_string(),
            i.detail.clone(),
        ]);
        for f in &i.fields {
            t.add_row(vec![
                String::new(),
                String::new(),
                format!("{}: ikit {} · running {}", f.field, f.from, f.to),
            ]);
        }
    }
    println!("{t}");
    println!("`ikit apply --force` recreates the containers from the applied files.");
}

pub async fn destroy(ctx: &Ctx, volumes: bool, yes: bool) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let target = app.workload_get(&wl).await?.target;
    let what = if volumes {
        "containers AND volumes (all data)"
    } else {
        "containers (volumes are kept)"
    };
    if !ctx.confirm(
        &format!("Destroy {wl} on {target}: remove its {what}?"),
        yes,
    )? {
        return Ok(());
    }
    if volumes
        && ctx.interactive
        && !yes
        && inquire::Text::new(&format!("Type {wl} to confirm deleting its data:")).prompt()? != wl
    {
        anyhow::bail!("confirmation did not match; nothing was destroyed");
    }
    let run = app.deploy_destroy(&wl, volumes, &actor()).await?;
    if ctx.output == Output::Json {
        return print_json(
            &serde_json::json!({ "workload": wl, "run_id": run, "volumes_removed": volumes }),
        );
    }
    println!("Destroyed {wl} on {target} (run {run}). The workload definition is kept as draft.");
    if !volumes {
        println!("Volumes were kept; `ikit destroy --volumes` also deletes them.");
    }
    Ok(())
}

pub async fn runs(ctx: &Ctx, limit: i64) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let runs = app.workload_runs(&wl, limit).await?;
    if ctx.output == Output::Json {
        return print_json(&runs);
    }
    if runs.is_empty() {
        println!("{wl} has not been applied yet.");
        return Ok(());
    }
    let mut t = table(&["RUN", "ACTION", "RESULT", "BY", "STARTED", "ERROR"]);
    for r in &runs {
        let error = r
            .error
            .as_deref()
            .unwrap_or("")
            .lines()
            .last()
            .unwrap_or("")
            .to_owned();
        t.add_row(vec![
            r.id.to_string(),
            r.action.to_string(),
            r.result.to_string(),
            r.actor.clone(),
            r.started_at.format("%Y-%m-%d %H:%M:%S").to_string(),
            error,
        ]);
    }
    println!("{t}");
    Ok(())
}

pub fn print_plan(p: &DeployPlan) {
    let header = if p.plan.first_apply {
        "first deploy"
    } else {
        "changes"
    };
    println!("Plan for {} on {} ({header}):", p.workload, p.target);
    for r in &p.resources {
        let kind = r.api.kind();
        let on = r.backend.as_deref().unwrap_or("no backend yet");
        if let Some(old) = &r.replaces {
            let was = old.backend.as_deref().unwrap_or("its backend");
            println!("  ~ {}  {was} ({}) → {on} ({})", r.resource, old.api, r.api);
        }
        println!(
            "  + {kind:<6} {}  ({} via {on}, for {})",
            r.external_id, r.api, r.resource
        );
        if let Some(old) = &r.replaces {
            println!(
                "    ! {} stays on {}: nothing in it is copied. Drain or copy it, then `ikit res rm {} --replaced`.",
                old.external_id,
                old.backend.as_deref().unwrap_or("its backend"),
                r.resource
            );
        }
    }
    for i in &p.identities {
        let n = i.covers.len();
        let what = format!("{n} resource{}", if n == 1 { "" } else { "s" });
        match i.action {
            ikit_app::IdentityAction::Create => {
                println!(
                    "  + iam user {}  (key for {}, {what})",
                    i.user_name, i.service
                )
            }
            ikit_app::IdentityAction::UpdatePolicy => {
                println!(
                    "  ~ iam policy {}  ({what}: {})",
                    i.user_name,
                    i.covers.join(", ")
                )
            }
            ikit_app::IdentityAction::RetireKey => {
                println!(
                    "  - old key of {}  (after {} runs with its new one)",
                    i.user_name, i.service
                )
            }
        }
    }
    if p.plan.is_empty() {
        if p.status != ikit_core::WorkloadStatus::Applied {
            println!(
                "  no file changes, but the workload is {}; apply will retry it",
                p.status
            );
        } else if !p.needs_apply() {
            println!("  no changes");
        } else {
            println!("  no service changes");
        }
    }
    for c in &p.plan.changes {
        match c {
            Change::Add { service, image } => println!("  + {service:<20} {image}"),
            Change::Remove { service } => println!("  - {service}"),
            Change::Update {
                service, details, ..
            } => {
                println!("  ~ {service}");
                for d in details {
                    println!("      {d}");
                }
            }
        }
    }
    print_hooks(p);
    if let Some(e) = &p.edge {
        for c in &e.changes {
            match c {
                EdgeChange::Add { site, detail } => {
                    println!("  + {site:<20} {detail} ({})", e.kind)
                }
                EdgeChange::Update { site, detail } => println!("  ~ {site:<20} {detail}"),
                EdgeChange::Remove { site } => println!("  - {site:<20} off the {} proxy", e.kind),
            }
        }
        for w in &e.warnings {
            warn(w);
        }
    }
    for w in &p.warnings {
        warn(w);
    }
    for b in &p.blockers {
        warn(format!("apply is blocked: {b}"));
    }
    if p.plan
        .changes
        .iter()
        .any(|c| matches!(c, Change::Remove { .. }))
    {
        warn("removed services' containers are deleted; their volumes are kept");
    }
}

pub fn print_outcomes(outcomes: &[ikit_app::HookOutcome]) {
    for o in outcomes {
        let reason = o
            .reason
            .map(|r| format!(" ({})", format!("{r:?}").to_lowercase()))
            .unwrap_or_default();
        match &o.warning {
            Some(w) => warn(format!("hook {} ({}, {}): {w}", o.hook, o.phase, o.step)),
            None => println!("  ran hook {} {}: {}{reason}", o.phase, o.hook, o.step),
        }
    }
}

fn print_hooks(p: &DeployPlan) {
    use ikit_core::{HookKind, ScriptStatus};
    for h in &p.hooks {
        if h.kind != HookKind::Sql {
            println!("  hook {} runs {}: {}", h.hook, h.phase, h.action);
            continue;
        }
        if h.pending() == 0 && h.changed().is_empty() && h.note.is_none() {
            continue;
        }
        println!("  hook {} ({}):", h.hook, h.action);
        for s in &h.scripts {
            match s.status {
                ScriptStatus::New => println!("      run    {}", s.script),
                ScriptStatus::Rerun => println!("      rerun  {} (repeatable, changed)", s.script),
                ScriptStatus::Changed => {
                    println!(
                        "      REFUSE {} (changed after it was applied; `ikit apply --allow-changed` reruns it)",
                        s.script
                    )
                }
                ScriptStatus::Applied => {}
            }
        }
        if let Some(note) = &h.note {
            println!("      note: {note}");
        }
    }
}

fn print_pulled(pulled: &[ikit_app::PulledImage]) {
    for p in pulled {
        let short = |id: &Option<String>| {
            id.as_deref()
                .map(|i| {
                    i.trim_start_matches("sha256:")
                        .chars()
                        .take(12)
                        .collect::<String>()
                })
                .unwrap_or_else(|| "none".to_owned())
        };
        if p.changed() {
            println!(
                "  pulled {} ({}): {} → {}, recreated",
                p.service,
                p.image,
                short(&p.before),
                short(&p.after)
            );
        } else {
            println!(
                "  pulled {} ({}): already the newest image ({})",
                p.service,
                p.image,
                short(&p.after)
            );
        }
    }
}

fn print_containers(containers: &[ContainerStatus]) {
    if containers.is_empty() {
        return;
    }
    let mut t = table(&["SERVICE", "STATE", "HEALTH", "PORTS", "STATUS"]);
    for c in containers {
        t.add_row(vec![
            c.service.clone(),
            c.state.clone(),
            c.health.clone(),
            c.ports.join("\n"),
            c.status.clone(),
        ]);
    }
    println!("{t}");
}

/// `docker compose logs` on the workload's target, with the terminal attached so
/// `--follow` streams until Ctrl-C. Exits with compose's status.
/// `ikit restart`: `docker compose restart` on the target, for all services or these.
pub async fn restart(ctx: &Ctx, services: &[String]) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let known: Vec<String> = app
        .services_list(&wl)
        .await?
        .into_iter()
        .map(|s| s.name)
        .collect();
    if let Some(s) = services.iter().find(|s| !known.contains(s)) {
        anyhow::bail!(
            "{wl} has no service `{s}` (its services: {})",
            known.join(", ")
        );
    }
    let mut args = vec!["restart"];
    args.extend(services.iter().map(String::as_str));
    let (program, argv) = app.compose_command(&wl, &args).await?;
    let status = tokio::process::Command::new(&program)
        .args(&argv)
        .status()
        .await
        .map_err(|e| anyhow::anyhow!("running {program}: {e}"))?;
    if !status.success() {
        anyhow::bail!("docker compose restart failed on {wl}'s target");
    }
    if ctx.output == crate::output::Output::Json {
        return crate::output::print_json(
            &serde_json::json!({ "workload": wl, "restarted": services }),
        );
    }
    if services.is_empty() {
        println!("Restarted every container of {wl}.");
    } else {
        println!("Restarted {} in {wl}.", services.join(", "));
    }
    Ok(())
}

pub async fn logs(
    ctx: &Ctx,
    services: &[String],
    follow: bool,
    tail: Option<u32>,
    since: Option<String>,
    timestamps: bool,
) -> anyhow::Result<()> {
    let (app, wl) = workload(ctx).await?;
    let known: Vec<String> = app
        .services_list(&wl)
        .await?
        .into_iter()
        .map(|s| s.name)
        .collect();
    if let Some(s) = services.iter().find(|s| !known.contains(s)) {
        anyhow::bail!(
            "{wl} has no service `{s}` (its services: {})",
            known.join(", ")
        );
    }
    let tail = tail.map(|n| n.to_string());
    let mut args = vec!["logs"];
    if follow {
        args.push("--follow");
    }
    if let Some(n) = &tail {
        args.extend(["--tail", n]);
    }
    if let Some(s) = &since {
        args.extend(["--since", s]);
    }
    if timestamps {
        args.push("--timestamps");
    }
    args.extend(services.iter().map(String::as_str));
    let (program, argv) = app.compose_command(&wl, &args).await?;
    let status = tokio::process::Command::new(&program)
        .args(&argv)
        .status()
        .await
        .map_err(|e| anyhow::anyhow!("running {program}: {e}"))?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}
