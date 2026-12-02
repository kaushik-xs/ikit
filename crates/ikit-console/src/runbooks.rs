//! Runbooks (`/runbooks`): the org's scripts as forms, for whoever is on call. A script's
//! `# ikit:` header lists the values it reads; each becomes a field showing where the value
//! comes from by default, to be left alone or overridden for this run. A run always shows
//! what it will run with first (`script run --dry-run`), then runs, and lands in the
//! script's history, per environment.

use crate::ikit::{self, json_or};
use crate::jobs::Jobs;
use crate::pages::{self, ago, st};
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value as Json, json};

/// Fields on one form (state keys `p0`…).
pub const MAX_PARAMS: usize = 12;

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Where a param's value comes from, in words.
fn source(p: &Json) -> String {
    match (
        p["from"].as_str(),
        p["value"].as_str(),
        p["default"].as_str(),
    ) {
        (Some(f), _, Some(d)) => format!("{f} (else {d})"),
        (Some(f), _, None) => f.to_string(),
        (None, Some(v), _) => format!("= {v}"),
        _ => String::new(),
    }
}

/// The org's scripts with their last run.
pub async fn list(wanted: Option<&str>) -> Result<Json> {
    let orgs = pages::orgs_list().await?;
    let org = pages::pick_org(&orgs, wanted)
        .ok_or_else(|| anyhow!("no org yet: create one on the Orgs page"))?;
    let a = ["--org", org.as_str(), "script", "list"];
    let b = ["--org", org.as_str(), "script", "history", "--limit", "200"];
    let (scripts, history) = tokio::join!(ikit::json(&a), json_or(&b, json!([])));
    let history = history.as_array().cloned().unwrap_or_default();
    let cards: Vec<Json> = scripts?
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|s| {
            let name = st(&s["name"]);
            let runs: Vec<&Json> = history.iter().filter(|h| h["script"] == name.as_str()).collect();
            let last = runs.first();
            json!({
                "name": name,
                "description": st(&s["description"]),
                "runsOn": st(&s["runs_on"]),
                "params": s["spec"]["params"].as_array().map_or(0, Vec::len),
                "runs": runs.len(),
                "last": last.map(|l| format!("{} on {} ({})", st(&l["result"]), st(&l["workload"]), ago(&st(&l["ran_at"])))).unwrap_or_else(|| "never run".into()),
                "lastBad": last.is_some_and(|l| l["result"] == "failed"),
                "href": format!("/runbooks/{name}?org={org}"),
            })
        })
        .collect();
    Ok(json!({ "org": org, "orgOptions": pages::org_options(&orgs), "cards": cards }))
}

/// One runbook: its form and history.
pub async fn page(wanted: Option<&str>, name: &str, wl: Option<&str>) -> Result<Json> {
    let orgs = pages::orgs_list().await?;
    let org = pages::pick_org(&orgs, wanted)
        .ok_or_else(|| anyhow!("no org yet: create one on the Orgs page"))?;
    let scripts = ikit::json(&["--org", &org, "script", "list"]).await?;
    let s = scripts
        .as_array()
        .and_then(|a| a.iter().find(|s| s["name"] == name))
        .cloned()
        .ok_or_else(|| anyhow!("not found: no script {name} in {org}"))?;
    let wls: Vec<String> = json_or(&["--org", &org, "wl", "list"], json!([]))
        .await
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| st(&w["name"]))
        .collect();
    let first = wl
        .filter(|w| wls.iter().any(|x| x == w))
        .map(String::from)
        .or_else(|| wls.first().cloned())
        .unwrap_or_default();
    let params: Vec<Json> = s["spec"]["params"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .take(MAX_PARAMS)
        .map(|p| {
            json!({
                "name": p["name"],
                "source": source(p),
                "secret": p["secret"] == true,
                "required": p["required"] != false,
            })
        })
        .collect();
    let history: Vec<Json> = json_or(&["--org", &org, "script", "history", name, "--limit", "50"], json!([]))
        .await
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, h)| {
            json!({
                "id": i,
                "workload": h["workload"],
                "result": pages::status_label(&st(&h["result"])),
                "exit": h["exit_code"],
                "by": h["hook"].as_str().map(|n| format!("hook {n}")).unwrap_or_else(|| "by hand".into()),
                "when": ago(&st(&h["ran_at"])),
                "error": h["error"].as_str().unwrap_or(""),
                "output": h["output_tail"].as_str().unwrap_or(""),
            })
        })
        .collect();
    let csv = !s["spec"]["csv"].is_null();
    Ok(json!({
        "org": org,
        "name": name,
        "description": st(&s["description"]),
        "runsOn": st(&s["runs_on"]),
        "interpreter": st(&s["interpreter"]),
        "csv": csv,
        "timeout": s["spec"]["timeout_secs"],
        "params": params,
        "paramCount": params.len(),
        "workloads": wls.iter().map(|w| json!({ "value": w, "label": w })).collect::<Vec<_>>(),
        "fromOptions": std::iter::once(json!({ "value": "", "label": "—" })).chain(wls.iter().map(|w| json!({ "value": w, "label": w }))).collect::<Vec<_>>(),
        "first": first,
        "history": history,
        "crumbs": [ { "label": "Runbooks", "href": format!("/runbooks?org={org}") }, { "label": name } ],
    }))
}

