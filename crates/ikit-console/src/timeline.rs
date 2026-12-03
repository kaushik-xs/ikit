//! Timeline (`/timeline`): what happened to an environment, newest first, and who did it.
//! From the workload's runs (deploys with what each changed, destroys, backups, restores,
//! scripts and hooks, from any machine, with the actor ikit recorded), the script history
//! (which script, its exit), env changes (`svc env-history`, one event per action) and
//! this console's jobs on it.

use crate::ikit::json_or;
use crate::jobs::Jobs;
use crate::pages::{ago, st, status_label};
use anyhow::Result;
use serde_json::{Value as Json, json};
use std::collections::HashMap;

/// One deploy's changes, in short lines: `+ web (nginx:1.27)`, `core: image a → b`.
fn changes(plan: &Json) -> Vec<String> {
    let mut out = Vec::new();
    for c in plan["changes"].as_array().into_iter().flatten() {
        let svc = st(&c["service"]);
        match c["action"].as_str() {
            Some("add") => out.push(format!("+ {svc} ({})", st(&c["image"]))),
            Some("remove") => out.push(format!("− {svc}")),
            _ => {
                for d in c["details"].as_array().into_iter().flatten() {
                    out.push(format!("{svc}: {}", d.as_str().unwrap_or("")));
                }
            }
        }
    }
    out
}

fn kind_label(action: &str) -> &'static str {
    match action {
        "apply" => "Deploy",
        "destroy" => "Destroy",
        "backup" => "Backup",
        "restore" => "Restore",
        "script" => "Script",
        "hook" => "Hooks",
        _ => "Other",
    }
}

