//! Each page's data, read from ikit with `-o json` and shaped for its screen. The
//! expression language has no `join` or date functions, so display strings are made here.

use crate::ikit::{json as ik, json_or};
use crate::jobs::{Job, Jobs};
use anyhow::{Result, anyhow};
use serde_json::{Value as Json, json};

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

fn arr(v: &Json) -> Vec<Json> {
    v.as_array().cloned().unwrap_or_default()
}

pub fn st(v: &Json) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// "3 min ago", "2 h ago", "4 d ago" for an RFC 3339 time.
pub fn ago(t: &str) -> String {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(t) else {
        return String::new();
    };
    let secs = (chrono::Utc::now() - at.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

pub fn status_label(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f
            .to_uppercase()
            .chain(c)
            .collect::<String>()
            .replace('_', " "),
        None => "Unknown".into(),
    }
}

async fn orgs_list() -> Result<Vec<Json>> {
    Ok(arr(&ik(&["org", "list"]).await?))
}

fn active(orgs: &[Json]) -> Option<String> {
    orgs.iter()
        .find(|o| o["active"] == true)
        .map(|o| st(&o["name"]))
        .or_else(|| orgs.first().map(|o| st(&o["name"])))
}

fn pick_org(orgs: &[Json], wanted: Option<&str>) -> Option<String> {
    match wanted {
        Some(w) if orgs.iter().any(|o| o["name"] == w) => Some(w.to_string()),
        _ => active(orgs),
    }
}

fn org_options(orgs: &[Json]) -> Json {
    json!(
        orgs.iter()
            .map(|o| json!({ "value": o["name"], "label": o["name"] }))
            .collect::<Vec<_>>()
    )
}

fn connection(t: &Json) -> String {
    let c = &t["connection"];
    match st(&c["type"]).as_str() {
        "local" => "This machine".into(),
        "ssh" => {
            let user = c["user"]
                .as_str()
                .map(|u| format!("{u}@"))
                .unwrap_or_default();
            let port = c["port"]
                .as_u64()
                .map(|p| format!(":{p}"))
                .unwrap_or_default();
            format!("ssh {user}{}{port}", st(&c["host"]))
        }
        "zerotier" | "zt" => format!("ZeroTier {}", st(&c["network"])),
        other => other.to_string(),
    }
}

fn target_row(t: &Json) -> Json {
    let checks = arr(&t["last_checks"]);
    let failed: Vec<String> = checks
        .iter()
        .filter(|c| c["ok"] != true)
        .map(|c| format!("{}: {}", st(&c["name"]), st(&c["detail"])))
        .collect();
    let docker = checks
        .iter()
        .find(|c| c["name"] == "docker engine")
        .map(|c| st(&c["detail"]))
        .unwrap_or_default();
    json!({
        "name": t["name"],
        "kind": st(&t["kind"]).to_uppercase(),
        "connection": connection(t),
        "status": status_label(&st(&t["status"])),
        "docker": docker,
        "edge": t["edge"].get("kind").and_then(Json::as_str).unwrap_or("—"),
        "checked": ago(&st(&t["last_checked_at"])),
        "problems": failed.join("; "),
    })
}

fn wl_row(org: &str, w: &Json) -> Json {
    let name = st(&w["name"]);
    json!({
        "org": org,
        "name": name,
        "env": w["env"],
        "target": w["target"],
        "status": status_label(&st(&w["status"])),
        "updated": ago(&st(&w["updated_at"])),
        "href": format!("/workloads/{name}?org={org}"),
    })
}

async fn all_workloads() -> Vec<Json> {
    arr(&json_or(&["wl", "list", "--all-orgs"], json!([])).await)
        .iter()
        .map(|r| wl_row(&st(&r["org"]), &r["workload"]))
        .collect()
}

/// The active org's name, or empty.
pub async fn current_org() -> String {
    orgs_list()
        .await
        .ok()
        .and_then(|o| active(&o))
        .unwrap_or_default()
}

pub fn job_row(j: &Job) -> Json {
    json!({
        "id": j.id,
        "title": j.title,
        "kind": j.kind,
        "status": j.status.label(),
        "started": ago(&j.started),
        "href": format!("/jobs/{}", j.id),
    })
}

pub async fn orgs() -> Result<Json> {
    let orgs = orgs_list().await?;
    let rows: Vec<Json> = orgs
        .iter()
        .map(|o| {
            json!({
                "name": o["name"],
                "displayName": o["display_name"].as_str().unwrap_or("—"),
                "prefix": o["prefix"],
                "envs": arr(&o["envs"]).iter().map(st).collect::<Vec<_>>().join(", "),
                "workloads": o["workloads"],
                "active": o["active"] == true,
                "current": if o["active"] == true { "Current" } else { "" },
            })
        })
        .collect();
    Ok(json!({ "orgs": rows, "org": active(&orgs).unwrap_or_default() }))
}

pub async fn targets(wanted: Option<&str>) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted)
        .ok_or_else(|| anyhow!("no org yet: create one on the Orgs page"))?;
    let targets: Vec<Json> = arr(&ik(&["--org", &org, "target", "list"]).await?)
        .iter()
        .map(target_row)
        .collect();
    Ok(json!({ "org": org, "orgOptions": org_options(&orgs), "targets": targets }))
}

