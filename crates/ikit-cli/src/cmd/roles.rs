//! `ikit target roles`, `ikit target prepare` and `ikit target role-history`: setting up a VM
//! target's host with the host roles built into ikit (Docker, ufw, fail2ban, tools).

use std::collections::BTreeMap;

use anyhow::bail;
use ikit_app::{App, PrepareRequest, StepAction, TargetRoles};
use ikit_core::{RoleRun, RoleState, RunResult};
use inquire::{MultiSelect, Select};

use crate::Ctx;
use crate::output::{Output, print_json, table};

/// `ikit target roles [TARGET]`.
pub async fn list(ctx: &Ctx, app: &App, target: Option<&str>, check: bool) -> anyhow::Result<()> {
    let Some(target) = target else {
        let catalog = app.role_catalog();
        if ctx.output == Output::Json {
            return print_json(&catalog);
        }
        let mut t = table(&["ROLE", "WHAT", "PARAMS"]);
        for r in &catalog {
            let params: Vec<String> = r
                .params
                .iter()
                .map(|p| {
                    if p.choices.is_empty() {
                        format!("{}={}", p.name, p.default)
                    } else {
                        format!("{}={}", p.name, p.choices.join("|"))
                    }
                })
                .collect();
            t.add_row(vec![
                r.name.clone(),
                r.description.clone(),
                params.join(" "),
            ]);
        }
        println!("{t}");
        println!("Set a target up with: ikit target prepare <target> --roles docker,ufw");
        return Ok(());
    };
    let roles = app.target_roles(target, check).await?;
    if ctx.output == Output::Json {
        return print_json(&roles);
    }
    render(&roles);
    Ok(())
}

fn state_text(s: Option<RoleState>) -> &'static str {
    match s {
        Some(RoleState::Installed) => "installed",
        Some(RoleState::Missing) => "missing",
        Some(RoleState::Unknown) => "unknown",
        None => "-",
    }
}

fn last_text(r: Option<&RoleRun>) -> String {
    r.map(|r| {
        format!(
            "{} {} {}",
            r.action,
            r.result,
            r.ran_at.format("%Y-%m-%d %H:%M")
        )
    })
    .unwrap_or_else(|| "never".into())
}

fn render(roles: &TargetRoles) {
    if let Some(h) = &roles.host {
        println!(
            "{}: {} (as {}{})",
            roles.target,
            h.os,
            h.login_user,
            if h.root { ", root" } else { ", no root" }
        );
    }
    if let Some(p) = &roles.problem {
        println!("warning: {p}");
    }
    let mut t = table(&["ROLE", "PICKED", "ON HOST", "LAST RUN", "VALUES"]);
    for r in &roles.roles {
        let values: Vec<String> = r
            .params
            .iter()
            .filter_map(|p| p.value.as_ref().map(|v| format!("{}={v}", p.name)))
            .collect();
        t.add_row(vec![
            r.name.clone(),
            if r.selected { "yes" } else { "" }.into(),
            state_text(r.state).into(),
            last_text(r.last_run.as_ref()),
            values.join(" "),
        ]);
    }
    println!("{t}");
}

pub struct PrepareArgs {
    pub target: String,
    pub roles: Vec<String>,
    pub params: Vec<String>,
    pub force: bool,
    pub remove: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub this_machine: bool,
}