pub async fn page(jobs: &Jobs, wanted_org: Option<&str>, wanted_wl: Option<&str>) -> Result<Json> {
    let all = json_or(&["wl", "list", "--all-orgs"], json!([])).await;
    let wls: Vec<(String, String)> = all
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| (st(&r["org"]), st(&r["workload"]["name"])))
        .collect();
    let env_of: HashMap<(String, String), String> = all
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            (
                (st(&r["org"]), st(&r["workload"]["name"])),
                st(&r["workload"]["env"]),
            )
        })
        .collect();
    let picked: Vec<(String, String)> = match (wanted_org, wanted_wl) {
        (Some(o), Some(w)) if !w.is_empty() => wls
            .iter()
            .filter(|(a, b)| a == o && b == w)
            .cloned()
            .collect(),
        (Some(o), _) if !o.is_empty() => wls.iter().filter(|(a, _)| a == o).cloned().collect(),
        _ => wls.clone(),
    };
    let mut events: Vec<Json> = Vec::new();
    for (org, wl) in &picked {
        let base = ["--org", org.as_str(), "--wl", wl.as_str()];
        let (a, b, c) = (
            [&base[..], &["wl", "runs", "--limit", "100"]].concat(),
            [&base[..], &["script", "history", "--limit", "100"]].concat(),
            [&base[..], &["svc", "env-history", "--limit", "200"]].concat(),
        );
        let (runs, scripts, env_changes) = tokio::join!(
            json_or(&a, json!([])),
            json_or(&b, json!([])),
            json_or(&c, json!([]))
        );
        let by_run: HashMap<i64, &Json> = scripts
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| Some((s["run_id"].as_i64()?, s)))
            .collect();
        let short = {
            let env = env_of
                .get(&(org.clone(), wl.clone()))
                .map(String::as_str)
                .unwrap_or("");
            match crate::watch::wl_number(wl, env) {
                Some(n) => format!("{env}-{n}"),
                None => wl.clone(),
            }
        };
        for r in runs.as_array().into_iter().flatten() {
            let action = st(&r["action"]);
            let plan: Json = r["plan"]
                .as_str()
                .and_then(|p| serde_json::from_str(p).ok())
                .unwrap_or_else(|| r["plan"].clone());
            let mut detail = if action == "apply" {
                changes(&plan)
            } else {
                vec![]
            };
            let mut title = match action.as_str() {
                "apply" if plan["first_apply"] == true => "First deploy".to_string(),
                "apply" if detail.is_empty() => "Deploy (no changes)".to_string(),
                "apply" => format!(
                    "Deploy: {} change{}",
                    detail.len(),
                    if detail.len() == 1 { "" } else { "s" }
                ),
                other => kind_label(other).to_string(),
            };
            if let Some(s) = r["id"].as_i64().and_then(|id| by_run.get(&id)) {
                title = format!("Script {}", st(&s["script"]));
                if let Some(h) = s["hook"].as_str() {
                    title.push_str(&format!(" (hook {h})"));
                }
                if let Some(code) = s["exit_code"].as_i64() {
                    detail.push(format!("exit {code}"));
                }
            }
            let err = st(&r["error"]);
            if !err.is_empty() {
                detail.push(err);
            }
            events.push(json!({
                "key": format!("r:{org}/{wl}/{}", r["id"]),
                "at": st(&r["started_at"]),
                "when": ago(&st(&r["started_at"])),
                "org": org, "wl": wl, "short": short,
                "kind": kind_label(&action),
                "title": title,
                "result": status_label(&st(&r["result"])),
                "actor": st(&r["actor"]),
                "detail": detail.join("\n"),
                "href": format!("/workloads/{wl}?org={org}"),
            }));
        }
        // Env changes, one event per action (an import of several vars is one).
        let mut batches: Vec<(String, Vec<&Json>)> = Vec::new();
        for r in env_changes.as_array().into_iter().flatten() {
            let b = st(&r["batch"]);
            match batches.iter_mut().find(|(k, _)| *k == b) {
                Some((_, list)) => list.push(r),
                None => batches.push((b, vec![r])),
            }
        }
        for (batch, list) in batches {
            let first = list[0];
            let svc = st(&first["service"]);
            let names: Vec<String> = list.iter().map(|r| st(&r["name"])).collect();
            let exported = list.iter().all(|r| r["change"] == "exported");
            let title = if exported {
                format!("Secrets of {svc} exported: {}", names.join(", "))
            } else {
                format!("Env of {svc}: {}", names.join(", "))
            };
            events.push(json!({
                "key": format!("e:{org}/{wl}/{batch}"),
                "at": st(&first["at"]),
                "when": ago(&st(&first["at"])),
                "org": org, "wl": wl, "short": short,
                "kind": "Env",
                "title": title,
                "result": "Ok",
                "actor": st(&first["actor"]),
                "detail": list
                    .iter()
                    .map(|r| format!("{}: {}", st(&r["name"]), crate::env::change_text(r)))
                    .collect::<Vec<_>>()
                    .join("\n"),
                "href": format!("/services/env?org={org}&wl={wl}&svc={svc}"),
            }));
        }
        for j in jobs.list() {
            let t = j.target.clone().unwrap_or(Json::Null);
            if t["org"] != org.as_str() || t["wl"] != wl.as_str() {
                continue;
            }
            events.push(json!({
                "key": format!("j:{}", j.id),
                "at": j.started,
                "when": ago(&j.started),
                "org": org, "wl": wl, "short": short,
                "kind": "Console",
                "title": j.title,
                "result": j.status.label(),
                "actor": crate::ikit::actor(),
                "detail": j.error.clone().unwrap_or_default(),
                "href": format!("/jobs/{}", j.id),
            }));
        }
    }
    events.sort_by(|a, b| st(&b["at"]).cmp(&st(&a["at"])));
    events.truncate(500);
    let options: Vec<Json> =
        std::iter::once(json!({ "value": "", "label": "Every environment" }))
            .chain(wls.iter().map(
                |(o, w)| json!({ "value": format!("{o}/{w}"), "label": format!("{w} ({o})") }),
            ))
            .collect();
    let pick = match (wanted_org, wanted_wl) {
        (Some(o), Some(w)) if !w.is_empty() => format!("{o}/{w}"),
        _ => String::new(),
    };
    Ok(json!({
        "events": events,
        "options": options,
        "pick": pick,
        "scope": if picked.len() == 1 { picked[0].1.clone() } else { format!("{} environments", picked.len()) },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarises_a_deploys_changes() {
        let plan = json!({ "changes": [
            { "action": "add", "service": "web", "image": "nginx:1.27" },
            { "action": "remove", "service": "redis" },
            { "action": "update", "service": "core", "details": ["image \"a:1\" → \"a:2\""] },
        ] });
        assert_eq!(
            changes(&plan),
            [
                "+ web (nginx:1.27)",
                "− redis",
                "core: image \"a:1\" → \"a:2\""
            ]
        );
    }
}
