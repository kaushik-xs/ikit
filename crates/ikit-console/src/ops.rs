//! Operations (`/ops`): every service of every environment, in every org, on one page, worst
//! first, with what an on-call person does about one: read its log, restart it, roll it
//! back to the version it ran before, pull and recreate it, redeploy its environment.
//! Also `/ops/logs`: the recent log of several services at once, filtered, from any target.
//!
//! The previous version comes from the workload's own history: each successful apply
//! records its plan, whose changes say `image "old" → "new"` per service.

use crate::ikit::{self, json_or};
use crate::jobs::Jobs;
use crate::pages::{ago, st};
use crate::watch::Watch;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::time::Duration;

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// `image "a" → "b"` in a plan's details: (a, b).
fn image_change(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("image ")?;
    let (a, b) = rest.split_once(" → ")?;
    let unq = |s: &str| s.trim().trim_matches('"').to_string();
    Some((unq(a), unq(b)))
}

/// The tag of `repo:tag` or `repo:tag@sha256:…`; none for a digest alone.
fn tag(image: &str) -> Option<String> {
    let no_digest = image.split('@').next()?;
    let last = no_digest.rsplit('/').next()?;
    last.split_once(':').map(|(_, t)| t.to_string())
}

/// A tag `svc deploy --version` takes: it starts with a digit (`1.4.2`, `v2.0` → no).
fn version_like(t: &str) -> bool {
    t.chars().next().is_some_and(|c| c.is_ascii_digit())
}

/// Per service: the image it ran before its last image change, from successful applies
/// (newest first).
fn previous_images(runs: &Json) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for r in runs.as_array().into_iter().flatten() {
        if r["action"] != "apply" || r["result"] != "ok" {
            continue;
        }
        let plan: Json = r["plan"]
            .as_str()
            .and_then(|p| serde_json::from_str(p).ok())
            .unwrap_or_else(|| r["plan"].clone());
        for c in plan["changes"].as_array().into_iter().flatten() {
            let svc = st(&c["service"]);
            for d in c["details"].as_array().into_iter().flatten() {
                if let Some((old, _)) = d.as_str().and_then(image_change) {
                    out.entry(svc.clone()).or_insert(old);
                }
            }
        }
    }
    out
}

fn up_text(secs: Option<i64>) -> String {
    match secs {
        None => String::new(),
        Some(s) if s < 120 => format!("{s} s"),
        Some(s) if s < 7200 => format!("{} min", s / 60),
        Some(s) if s < 172_800 => format!("{} h", s / 3600),
        Some(s) => format!("{} d", s / 86_400),
    }
}