#[derive(Deserialize, serde::Serialize)]
pub struct Run {
    pub org: String,
    pub name: String,
    pub wl: String,
    #[serde(default)]
    pub from: String,
    /// Overrides, in the order of the script's params; blank keeps the header's source.
    #[serde(default)]
    pub values: Vec<String>,
    #[serde(default)]
    pub args: String,
    /// Only show what it would run with.
    #[serde(default)]
    pub dry: bool,
}

pub async fn start(jobs: &Jobs, key: u64, req: Run) -> Result<u64> {
    for (v, what) in [
        (&req.org, "org"),
        (&req.name, "runbook"),
        (&req.wl, "environment"),
    ] {
        if !name_ok(v) {
            bail!("pick an {what}");
        }
    }
    if !req.from.is_empty() && !name_ok(&req.from) {
        bail!("pick the second environment from the list");
    }
    let scripts = ikit::json(&["--org", &req.org, "script", "list"]).await?;
    let s = scripts
        .as_array()
        .and_then(|a| a.iter().find(|s| s["name"] == req.name.as_str()))
        .cloned()
        .ok_or_else(|| anyhow!("no script {}", req.name))?;
    let params = s["spec"]["params"].as_array().cloned().unwrap_or_default();
    let mut flags: Vec<String> = Vec::new();
    for (i, v) in req.values.iter().enumerate().take(MAX_PARAMS) {
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        let Some(p) = params.get(i) else { break };
        // Secrets resolve from ikit's state; typing one here would put it on a command line.
        if p["secret"] == true {
            continue;
        }
        if v.chars().any(char::is_control) {
            bail!("{} has a control character", st(&p["name"]));
        }
        flags.push(format!("--param={}={v}", st(&p["name"])));
    }
    if !req.from.is_empty() {
        flags.push(format!("--from={}", req.from));
    }
    let args: Vec<String> = req.args.split_whitespace().map(String::from).collect();
    if args.iter().any(|a| a.chars().any(char::is_control)) {
        bail!("arguments have a control character");
    }
    let run_args = |extra: &str| -> Vec<String> {
        let mut a = vec![
            "--org".into(),
            req.org.clone(),
            "--wl".into(),
            req.wl.clone(),
            "script".into(),
            "run".into(),
            req.name.clone(),
        ];
        a.extend(flags.iter().cloned());
        a.push(extra.into());
        if !args.is_empty() {
            a.push("--".into());
            a.extend(args.iter().cloned());
        }
        a
    };
    let preview = run_args("--dry-run");
    let run = run_args("-y");
    let dry = req.dry;
    let title = if dry {
        format!("Preview {} on {}", req.name, req.wl)
    } else {
        format!("Run {} on {}", req.name, req.wl)
    };
    let steps: &[&str] = if dry {
        &["What it runs with"]
    } else {
        &["What it runs with", "Run"]
    };
    let (org, wl, name) = (req.org.clone(), req.wl.clone(), req.name.clone());
    Ok(
        jobs.start(key, &title, "runbook", steps, move |ctx| async move {
            ctx.about(&org, &wl);
            ctx.step("What it runs with");
            let r: Vec<&str> = preview.iter().map(String::as_str).collect();
            ctx.ikit(&r).await?;
            if !dry {
                ctx.step("Run");
                let r: Vec<&str> = run.iter().map(String::as_str).collect();
                ctx.ikit(&r).await?;
            }
            ctx.link(
                "Back to the runbook",
                format!("/runbooks/{name}?org={org}&wl={wl}"),
            );
            ctx.link("Timeline", format!("/timeline?org={org}&wl={wl}"));
            Ok(())
        }),
    )
}