pub async fn registry(wanted: Option<&str>) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted)
        .ok_or_else(|| anyhow!("no org yet: create one on the Orgs page"))?;
    let services: Vec<Json> = arr(&ik(&["--org", &org, "registry", "list"]).await?)
        .iter()
        .map(|s| {
            let versions = arr(&s["versions"]);
            // Newest added (highest id): ikit lists versions in no particular order.
            let latest = versions
                .iter()
                .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
                .cloned()
                .unwrap_or(Json::Null);
            json!({
                "name": s["name"],
                "displayName": s["display_name"].as_str().unwrap_or(""),
                "category": status_label(&st(&s["category"])),
                "description": s["description"].as_str().unwrap_or(""),
                "version": latest["version"],
                "image": latest["image"],
                "pinned": if latest["digest"].is_null() { "Moving tag" } else { "Pinned" },
                "versions": versions.len(),
                "tags": arr(&s["tags"]).iter().map(st).collect::<Vec<_>>().join(", "),
            })
        })
        .collect();
    let deploy = crate::launch::deploy_dir();
    Ok(json!({
        "org": org,
        "orgOptions": org_options(&orgs),
        "services": services,
        "registryFile": deploy.join("registry.yaml").to_string_lossy(),
        "scriptsDir": deploy.join("scripts").to_string_lossy(),
    }))
}

pub async fn workloads() -> Result<Json> {
    let wls = all_workloads().await;
    let orgs = orgs_list().await?;
    Ok(json!({ "workloads": wls, "org": active(&orgs).unwrap_or_default() }))
}

/// What the frame shows on every page: search items, notifications, running jobs.
pub async fn chrome(jobs: &Jobs) -> Json {
    let (orgs, wls) = tokio::join!(json_or(&["org", "list"], json!([])), all_workloads());
    let orgs = arr(&orgs);
    let org = active(&orgs).unwrap_or_default();
    let ta = ["--org", org.as_str(), "target", "list"];
    let targets = arr(&json_or(&ta, json!([])).await);
    let all = jobs.list();
    let running = all
        .iter()
        .filter(|j| j.status == crate::jobs::Status::Running)
        .count();
    let notifications: Vec<Json> = all
        .iter()
        .take(12)
        .map(|j| {
            let (tone, body) = match j.status {
                crate::jobs::Status::Running => ("info", "Running…".to_string()),
                crate::jobs::Status::Succeeded => ("success", "Finished".to_string()),
                _ => ("warning", j.error.clone().unwrap_or_else(|| "Failed".into())),
            };
            json!({ "id": j.id, "title": j.title, "body": body, "when": ago(&j.started), "tone": tone, "read": j.status != crate::jobs::Status::Running && j.status != crate::jobs::Status::Failed, "href": format!("/jobs/{}", j.id) })
        })
        .collect();
    json!({
        "search": {
            "workloads": wls.iter().map(|w| json!({ "label": w["name"], "href": w["href"], "keywords": format!("{} {} {} {}", st(&w["org"]), st(&w["env"]), st(&w["target"]), st(&w["status"])) })).collect::<Vec<_>>(),
            "targets": targets.iter().map(|t| json!({ "label": t["name"], "href": format!("/targets?org={org}"), "keywords": connection(t) })).collect::<Vec<_>>(),
            "orgs": orgs.iter().map(|o| json!({ "label": o["name"], "href": format!("/targets?org={}", st(&o["name"])), "keywords": st(&o["prefix"]) })).collect::<Vec<_>>(),
        },
        "notifications": notifications,
        "orgSwitch": org_options(&orgs),
        "runningJobs": running,
        "currentOrg": org,
    })
}

pub async fn org_new() -> Result<Json> {
    let orgs = orgs_list().await.unwrap_or_default();
    Ok(json!({ "org": active(&orgs).unwrap_or_default(), "orgCount": orgs.len() }))
}