/// The Operations page's data.
pub async fn page(watch: &Watch) -> Result<Json> {
    let wls = watch.workloads();
    let targets = watch.targets();
    let backups = watch.backups();
    let limit = crate::alerts::load().backup_hours as i64;
    let mut rows = Vec::new();
    let mut envs = Vec::new();
    for w in &wls {
        let base = ["--org", w.org.as_str(), "--wl", w.name.as_str()];
        let (a, b) = (
            [&base[..], &["wl", "show"]].concat(),
            [&base[..], &["wl", "runs", "--limit", "50"]].concat(),
        );
        let (show, runs) = tokio::join!(json_or(&a, Json::Null), json_or(&b, json!([])));
        let prev = previous_images(&runs);
        let reachable = targets
            .iter()
            .find(|t| t.org == w.org && t.name == w.target)
            .is_none_or(|t| t.ok);
        let local = targets
            .iter()
            .any(|t| t.org == w.org && t.name == w.target && t.local);
        let svcs = show["services"].as_array().cloned().unwrap_or_default();
        let mut bad = 0;
        for s in &svcs {
            let name = st(&s["name"]);
            let c = w.containers.iter().find(|c| c.service == name);
            let (dot, state) = match (c, w.known, reachable, w.status.as_str()) {
                (_, _, false, _) => ("a", "target not answering".to_string()),
                (_, false, _, _) => ("n", "unknown".to_string()),
                (None, true, _, "applied") => ("b", "not running".to_string()),
                (None, true, _, s) => (
                    "n",
                    if s.is_empty() {
                        "not deployed".into()
                    } else {
                        s.to_string()
                    },
                ),
                (Some(c), _, _, _) => {
                    let v = c.view();
                    (
                        match v["dot"].as_str().unwrap_or("") {
                            "a" => "a",
                            "b" => "b",
                            "n" => "n",
                            _ => "",
                        },
                        st(&v["text"]),
                    )
                }
            };
            if dot == "a" || dot == "b" {
                bad += 1;
            }
            let image = st(&s["image"]);
            let before = prev.get(&name).cloned().unwrap_or_default();
            let back = tag(&before).filter(|t| version_like(t) && before != image);
            rows.push(json!({
                "key": format!("{}/{}/{}", w.org, w.name, name),
                "org": w.org, "env": w.env, "wl": w.name, "short": w.short(), "svc": name,
                "group": st(&s["group"]),
                "dot": dot, "state": state,
                "attention": if dot == "a" || dot == "b" { "Needs attention" } else { "OK" },
                "restarts": c.map(|c| c.restarts).unwrap_or(0),
                "up": up_text(c.and_then(|c| c.up)),
                "version": st(&s["version"]),
                "image": image,
                "back": back.clone().unwrap_or_default(),
                "backLabel": back.map(|t| format!("Roll back to {t}")).unwrap_or_default(),
                "local": local,
                "logHref": format!("/logs/{}/{}?org={}", w.name, name, w.org),
                "wlHref": w.href(),
                "timelineHref": format!("/timeline?org={}&wl={}", w.org, w.name),
            }));
        }
        // Its stalest database: of each database's newest backup, the oldest.
        let worst = backups
            .iter()
            .filter(|b| b.org == w.org && b.wl == w.name)
            .max_by_key(|b| b.hours);
        envs.push(json!({
            "backup": worst.map(|b| format!("{} h ago ({})", b.hours, b.service)).unwrap_or_else(|| "none".into()),
            "backupStale": worst.is_some_and(|b| b.hours >= limit),
            "org": w.org, "wl": w.name, "short": w.short(), "env": w.env, "target": w.target,
            "status": w.status, "services": svcs.len(), "bad": bad, "reachable": reachable,
            "lastRun": if w.last_run.is_empty() { "never".to_string() } else { ago(&w.last_run) },
            "lastError": w.last_error,
            "href": w.href(),
            "timelineHref": format!("/timeline?org={}&wl={}", w.org, w.name),
            "logsHref": format!("/ops/logs?org={}&wl={}", w.org, w.name),
        }));
    }
    // Worst first: down, then degraded, then the rest; by environment within.
    let rank = |d: &str| match d {
        "b" => 0,
        "a" => 1,
        "n" => 3,
        _ => 2,
    };
    rows.sort_by(|a, b| {
        rank(a["dot"].as_str().unwrap_or(""))
            .cmp(&rank(b["dot"].as_str().unwrap_or("")))
            .then(st(&a["org"]).cmp(&st(&b["org"])))
            .then(st(&a["wl"]).cmp(&st(&b["wl"])))
    });
    envs.sort_by_key(|e| std::cmp::Reverse(e["bad"].as_u64().unwrap_or(0)));
    let problems = watch.problems();
    let total = rows.len();
    let needs = rows
        .iter()
        .filter(|r| r["attention"] == "Needs attention")
        .count();
    let failed = wls.iter().filter(|w| !w.last_error.is_empty()).count();
    let down_targets = targets.iter().filter(|t| !t.ok).count();
    Ok(json!({
        "ready": watch.ready(),
        "rows": rows,
        "envs": envs,
        "problems": problems,
        "stats": {
            "envs": wls.len(),
            "services": total,
            "needs": needs,
            "failed": failed,
            "targetsDown": down_targets,
        },
    }))
}

#[derive(Deserialize, serde::Serialize)]
pub struct Act {
    pub org: String,
    pub wl: String,
    #[serde(default)]
    pub svc: String,
    pub action: String,
}