/// `ikit target prepare TARGET`: plan, confirm, then run each role in order.
pub async fn prepare(ctx: &Ctx, app: &App, a: PrepareArgs) -> anyhow::Result<()> {
    let mut params = BTreeMap::new();
    for p in &a.params {
        let Some((k, v)) = p.split_once('=') else {
            bail!("--param {p}: give it as <role>.<PARAM>=<value>, e.g. docker.LOG_MAX_SIZE=100m");
        };
        params.insert(k.trim().to_owned(), v.to_owned());
    }
    let mut roles: Vec<String> = a
        .roles
        .iter()
        .flat_map(|r| r.split(','))
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty())
        .collect();
    if roles.is_empty() {
        if !ctx.interactive || ctx.output == Output::Json {
            bail!(
                "pick roles with --roles, e.g. --roles docker,ufw (see `ikit target roles {}`)",
                a.target
            );
        }
        roles = pick(app, &a.target, a.remove).await?;
    }
    if ctx.interactive && ctx.output != Output::Json && !a.remove {
        ask_choices(app, &a.target, &roles, &mut params).await?;
    }
    let req = PrepareRequest {
        roles,
        params,
        force: a.force,
        remove: a.remove,
        allow_local: a.this_machine,
    };
    let plan = app.target_prepare_plan(&a.target, &req).await?;
    let todo: Vec<_> = plan
        .steps
        .iter()
        .filter(|s| s.action != StepAction::Skip)
        .collect();
    if ctx.output == Output::Table {
        println!(
            "{}: {} (as {})",
            plan.target, plan.host.os, plan.host.login_user
        );
        let mut t = table(&["ROLE", "ON HOST", "WILL", "VALUES"]);
        for s in &plan.steps {
            let will = match s.action {
                StepAction::Install if s.state == RoleState::Installed => "run again",
                StepAction::Install => "install",
                StepAction::Remove => "remove",
                StepAction::Skip if a.remove => "skip (not there)",
                StepAction::Skip => "skip (already there)",
            };
            let values: Vec<String> = s.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
            t.add_row(vec![
                s.role.clone(),
                state_text(Some(s.state)).into(),
                will.into(),
                values.join(" "),
            ]);
        }
        println!("{t}");
    }
    if a.dry_run {
        if ctx.output == Output::Json {
            return print_json(&plan);
        }
        if todo.len() < plan.steps.len() && !a.force && !a.remove {
            println!("Dry run: nothing changed. Add --force to run installed roles again.");
        } else {
            println!("Dry run: nothing changed.");
        }
        return Ok(());
    }
    if todo.is_empty() {
        // Still records the picks: the host has every role asked for.
        for s in &plan.steps {
            app.target_prepare_step(&a.target, s, a.this_machine)
                .await?;
        }
        if ctx.output == Output::Json {
            return print_json(
                &serde_json::json!({ "target": a.target, "plan": plan, "runs": [] }),
            );
        }
        println!("Nothing to do: the host already has them. --force runs them again.");
        return Ok(());
    }
    let names: Vec<&str> = todo.iter().map(|s| s.role.as_str()).collect();
    let verb = if a.remove { "Remove" } else { "Set up" };
    if !ctx.confirm(
        &format!("{verb} {} on {} as root?", names.join(", "), a.target),
        a.yes,
    )? {
        return Ok(());
    }
    let mut runs: Vec<RoleRun> = Vec::new();
    for s in &plan.steps {
        if ctx.output == Output::Table && s.action != StepAction::Skip {
            println!(
                "==> {} {}",
                if a.remove { "removing" } else { "installing" },
                s.role
            );
        }
        let Some(run) = app
            .target_prepare_step(&a.target, s, a.this_machine)
            .await?
        else {
            continue;
        };
        if ctx.output == Output::Table
            && let Some(out) = run.output_tail.as_deref().filter(|o| !o.is_empty())
        {
            let lines: Vec<&str> = out.lines().collect();
            for line in &lines[lines.len().saturating_sub(6)..] {
                println!("    {line}");
            }
        }
        let failed = run.result != RunResult::Ok;
        runs.push(run);
        if failed {
            break;
        }
    }
    let failed = runs.iter().find(|r| r.result != RunResult::Ok);
    if ctx.output == Output::Json {
        print_json(&serde_json::json!({ "target": a.target, "plan": plan, "runs": runs }))?;
    } else if failed.is_none() {
        println!("Done: {}.", names.join(", "));
    }
    if let Some(f) = failed {
        let left: Vec<&str> = names
            .iter()
            .skip_while(|n| **n != f.role)
            .skip(1)
            .copied()
            .collect();
        bail!(
            "{}{}",
            f.error.as_deref().unwrap_or("a role failed"),
            if left.is_empty() {
                String::new()
            } else {
                format!("\nnot run: {}", left.join(", "))
            }
        );
    }
    Ok(())
}

/// Asks for a picked role's choice (the overlay's network) when it wasn't given and the
/// target has none saved.
async fn ask_choices(
    app: &App,
    target: &str,
    roles: &[String],
    params: &mut BTreeMap<String, String>,
) -> anyhow::Result<()> {
    let catalog = app.target_roles(target, false).await?;
    for r in catalog.roles.iter().filter(|r| roles.contains(&r.name)) {
        for p in r.params.iter().filter(|p| !p.choices.is_empty()) {
            let key = format!("{}.{}", r.name, p.name);
            if params.contains_key(&key) || p.value.is_some() {
                continue;
            }
            let v =
                Select::new(&format!("{key} ({}):", p.description), p.choices.clone()).prompt()?;
            params.insert(key, v);
        }
    }
    Ok(())
}

/// Asks which roles, starting from the ones picked before (or, for a new target, none).
async fn pick(app: &App, target: &str, remove: bool) -> anyhow::Result<Vec<String>> {
    let roles = app.target_roles(target, true).await?;
    if let Some(p) = &roles.problem {
        bail!("{p}");
    }
    let shown: Vec<_> = roles
        .roles
        .iter()
        .filter(|r| !remove || r.removable)
        .collect();
    let labels: Vec<String> = shown
        .iter()
        .map(|r| format!("{:<14} [{}] {}", r.name, state_text(r.state), r.description))
        .collect();
    let defaults: Vec<usize> = shown
        .iter()
        .enumerate()
        .filter(|(_, r)| r.selected && !remove)
        .map(|(i, _)| i)
        .collect();
    let chosen = MultiSelect::new(
        &format!(
            "Roles to {} on {target}:",
            if remove { "remove" } else { "set up" }
        ),
        labels.clone(),
    )
    .with_default(&defaults)
    .with_help_message("space to pick, enter to confirm, type to filter")
    .prompt()?;
    if chosen.is_empty() {
        bail!("no roles picked");
    }
    Ok(chosen
        .iter()
        .filter_map(|c| labels.iter().position(|l| l == c))
        .map(|i| shown[i].name.clone())
        .collect())
}

/// `ikit target role-history [TARGET]`.
pub async fn history(
    ctx: &Ctx,
    app: &App,
    target: Option<&str>,
    role: Option<&str>,
    limit: i64,
) -> anyhow::Result<()> {
    let runs = app.role_history(target, role, limit).await?;
    if ctx.output == Output::Json {
        return print_json(&runs);
    }
    let mut t = table(&["WHEN", "TARGET", "ROLE", "ACTION", "RESULT", "BY", "ERROR"]);
    for r in &runs {
        t.add_row(vec![
            r.ran_at.format("%Y-%m-%d %H:%M").to_string(),
            r.target.clone(),
            r.role.clone(),
            r.action.to_string(),
            r.result.to_string(),
            r.ran_by.clone(),
            r.error
                .as_deref()
                .and_then(|e| e.lines().next())
                .unwrap_or("")
                .to_owned(),
        ]);
    }
    println!("{t}");
    Ok(())
}