fn publish_scope(bind: &str) -> &'static str {
    match bind {
        "" | "0.0.0.0" | "::" => "Every interface",
        b if b.starts_with("127.") || b == "::1" => "This host only (loopback)",
        "172.17.0.1" => "Docker bridge (same host)",
        b if b.starts_with("10.")
            || b.starts_with("192.168.")
            || (b.starts_with("172.")
                && b.split('.')
                    .nth(1)
                    .and_then(|x| x.parse::<u8>().ok())
                    .is_some_and(|x| (16..32).contains(&x))) =>
        {
            "Private network"
        }
        _ => "Public address",
    }
}

pub async fn workload(name: &str, wanted: Option<&str>, jobs: &Jobs) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = match wanted {
        Some(o) => o.to_string(),
        None => {
            let all = arr(&json_or(&["wl", "list", "--all-orgs"], json!([])).await);
            all.iter()
                .find(|r| r["workload"]["name"] == name)
                .map(|r| st(&r["org"]))
                .or_else(|| active(&orgs))
                .unwrap_or_default()
        }
    };
    let w = ["--org", org.as_str(), "--wl", name];
    let cmd = |rest: &[&str]| -> Vec<String> {
        w.iter().chain(rest.iter()).map(|s| s.to_string()).collect()
    };
    let (show, status, hooks, routes, runs) = {
        let (a, b, c, d, e) = (
            cmd(&["wl", "show"]),
            cmd(&["status"]),
            cmd(&["hook", "list"]),
            cmd(&["route", "list"]),
            cmd(&["wl", "runs"]),
        );
        let (a, b, c, d, e) = (refs(&a), refs(&b), refs(&c), refs(&d), refs(&e));
        tokio::join!(
            ik(&a),
            json_or(&b, json!({ "containers": [] })),
            json_or(&c, json!([])),
            json_or(&d, json!({ "routes": [] })),
            json_or(&e, json!([]))
        )
    };
    let show = show?;
    let containers = arr(&status["containers"]);
    let services: Vec<Json> = arr(&show["services"])
        .iter()
        .map(|s| {
            let name = st(&s["name"]);
            let c = containers.iter().find(|c| c["service"] == name.as_str());
            let publish: Vec<String> = arr(&s["publish"])
                .iter()
                .map(|p| {
                    let bind = p["bind"].as_str().map(|b| format!("{b}:")).unwrap_or_default();
                    format!("{bind}{}→{}", p["host"].as_u64().map(|h| h.to_string()).unwrap_or_else(|| "auto".into()), p["container"])
                })
                .collect();
            let state = c.map(|c| st(&c["state"])).unwrap_or_else(|| "not deployed".into());
            let health = c.map(|c| st(&c["health"])).unwrap_or_default();
            json!({
                "name": name,
                "group": s["group"],
                "version": s["version"],
                "image": s["image"],
                "state": status_label(&if health.is_empty() { state.clone() } else { format!("{state} ({health})") }),
                "uptime": c.map(|c| st(&c["status"])).unwrap_or_default(),
                "publish": publish.join(", "),
                "secrets": arr(&s["secret_env"]).iter().map(st).collect::<Vec<_>>(),
            })
        })
        .collect();
    let secrets: Vec<Json> = services
        .iter()
        .flat_map(|s| {
            let svc = st(&s["name"]);
            arr(&s["secrets"]).into_iter().map(
                move |k| json!({ "service": svc, "key": k, "id": format!("{svc}/{}", st(&k)) }),
            )
        })
        .collect();
    let hooks: Vec<Json> = arr(&hooks)
        .iter()
        .map(|h| {
            let params = h["params"].as_object().map(|m| m.iter().map(|(k, v)| format!("{k}={}", v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            json!({ "name": h["name"], "phase": h["phase"], "kind": h["kind"], "what": h["script"].as_str().or(h["source"].as_str()).or(h["shell"].as_str()).unwrap_or(""), "params": params })
        })
        .collect();
    let routes: Vec<Json> = arr(&routes["routes"])
        .iter()
        .map(|r| {
            let host = st(&r["host"]);
            let path = r["path"].as_str().unwrap_or("");
            let tls = st(&r["tls"]);
            let scheme = if tls == "off" { "http" } else { "https" };
            json!({ "url": format!("{scheme}://{host}{path}"), "to": r["service"].as_str().or(r["to"].as_str()).unwrap_or("static"), "tls": tls })
        })
        .collect();
    let runs: Vec<Json> = arr(&runs)
        .iter()
        .take(15)
        .map(|r| {
            let changes = r["plan"]
                .as_str()
                .and_then(|p| serde_json::from_str::<Json>(p).ok())
                .map(|p| arr(&p["changes"]).len())
                .unwrap_or(0);
            json!({
                "id": r["id"],
                "action": status_label(&st(&r["action"])),
                "result": status_label(&st(&r["result"])),
                "actor": r["actor"],
                "changes": changes,
                "error": r["error"].as_str().unwrap_or(""),
                "when": ago(&st(&r["started_at"])),
            })
        })
        .collect();
    let running = services
        .iter()
        .filter(|s| st(&s["state"]).starts_with("Running"))
        .count();
    let mut ports: Vec<Json> = Vec::new();
    for s in arr(&show["services"]) {
        for p in arr(&s["publish"]) {
            let bind = p["bind"].as_str().unwrap_or("").to_string();
            let host = p["host"]
                .as_u64()
                .map(|h| h.to_string())
                .unwrap_or_else(|| "auto".into());
            let shown = if bind.is_empty() {
                format!("*:{host}")
            } else {
                format!("{bind}:{host}")
            };
            ports.push(json!({ "id": format!("{}-{shown}", st(&s["name"])), "service": s["name"], "address": shown, "container": p["container"], "scope": publish_scope(&bind) }));
        }
    }
    let activity: Vec<Json> = jobs
        .list()
        .iter()
        .filter(|j| {
            let on = |v: &Json| v["wl"] == name && v["org"] == org.as_str();
            j.target.as_ref().is_some_and(on)
                || j.meta
                    .get("workloads")
                    .and_then(Json::as_array)
                    .is_some_and(|a| a.iter().any(on))
        })
        .take(30)
        .map(job_row)
        .collect();
    let last = runs.first().cloned().unwrap_or(Json::Null);
    let summary = vec![
        json!({ "label": "Status", "value": status_label(&st(&show["status"])) }),
        json!({ "label": "Org", "value": org }),
        json!({ "label": "Environment", "value": show["env"] }),
        json!({ "label": "Target", "value": show["target"] }),
        json!({ "label": "Services", "value": format!("{running} of {} running", services.len()) }),
        json!({ "label": "Last run", "value": if last.is_null() { "never".to_string() } else { format!("{} · {} · {}", st(&last["action"]), st(&last["result"]), st(&last["when"])) } }),
        json!({ "label": "Created", "value": ago(&st(&show["created_at"])) }),
        json!({ "label": "Updated", "value": ago(&st(&show["updated_at"])) }),
    ];
    Ok(json!({
        "ports": ports,
        "activity": activity,
        "summary": summary,
        "org": org,
        "crumbs": [{ "label": "Environments", "href": "/workloads" }, { "label": org.clone(), "href": "/workloads" }, { "label": name }],
        "wl": {
            "name": show["name"],
            "env": show["env"],
            "target": show["target"],
            "status": status_label(&st(&show["status"])),
            "created": ago(&st(&show["created_at"])),
            "updated": ago(&st(&show["updated_at"])),
        },
        "services": services,
        "running": running,
        "serviceCount": services.len(),
        "secrets": secrets,
        "hooks": hooks,
        "routes": routes,
        "runs": runs,
    }))
}

pub async fn launch(wanted: Option<&str>) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted).unwrap_or_default();
    let (ta, pa) = (
        ["--org", org.as_str(), "target", "list"],
        ["--org", org.as_str(), "profile", "list"],
    );
    let (targets, profiles) = tokio::join!(json_or(&ta, json!([])), json_or(&pa, json!([])));
    let deploy = crate::launch::deploy_dir();
    // One that answered its last test, if any.
    let all = arr(&targets);
    let first_target = all
        .iter()
        .find(|t| t["status"] == "ready")
        .or(all.first())
        .map(|t| t["name"].clone())
        .unwrap_or(json!(""));
    let envs_by_org: serde_json::Map<String, Json> = orgs
        .iter()
        .map(|o| {
            (
                st(&o["name"]),
                json!(arr(&o["envs"]).iter().map(st).collect::<Vec<_>>()),
            )
        })
        .collect();
    let first_env = envs_by_org
        .get(&org)
        .and_then(|e| e.get(0))
        .cloned()
        .unwrap_or(json!("qa"));
    Ok(json!({
        "org": org,
        "orgOptions": org_options(&orgs),
        "hasOrgs": !orgs.is_empty(),
        "envsByOrg": envs_by_org,
        "firstEnv": first_env,
        "targetOptions": arr(&targets).iter().map(|t| json!({ "value": t["name"], "label": format!("{} · {}", st(&t["name"]), connection(t)) })).collect::<Vec<_>>(),
        "firstTarget": first_target,
        "profiles": arr(&profiles).iter().filter(|p| p["kind"] == "aws").map(|p| st(&p["name"])).collect::<Vec<_>>().join(", "),
        "registryFile": deploy.join("registry.yaml").to_string_lossy(),
        "scriptsDir": deploy.join("scripts").to_string_lossy(),
        "deployFound": deploy.join("registry.yaml").is_file(),
    }))
}