/// Starts an operation on a service or an environment as a job.
pub async fn start(jobs: &Jobs, key: u64, req: Act) -> Result<u64> {
    if !name_ok(&req.org) || !name_ok(&req.wl) {
        bail!("no such environment");
    }
    let svc_needed = matches!(
        req.action.as_str(),
        "restart" | "pull" | "rollback" | "logs"
    );
    if svc_needed && !name_ok(&req.svc) {
        bail!("pick a service");
    }
    let base = [
        "--org".to_string(),
        req.org.clone(),
        "--wl".to_string(),
        req.wl.clone(),
    ];
    let a = |xs: &[&str]| -> Vec<String> {
        base.iter()
            .cloned()
            .chain(xs.iter().map(|s| s.to_string()))
            .collect()
    };
    let svc = req.svc.as_str();
    let (title, steps): (String, Vec<(&str, Vec<String>)>) = match req.action.as_str() {
        "restart" => (
            format!("Restart {svc} ({})", req.wl),
            vec![
                ("Restart", a(&["restart", svc])),
                ("Status", a(&["status"])),
            ],
        ),
        "restart-all" => (
            format!("Restart {}", req.wl),
            vec![("Restart", a(&["restart"])), ("Status", a(&["status"]))],
        ),
        "pull" => (
            format!("Pull and recreate {svc} ({})", req.wl),
            vec![
                ("Pull and recreate", a(&["apply", "-y", "--pull", svc])),
                ("Status", a(&["status"])),
            ],
        ),
        "redeploy" => (
            format!("Redeploy {}", req.wl),
            vec![
                ("Apply (force)", a(&["apply", "-y", "--force"])),
                ("Status", a(&["status"])),
            ],
        ),
        "logs" => (
            format!("Log of {svc} ({})", req.wl),
            vec![(
                "Last 300 lines",
                a(&["logs", svc, "--tail", "300", "--timestamps"]),
            )],
        ),
        "rollback" => {
            // The target comes from the workload's history, not from the request.
            let runs = ikit::json(
                &a(&["wl", "runs", "--limit", "50"])
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )
            .await?;
            let show = ikit::json(
                &a(&["wl", "show"])
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )
            .await?;
            let this = show["services"]
                .as_array()
                .and_then(|s| s.iter().find(|x| x["name"] == svc))
                .cloned()
                .ok_or_else(|| anyhow!("{} has no service {svc}", req.wl))?;
            let now = st(&this["image"]);
            let before = previous_images(&runs)
                .remove(svc)
                .ok_or_else(|| anyhow!("no earlier version of {svc} in {}'s history", req.wl))?;
            let version = tag(&before)
                .filter(|t| version_like(t))
                .ok_or_else(|| anyhow!("{before} has no version tag to go back to"))?;
            if before == now {
                bail!("{svc} already runs {before}");
            }
            // A version the registry has (with that image): pin it and apply, which needs no
            // image registry. Otherwise `svc deploy` registers it (and rolls back on failure).
            let reg = st(&this["registry_service"]);
            let known = !reg.is_empty()
                && ikit::json(&["--org", &req.org, "registry", "show", &reg])
                    .await
                    .ok()
                    .and_then(|r| r["versions"].as_array().cloned())
                    .is_some_and(|vs| {
                        vs.iter()
                            .any(|v| st(&v["version"]) == version && st(&v["image"]) == before)
                    });
            let steps = if known {
                vec![
                    (
                        "Pin the previous version",
                        a(&["svc", "upgrade", svc, "--to", &version]),
                    ),
                    ("Deploy", a(&["apply", "-y"])),
                    ("Status", a(&["status"])),
                ]
            } else {
                vec![
                    (
                        "Deploy the previous version",
                        a(&[
                            "svc",
                            "deploy",
                            svc,
                            "--version",
                            &version,
                            &format!("--image={before}"),
                            "-y",
                        ]),
                    ),
                    ("Status", a(&["status"])),
                ]
            };
            (format!("Roll back {svc} to {version} ({})", req.wl), steps)
        }
        _ => bail!("unknown action"),
    };
    let labels: Vec<String> = steps.iter().map(|(l, _)| l.to_string()).collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let (org, wl) = (req.org.clone(), req.wl.clone());
    let steps: Vec<(String, Vec<String>)> =
        steps.into_iter().map(|(l, a)| (l.to_string(), a)).collect();
    Ok(
        jobs.start(key, &title, "ops", &refs, move |ctx| async move {
            ctx.about(&org, &wl);
            for (label, args) in &steps {
                ctx.step(label);
                let r: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit(&r).await?;
            }
            ctx.link("Operations", "/ops");
            ctx.link("Timeline", format!("/timeline?org={org}&wl={wl}"));
            Ok(())
        }),
    )
}

/// `/ops/logs`: the recent log of a workload's services, merged and filtered.
pub async fn logs(org: &str, wl: &str, svcs: &str, since: &str, grep: &str) -> Result<Json> {
    let mut out = json!({
        "org": org, "wl": wl, "svcs": svcs, "since": if since.is_empty() { "15m" } else { since },
        "grep": grep, "lines": [], "note": "", "services": [], "servicesText": "", "workloads": [], "count": 0,
    });
    let all = json_or(&["wl", "list", "--all-orgs"], json!([])).await;
    out["workloads"] = json!(
        all.as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let (o, n) = (st(&r["org"]), st(&r["workload"]["name"]));
                json!({ "value": format!("{o}/{n}"), "label": format!("{n} ({o})") })
            })
            .collect::<Vec<_>>()
    );
    if !name_ok(org) || !name_ok(wl) {
        out["note"] = json!("Pick an environment.");
        return Ok(out);
    }
    let base = ["--org", org, "--wl", wl];
    let show = json_or(&[&base[..], &["wl", "show"]].concat(), Json::Null).await;
    let names: Vec<String> = show["services"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| st(&s["name"]))
        .collect();
    out["servicesText"] = json!(names.join(", "));
    out["services"] = json!(names);
    let picked: Vec<&str> = svcs
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && names.iter().any(|n| n == s))
        .collect();
    let since = if since.is_empty() { "15m" } else { since };
    if !since
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || ":-.T".contains(c))
        || since.starts_with('-')
    {
        bail!("since: e.g. 15m, 2h or 2026-11-28T10:00:00");
    }
    let mut args: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    args.extend(["logs", "--timestamps", "--since", since, "--tail", "2000"].map(String::from));
    args.extend(picked.iter().map(|s| s.to_string()));
    let mut lines: Vec<String> = Vec::new();
    let run = ikit::stream(&args, &[], |is_err, l| {
        if !is_err {
            lines.push(l.to_string());
        }
    });
    let res = tokio::time::timeout(Duration::from_secs(30), run).await;
    match res {
        Err(_) => out["note"] = json!("The target took over 30 s to answer; showing what came."),
        Ok(Err(e)) => out["note"] = json!(format!("{e:#}")),
        Ok(Ok(o)) if !o.ok => out["note"] = json!(ikit::last_lines(&o.stderr, 3)),
        _ => {}
    }
    let needle = grep.to_lowercase();
    // `service-1  | 2026-…Z text`: by service, time and text; sorted by time across services.
    let mut parsed: Vec<(String, String, String)> = lines
        .iter()
        .filter(|l| needle.is_empty() || l.to_lowercase().contains(&needle))
        .map(|l| {
            let (svc, rest) = l
                .split_once(" | ")
                .or_else(|| l.split_once('|'))
                .unwrap_or(("", l));
            let rest = rest.trim_start();
            let (ts, text) = rest.split_once(' ').unwrap_or(("", rest));
            (ts.to_string(), svc.trim().to_string(), text.to_string())
        })
        .collect();
    parsed.sort_by(|a, b| a.0.cmp(&b.0));
    let n = parsed.len();
    out["lines"] = json!(parsed
        .into_iter()
        .skip(n.saturating_sub(1500))
        .map(|(ts, svc, text)| {
            let lower = text.to_lowercase();
            let level = if lower.contains("error") || lower.contains("panic") || lower.contains("fatal") {
                "error"
            } else if lower.contains("warn") {
                "warn"
            } else {
                "info"
            };
            json!({ "time": ts.get(11..19).unwrap_or(&ts), "svc": svc, "text": format!("{svc:<16} {text}"), "level": level })
        })
        .collect::<Vec<_>>());
    out["count"] = json!(n);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_image_before_the_last_change() {
        let runs = json!([
            { "action": "apply", "result": "ok", "plan": serde_json::to_string(&json!({ "changes": [
                { "action": "update", "service": "core", "details": ["image \"acme/core:1.5.0\" → \"acme/core:1.6.0\""] }
            ] })).unwrap() },
            { "action": "apply", "result": "failed", "plan": "{}" },
            { "action": "apply", "result": "ok", "plan": serde_json::to_string(&json!({ "changes": [
                { "action": "update", "service": "core", "details": ["image \"acme/core:1.4.0\" → \"acme/core:1.5.0\""] }
            ] })).unwrap() },
        ]);
        assert_eq!(previous_images(&runs)["core"], "acme/core:1.5.0");
        assert_eq!(tag("acme/core:1.5.0@sha256:ab").as_deref(), Some("1.5.0"));
        assert_eq!(tag("localhost:5000/core").as_deref(), None);
        assert!(version_like("1.5.0") && !version_like("latest"));
    }
}
