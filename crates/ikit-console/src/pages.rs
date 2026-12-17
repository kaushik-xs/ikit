//! Each page's data, read from ikit with `-o json` and shaped for its screen. The
//! expression language has no `join` or date functions, so display strings are made here.

use crate::ikit::{json as ik, json_or};
use crate::jobs::{Job, Jobs};
use anyhow::{Result, anyhow};
use serde_json::{Value as Json, json};

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

pub fn arr(v: &Json) -> Vec<Json> {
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

pub(crate) async fn orgs_list() -> Result<Vec<Json>> {
    Ok(arr(&ik(&["org", "list"]).await?))
}

fn active(orgs: &[Json]) -> Option<String> {
    orgs.iter()
        .find(|o| o["active"] == true)
        .map(|o| st(&o["name"]))
        .or_else(|| orgs.first().map(|o| st(&o["name"])))
}

pub(crate) fn pick_org(orgs: &[Json], wanted: Option<&str>) -> Option<String> {
    match wanted {
        Some(w) if orgs.iter().any(|o| o["name"] == w) => Some(w.to_string()),
        _ => active(orgs),
    }
}

pub(crate) fn org_options(orgs: &[Json]) -> Json {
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

/// A link that fixes a failed job's `error`, when it is one ikit can explain.
fn fix_for(org: &str, wl: &str, error: &str) -> Json {
    let e = error.to_ascii_lowercase();
    // "`dwigital-shell` is not a service in this workload": add it.
    if let Some(svc) = error
        .split('`')
        .nth(1)
        .filter(|_| e.contains("is not a service in"))
    {
        return json!({ "label": format!("Add {svc}"), "href": format!("/services/new?org={org}&wl={wl}&services={svc}") });
    }
    if e.contains("digest-pinned") {
        return json!({ "label": "Pin the images", "href": format!("/registry?org={org}") });
    }
    if e.contains("unauthorized") || e.contains("denied") || e.contains("login") {
        return json!({ "label": "Add an image registry login", "href": format!("/manage/logins?org={org}") });
    }
    if e.contains("credentials") || e.contains("aws") || e.contains("bucket") {
        return json!({ "label": "Choose where buckets and queues go", "href": format!("/manage?org={org}") });
    }
    json!({ "label": "See what happened", "href": Json::Null })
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
                "color": o["color"].as_str().unwrap_or(""),
                "logo": o["logo"].as_str().unwrap_or(""),
                "state": state_label(o),
                "backupStorage": o["backup_storage"].as_str().unwrap_or(""),
                "backupSet": o["backup_storage"].is_string(),
            })
        })
        .collect();
    let unprotected: Vec<String> = orgs
        .iter()
        .filter(|o| !o["backup_storage"].is_string())
        .map(|o| st(&o["name"]))
        .collect();
    Ok(json!({
        "orgs": rows,
        "org": active(&orgs).unwrap_or_default(),
        "unprotected": unprotected.join(", "),
        "unprotectedCount": unprotected.len(),
    }))
}

/// A recorded command line without the flags that only say how it ran (`--home <dir>`,
/// `--no-input`), cut to fit a table cell.
fn short_command(c: &str) -> String {
    let mut out = Vec::new();
    let mut words = c.split_whitespace();
    while let Some(w) = words.next() {
        match w {
            "--home" => {
                words.next();
            }
            "--no-input" => {}
            w if w.starts_with("--home=") => {}
            w => out.push(w),
        }
    }
    let s = out.join(" ");
    if s.chars().count() > 40 {
        format!("{}…", s.chars().take(39).collect::<String>())
    } else {
        s
    }
}

/// `user@host` without the host's domain.
fn short_who(w: &str) -> String {
    match w.split_once('@') {
        Some((u, h)) => format!("{u}@{}", h.split('.').next().unwrap_or(h)),
        None => w.to_string(),
    }
}

/// A storage's location as `ikit storage list` describes it, from its JSON.
fn describe_storage(s: &Json) -> String {
    let scheme = match st(&s["provider"]).as_str() {
        "local" => return format!("folder {}", st(&s["options"]["root"])),
        "azure" => "az",
        "gcs" => "gs",
        _ => "s3",
    };
    let prefix = st(&s["prefix"]);
    if prefix.is_empty() {
        format!("{scheme}://{}", st(&s["bucket"]))
    } else {
        format!("{scheme}://{}/{prefix}", st(&s["bucket"]))
    }
}

/// A shared org's sync state for its Edit page (`ikit org status` and `history`), or
/// `{ on: false }` for a local-only one. Reading it reaches the remote.
async fn shared(name: &str, o: &Json) -> Json {
    let Some(remote) = o["remote"].as_str() else {
        return json!({ "on": false });
    };
    let (sa, ha) = (
        ["--org", name, "org", "status"],
        ["--org", name, "org", "history", "--limit", "10"],
    );
    let (status, history) = tokio::join!(json_or(&sa, Json::Null), json_or(&ha, json!([])));
    let local = status["local_generation"].as_u64();
    let head = &status["head"];
    let head_gen = head["generation"].as_u64();
    let changes = status["local_changes"] == true;
    let behind = match (local, head_gen) {
        (Some(l), Some(h)) => h > l,
        (None, Some(_)) => true,
        _ => false,
    };
    let (tone, summary) = if status.is_null() {
        ("warning", "Couldn't reach the remote state.".to_string())
    } else if head.is_null() {
        (
            "destructive",
            "The remote has no HEAD.json: it may have been deleted.".to_string(),
        )
    } else if changes && behind {
        (
            "warning",
            format!(
                "This machine has changes that were never pushed, and the remote moved on to generation {}. Pull, dropping them, then redo them.",
                head_gen.unwrap_or(0)
            ),
        )
    } else if changes {
        (
            "warning",
            "This machine has changes that were never pushed: push them.".to_string(),
        )
    } else if behind {
        (
            "info",
            format!(
                "The remote is at generation {}: pull to catch up (any change does too).",
                head_gen.unwrap_or(0)
            ),
        )
    } else {
        (
            "success",
            format!("Up to date at generation {}.", head_gen.unwrap_or(0)),
        )
    };
    let lock = &status["lock"];
    let history: Vec<Json> = arr(&history)
        .iter()
        .map(|h| {
            json!({
                "generation": h["generation"],
                "label": format!("{}{}", h["generation"], if h["current"] == true { " (current)" } else { "" }),
                "current": h["current"] == true,
                "when": ago(&st(&h["written_at"])),
                "by": h["written_by"].as_str().map(short_who).unwrap_or_else(|| "—".into()),
                "command": h["command"].as_str().map(short_command).unwrap_or_else(|| "(no record)".into()),
            })
        })
        .collect();
    json!({
        "on": true,
        "remote": remote,
        "storage": o["state_storage"].as_str().unwrap_or(""),
        "reachable": !status.is_null(),
        "tone": tone,
        "summary": summary,
        "local": local.map(|g| format!("Generation {g}, synced {}", ago(&st(&status["synced_at"])))).unwrap_or_else(|| "Never synced".into()),
        "head": head_gen.map(|g| format!("Generation {g} · {} by {}", ago(&st(&head["written_at"])), st(&head["written_by"]))).unwrap_or_else(|| "—".into()),
        "changes": changes,
        "behind": behind,
        "locked": !lock.is_null(),
        "lock": if lock.is_null() { "Free".to_string() } else { format!("{} since {} ({})", st(&lock["holder"]), ago(&st(&lock["acquired_at"])), st(&lock["command"])) },
        "history": history,
        "cloneWith": format!("ikit org clone {remote}"),
    })
}

/// Where an org's state lives, for a person: "Shared · s3://… (storage nas)" or "Only on
/// this machine".
fn state_label(o: &Json) -> String {
    match (o["remote"].as_str(), o["state_storage"].as_str()) {
        (Some(r), Some(s)) => format!("Shared · {r} (storage {s})"),
        (Some(r), None) => format!("Shared · {r}"),
        (None, _) => "Only on this machine".into(),
    }
}

/// Colors offered for an org, besides any other picked by hand.
pub fn palette() -> Json {
    json!([
        "#0d8af0", "#6366f1", "#8b5cf6", "#ec4899", "#ef4444", "#f97316", "#f59e0b", "#22c55e",
        "#14b8a6", "#06b6d4",
    ])
}

/// Edit an org: its display name, color and logo.
pub async fn org_edit(name: &str) -> Result<Json> {
    let o = ik(&["org", "show", name]).await?;
    let backup = o["backup_storage"].as_str().unwrap_or("").to_string();
    let storages = arr(&json_or(&["--org", name, "storage", "list"], json!([])).await);
    // Where the state can go: any storage but the backup one (a copy there would go with it).
    let share_options: Vec<Json> = storages
        .iter()
        .filter(|s| s["name"] != o["backup_storage"])
        .map(|s| json!({ "value": s["name"], "label": format!("{} · {}", st(&s["name"]), describe_storage(s)) }))
        .collect();
    let mut storage_options =
        vec![json!({ "value": "", "label": "None (no disaster-recovery copy)" })];
    storage_options.extend(storages.iter().map(|s| {
        let n = st(&s["name"]);
        let label = if s["name"] == o["state_storage"] {
            format!("{n} (also holds the shared state)")
        } else {
            n.clone()
        };
        json!({ "value": n, "label": label })
    }));
    // Reading the newest copy reaches the storage: only when there is one.
    let status = if backup.is_empty() {
        json!({})
    } else {
        json_or(&["--org", name, "org", "backup", "status"], json!({})).await
    };
    let newest = if backup.is_empty() {
        String::new()
    } else {
        match status["head"].as_object() {
            Some(h) => format!(
                "Copy {} · {} by {}",
                h.get("generation").and_then(Json::as_u64).unwrap_or(0),
                ago(h.get("written_at").and_then(Json::as_str).unwrap_or("")),
                h.get("written_by").and_then(Json::as_str).unwrap_or("?"),
            ),
            None if status["storage"].is_string() => "None yet".into(),
            None => "Couldn't reach the backup storage".into(),
        }
    };
    let location = st(&status["location"]);
    Ok(json!({
        "orgName": o["name"],
        "displayName": o["display_name"].as_str().unwrap_or(""),
        "color": o["color"].as_str().unwrap_or(""),
        "logo": o["logo"].as_str().unwrap_or(""),
        "state": state_label(&o),
        "backupStorage": backup,
        "storageOptions": storage_options,
        "newestCopy": newest,
        "recoverWith": if location.is_empty() { String::new() } else { format!("ikit org recover {location}") },
        "shared": shared(name, &o).await,
        "shareOptions": share_options,
        "aws": crate::environment::aws_choices(
            &json_or(&["--org", name, "profile", "list"], json!([])).await,
        ),
        "palette": palette(),
        "crumbs": [ { "label": "Orgs", "href": "/orgs" }, { "label": format!("Edit {}", st(&o["name"])) } ],
    }))
}

/// Where an org keeps its secrets (`ikit org secrets list`): the age-encrypted files in its
/// folder, or still this machine's keychain (an org from an older ikit, not yet moved), and
/// who can read each file.
pub async fn org_secrets(name: &str) -> Result<Json> {
    let info = ik(&["--org", name, "org", "secrets", "list"]).await?;
    let me = st(&info["me"]);
    let mut readers = Vec::new();
    let mut files = Vec::new();
    for scope in arr(&info["scopes"]) {
        let sc = st(&scope["scope"]);
        let recipients = arr(&scope["recipients"]);
        let recovery = recipients
            .iter()
            .any(|r| st(&r["label"]).starts_with("recovery"));
        files.push(json!({
            "scope": sc,
            "file": format!("secrets/{sc}.age"),
            "secrets": match scope["secrets"].as_u64() {
                Some(n) => format!("{n} secret{}", if n == 1 { "" } else { "s" }),
                None => "This machine can't read it".into(),
            },
            "readers": recipients.len(),
            "recovery": recovery,
        }));
        for r in recipients {
            let key = st(&r["key"]);
            let short = if key.chars().count() > 28 {
                format!("{}…", key.chars().take(28).collect::<String>())
            } else {
                key.clone()
            };
            readers.push(json!({
                "id": format!("{sc}/{key}"),
                "scope": sc,
                "file": format!("{sc}.age"),
                "who": r["label"].as_str().unwrap_or("(no label)"),
                "key": key,
                "short": short,
                "you": !me.is_empty() && key == me,
            }));
        }
    }
    let scope_options: Vec<Json> = files
        .iter()
        .map(|f| {
            let sc = st(&f["scope"]);
            let label = if sc == "org" {
                "The org file (org.age)".to_string()
            } else {
                format!("{sc} only ({sc}.age)")
            };
            json!({ "value": if sc == "org" { String::new() } else { sc }, "label": label })
        })
        .collect();
    Ok(json!({
        "orgName": name,
        "store": st(&info["store"]),
        "me": me,
        "files": files,
        "readers": readers,
        "scopeOptions": scope_options,
        "crumbs": [ { "label": "Orgs", "href": "/orgs" }, { "label": format!("Secrets of {name}") } ],
    }))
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
    let (list, usage) = (
        ["--org", org.as_str(), "registry", "list"],
        ["--org", org.as_str(), "registry", "usage"],
    );
    let (list, usage) = tokio::join!(ik(&list), ik(&usage));
    let (list, used_by) = (list?, used_by(&usage?));
    let services: Vec<Json> = arr(&list)
        .iter()
        .map(|s| {
            let versions = arr(&s["versions"]);
            // Newest added (highest id): ikit lists versions in no particular order.
            let latest = versions
                .iter()
                .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
                .cloned()
                .unwrap_or(Json::Null);
            let users = used_by.get(&st(&s["name"])).cloned().unwrap_or_default();
            json!({
                "name": s["name"],
                "usedBy": users.join(", "),
                "use": if users.is_empty() { "Unused" } else { "In use" },
                "displayName": s["display_name"].as_str().unwrap_or(""),
                "category": status_label(&st(&s["category"])),
                "description": s["description"].as_str().unwrap_or(""),
                "version": latest["version"],
                "image": latest["image"],
                "pinned": pin_label(&latest),
                "versions": versions.len(),
                "tags": arr(&s["tags"]).iter().map(st).collect::<Vec<_>>().join(", "),
                "icon": s["icon"].as_str().unwrap_or(""),
                "glyph": glyph(&st(&s["category"])),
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

/// Registry service → the workloads using it, from `ikit registry usage` (every service).
fn used_by(usage: &Json) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut by: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for u in arr(usage) {
        let users = by.entry(st(&u["registry"])).or_default();
        let w = st(&u["workload"]);
        if !users.contains(&w) {
            users.push(w);
        }
    }
    by
}

/// The most services one bulk delete takes.
pub const MAX_BULK_DELETE: usize = 200;

/// The confirm page for deleting several registry services at once. Only services no
/// workload uses can go; the rest are listed with what uses them and left alone.
pub async fn delete_services(org: &str, names: &[String]) -> Result<Json> {
    let (list, usage) = (
        ["--org", org, "registry", "list"],
        ["--org", org, "registry", "usage"],
    );
    let (list, usage) = tokio::join!(ik(&list), ik(&usage));
    let (list, used_by) = (list?, used_by(&usage?));
    let known: Vec<String> = arr(&list).iter().map(|s| st(&s["name"])).collect();
    let (mut deletable, mut blocked, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for n in names {
        if !known.contains(n) {
            missing.push(n.clone());
        } else if let Some(users) = used_by.get(n) {
            blocked.push(json!({
                "name": n,
                "text": format!("{n} is used by {}", users.join(", ")),
                "href": format!("/workloads/{}?org={org}", users[0]),
            }));
        } else {
            deletable.push(n.clone());
        }
    }
    let n = deletable.len();
    let plural = if n == 1 { "service" } else { "services" };
    let mut notes = Vec::new();
    if !missing.is_empty() {
        notes.push(format!("Already gone: {}.", missing.join(", ")));
    }
    Ok(json!({
        "org": org,
        "heading": format!("Delete {n} {plural}"),
        "what": format!("Removes {} and all their versions from {org}'s registry. Images in image registries aren't touched.", deletable.join(", ")),
        "deletable": deletable,
        "blocked": blocked,
        "notes": notes,
        "confirmWord": format!("delete {n}"),
        "back": format!("/registry?org={org}"),
    }))
}

/// The Add a service page's ghcr.io packages, loaded after the page (/api/registry/ghcr):
/// the packages the org's ghcr.io login can see (`ikit registry ghcr`), grouped by owner.
pub async fn ghcr_rows(org: &str) -> Json {
    let report = match ik(&["--org", org, "registry", "ghcr"]).await {
        Ok(r) => r,
        Err(e) => {
            return json!({ "groups": [], "problems": [format!("{e}")], "username": "", "owners": "", "added": [] });
        }
    };
    // The same packages as the Add a service page's cards (catalog rows' shape), each with
    // its owner's GitHub avatar for a logo.
    let picks: Vec<Json> = arr(&report["packages"])
        .iter()
        .map(|p| {
            let (owner, name) = (st(&p["owner"]), st(&p["name"]));
            let service = p["service"].as_str().unwrap_or("");
            let short = name.rsplit('/').next().unwrap_or(&name).to_lowercase();
            let description = match p["repository"].as_str().filter(|r| !r.is_empty()) {
                Some(repo) => format!("From {repo}"),
                None => format!("{owner}'s package"),
            };
            json!({
                "image": p["image"],
                "name": if service.is_empty() { short } else { service.to_string() },
                "title": name,
                "description": description,
                "category": "app",
                "logo": format!("https://github.com/{owner}.png?size=96"),
                "glyph": glyph("app"),
                "badge": status_label(&st(&p["visibility"])),
                "existing": !service.is_empty(),
            })
        })
        .collect();
    // Grouped by owner (packages come sorted by owner), each under its avatar.
    let mut groups: Vec<Json> = Vec::new();
    for (p, pick) in arr(&report["packages"]).iter().zip(&picks) {
        let owner = st(&p["owner"]);
        match groups.last_mut() {
            Some(g) if g["owner"] == owner.as_str() => {
                g["picks"].as_array_mut().expect("picks").push(pick.clone())
            }
            _ => groups.push(json!({ "owner": owner, "logo": pick["logo"], "picks": [pick] })),
        }
    }
    for g in &mut groups {
        let n = arr(&g["picks"]).len();
        g["count"] = json!(format!("{n} package{}", if n == 1 { "" } else { "s" }));
    }
    let username = report["username"].as_str().unwrap_or("");
    let problems = arr(&report["problems"]);
    json!({
        "username": username,
        "owners": arr(&report["owners"]).iter().map(st).collect::<Vec<_>>().join(", "),
        "added": arr(&report["added_owners"]).iter().map(st).collect::<Vec<_>>(),
        "groups": groups,
        "problems": problems,
    })
}

/// Workloads of every org, or only an org's (`org`), or only an env's (`env`, from an
/// Environments row).
pub async fn workloads(org: Option<&str>, env: Option<&str>) -> Result<Json> {
    let mut wls = all_workloads().await;
    let orgs = orgs_list().await?;
    wls.retain(|w| org.is_none_or(|o| w["org"] == o) && env.is_none_or(|e| w["env"] == e));
    let filter = match (org, env) {
        (Some(o), Some(e)) => format!("{o} · {e}"),
        (Some(o), None) => o.to_string(),
        (None, Some(e)) => e.to_string(),
        (None, None) => String::new(),
    };
    Ok(json!({
        "workloads": wls,
        "org": org.map(String::from).or_else(|| active(&orgs)).unwrap_or_default(),
        "envFilter": filter,
    }))
}

/// Environments: each org's envs with how many workloads each has, how many of them are
/// deployed or failed, and which secrets file their secrets are in.
pub async fn environments() -> Result<Json> {
    let orgs = orgs_list().await?;
    let wls = all_workloads().await;
    let mut rows = Vec::new();
    for o in &orgs {
        let org = st(&o["name"]);
        let a = ["--org", org.as_str(), "org", "secrets", "list"];
        let scopes: Vec<String> = arr(&json_or(&a, Json::Null).await["scopes"])
            .iter()
            .map(|s| st(&s["scope"]))
            .collect();
        let profiles = json_or(&["--org", org.as_str(), "env", "hardening"], json!([])).await;
        for env in arr(&o["envs"]).iter().map(st) {
            let profile = arr(&profiles)
                .into_iter()
                .find(|p| p["env"] == env.as_str())
                .map(|p| st(&p["profile"]))
                .unwrap_or_else(|| "off".into());
            let mine: Vec<&Json> = wls
                .iter()
                .filter(|w| w["org"] == org.as_str() && w["env"] == env.as_str())
                .collect();
            let count = |status: &str| mine.iter().filter(|w| w["status"] == status).count();
            rows.push(json!({
                "key": format!("{org}/{env}"),
                "org": org,
                "env": env,
                "workloads": mine.len(),
                "applied": count("Applied"),
                "failed": count("Failed"),
                "secrets": if scopes.contains(&env) { "Own file" } else { "Org file" },
                "href": format!("/workloads?org={org}&env={env}"),
                "security": format!("{}{}", profile[..1].to_uppercase(), &profile[1..]),
                "securityTone": match profile.as_str() { "restricted" => "success", "off" => "outline", _ => "info" },
                "securityHref": format!("/environments/security?org={org}&env={env}"),
            }));
        }
    }
    Ok(json!({
        "environments": rows,
        "org": active(&orgs).unwrap_or_default(),
        "orgOptions": org_options(&orgs),
    }))
}

/// New environment: a name for one of the org's environments, nothing more.
pub async fn environment_new(wanted: Option<&str>) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted).ok_or_else(|| anyhow!("no org yet: create one first"))?;
    let envs: Vec<String> = orgs
        .iter()
        .find(|o| o["name"] == org.as_str())
        .map(|o| arr(&o["envs"]).iter().map(st).collect())
        .unwrap_or_default();
    Ok(json!({
        "org": org,
        "orgOptions": org_options(&orgs),
        "envs": envs.join(", "),
    }))
}

/// The org switcher's rows: each org with its look and what's in it, the active one first.
fn org_menu(orgs: &[Json]) -> Vec<Json> {
    let mut rows: Vec<Json> = orgs
        .iter()
        .map(|o| {
            let name = st(&o["name"]);
            let display = o["display_name"].as_str().filter(|d| !d.is_empty());
            let n = o["workloads"].as_u64().unwrap_or(0);
            let envs = arr(&o["envs"]).iter().map(st).collect::<Vec<_>>();
            json!({
                "name": name,
                "label": display.unwrap_or(&name),
                "sub": format!(
                    "{}{} workload{} · {}",
                    if display.is_some() { format!("{name} · ") } else { String::new() },
                    n,
                    if n == 1 { "" } else { "s" },
                    envs.join(", ")
                ),
                "initial": name.chars().next().map(|c| c.to_ascii_uppercase().to_string()).unwrap_or_default(),
                "color": o["color"].as_str().unwrap_or(""),
                "logo": o["logo"].as_str().unwrap_or(""),
                "active": o["active"] == true,
            })
        })
        .collect();
    rows.sort_by_key(|r| r["active"] != true);
    rows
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
        "orgMenu": org_menu(&orgs),
        "runningJobs": running,
        "currentOrg": org,
        "manageNav": crate::manage::nav(),
    })
}

pub async fn org_new() -> Result<Json> {
    let orgs = orgs_list().await.unwrap_or_default();
    Ok(json!({
        "org": active(&orgs).unwrap_or_default(),
        "orgCount": orgs.len(),
        "palette": palette(),
        "aws": crate::environment::aws_choices(&Json::Null),
    }))
}

/// A plan field's kind as a badge: (label, variant).
fn kind_badge(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "security" => ("Security", "info"),
        "resources" => ("Resources", "secondary"),
        "network" => ("Network", "outline"),
        "env" => ("Env", "secondary"),
        "image" => ("Image", "info"),
        "storage" => ("Storage", "outline"),
        "metadata" => ("Metadata", "outline"),
        _ => ("Runtime", "secondary"),
    }
}

/// The Plan page (`/workloads/<wl>/plan`): every field `apply` changes per service, drift
/// field by field, or that another run holds the lock.
pub async fn plan(name: &str, org: &str) -> Result<Json> {
    let w = ["--org", org, "--wl", name];
    let (a, b) = (
        [&w[..], &["plan"]].concat(),
        [&w[..], &["status", "--drift"]].concat(),
    );
    let (planned, drift) = tokio::join!(crate::ikit::json_exit(&a), crate::ikit::json_exit(&b));
    let (p, code) = planned?;
    let mut fields_changing = 0;
    let mut recreated = 0;
    let services: Vec<Json> = arr(&p["plan"]["changes"])
        .iter()
        .map(|c| {
            let action = st(&c["action"]);
            let fields: Vec<Json> = arr(&c["fields"])
                .iter()
                .map(|f| {
                    let (label, tone) = kind_badge(&st(&f["kind"]));
                    json!({ "id": st(&f["field"]), "field": f["field"], "from": f["from"], "to": f["to"], "kind": label, "tone": tone })
                })
                .collect();
            fields_changing += fields.len().max(usize::from(action != "update"));
            recreated += usize::from(action != "remove");
            let (badge, tone) = match action.as_str() {
                "add" => ("Will create", "success"),
                "remove" => ("Will remove", "destructive"),
                _ => ("Will recreate", "warning"),
            };
            json!({
                "name": c["service"], "action": action, "badge": badge, "tone": tone,
                "image": c["image"], "fields": fields, "count": arr(&c["fields"]).len(),
                "before": c["before"], "after": c["after"],
            })
        })
        .collect();
    let drift: Vec<Json> = drift
        .ok()
        .and_then(|(d, _)| d.as_array().and_then(|a| a.first().cloned()))
        .map(|d| {
            arr(&d["items"])
                .iter()
                .map(|i| {
                    let modified = i["kind"] == "modified";
                    let fields: Vec<Json> = arr(&i["fields"])
                        .iter()
                        .map(|f| json!({
                            "id": st(&f["field"]), "field": f["field"], "ikit": f["from"], "running": f["to"],
                            "why": "Changed on the target by hand, or the files were written without recreating it",
                            "next": "Recreated with ikit's value",
                        }))
                        .collect();
                    json!({ "service": i["service"], "kind": i["kind"], "detail": i["detail"], "fields": fields, "modified": modified })
                })
                .collect()
        })
        .unwrap_or_default();
    let locked = code == 3;
    Ok(json!({
        "org": org,
        "wl": { "name": name, "target": p["target"] },
        "crumbs": [{ "label": "Workloads", "href": "/workloads" }, { "label": org, "href": format!("/workloads?org={org}") }, { "label": name, "href": format!("/workloads/{name}?org={org}") }, { "label": "Plan" }],
        "locked": locked,
        "lockedBy": p["locked_by"],
        "services": services,
        "fieldsChanging": fields_changing,
        "recreated": recreated,
        "warnings": p["warnings"].as_array().cloned().unwrap_or_default(),
        "blockers": p["blockers"].as_array().cloned().unwrap_or_default(),
        "drift": drift,
        "upToDate": !locked && services.is_empty(),
    }))
}

/// The publish dialog's "Reachable from" choices, this machine first.
pub fn reach_options(has_private: bool, refuse_all: bool) -> Json {
    json!([
        { "value": "loopback", "label": "This machine only · 127.0.0.1 (recommended)" },
        { "value": "private", "label": if has_private { "A private address · LAN, ZeroTier or Tailscale" } else { "A private address · none found on the target" }, "disabled": !has_private },
        { "value": "all", "label": if refuse_all { "All interfaces · refused in this environment" } else { "All interfaces · 0.0.0.0 and ::" }, "disabled": refuse_all },
    ])
}

/// An org's `config.yaml` as JSON (`Null` when it can't be read).
pub async fn org_config(org: &str) -> Json {
    let show = json_or(&["--org", org, "org", "show"], Json::Null).await;
    std::fs::read_to_string(std::path::Path::new(&st(&show["dir"])).join("config.yaml"))
        .ok()
        .and_then(|s| serde_yaml_ng::from_str(&s).ok())
        .unwrap_or(Json::Null)
}

/// Where a published port is reachable from: (exposure, label, badge variant).
pub fn exposure_badge(bind: &str) -> (&'static str, &'static str, &'static str) {
    use ikit_core::Exposure;
    let bind = Some(bind).filter(|b| !b.is_empty());
    match Exposure::of(bind) {
        Exposure::All => ("all", "All interfaces · exposed", "destructive"),
        Exposure::Loopback => ("loopback", "This machine only", "success"),
        Exposure::Private if bind == Some("172.17.0.1") => {
            ("private", "Docker bridge (same host)", "warning")
        }
        Exposure::Private => ("private", "Private network", "warning"),
        Exposure::Public => ("public", "Public address", "warning"),
    }
}

/// Why a remove can't back the workload up first; empty when it can. Backups dump the
/// running databases, so only an applied workload with a database and a storage to write to
/// can.
pub fn backup_why(databases: usize, deployed: bool, no_storage: bool) -> &'static str {
    if databases == 0 {
        "Nothing to back up: it runs no databases."
    } else if !deployed {
        "Nothing to back up: it isn't deployed, so its databases aren't running."
    } else if no_storage {
        "No backup storage in this org yet: add one to back up first."
    } else {
        ""
    }
}

/// The org's backup storages, as choices for "back up first": no backup, then each one.
pub async fn storage_names(org: &str) -> Json {
    let list = if org.is_empty() {
        json!([])
    } else {
        json_or(&["--org", org, "storage", "list"], json!([])).await
    };
    let names: Vec<String> = arr(&list)
        .iter()
        .map(|s| st(&s["name"]))
        .filter(|n| !n.is_empty())
        .collect();
    let mut opts = vec![json!({ "value": "", "label": "Don't back up" })];
    opts.extend(
        names
            .iter()
            .map(|n| json!({ "value": n, "label": format!("Back up to {n}") })),
    );
    json!({ "names": names, "options": opts })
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
    let storages = storage_names(&org).await;
    let registry = json_or(&["--org", org.as_str(), "registry", "list"], json!([])).await;
    let databases = arr(&show["services"])
        .iter()
        .filter(|s| crate::environment::is_database(s["registry_service"].as_str().unwrap_or("")))
        .count();
    let deployed = show["status"] == "applied";
    let no_storage = storages["names"].as_array().is_none_or(Vec::is_empty);
    let backup_why = backup_why(databases, deployed, no_storage);
    let containers = arr(&status["containers"]);
    let name_wl = st(&show["name"]);
    let services: Vec<Json> = arr(&show["services"])
        .iter()
        .map(|s| {
            let name = st(&s["name"]);
            // A service with replicas has a container each: its state is the worst one's,
            // and `replicas` says how many are up of how many it runs.
            let label = |c: &Json| {
                let (state, health) = (st(&c["state"]), st(&c["health"]));
                status_label(&if health.is_empty() {
                    state
                } else {
                    format!("{state} ({health})")
                })
            };
            let rank = |l: &str| match l {
                "Running (healthy)" => 0,
                "Running" => 1,
                "Running (unhealthy)" => 4,
                "Exited" => 5,
                "Restarting" => 6,
                l if l.starts_with("Running") => 2,
                _ => 3,
            };
            let mine: Vec<&Json> = containers
                .iter()
                .filter(|c| c["service"] == name.as_str())
                .collect();
            let c = mine.iter().copied().max_by_key(|c| rank(&label(c)));
            let up = mine.iter().filter(|c| c["state"] == "running").count();
            let wanted = s["replicas"]
                .as_u64()
                .map_or(mine.len(), |n| n as usize)
                .max(mine.len());
            let replicas = if mine.is_empty() {
                String::new()
            } else {
                format!("{up} of {wanted} up")
            };
            let publish: Vec<String> = arr(&s["publish"])
                .iter()
                .map(|p| {
                    let bind = p["bind"]
                        .as_str()
                        .map(|b| format!("{b}:"))
                        .unwrap_or_default();
                    format!(
                        "{bind}{}→{}",
                        p["host"]
                            .as_u64()
                            .map(|h| h.to_string())
                            .unwrap_or_else(|| "auto".into()),
                        p["container"]
                    )
                })
                .collect();
            // Its registry version's volumes, by the name docker gives them
            // (`<workload>_<service>_<volume>`, as compose.yaml renders them).
            let volumes: Vec<String> = arr(&registry)
                .iter()
                .find(|e| e["name"] == s["registry_service"])
                .and_then(|e| {
                    arr(&e["versions"])
                        .into_iter()
                        .find(|v| v["version"] == s["version"])
                })
                .map(|v| {
                    arr(&v["spec"]["volumes"])
                        .iter()
                        .map(|x| {
                            format!("{name_wl}_{name}_{} → {}", st(&x["name"]), st(&x["path"]))
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "name": name,
                "group": s["group"],
                "version": s["version"],
                "image": s["image"],
                "volumes": volumes.join(", "),
                "noVolume": volumes.is_empty() && s["group"] == "data",
                "state": c.map(label).unwrap_or_else(|| "Not deployed".into()),
                "replicas": replicas,
                "allUp": !mine.is_empty() && up == wanted,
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
            // A SQL hook keeping its files shows them, in run order.
            let files: Vec<String> = arr(&h["files"]).iter().map(|f| st(&f["name"])).collect();
            let what = if files.is_empty() {
                h["script"].as_str().or(h["source"].as_str()).or(h["shell"].as_str()).unwrap_or("").to_string()
            } else {
                format!("in {}: {}", st(&h["service"]), files.join(", "))
            };
            json!({ "name": h["name"], "phase": h["phase"], "kind": h["kind"], "what": what, "params": params, "auto": h["auto"].is_string(), "script": h["script"].as_str().unwrap_or(""), "kept": !files.is_empty() })
        })
        .collect();
    let routes: Vec<Json> = arr(&routes["routes"])
        .iter()
        .map(|r| {
            let host = st(&r["host"]);
            let path = r["path"].as_str().unwrap_or("");
            let tls = st(&r["tls"]);
            let scheme = if tls == "off" { "http" } else { "https" };
            json!({ "url": format!("{scheme}://{host}{path}"), "spec": format!("{host}{path}"), "to": r["service"].as_str().or(r["to"].as_str()).unwrap_or("static"), "tls": tls })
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
    let running = services.iter().filter(|s| s["allUp"] == true).count();
    // Each service's hardening, for the Security tab and the Services table's column.
    let security = crate::security::workload(&org, name).await;
    let services: Vec<Json> = services
        .into_iter()
        .map(|mut s| {
            let sec = arr(&security["services"])
                .into_iter()
                .find(|x| x["name"] == s["name"])
                .unwrap_or(Json::Null);
            s["sec"] = sec;
            s
        })
        .collect();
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
            let (exposure, scope, tone) = exposure_badge(&bind);
            let shown = if exposure == "all" {
                format!("0.0.0.0:{host} + [::]:{host}")
            } else {
                shown
            };
            ports.push(json!({
                "id": format!("{}-{shown}", st(&s["name"])), "service": s["name"], "address": shown,
                "container": p["container"], "scope": scope, "tone": tone, "exposure": exposure,
                "key": format!("{}:{host}:{}", st(&s["name"]), p["container"]),
            }));
        }
    }
    let mine: Vec<Job> = jobs
        .list()
        .into_iter()
        .filter(|j| {
            let on = |v: &Json| v["wl"] == name && v["org"] == org.as_str();
            j.target.as_ref().is_some_and(on)
                || j.meta
                    .get("workloads")
                    .and_then(Json::as_array)
                    .is_some_and(|a| a.iter().any(on))
        })
        .take(30)
        .collect();
    let activity: Vec<Json> = mine.iter().map(job_row).collect();
    // The newest job failed: why, and what fixes it when ikit can tell.
    let blocked = mine
        .first()
        .filter(|j| j.status.label() == "Failed")
        .map(|j| {
            let error = j.error.clone().unwrap_or_default();
            json!({ "title": j.title, "error": error, "href": format!("/jobs/{}", j.id), "fix": fix_for(&org, name, &error) })
        })
        .unwrap_or(Json::Null);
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
    let exposed: Vec<Json> = ports
        .iter()
        .filter(|p| p["exposure"] == "all")
        .map(|p| p["key"].clone())
        .collect();
    // The target's private addresses, for "Reachable from: a private address".
    // shortcut: probes the target on every page load; cache per target if it gets slow.
    let target_ports = json_or(
        &[
            "--org",
            org.as_str(),
            "target",
            "ports",
            &st(&show["target"]),
        ],
        json!({}),
    )
    .await;
    let private_addrs: Vec<Json> = arr(&target_ports["private_addresses"])
        .iter()
        .filter(|a| a.as_str().is_some_and(|a| !a.contains(':')))
        .map(|a| json!({ "value": a, "label": a }))
        .collect();
    let refuse_all = org_config(&org).await["ports"]["refuse_all_interfaces"]
        .as_array()
        .map_or(show["env"] == "prod", |envs| envs.contains(&show["env"]));
    // The org's stack saved from this workload, if any: the header offers to update it.
    let sql_services: Vec<String> = arr(&show["services"])
        .iter()
        .filter(|s| crate::environment::is_database(s["registry_service"].as_str().unwrap_or("")))
        .map(|s| st(&s["name"]))
        .collect();
    let saved_as = arr(&json_or(&["--org", &org, "stack", "list"], json!([])).await)
        .iter()
        .find(|s| s["saved_from"] == name)
        .map(|s| st(&s["name"]))
        .unwrap_or_default();
    Ok(json!({
        "savedAs": saved_as,
        "ports": ports,
        "exposed": exposed,
        "security": security,
        "privateAddrs": private_addrs,
        "refuseAll": refuse_all,
        "reachOptions": reach_options(!private_addrs.is_empty(), refuse_all),
        "publishOptions": arr(&show["services"]).iter().map(|s| json!({ "value": s["name"], "label": s["name"] })).collect::<Vec<_>>(),
        "activity": activity,
        "blocked": blocked,
        "summary": summary,
        "org": org,
        "crumbs": [{ "label": "Workloads", "href": "/workloads" }, { "label": org.clone(), "href": format!("/workloads?org={org}") }, { "label": name, "href": format!("/workloads/{name}?org={org}") }, { "label": "Dashboard" }],
        "wl": {
            "name": show["name"],
            "env": show["env"],
            "target": show["target"],
            "status": status_label(&st(&show["status"])),
            "created": ago(&st(&show["created_at"])),
            "updated": ago(&st(&show["updated_at"])),
        },
        "storages": storages,
        "databases": databases,
        "backupWhy": backup_why,
        "needStorage": databases > 0 && deployed && no_storage,
        "services": services,
        "running": running,
        "serviceCount": services.len(),
        "secrets": secrets,
        "hooks": hooks,
        // Where SQL hooks can run: the workload's databases (the first is the form's default).
        "sqlServices": sql_services.iter().map(|n| json!({ "value": n, "label": n })).collect::<Vec<_>>(),
        "sqlDefault": sql_services.first().cloned().unwrap_or_default(),
        "routes": routes,
        // Services a domain can be routed to: not the data ones.
        "exposeOptions": arr(&show["services"]).iter().filter(|s| s["group"] != "data").map(|s| json!({ "value": s["name"], "label": s["name"] })).collect::<Vec<_>>(),
        "runs": runs,
        "open": open_view(&json_or(&[&w[..], &["open", "--status"]].concat(), json!([])).await, name),
        "firstLogin": first_login(&org, name).await,
    }))
}

/// What a workload's registry says to ask a person (`ask:` on an env var, e.g. the first
/// login's admin email and password): [{ service, key, label, secret, value (plain ones:
/// what it is now) }], with `seed` (a hook re-runs it after saving).
async fn first_login(org: &str, wl: &str) -> Json {
    let (a, r, h) = (
        ["--org", org, "--wl", wl, "svc", "list"],
        ["--org", org, "registry", "list"],
        ["--org", org, "--wl", wl, "hook", "list"],
    );
    let (svcs, registry, hooks) = tokio::join!(
        json_or(&a, json!([])),
        json_or(&r, json!([])),
        json_or(&h, json!([]))
    );
    let mut asks = Vec::new();
    for s in arr(&svcs) {
        let Some(entry) = arr(&registry)
            .into_iter()
            .find(|e| e["name"] == s["registry_service"])
        else {
            continue;
        };
        let Some(version) = arr(&entry["versions"])
            .into_iter()
            .find(|v| v["version"] == s["version"])
        else {
            continue;
        };
        for e in arr(&version["spec"]["env"])
            .iter()
            .filter(|e| e["ask"].is_string())
        {
            let key = st(&e["name"]);
            let secret = e["secret"] == true;
            let value = if secret {
                String::new()
            } else {
                s["env"][&key]
                    .as_str()
                    .or(e["default"].as_str())
                    .unwrap_or("")
                    .to_string()
            };
            asks.push(json!({ "service": s["name"], "key": key, "label": e["ask"], "secret": secret, "value": value }));
        }
    }
    let seed = arr(&hooks)
        .iter()
        .find(|h| h["phase"] == "post-apply" && h["script"].is_string())
        .map(|h| h["name"].clone())
        .unwrap_or(Json::Null);
    // No hook uses them yet: the script that would, and what the workload still lacks
    // for ikit to attach it (its header's `attach: services`).
    let mut waiting = Json::Null;
    if seed.is_null() && !asks.is_empty() {
        let scripts = json_or(&["--org", org, "script", "list"], json!([])).await;
        let reads = |s: &Json| {
            arr(&s["spec"]["params"]).iter().any(|p| {
                asks.iter().any(|a| {
                    p["from"]
                        == format!("service.{}.env.{}", st(&a["service"]), st(&a["key"])).as_str()
                })
            })
        };
        let has: Vec<String> = arr(&svcs)
            .iter()
            .flat_map(|s| [st(&s["name"]), st(&s["registry_service"])])
            .collect();
        if let Some(s) = arr(&scripts)
            .iter()
            .find(|s| !s["spec"]["attach"].is_null() && reads(s))
        {
            let missing: Vec<String> = arr(&s["spec"]["attach"]["services"])
                .iter()
                .map(st)
                .filter(|n| !has.contains(n))
                .collect();
            waiting = json!(format!(
                "Nothing uses these yet: the {} script creates the admin, and ikit attaches it once this workload also runs {}.",
                st(&s["name"]),
                missing.join(", ")
            ));
        }
    }
    json!({ "asks": asks, "seed": seed, "waiting": waiting })
}

/// How browsers reach a workload, from `ikit open --status`: { urls [{ service, url }] (its
/// own published browser-facing ports), missing (ones not published, here or in the
/// workloads it links to), main (the first URL) }.
fn open_view(status: &Json, wl: &str) -> Json {
    let rows = arr(status);
    let urls: Vec<Json> = rows
        .iter()
        .filter(|p| p["workload"] == wl && p["url"].is_string())
        .map(|p| json!({ "service": p["service"], "url": p["url"] }))
        .collect();
    let missing = rows.iter().filter(|p| p["url"].is_null()).count();
    json!({
        "main": urls.first().map(|u| u["url"].clone()).unwrap_or(Json::Null),
        "urls": urls,
        "missing": missing,
        "any": !rows.is_empty(),
    })
}

// ───────────────────────────── getting started, create workload, set a value

/// The env vars a service's newest registry version has, shaped for the forms.
/// `needed`: the service can't be added without it (required, with no default, no
/// `from` and nothing generated).
fn spec_vars(version: &Json) -> Vec<Json> {
    arr(&version["spec"]["env"])
        .iter()
        .map(|v| {
            // Values only a person can give, and ones the registry says to ask for
            // (`ask:`, e.g. the first login's admin password).
            let needed = (v["required"] == true
                && v["default"].is_null()
                && v["from"].is_null()
                && v["generate"].is_null())
                || v["ask"].is_string();
            json!({
                "key": v["name"],
                "secret": v["secret"] == true,
                "generate": !v["generate"].is_null(),
                "computed": !v["from"].is_null(),
                "needed": needed,
                "default": v["default"].as_str().unwrap_or(""),
                "description": v["ask"].as_str().or(v["description"].as_str()).unwrap_or(""),
                "choices": v["enum"].clone(),
            })
        })
        .collect()
}

fn newest(service: &Json) -> Json {
    arr(&service["versions"])
        .into_iter()
        .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
        .unwrap_or(Json::Null)
}

/// What the Values step's panel headers show of each pick: `{ <name>: { label, category,
/// version, description, icon, glyph, added, instance, asked, optional, auto } }`.
fn svc_info(chosen: &[Json]) -> Json {
    let map: serde_json::Map<String, Json> = chosen
        .iter()
        .map(|c| {
            let needs = arr(&c["needs"]);
            let optional = needs.iter().filter(|n| n["optional"] == true).count();
            let category = st(&c["category"]).to_ascii_lowercase();
            (
                st(&c["name"]),
                json!({
                    "label": c["label"],
                    "category": if category.is_empty() { "app".into() } else { category },
                    "version": c["version"],
                    "description": c["description"].as_str().unwrap_or(""),
                    "icon": c["icon"].as_str().unwrap_or(""),
                    "glyph": c["glyph"],
                    "added": c["added"] == true,
                    "instance": c["instance"] == true,
                    "asked": needs.len() - optional,
                    "optional": optional,
                    "auto": needs.iter().filter(|n| !st(&n["auto"]).is_empty()).count(),
                }),
            )
        })
        .collect();
    Json::Object(map)
}

/// Whether `key` names a postgres connection URL (as `ikit registry wire` reads it):
/// DATABASE_URL, POSTGRES_URL, `*_DATABASE_URL`, ….
pub fn is_db_url(key: &str) -> bool {
    matches!(
        key,
        "DATABASE_URL"
            | "DATABASE_URI"
            | "DB_URL"
            | "DB_URI"
            | "POSTGRES_URL"
            | "POSTGRES_URI"
            | "POSTGRESQL_URL"
            | "PG_URL"
            | "PG_DATABASE_URL"
    ) || ["_DATABASE_URL", "_DATABASE__URL", "_DATABASE_URI"]
        .iter()
        .any(|s| key.ends_with(s))
}

/// Whether a pick's registry version has its own database user (DB_NAME, DB_USER and
/// DB_PASSWORD), which create-service-dbs makes and a database URL is built from.
pub fn has_db_user(registry: &Json, c: &Json) -> bool {
    let env = version_of(registry, c)
        .map(|v| arr(&v["spec"]["env"]))
        .unwrap_or_default();
    ["DB_NAME", "DB_USER", "DB_PASSWORD"]
        .iter()
        .all(|k| env.iter().any(|x| x["name"] == *k))
}

/// For each pick, the database URLs it can be given, one per picked postgres: its own
/// database and user (the ones it has, or the ones `ikit registry wire --include` gives it
/// when the workload is created), which create-service-dbs makes.
pub fn db_url_options(registry: &Json, chosen: &[Json]) -> Json {
    let services = arr(registry);
    let postgres: Vec<(String, u64)> = chosen
        .iter()
        .filter(|c| {
            let reg = if c["instance"] == true {
                st(&c["service"])
            } else {
                st(&c["name"])
            };
            services
                .iter()
                .any(|e| st(&e["name"]) == reg && runs_postgres(e))
        })
        .map(|c| {
            let port = version_of(registry, c)
                .and_then(|v| v["spec"]["ports"][0]["container"].as_u64())
                .unwrap_or(5432);
            (st(&c["name"]), port)
        })
        .collect();
    // Each pick's own database and user (its DB_NAME/DB_USER defaults, else what `ikit
    // registry wire` gives it), and whether it has or can get one (a database URL).
    let own: Vec<(String, String, String, bool)> = chosen
        .iter()
        .map(|c| {
            let name = st(&c["name"]);
            let reg = if c["instance"] == true {
                st(&c["service"])
            } else {
                name.clone()
            };
            let env = version_of(registry, c)
                .map(|v| arr(&v["spec"]["env"]))
                .unwrap_or_default();
            let default = |k: &str, or: String| {
                env.iter()
                    .find(|x| x["name"] == k)
                    .and_then(|x| x["default"].as_str().map(String::from))
                    .unwrap_or(or)
            };
            let ident = reg.replace(['-', '.'], "_").to_lowercase();
            let can = has_db_user(registry, c) || env.iter().any(|x| is_db_url(&st(&x["name"])));
            (
                name,
                default("DB_NAME", ident.clone()),
                default("DB_USER", format!("{ident}_app")),
                can,
            )
        })
        .collect();
    let is_pg = |n: &str| postgres.iter().any(|(pg, _)| pg == n);
    let map: serde_json::Map<String, Json> = own
        .iter()
        .map(|(name, db, user, _)| {
            let mut opts = vec![json!({ "value": "", "label": "Pick a database…" })];
            opts.extend(postgres.iter().filter(|(pg, _)| pg != name).map(|(pg, port)| {
                json!({
                    "value": postgres_url(pg),
                    "label": format!("{pg}: own database {db}, user {user} · postgresql://{user}:•••@{pg}:{port}/{db}"),
                })
            }));
            // Or another pick's database, with its user and password (a worker of an app).
            for (other, odb, ouser, can) in &own {
                if other == name || !can || is_pg(other) {
                    continue;
                }
                for (pg, port) in &postgres {
                    opts.push(json!({
                        "value": shared_postgres_url(other, pg),
                        "label": format!("share {other}'s database on {pg} · postgresql://{ouser}:•••@{pg}:{port}/{odb}"),
                    }));
                }
            }
            (name.clone(), json!(opts))
        })
        .collect();
    Json::Object(map)
}

/// A postgres connection URL to another service's database: `owner`'s database user,
/// password and name (create-service-dbs makes them) on postgres `pg`.
pub fn shared_postgres_url(owner: &str, pg: &str) -> String {
    format!(
        "template:postgresql://{{{{service:{owner}.env.DB_USER}}}}:{{{{service:{owner}.env.DB_PASSWORD}}}}@{{{{service:{pg}.host}}}}:{{{{service:{pg}.port}}}}/{{{{service:{owner}.env.DB_NAME}}}}"
    )
}

/// The database owner and postgres a [`shared_postgres_url`] names.
pub fn shared_postgres_parts(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("template:postgresql://{{service:")?;
    let (owner, rest) = rest.split_once(".env.DB_USER}}")?;
    let (_, rest) = rest.split_once("@{{service:")?;
    let (pg, _) = rest.split_once(".host}}")?;
    Some((owner.to_string(), pg.to_string()))
}

/// A postgres connection URL ikit fills in at deploy: postgres `pg`'s address and the
/// service's own database user, password and name.
pub fn postgres_url(pg: &str) -> String {
    format!(
        "template:postgresql://{{{{env.DB_USER}}}}:{{{{env.DB_PASSWORD}}}}@{{{{service:{pg}.host}}}}:{{{{service:{pg}.port}}}}/{{{{env.DB_NAME}}}}"
    )
}

/// The registry version a picked service (or named instance) is on.
fn version_of(registry: &Json, c: &Json) -> Option<Json> {
    let reg = if c["instance"] == true {
        st(&c["service"])
    } else {
        st(&c["name"])
    };
    arr(registry)
        .iter()
        .find(|e| st(&e["name"]) == reg)
        .and_then(|e| {
            arr(&e["versions"])
                .into_iter()
                .find(|v| v["version"] == c["version"])
        })
}

/// Create a workload's picks with every value a person can set, not only the ones they
/// must: after each service's asked values come its other plain vars (`optional`, seeded
/// with the image's default, set only when changed). Secrets and what ikit fills in
/// (`from`, `generate`) aren't offered. Optional ones are dropped past MAX_WORKLOAD_NEEDS
/// (counted in each pick's `dropped`), so the
/// form's slots stay the same for the same picks.
pub fn workload_needs(
    registry: &Json,
    picked: &[String],
    instances: &[Instance],
) -> Result<(Vec<Json>, Vec<Json>)> {
    workload_needs_in(registry, picked, instances, &[])
}

/// [`workload_needs`] for a workload whose links already run `provided` (Edit a workload):
/// those aren't added as dependencies.
pub fn workload_needs_in(
    registry: &Json,
    picked: &[String],
    instances: &[Instance],
    provided: &[String],
) -> Result<(Vec<Json>, Vec<Json>)> {
    let (mut chosen, needs) =
        resolve_instances(registry, picked, instances, &[], &[], provided, "")?;
    let mut room = MAX_WORKLOAD_NEEDS.saturating_sub(needs.len());
    for c in chosen.iter_mut() {
        let asked = arr(&c["needs"]);
        let extra: Vec<Json> = version_of(registry, c)
            .map(|v| arr(&v["spec"]["env"]))
            .unwrap_or_default()
            .into_iter()
            .filter(|x| !asked.iter().any(|a| a["key"] == x["name"]))
            .collect();
        let fits = extra.len().min(room);
        room -= fits;
        c["dropped"] = json!(extra.len() - fits);
        let extra: Vec<Json> = extra.into_iter().take(fits).collect();
        let name = st(&c["name"]);
        let mut all: Vec<Json> = asked
            .iter()
            .map(|a| {
                let mut a = a.clone();
                a["optional"] = json!(false);
                a["dbUrl"] = json!(is_db_url(&st(&a["key"])));
                a
            })
            .collect();
        all.extend(extra.iter().map(|x| {
            let secret = x["secret"] == true;
            // What ikit puts there when it's left empty: built from other values (`from`)
            // or generated; the form shows it and offers to override it.
            let auto = set_by_ikit(x).unwrap_or_default();
            let default = if secret || !auto.is_empty() {
                ""
            } else {
                x["default"].as_str().unwrap_or("")
            };
            json!({
                "service": name,
                "key": x["name"],
                "secret": secret,
                "optional": true,
                "default": default,
                "auto": auto,
                "formula": ikit_formula(x),
                "dbUrl": is_db_url(&st(&x["name"])),
                "description": x["description"].as_str().unwrap_or(""),
                "id": format!("{name}.{}", st(&x["name"])),
            })
        }));
        let (n, required) = (all.len(), asked.len());
        for (i, x) in all.iter_mut().enumerate() {
            x["first"] = json!(i == 0);
            x["last"] = json!(i + 1 == n);
            x["count"] = json!(required);
        }
        c["needs"] = json!(all);
    }
    let needs = chosen.iter().flat_map(|c| arr(&c["needs"])).collect();
    Ok((chosen, needs))
}

/// For each picked service, the others it can reach as `{ value, label }` options (as the
/// Env page's "Or link to a service"): a value links to one's internal URL, which ikit fills
/// in at deploy. A new workload has no links yet, so only its own picks are offered.
pub fn new_link_options(registry: &Json, chosen: &[Json]) -> Json {
    let own: Vec<Json> = chosen
        .iter()
        .map(|c| {
            let id = version_of(registry, c).map_or(Json::Null, |v| v["id"].clone());
            json!({ "name": c["name"], "group": c["category"], "version_id": id })
        })
        .collect();
    let src = json!({ "own": own, "linked": [], "registry": registry });
    let map: serde_json::Map<String, Json> = chosen
        .iter()
        .map(|c| {
            let name = st(&c["name"]);
            let opts = crate::env::link_options(&name, &st(&c["category"]), &src);
            (name, json!(opts))
        })
        .collect();
    Json::Object(map)
}

/// Create a workload's Start order card: for each pick, the other picks its registry
/// version already starts after (`registry`) and the ones it can be set to (`others`):
/// `[{ service, label, registry: [name], others: [name] }]`.
pub fn start_options(registry: &Json, chosen: &[Json]) -> Vec<Json> {
    let registry_of = |c: &Json| {
        if c["instance"] == true {
            st(&c["service"])
        } else {
            st(&c["name"])
        }
    };
    chosen
        .iter()
        .map(|c| {
            let name = st(&c["name"]);
            let deps: Vec<String> = version_of(registry, c)
                .map(|v| {
                    arr(&v["spec"]["depends_on"])
                        .iter()
                        .map(|d| st(d).split('@').next().unwrap_or("").to_string())
                        .collect()
                })
                .unwrap_or_default();
            // As compose resolves them: the instance so named, else the first of it.
            let reg: Vec<String> = deps
                .iter()
                .filter_map(|d| {
                    chosen
                        .iter()
                        .find(|o| st(&o["name"]) == *d)
                        .or_else(|| chosen.iter().find(|o| registry_of(o) == *d))
                        .map(|o| st(&o["name"]))
                })
                .filter(|d| *d != name)
                .collect();
            let others: Vec<String> = chosen
                .iter()
                .map(|o| st(&o["name"]))
                .filter(|o| *o != name && !reg.contains(o))
                .collect();
            json!({ "service": name, "label": c["label"], "registry": reg, "others": others })
        })
        .collect()
}

/// The start order picks sent back (`after`: `["svc>dep", …]`) as each service's list,
/// checked against `options` (start_options): both must be picks, and no loop with what
/// the registry already says.
pub fn start_after(
    options: &[Json],
    sent: &Json,
) -> std::result::Result<std::collections::BTreeMap<String, Vec<String>>, String> {
    let mut out: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for pair in arr(sent) {
        let pair = st(&pair);
        let Some((svc, dep)) = pair.split_once('>') else {
            continue;
        };
        let Some(o) = options.iter().find(|o| o["service"] == svc) else {
            // A pick taken out since: its choices go with it.
            continue;
        };
        if !arr(&o["others"]).iter().any(|x| *x == dep) {
            continue;
        }
        let list = out.entry(svc.to_string()).or_default();
        if !list.iter().any(|d| d == dep) {
            list.push(dep.to_string());
        }
    }
    // Every edge: the registry's and the ones picked.
    let edges = |n: &str| -> Vec<String> {
        let o = options.iter().find(|o| o["service"] == n);
        o.map(|o| arr(&o["registry"]).iter().map(st).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .chain(out.get(n).cloned().unwrap_or_default())
            .collect()
    };
    for start in out.keys() {
        let (mut stack, mut seen) = (vec![(start.clone(), vec![start.clone()])], Vec::new());
        while let Some((at, path)) = stack.pop() {
            for next in edges(&at) {
                let mut p = path.clone();
                p.push(next.clone());
                if next == *start {
                    return Err(format!("that start order makes a loop: {}", p.join(" → ")));
                }
                if !seen.contains(&next) {
                    seen.push(next.clone());
                    stack.push((next, p));
                }
            }
        }
    }
    Ok(out)
}

/// The most apps Create a workload asks a database for (form slots db0…db15).
pub const MAX_DB_PICKS: usize = 16;

/// Whether a registry entry runs postgres (postgres, postgis, pgvector, … images).
fn runs_postgres(entry: &Json) -> bool {
    ikit_core::SqlEngine::detect(&st(&entry["name"])) == Some(ikit_core::SqlEngine::Postgres)
        || ikit_core::SqlEngine::detect_image(&st(&newest(entry)["image"]))
            == Some(ikit_core::SqlEngine::Postgres)
}

/// When the picks run several postgres, the apps reading one (a `service:<pg>.` reference
/// in a value ikit sets) and the postgres they can pick: `([{ service, label, default }],
/// [{ value, label }])`. Empty with fewer than two postgres. The default is the one named
/// `postgres`, else the first, as ikit's own.
pub fn db_picks(registry: &Json, chosen: &[Json]) -> (Vec<Json>, Vec<Json>) {
    let services = arr(registry);
    let registry_of = |c: &Json| {
        if c["instance"] == true {
            st(&c["service"])
        } else {
            st(&c["name"])
        }
    };
    let pg_rows: Vec<&Json> = chosen
        .iter()
        .filter(|c| {
            let r = registry_of(c);
            services
                .iter()
                .any(|e| st(&e["name"]) == r && runs_postgres(e))
        })
        .collect();
    if pg_rows.len() < 2 {
        return (vec![], vec![]);
    }
    let pg_names: Vec<String> = pg_rows.iter().map(|c| st(&c["name"])).collect();
    let pg_registry: Vec<String> = pg_rows.iter().map(|c| registry_of(c)).collect();
    let default = pg_names
        .iter()
        .find(|n| *n == "postgres")
        .unwrap_or(&pg_names[0])
        .clone();
    let reads_pg = |c: &Json| {
        arr(&c["handled"]).iter().any(|h| {
            let f = st(&h["from"]);
            pg_names
                .iter()
                .chain(&pg_registry)
                .any(|n| f.contains(&format!("service:{n}.")))
        })
    };
    // A worker reads its service's database user (`service:<app>.env.DB_…`): it follows.
    let worker = |c: &Json| {
        arr(&c["handled"]).iter().any(|h| {
            let f = st(&h["from"]);
            chosen.iter().any(|o| {
                o["name"] != c["name"] && f.contains(&format!("service:{}.env.DB_", st(&o["name"])))
            })
        })
    };
    let apps = chosen
        .iter()
        .filter(|c| !pg_names.contains(&st(&c["name"])) && reads_pg(c) && !worker(c))
        .take(MAX_DB_PICKS)
        .map(|c| json!({ "service": c["name"], "label": c["label"], "default": default }))
        .collect();
    let options = pg_rows
        .iter()
        .map(|c| {
            let n = st(&c["name"]);
            let tail = if n == default { ", the default" } else { "" };
            json!({ "value": n, "label": format!("{n} ({} {}{tail})", registry_of(c), st(&c["version"])) })
        })
        .collect();
    (apps, options)
}

/// Which app each database slot is for (`service,…`), posted back so the server refuses
/// picks whose slots moved.
pub fn db_sig(apps: &[Json]) -> String {
    apps.iter()
        .map(|a| st(&a["service"]))
        .collect::<Vec<_>>()
        .join(",")
}

/// How ikit sets an env var nobody is asked for (generated, or built from other services),
/// in words; `None` for one with a plain default or no value.
fn set_by_ikit(var: &Json) -> Option<String> {
    if !var["generate"].is_null() {
        return Some("generated, kept in the org's secrets".into());
    }
    let from = var["from"].as_str()?;
    let names = |text: &str| -> Vec<String> {
        let mut out: Vec<String> = text
            .split("service:")
            .skip(1)
            .filter_map(|r| r.split('.').next())
            .map(String::from)
            .collect();
        out.dedup();
        out
    };
    Some(match from.strip_prefix("template:") {
        Some(body) => match names(body).as_slice() {
            [] => "built from its other values".into(),
            n => format!("built from {}", n.join(" and ")),
        },
        None if from.starts_with("resource:jobs") => "from the queue ikit makes".into(),
        None if from.starts_with("resource:") => "from the bucket ikit makes".into(),
        None => match from
            .strip_prefix("service:")
            .and_then(|r| r.split_once('.'))
        {
            Some((svc, "public_url")) => format!("{svc}'s public URL"),
            Some((svc, "internal_url")) => format!("{svc}'s address"),
            Some((svc, field)) => format!("{svc}'s {}", field.replace('.', " ")),
            None => format!("from {}", from.split(':').next().unwrap_or(from)),
        },
    })
}

/// What ikit fills a value it sets with, as the registry writes it (`template:` bodies
/// and `service:` links), for the form to show beside it; "" for a generated one.
fn ikit_formula(var: &Json) -> String {
    let from = st(&var["from"]);
    from.strip_prefix("template:").unwrap_or(&from).to_string()
}

/// The services a workload can be made of: the org's registry, newest versions.
fn catalog(registry: &Json) -> Vec<Json> {
    let order = |c: &str| match c {
        "data" => 0,
        "platform" => 1,
        _ => 2,
    };
    let mut rows: Vec<Json> = arr(registry)
        .iter()
        .map(|s| {
            let v = newest(s);
            let vars = spec_vars(&v);
            let asked: Vec<&Json> = vars.iter().filter(|x| x["needed"] == true).collect();
            // `first` and `count`: the screen heads each service's values with its name.
            let needs: Vec<Json> = asked
                .iter()
                .enumerate()
                .map(|(n, x)| json!({ "service": s["name"], "key": x["key"], "secret": x["secret"], "description": x["description"], "id": format!("{}.{}", st(&s["name"]), st(&x["key"])), "first": n == 0, "last": n + 1 == asked.len(), "count": asked.len() }))
                .collect();
            let handled: Vec<Json> = arr(&v["spec"]["env"])
                .iter()
                .filter_map(|e| Some(json!({ "service": s["name"], "key": e["name"], "how": set_by_ikit(e)?, "from": ikit_formula(e) })))
                .collect();
            json!({
                "name": s["name"],
                "label": s["display_name"].as_str().filter(|x| !x.is_empty()).unwrap_or(st(&s["name"]).as_str()),
                "category": s["category"],
                "description": s["description"].as_str().unwrap_or(""),
                "version": v["version"],
                "versionOptions": instance_version_options(&arr(&s["versions"])),
                "needs": needs,
                "handled": handled,
                "icon": s["icon"].as_str().unwrap_or(""),
                "glyph": glyph(&st(&s["category"])),
            })
        })
        .collect();
    rows.sort_by_key(|r| (order(&st(&r["category"])), st(&r["name"])));
    rows
}

/// A named instance picked on Create a workload or Add services: a registry service run
/// under a name of its own (`ikit svc add SERVICE@VERSION --name NAME`), so one service can
/// run more than once, each on its own version. Written `NAME=SERVICE[@VERSION]` in the
/// page's address and forms; the forms also send `[{ name, service, version }]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    pub name: String,
    pub service: String,
    /// A version constraint (`latest`, `^1`, `1.4.2`); `latest` when none was given.
    pub version: String,
}

impl Instance {
    pub fn token(&self) -> String {
        format!("{}={}@{}", self.name, self.service, self.version)
    }

    /// What `svc add` takes for it: `SERVICE@VERSION`.
    pub fn spec(&self) -> String {
        format!("{}@{}", self.service, self.version)
    }
}

/// The instances in a form's `instances`: a list of `{ name, service, version }`, or
/// `NAME=SERVICE[@VERSION]` tokens, comma separated. Unchecked: see [`resolve_instances`].
pub fn parse_instances(v: &Json) -> Vec<Instance> {
    let one = |name: &str, service: &str, version: &str| Instance {
        name: name.trim().to_string(),
        service: service.trim().to_string(),
        version: match version.trim() {
            "" => "latest".to_string(),
            v => v.to_string(),
        },
    };
    match v {
        Json::Array(a) => a
            .iter()
            .filter(|x| x.is_object())
            .map(|x| one(&st(&x["name"]), &st(&x["service"]), &st(&x["version"])))
            .collect(),
        Json::String(csv) => csv
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(|tok| {
                let (name, rest) = tok.split_once('=').unwrap_or(("", tok));
                let (service, version) = rest.split_once('@').unwrap_or((rest, ""));
                one(name, service, version)
            })
            .collect(),
        _ => vec![],
    }
}

/// The instances as the page's address carries them (`instances=`), percent-encoded.
pub fn instances_query(instances: &[Instance]) -> String {
    let csv: Vec<String> = instances.iter().map(Instance::token).collect();
    csv.join(",")
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b',' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The registry's services to name an instance of: `{ value, label }`, by name.
fn service_options(registry: &Json) -> Vec<Json> {
    let mut out: Vec<Json> = arr(registry)
        .iter()
        .map(|s| {
            let name = st(&s["name"]);
            let label = match s["display_name"].as_str().filter(|x| !x.is_empty()) {
                Some(d) if d != name => format!("{d} ({name})"),
                _ => name.clone(),
            };
            json!({ "value": name, "label": label })
        })
        .collect();
    out.sort_by_key(|o| st(&o["value"]));
    out
}

/// The versions a named instance can be on: latest, the newest of each major, or one.
fn instance_version_options(versions: &[Json]) -> Vec<Json> {
    let mut out = constraint_options("latest", versions);
    if let Some(first) = out.first_mut() {
        first["label"] = json!("latest: always the newest stable");
    }
    out
}

/// The picks of Create a workload and Add services, named instances included, resolved:
/// the services to add (`chosen`, dependencies added, the instances last with `service`
/// and `constraint`) and the values they need (an instance's keyed by its name). The
/// dependencies of an instance's service are added; the service itself isn't, unless it's
/// picked or another needs it. `present` and `present_names`: the registry services and
/// service names the workload already has (Add services), whose dependencies aren't
/// added again and whose names an instance can't take.
pub fn resolve_instances(
    registry: &Json,
    picked: &[String],
    instances: &[Instance],
    present: &[String],
    present_names: &[String],
    provided: &[String],
    wl: &str,
) -> Result<(Vec<Json>, Vec<Json>)> {
    let services = arr(registry);
    let entry = |n: &str| services.iter().find(|s| s["name"] == n);
    // Each instance's registry entry and the version it's on (for the values it needs).
    let mut rows: Vec<Json> = Vec::new();
    let mut roots: Vec<String> = picked.to_vec();
    for i in instances {
        let Some(e) = entry(&i.service) else {
            return Err(anyhow!("the registry has no service {}", i.service));
        };
        let versions = arr(&e["versions"]);
        let exact = versions.iter().find(|v| v["version"] == i.version.as_str());
        if exact.is_none() && i.version.parse::<semver::Version>().is_ok() {
            return Err(anyhow!("{} has no version {}", i.service, i.version));
        }
        let v = exact.cloned().unwrap_or_else(|| newest(e));
        roots.extend(
            needed_by(&v)
                .into_iter()
                .map(|(d, _)| d)
                .filter(|d| !provided.contains(d)),
        );
        let vars: Vec<Json> = spec_vars(&v)
            .into_iter()
            .filter(|x| x["needed"] == true)
            .collect();
        // `first` and `count`: the screen heads each service's values with its name.
        let needs: Vec<Json> = vars
            .iter()
            .enumerate()
            .map(|(n, x)| json!({ "service": i.name, "key": x["key"], "secret": x["secret"], "description": x["description"], "id": format!("{}.{}", i.name, st(&x["key"])), "first": n == 0, "last": n + 1 == vars.len(), "count": vars.len() }))
            .collect();
        let shown = e["display_name"]
            .as_str()
            .filter(|x| !x.is_empty())
            .unwrap_or(&i.service);
        rows.push(json!({
            "name": i.name,
            "service": i.service,
            "constraint": i.version,
            "instance": true,
            "added": false,
            "label": format!("{} ({shown} {})", i.name, i.version),
            "category": e["category"],
            "description": e["description"].as_str().unwrap_or(""),
            "version": v["version"],
            "needs": needs,
            "handled": arr(&v["spec"]["env"])
                .iter()
                .filter_map(|x| Some(json!({ "service": i.name, "key": x["name"], "how": set_by_ikit(x)?, "from": ikit_formula(x) })))
                .collect::<Vec<_>>(),
            "icon": e["icon"].as_str().unwrap_or(""),
            "glyph": glyph(&st(&e["category"])),
        }));
    }
    if let Some(n) = picked.iter().find(|n| present.contains(n)) {
        return Err(anyhow!(
            "{wl} already has {n}; add another as a named instance below"
        ));
    }
    roots.sort();
    roots.dedup();
    let (chosen, _) = resolve_picks(registry, &roots, provided)?;
    let chosen: Vec<Json> = chosen
        .into_iter()
        .filter(|c| !present.contains(&st(&c["name"])))
        .map(|mut c| {
            c["added"] = json!(!picked.contains(&st(&c["name"])));
            c
        })
        .collect();
    // Names: each instance's its own, not one the workload or another pick already has.
    let mut taken: Vec<String> = present_names.to_vec();
    taken.extend(chosen.iter().map(|c| st(&c["name"])));
    for i in instances {
        if taken.contains(&i.name) {
            return Err(anyhow!(
                "the name {} is taken: give the {} instance another",
                i.name,
                i.service
            ));
        }
        taken.push(i.name.clone());
    }
    let mut chosen = chosen;
    chosen.extend(rows);
    let needs = chosen.iter().flat_map(|s| arr(&s["needs"])).collect();
    Ok((chosen, needs))
}

/// Which value each form slot holds (`service.KEY,…`, slot order). The form posts it back so
/// the server refuses values whose slots moved because the registry changed meanwhile.
pub fn asked_sig(needs: &[Json]) -> String {
    needs
        .iter()
        .map(|n| format!("{}.{}", st(&n["service"]), st(&n["key"])))
        .collect::<Vec<_>>()
        .join(",")
}

/// The registry services the workloads `wl` links to run: what it needn't run itself.
pub async fn linked_services(org: &str, wl: &str) -> Vec<String> {
    let links = json_or(&["--org", org, "wl", "links", wl], json!({})).await;
    let mut out = Vec::new();
    for l in arr(&links["links_to"]) {
        let linked = st(&l);
        let a = ["--org", org, "--wl", linked.as_str(), "svc", "list"];
        out.extend(
            arr(&json_or(&a, json!([])).await)
                .iter()
                .map(|s| st(&s["registry_service"])),
        );
    }
    out
}

/// The names of the services a workload has (instance names, not registry services).
pub async fn present_names(org: &str, wl: &str) -> Vec<String> {
    let a = ["--org", org, "--wl", wl, "svc", "list"];
    arr(&json_or(&a, json!([])).await)
        .iter()
        .map(|s| st(&s["name"]))
        .collect()
}

/// What an org still lacks before something runs, in order, for Home.
pub async fn getting_started(org: &str) -> Json {
    let has_org = !org.is_empty();
    let (targets, registry, wls) = if has_org {
        let (t, r, w) = (
            ["--org", org, "target", "list"],
            ["--org", org, "registry", "list"],
            ["--org", org, "wl", "list"],
        );
        tokio::join!(
            json_or(&t, json!([])),
            json_or(&r, json!([])),
            json_or(&w, json!([]))
        )
    } else {
        (json!([]), json!([]), json!([]))
    };
    let wls = arr(&wls);
    let has_target = !arr(&targets).is_empty();
    // Built-in data services and proxies don't count: an imported registry has apps.
    let has_registry = arr(&registry).iter().any(|s| s["category"] == "app");
    let has_wl = !wls.is_empty();
    let (mut has_services, mut opened) = (false, false);
    for w in &wls {
        let a = [
            "--org",
            org,
            "--wl",
            w["name"].as_str().unwrap_or(""),
            "wl",
            "show",
        ];
        let services = arr(&json_or(&a, Json::Null).await["services"]);
        has_services |= !services.is_empty();
        opened |=
            w["status"] == "applied" && services.iter().any(|s| !arr(&s["publish"]).is_empty());
    }
    let deployed: Vec<&Json> = wls.iter().filter(|w| w["status"] == "applied").collect();
    let envs_up: std::collections::BTreeSet<String> =
        deployed.iter().map(|w| st(&w["env"])).collect();
    // Image access: every private registry the services' images come from has a login.
    let logins = if has_org {
        json_or(&["--org", org, "registry", "logins"], json!([])).await
    } else {
        json!([])
    };
    let login_hosts: Vec<String> = arr(&logins).iter().map(|l| st(&l["host"])).collect();
    let private: std::collections::BTreeSet<String> = arr(&registry)
        .iter()
        .flat_map(|s| arr(&s["versions"]))
        .map(|v| crate::setup::image_host(&st(&v["image"])))
        .filter(|h| !crate::setup::PUBLIC_HOSTS.contains(&h.as_str()))
        .collect();
    let can_pull = has_registry
        && private
            .iter()
            .all(|h| login_hosts.contains(h) || crate::environment::docker_login(h));
    let first = deployed.first().map(|w| st(&w["name"])).unwrap_or_default();
    let q = if has_org {
        format!("?org={org}")
    } else {
        String::new()
    };
    let steps = [
        (
            has_org,
            "Create an org",
            "Its own registry, targets, workloads and secrets.",
            "/orgs/new".to_string(),
            "Create org",
        ),
        (
            has_target,
            "Attach a target",
            "The machine workloads run on: this one, or a server over SSH.",
            format!("/targets/new{q}"),
            "Attach",
        ),
        (
            has_registry,
            "Add your services",
            "Pick images from ghcr.io or Docker Hub (with their .env), or import a registry file.",
            format!("/registry/new{q}"),
            "Add services",
        ),
        (
            can_pull,
            "Let targets pull your images",
            "A login for each private registry (a ghcr.io token with read:packages).",
            format!("/manage/logins{q}"),
            "Add a login",
        ),
        (
            has_wl && has_services,
            "Create a workload",
            "An environment (dev, uat, …) on a target, with its services; you're asked for any value they need.",
            format!("/workloads/new{q}"),
            "Create",
        ),
        (
            !deployed.is_empty(),
            "Deploy",
            "Plan, then start the containers; database users are made by the attached scripts.",
            "/workloads".to_string(),
            "Go to workloads",
        ),
        (
            opened,
            "Open it and sign in",
            "Publish its UI on this machine and set the first login.",
            if first.is_empty() {
                "/workloads".to_string()
            } else {
                format!("/workloads/{first}{q}")
            },
            "Open the workload",
        ),
        (
            envs_up.len() > 1,
            "Bring up a second environment",
            "Save the first as a stack (versions pinned), launch it in uat, then promote as you go.",
            format!("/stacks/save{q}"),
            "Save as stack",
        ),
    ];
    let next = steps.iter().position(|s| !s.0);
    let done = steps.iter().filter(|s| s.0).count();
    let rows: Vec<Json> = steps
        .iter()
        .enumerate()
        .map(|(i, (ok, title, text, href, cta))| {
            json!({
                "n": i + 1,
                "title": title,
                "text": text,
                "href": href,
                "cta": cta,
                "done": ok,
                "next": next == Some(i),
                "cls": if *ok { "k-step done" } else if next == Some(i) { "k-step next" } else { "k-step" },
            })
        })
        .collect();
    json!({
        "steps": rows,
        "done": done,
        "total": steps.len(),
        "percent": done * 100 / steps.len(),
        "complete": next.is_none(),
    })
}

/// Most values Create workload and Add services ask for at once (state keys v0…v63 in their
/// screens; state keys are top-level only).
pub const MAX_NEEDS: usize = 64;

/// The most values Create a workload's form takes (slots v0…v127, g0…g127): every value of
/// the picks, asked or optional, fits in most workloads.
pub const MAX_WORKLOAD_NEEDS: usize = 128;

/// The services picked and everything they depend on (`depends_on`, followed through),
/// data first, then platform, then app, and the values they need, in the order the
/// Create workload screen numbers its slots. Unknown names are an error.
/// The registry services a version needs: its `depends_on`, and the services its env vars
/// read (`from: service:<name>.…`, e.g. authrs's FRONTEND_URL reads dwigital-shell's
/// public_url), each with why it's needed.
pub fn needed_by(version: &Json) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = arr(&version["spec"]["depends_on"])
        .iter()
        .map(|d| {
            (
                st(d).split('@').next().unwrap_or("").to_string(),
                String::new(),
            )
        })
        .filter(|(d, _)| !d.is_empty())
        .collect();
    for e in arr(&version["spec"]["env"]) {
        // `service:<wl>/<svc>` names another workload: not this one's to add.
        if let Some(rest) = e["from"].as_str().and_then(|f| f.strip_prefix("service:"))
            && let Some(name) = rest.split('.').next()
            && !name.contains('/')
            && !out.iter().any(|(d, _)| d == name)
        {
            out.push((name.to_string(), st(&e["name"])));
        }
    }
    out
}

/// `picked` and everything they need (dependencies, and services their env reads), less
/// what `provided` (the workload's linked workloads) already runs.
pub fn resolve_picks(
    registry: &Json,
    picked: &[String],
    provided: &[String],
) -> Result<(Vec<Json>, Vec<Json>)> {
    let all = catalog(registry);
    let by_name = |n: &str| all.iter().find(|s| s["name"] == n);
    let deps = |n: &str| -> Vec<(String, String)> {
        arr(registry)
            .iter()
            .find(|s| s["name"] == n)
            .map(|s| needed_by(&newest(s)))
            .unwrap_or_default()
    };
    let mut seen: Vec<String> = Vec::new();
    let mut why: std::collections::BTreeMap<String, String> = Default::default();
    let mut queue: Vec<String> = picked.to_vec();
    while let Some(n) = queue.pop() {
        if seen.contains(&n) {
            continue;
        }
        if by_name(&n).is_none() {
            return Err(anyhow!("the registry has no service {n}"));
        }
        for (d, var) in deps(&n) {
            if provided.contains(&d) || seen.contains(&d) || picked.contains(&d) {
                continue;
            }
            why.entry(d.clone()).or_insert_with(|| match var.as_str() {
                "" => format!("{n} depends on it"),
                v => format!("{n}'s {v} reads it"),
            });
            queue.push(d);
        }
        seen.push(n);
    }
    // `all` is already in group order (data, platform, app), then by name.
    let chosen: Vec<Json> = all
        .iter()
        .filter(|s| seen.contains(&st(&s["name"])))
        .map(|s| {
            let mut s = s.clone();
            let name = st(&s["name"]);
            s["added"] = json!(!picked.contains(&name));
            s["why"] = json!(why.get(&name).cloned().unwrap_or_default());
            s
        })
        .collect();
    let needs: Vec<Json> = chosen.iter().flat_map(|s| arr(&s["needs"])).collect();
    Ok((chosen, needs))
}

/// What the services picked still need before they can deploy in `env` on `target`:
/// registry logins and where buckets and queues go (`setup::access_needs`), with the
/// choices the Access step offers (the org's backends, the ~/.aws profiles).
pub async fn workload_access(
    org: &str,
    env: &str,
    target: &str,
    targets: &Json,
    registry: &Json,
    chosen: &[Json],
) -> Json {
    // A named instance's registry service is `service`.
    let names: Vec<String> = chosen
        .iter()
        .map(|c| {
            c["service"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| st(&c["name"]))
        })
        .collect();
    let services: Vec<Json> = arr(registry)
        .into_iter()
        .filter(|s| names.contains(&st(&s["name"])))
        .collect();
    let (l, b, p, sc) = (
        ["--org", org, "registry", "logins"],
        ["--org", org, "res", "backend", "list"],
        ["--org", org, "profile", "list"],
        ["--org", org, "script", "list"],
    );
    let (logins, backends, profiles, scripts) = tokio::join!(
        json_or(&l, json!([])),
        json_or(&b, json!({})),
        json_or(&p, json!([])),
        json_or(&sc, json!([]))
    );
    let local = arr(targets)
        .iter()
        .any(|t| t["name"] == target && t["connection"]["type"] == "local");
    let mut a = crate::setup::access_needs(
        &services,
        env,
        &logins,
        &backends,
        local,
        crate::environment::docker_login,
    );
    a["hooks"] = json!(crate::setup::attached_hooks(&services, &scripts));
    // Services browsers use (a public port): the ones "Open it" publishes.
    a["public"] = json!(
        services
            .iter()
            .filter(|s| {
                arr(&s["versions"])
                    .into_iter()
                    .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
                    .is_some_and(|v| arr(&v["spec"]["ports"]).iter().any(|p| p["public"] == true))
            })
            .map(|s| st(&s["name"]))
            .collect::<Vec<_>>()
    );
    if let Json::Object(m) = crate::environment::aws_choices(&profiles) {
        for (k, v) in m {
            a[k] = v;
        }
    }
    a
}

/// Create workload: where (env, target, name), what (services by category) and, once
/// services are picked (`picks`: env, target, services), the values they need. `name` is
/// the name template typed in part one.
pub async fn workload_new(
    wanted: Option<&str>,
    picks: Option<(&str, &str, &str, Vec<Instance>)>,
    name: Option<&str>,
) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted).ok_or_else(|| anyhow!("no org yet: create one first"))?;
    let (t, r, w) = (
        ["--org", org.as_str(), "target", "list"],
        ["--org", org.as_str(), "registry", "list"],
        ["--org", org.as_str(), "wl", "list"],
    );
    let (targets, registry, wls) = tokio::join!(
        json_or(&t, json!([])),
        json_or(&r, json!([])),
        json_or(&w, json!([]))
    );
    let this = orgs.iter().find(|o| o["name"] == org.as_str());
    let prefix = this.map(|o| st(&o["prefix"])).unwrap_or_default();
    let envs: Vec<Json> = this
        .map(|o| arr(&o["envs"]))
        .unwrap_or_default()
        .iter()
        .map(|e| json!({ "value": e, "label": e }))
        .collect();
    // The env's next number for the preview, as {nnnnn}: one past the env's highest. Numbers of removed workloads aren't reused, so the real
    // one can be higher.
    let next_nnn: serde_json::Map<String, Json> = envs
        .iter()
        .map(|e| {
            let env = st(&e["value"]);
            let top = arr(&wls)
                .iter()
                .filter(|w| w["env"] == env.as_str())
                .filter_map(|w| w["seq"].as_u64())
                .max()
                .unwrap_or(0);
            (env, json!(format!("{:05}", top + 1)))
        })
        .collect();
    // What `ikit wl create --name` fills in (ikit_core::workload::NAME_PLACEHOLDERS).
    let name_vars = json!([
        { "key": "{org}", "about": "the org's name", "value": org },
        { "key": "{prefix}", "about": "the org's workload prefix", "value": prefix },
        { "key": "{env}", "about": "the environment", "value": Json::Null },
        { "key": "{target}", "about": "the target it runs on", "value": Json::Null },
        { "key": "{nnnnn}", "about": "the env's next number", "value": Json::Null },
    ]);
    let targets_json = targets.clone();
    let targets: Vec<Json> = arr(&targets)
        .iter()
        .map(|t| json!({ "value": t["name"], "label": format!("{} · {}", st(&t["name"]), connection(t)) }))
        .collect();
    let services = catalog(&registry);
    let needs: Vec<Json> = services.iter().flat_map(|s| arr(&s["needs"])).collect();
    let mut d = json!({
        "org": org,
        "orgOptions": org_options(&orgs),
        "envOptions": envs,
        "targetOptions": targets,
        "services": services,
        "needs": needs,
        "handled": [],
        "handledOnly": [],
        "chosen": Json::Null,
        "firstEnv": envs.first().map(|e| e["value"].clone()).unwrap_or(Json::Null),
        "firstTarget": targets.first().map(|e| e["value"].clone()).unwrap_or(Json::Null),
        "prefix": prefix,
        "nextNnn": next_nnn,
        "nameVars": name_vars,
        "firstName": name.unwrap_or(""),
        "serviceOptions": service_options(&registry),
        "genOptions": crate::genvalue::options(),
        "instancesCsv": "",
        // Drafts (drafts.rs): the org's, to pick up again, and in part 2 the one of these
        // picks, its values in the form's slots (dv, and how each is generated, dg).
        "drafts": crate::drafts::of_org(&org),
        "draft": Json::Null,
        "dv": vec![""; MAX_WORKLOAD_NEEDS],
        "dg": vec![""; MAX_WORKLOAD_NEEDS],
        "dbApps": [],
        "dbOptions": [],
        "links": {},
        "dbUrls": {},
        "needsDropped": 0,
        "svcInfo": {},
        "dbDefaults": vec![""; MAX_DB_PICKS],
        "dbSig": "",
        // Start order: start_options, and the picks it starts with ("svc>dep").
        "startOptions": [],
        "afterNow": [],
        // Edit a workload (workload_edit) fills these in; null and empty when creating.
        "edit": Json::Null,
        "editPicked": [],
        "editInst": [],
        "running": [],
        "adding": [],
        "removing": [],
    });
    if let Some((env, target, csv, instances)) = picks {
        let names: Vec<String> = csv
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect();
        let (chosen, needs) = workload_needs(&registry, &names, &instances)?;
        d["instancesCsv"] = json!(
            instances
                .iter()
                .map(Instance::token)
                .collect::<Vec<_>>()
                .join(",")
        );
        d["access"] = workload_access(&org, env, target, &targets_json, &registry, &chosen).await;
        d["depsAdded"] = json!(chosen.iter().filter(|c| c["added"] == true).count());
        // What ikit fills in is in `needs` too (optional rows with `auto`), to override.

        let (db_apps, db_options) = db_picks(&registry, &chosen);
        let mut defaults: Vec<Json> = db_apps.iter().map(|a| a["default"].clone()).collect();
        defaults.resize(MAX_DB_PICKS, json!(""));
        d["dbDefaults"] = json!(defaults);
        d["dbSig"] = json!(db_sig(&db_apps));
        d["dbApps"] = json!(db_apps);
        d["dbOptions"] = json!(db_options);
        d["links"] = new_link_options(&registry, &chosen);
        d["startOptions"] = json!(start_options(&registry, &chosen));
        d["dbUrls"] = db_url_options(&registry, &chosen);
        d["svcInfo"] = svc_info(&chosen);
        d["chosen"] = json!(chosen);
        d["asked"] = json!(asked_sig(&needs));
        d["needs"] = json!(needs);
        d["servicesCsv"] = json!(names.join(","));
        d["firstEnv"] = json!(env);
        d["firstTarget"] = json!(target);
        let key = crate::drafts::key(
            &org,
            env,
            target,
            &names,
            &instances_query(&instances),
            name.unwrap_or(""),
        );
        // Optional values start at the image's default; a draft's values win.
        d["needsDropped"] = json!(
            chosen
                .iter()
                .map(|c| c["dropped"].as_u64().unwrap_or(0))
                .sum::<u64>()
        );
        let mut dv: Vec<String> = needs
            .iter()
            .map(|n| st(&n["default"]))
            .chain(std::iter::repeat(String::new()))
            .take(MAX_WORKLOAD_NEEDS)
            .collect();
        if let Some(draft) = crate::drafts::find(&key) {
            let mut dg = vec![String::new(); MAX_WORKLOAD_NEEDS];
            for (i, n) in needs.iter().enumerate().take(MAX_WORKLOAD_NEEDS) {
                let id = crate::drafts::slot_id(&st(&n["service"]), &st(&n["key"]));
                if n["secret"] != true
                    && let Some(v) = draft["values"][&id].as_str()
                {
                    dv[i] = v.to_string();
                }
                dg[i] = st(&draft["gens"][&id]);
            }
            d["dg"] = json!(dg);
            d["draft"] = draft;
        }
        d["dv"] = json!(dv);
    }
    Ok(d)
}

/// What a workload runs now (`svc list`): each service with its group, constraint, the
/// plain values set on it (`env`) and the names of its secrets set (`secret_env`).
pub async fn current_services(org: &str, wl: &str) -> Vec<Json> {
    arr(&json_or(&["--org", org, "--wl", wl, "svc", "list"], json!([])).await)
}

/// What a workload's services start after now, over their registry versions' (`svc list`
/// rows' `depends_on`), as Create workload's start order picks (`"svc>dep"`).
pub fn current_after(rows: &[Json]) -> Vec<String> {
    rows.iter()
        .flat_map(|r| {
            let name = st(&r["name"]);
            arr(&r["depends_on"])
                .iter()
                .map(move |d| format!("{name}>{}", st(d)))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A workload's services as Create workload's picks: the ones named after their registry
/// service, and the named instances (named otherwise) at their version constraint.
pub fn current_picks(rows: &[Json]) -> (Vec<String>, Vec<Instance>) {
    let (mut picked, mut instances) = (Vec::new(), Vec::new());
    for r in rows {
        let (name, service) = (st(&r["name"]), st(&r["registry_service"]));
        if name == service {
            picked.push(name);
        } else {
            let version = match st(&r["constraint"]).as_str() {
                "" => "latest".to_string(),
                c => c.to_string(),
            };
            instances.push(Instance {
                name,
                service,
                version,
            });
        }
    }
    (picked, instances)
}

/// Edit a workload: what the picks need, taken as the whole workload (what its links run
/// isn't added). Each chosen is marked `present` when the workload runs it; each need of a
/// present one carries `current`, its value set there (null: not set, the image's default
/// applies), and a secret already set is `keep` and optional: left empty, it stays.
pub fn edit_needs(
    registry: &Json,
    picked: &[String],
    instances: &[Instance],
    provided: &[String],
    rows: &[Json],
) -> Result<(Vec<Json>, Vec<Json>)> {
    let (mut chosen, _) = workload_needs_in(registry, picked, instances, provided)?;
    for c in chosen.iter_mut() {
        let row = rows.iter().find(|r| r["name"] == c["name"]);
        c["present"] = json!(row.is_some());
        let Some(row) = row else { continue };
        let secrets: Vec<String> = arr(&row["secret_env"]).iter().map(st).collect();
        let mut needs = arr(&c["needs"]);
        for n in needs.iter_mut() {
            let key = st(&n["key"]);
            n["current"] = match &row["env"][&key] {
                Json::String(v) => json!(v),
                Json::Null => Json::Null,
                other => json!(other.to_string()),
            };
            if n["secret"] == true && secrets.contains(&key) {
                n["keep"] = json!(true);
                n["optional"] = json!(true);
            }
        }
        c["needs"] = json!(needs);
    }
    let needs = chosen.iter().flat_map(|c| arr(&c["needs"])).collect();
    Ok((chosen, needs))
}

/// The names a workload runs that the edited picks no longer have: what Save removes.
pub fn edit_removing(rows: &[Json], chosen: &[Json]) -> Vec<String> {
    rows.iter()
        .map(|r| st(&r["name"]))
        .filter(|n| !chosen.iter().any(|c| c["name"] == n.as_str()))
        .collect()
}

/// Edit a workload (`/workloads/{wl}/edit`): Create workload's page with the workload's
/// env, target and name fixed (`edit`: its name) and its services picked (`editPicked`,
/// `editInst`). With `picks`, part two: the values of the picks taken as the whole
/// workload, its present services' as set now, plus `adding` and `removing` (names).
pub async fn workload_edit(
    org: &str,
    wl: &str,
    picks: Option<(Vec<String>, Vec<Instance>)>,
) -> Result<Json> {
    let wls = json_or(&["--org", org, "wl", "list"], json!([])).await;
    let this = arr(&wls)
        .into_iter()
        .find(|w| w["name"] == wl)
        .ok_or_else(|| anyhow!("workload {wl} not found"))?;
    let (env, target) = (st(&this["env"]), st(&this["target"]));
    let mut d = workload_new(Some(org), None, Some(wl)).await?;
    let rows = current_services(org, wl).await;
    let (now_picked, now_inst) = current_picks(&rows);
    d["edit"] = json!(wl);
    d["drafts"] = json!([]);
    d["firstEnv"] = json!(env);
    d["firstTarget"] = json!(target);
    d["editPicked"] = json!(now_picked);
    d["editInst"] = json!(
        now_inst
            .iter()
            .enumerate()
            .map(|(i, x)| json!({ "id": format!("e{i}"), "service": x.service, "name": x.name, "version": x.version }))
            .collect::<Vec<_>>()
    );
    d["running"] = json!(rows.iter().map(|r| st(&r["name"])).collect::<Vec<_>>());
    d["adding"] = json!([]);
    d["removing"] = json!([]);
    let Some((names, instances)) = picks else {
        return Ok(d);
    };
    let (r, t) = (
        ["--org", org, "registry", "list"],
        ["--org", org, "target", "list"],
    );
    let (registry, targets, provided) = tokio::join!(
        json_or(&r, json!([])),
        json_or(&t, json!([])),
        linked_services(org, wl)
    );
    let (chosen, needs) = edit_needs(&registry, &names, &instances, &provided, &rows)?;
    let adding: Vec<Json> = chosen
        .iter()
        .filter(|c| c["present"] != true)
        .cloned()
        .collect();
    // Only what's added can still need a login or buckets; it isn't opened again here.
    let mut access = workload_access(org, &env, &target, &targets, &registry, &adding).await;
    access["public"] = json!([]);
    d["access"] = access;
    d["adding"] = json!(adding.iter().map(|c| st(&c["name"])).collect::<Vec<_>>());
    d["removing"] = json!(edit_removing(&rows, &chosen));
    d["instancesCsv"] = json!(
        instances
            .iter()
            .map(Instance::token)
            .collect::<Vec<_>>()
            .join(",")
    );
    d["depsAdded"] = json!(chosen.iter().filter(|c| c["added"] == true).count());
    d["links"] = new_link_options(&registry, &chosen);
    d["startOptions"] = json!(start_options(&registry, &chosen));
    d["afterNow"] = json!(current_after(&rows));
    d["svcInfo"] = svc_info(&chosen);
    d["needsDropped"] = json!(
        chosen
            .iter()
            .map(|c| c["dropped"].as_u64().unwrap_or(0))
            .sum::<u64>()
    );
    // A present service's values as set now (else the image's default); a secret set
    // stays empty, which keeps it.
    let dv: Vec<String> = needs
        .iter()
        .map(|n| match &n["current"] {
            Json::String(v) => v.clone(),
            _ if n["keep"] == true => String::new(),
            _ => st(&n["default"]),
        })
        .chain(std::iter::repeat(String::new()))
        .take(MAX_WORKLOAD_NEEDS)
        .collect();
    d["dv"] = json!(dv);
    d["chosen"] = json!(chosen);
    d["asked"] = json!(asked_sig(&needs));
    d["needs"] = json!(needs);
    d["servicesCsv"] = json!(names.join(","));
    Ok(d)
}

/// Set a value: every env var of every service of the org's workloads, to pick from.
pub async fn secret_new(wanted: Option<&str>, wl: Option<&str>) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted).ok_or_else(|| anyhow!("no org yet: create one first"))?;
    let (w, r) = (
        ["--org", org.as_str(), "wl", "list"],
        ["--org", org.as_str(), "registry", "list"],
    );
    let (wls, registry) = tokio::join!(json_or(&w, json!([])), json_or(&r, json!([])));
    let registry = arr(&registry);
    let mut vars = Vec::new();
    let mut services = Vec::new();
    for w in arr(&wls) {
        let name = st(&w["name"]);
        let a = ["--org", org.as_str(), "--wl", name.as_str(), "wl", "show"];
        for s in arr(&json_or(&a, Json::Null).await["services"]) {
            let svc = st(&s["name"]);
            let reg = registry
                .iter()
                .find(|r| r["name"] == s["registry_service"])
                .cloned()
                .unwrap_or(Json::Null);
            let version = arr(&reg["versions"])
                .into_iter()
                .find(|v| v["id"] == s["version_id"])
                .unwrap_or_else(|| newest(&reg));
            let set: Vec<String> = s["env"]
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            let secrets: Vec<String> = arr(&s["secret_env"]).iter().map(st).collect();
            services.push(json!({ "value": format!("{name}/{svc}"), "label": format!("{svc} · {name}"), "wl": name }));
            for v in spec_vars(&version) {
                if v["computed"] == true {
                    continue;
                }
                let key = st(&v["key"]);
                let is_set = set.contains(&key) || secrets.contains(&key);
                vars.push(json!({
                    "pick": format!("{name}/{svc}"),
                    "wl": name,
                    "service": svc,
                    "key": key,
                    "secret": v["secret"],
                    "generate": v["generate"],
                    "description": v["description"],
                    "default": v["default"],
                    "state": if is_set { "Set" } else if v["default"] != "" { "Default" } else { "Not set" },
                    "value": if v["secret"] == true { Json::Null } else { s["env"].get(&key).cloned().unwrap_or(Json::Null) },
                }));
            }
        }
    }
    let first = wl
        .and_then(|w| services.iter().find(|s| s["wl"] == w))
        .or(services.first())
        .map(|s| s["value"].clone())
        .unwrap_or(Json::Null);
    Ok(json!({
        "org": org,
        "orgOptions": org_options(&orgs),
        "serviceOptions": services,
        "vars": vars,
        "firstService": first,
    }))
}

// ───────────────────────────── add and edit services

/// The group choices of the service forms; "" keeps the registry's category (add) or the
/// group it is in (edit).
fn group_options(keep: &str) -> Json {
    json!([
        { "value": "", "label": keep },
        { "value": "app", "label": "app" },
        { "value": "platform", "label": "platform" },
        { "value": "data", "label": "data" },
    ])
}

fn csv_names(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect()
}

/// The most buckets and queues the Add services page offers backends for (state keys b0…).
pub const STORE_SLOTS: usize = 8;

/// The org's resource backends and env bindings (`ikit res backend list`).
pub async fn resource_backends(org: &str) -> Json {
    let a = ["--org", org, "res", "backend", "list"];
    json_or(&a, json!({ "backends": [], "bindings": [] })).await
}

/// Buckets and queues of their own the `chosen` services need (newest versions), each with
/// the backends that can serve it, the ones speaking one of its APIs. The first option, "",
/// leaves it on the env's binding. A need no backend can serve isn't offered: `plan` says so.
pub fn store_choices(registry: &Json, chosen: &[Json], backends: &Json, env: &str) -> Vec<Json> {
    let all = arr(&backends["backends"]);
    let bindings = arr(&backends["bindings"]);
    let mut out = Vec::new();
    for c in chosen {
        let name = st(&c["name"]);
        // A named instance's registry service is `service`; other rows are named after theirs.
        let reg = c["service"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| name.clone());
        let Some(entry) = arr(registry)
            .into_iter()
            .find(|e| e["name"] == reg.as_str())
        else {
            continue;
        };
        for need in arr(&newest(&entry)["spec"]["needs"]) {
            if !need["use"].is_null() {
                continue;
            }
            let apis: Vec<String> = match need["api"].as_str() {
                Some(a) => vec![a.to_string()],
                None => arr(&need["apis"]).iter().map(st).collect(),
            };
            let candidates: Vec<&Json> = all
                .iter()
                .filter(|b| apis.contains(&st(&b["api"])))
                .collect();
            if candidates.is_empty() {
                continue;
            }
            let default = apis.iter().find_map(|a| {
                bindings
                    .iter()
                    .find(|b| st(&b["env"]) == env && st(&b["api"]) == *a)
                    .map(|b| st(&b["backend"]))
            });
            let mut options = vec![json!({
                "value": "",
                "label": match &default {
                    Some(d) => format!("{env}'s default: {d}"),
                    None => format!("{env}'s default (none bound yet)"),
                },
            })];
            options.extend(candidates.iter().map(|b| {
                json!({
                    "value": st(&b["name"]),
                    "label": format!("{} ({})", st(&b["name"]), st(&b["api"])),
                })
            }));
            let kind = if apis.iter().any(|a| a == "s3") {
                "bucket"
            } else {
                "queue"
            };
            out.push(json!({
                "service": name,
                "need": st(&need["name"]),
                "kind": kind,
                "apis": apis.join("|"),
                "options": options,
            }));
        }
    }
    out
}

/// The registry services a workload runs.
pub async fn present_services(org: &str, wl: &str) -> Vec<String> {
    let a = ["--org", org, "--wl", wl, "svc", "list"];
    arr(&json_or(&a, json!([])).await)
        .iter()
        .map(|s| st(&s["registry_service"]))
        .collect()
}

/// Add services: to which workload, which registry services (those it already runs are
/// marked), and once picked (`picks`: services csv, group), the values they and the
/// dependencies added with them need.
pub async fn service_new(
    wanted: Option<&str>,
    wl: Option<&str>,
    picks: Option<(&str, &str, Vec<Instance>)>,
) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted).ok_or_else(|| anyhow!("no org yet: create one first"))?;
    let (w, r) = (
        ["--org", org.as_str(), "wl", "list"],
        ["--org", org.as_str(), "registry", "list"],
    );
    let (wls, registry) = tokio::join!(json_or(&w, json!([])), json_or(&r, json!([])));
    let names: Vec<String> = arr(&wls).iter().map(|w| st(&w["name"])).collect();
    let wl = wl
        .filter(|w| names.iter().any(|n| n == w))
        .map(String::from)
        .or_else(|| names.first().cloned());
    let present = match &wl {
        Some(wl) => present_services(&org, wl).await,
        None => vec![],
    };
    let services: Vec<Json> = catalog(&registry)
        .into_iter()
        .map(|mut s| {
            s["present"] = json!(present.contains(&st(&s["name"])));
            s
        })
        .collect();
    let mut d = json!({
        "org": org,
        "orgOptions": org_options(&orgs),
        "wl": wl,
        "wlOptions": names.iter().map(|n| json!({ "value": n, "label": n })).collect::<Vec<_>>(),
        "services": services,
        "groupOptions": group_options("Each one's registry category"),
        "group": "",
        "chosen": Json::Null,
        "needs": [],
        "stores": [],
        "serviceOptions": service_options(&registry),
        "genOptions": crate::genvalue::options(),
        "instancesCsv": "",
    });
    if let (Some((csv, group, instances)), Some(wl)) = (picks, &wl) {
        let names = csv_names(csv);
        let have = present_names(&org, wl).await;
        let provided = linked_services(&org, wl).await;
        let (chosen, needs) = resolve_instances(
            &registry, &names, &instances, &present, &have, &provided, wl,
        )?;
        d["instancesCsv"] = json!(
            instances
                .iter()
                .map(Instance::token)
                .collect::<Vec<_>>()
                .join(",")
        );
        let env = arr(&wls)
            .into_iter()
            .find(|w| w["name"] == wl.as_str())
            .map(|w| st(&w["env"]))
            .unwrap_or_default();
        let mut stores = store_choices(&registry, &chosen, &resource_backends(&org).await, &env);
        stores.truncate(STORE_SLOTS);
        d["stores"] = json!(stores);
        let chosen: Vec<Json> = chosen
            .into_iter()
            .map(|mut c| {
                let picked = c["added"] != true;
                // An instance goes in the picked group too, else its service's category.
                c["group"] = json!(if picked && !group.is_empty() {
                    group.to_string()
                } else {
                    st(&c["category"])
                });
                c
            })
            .collect();
        d["depsAdded"] = json!(chosen.iter().filter(|c| c["added"] == true).count());
        d["chosen"] = json!(chosen);
        d["asked"] = json!(asked_sig(&needs));
        d["needs"] = json!(needs);
        d["servicesCsv"] = json!(names.join(","));
        d["group"] = json!(group);
    }
    Ok(d)
}

/// The version constraints to offer for a service: the one it has, `latest`, the newest
/// of each major (`^N`), and every exact version, newest first.
fn constraint_options(current: &str, versions: &[Json]) -> Vec<Json> {
    let mut vs: Vec<semver::Version> = versions
        .iter()
        .filter_map(|v| v["version"].as_str()?.parse().ok())
        .collect();
    vs.sort();
    vs.reverse();
    let mut out: Vec<(String, String)> = vec![(current.to_string(), format!("{current} (now)"))];
    let mut push = |value: String, label: String| {
        if !out.iter().any(|(v, _)| *v == value) {
            out.push((value, label));
        }
    };
    push("latest".into(), "latest: always the newest stable".into());
    let mut majors: Vec<u64> = vs.iter().map(|v| v.major).collect();
    majors.dedup();
    for m in majors {
        push(format!("^{m}"), format!("^{m}: newest {m}.x"));
    }
    for v in &vs {
        push(v.to_string(), format!("{v} (pinned)"));
    }
    out.into_iter()
        .map(|(value, label)| json!({ "value": value, "label": label }))
        .collect()
}

/// Edit a service: its group and version constraint, with the versions the registry has.
pub async fn service_edit(org: &str, wl: &str, name: &str) -> Result<Json> {
    let (a, r, l) = (
        ["--org", org, "--wl", wl, "svc", "show", name],
        ["--org", org, "registry", "list"],
        ["--org", org, "--wl", wl, "svc", "list"],
    );
    let (show, registry, list) =
        tokio::join!(ik(&a), json_or(&r, json!([])), json_or(&l, json!([])));
    let show = show?;
    let svc = show["service"].clone();
    let (db, db_options) = service_db_choice(&svc, &show["version"]["spec"], &arr(&list));
    // The workload's own count, else the registry version's, else one container.
    let registry_replicas = show["version"]["spec"]["replicas"].as_u64().unwrap_or(1);
    let own = svc["replicas"].as_u64();
    let entry = arr(&registry)
        .into_iter()
        .find(|e| e["name"] == svc["registry_service"])
        .unwrap_or(Json::Null);
    let constraint = st(&svc["constraint"]);
    Ok(json!({
        "org": org,
        "wl": wl,
        "service": {
            "name": svc["name"],
            "group": svc["group"],
            "registry": svc["registry_service"],
            "constraint": constraint,
            "version": svc["version"],
            "image": svc["image"],
            "replicas": own.unwrap_or(registry_replicas).to_string(),
            "replicasFrom": if own.is_some() { "set for this workload".to_owned() } else { format!("the registry's ({registry_replicas})") },
            "ownReplicas": own.is_some(),
            "db": db,
        },
        "dbOptions": db_options,
        "groupOptions": group_options(&format!("Keep it in {}", st(&svc["group"]))),
        "versionOptions": constraint_options(&constraint, &arr(&entry["versions"])),
        "crumbs": [
            { "label": "Environments", "href": "/workloads" },
            { "label": wl, "href": format!("/workloads/{wl}?org={org}") },
            { "label": format!("Edit {}", st(&svc["name"])) },
        ],
    }))
}

/// The postgres a workload service uses and the ones it can pick, when the workload runs
/// several and its env reads one: `(instance, [{ value, label }])`, else `("", [])`.
fn service_db_choice(svc: &Json, spec: &Json, services: &[Json]) -> (String, Vec<Json>) {
    let pg = Some(ikit_core::SqlEngine::Postgres);
    let pgs: Vec<&Json> = services
        .iter()
        .filter(|s| {
            ikit_core::SqlEngine::detect(&st(&s["registry_service"])) == pg
                || ikit_core::SqlEngine::detect_image(&st(&s["image"])) == pg
        })
        .collect();
    if pgs.len() < 2 || pgs.iter().any(|p| p["name"] == svc["name"]) {
        return (String::new(), vec![]);
    }
    let reads = arr(&spec["env"]).iter().any(|e| {
        let f = st(&e["from"]);
        pgs.iter().any(|p| {
            f.contains(&format!("service:{}.", st(&p["name"])))
                || f.contains(&format!("service:{}.", st(&p["registry_service"])))
        })
    });
    if !reads {
        return (String::new(), vec![]);
    }
    let default = pgs
        .iter()
        .find(|p| p["name"] == "postgres")
        .unwrap_or(&pgs[0]);
    let picked = svc["uses"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .find_map(|v| pgs.iter().find(|p| p["name"] == *v));
    let options = pgs
        .iter()
        .map(|p| {
            let n = st(&p["name"]);
            let tail = if p["name"] == default["name"] { ", the default" } else { "" };
            json!({ "value": n, "label": format!("{n} ({} {}{tail})", st(&p["registry_service"]), st(&p["version"])) })
        })
        .collect();
    (st(&picked.unwrap_or(default)["name"]), options)
}

// ───────────────────────────── registry: add and edit a service

/// The icon kit glyph shown for a service without a logo, by category.
pub fn glyph(category: &str) -> &'static str {
    match category.to_ascii_lowercase().as_str() {
        "data" => "it:database",
        "platform" => "it:network-switch",
        _ => "it:app-container",
    }
}

/// A catalog search result shaped for the picker: `existing` when the registry already has
/// a service by its name.
pub fn catalog_rows(found: &Json, existing: &[String]) -> Vec<Json> {
    arr(found)
        .iter()
        .map(|c| {
            let name = st(&c["name"]);
            json!({
                "image": c["image"],
                "name": name,
                "title": c["title"],
                "description": c["description"],
                "category": c["category"],
                "logo": c["logo"].as_str().unwrap_or(""),
                "glyph": glyph(&st(&c["category"])),
                "badge": if c["official"] == true { "Official" } else if c["verified"] == true { "Verified" } else { "" },
                "stars": c["stars"],
                "existing": existing.contains(&name),
            })
        })
        .collect()
}

fn category_options() -> Json {
    json!([
        { "value": "app", "label": "app: your own services" },
        { "value": "platform", "label": "platform: proxies, gateways, shared services" },
        { "value": "data", "label": "data: databases, caches, queues" },
    ])
}

/// Add a service to the registry: the form's choices.
/// `image` and `name` (may be empty) start the form from an image, e.g. a GHCR package.
/// One image picked in the Add a service wizard, with its answers so far (the fields
/// `/api/registry` takes, plus `repo` and `manual`).
fn pick_item(
    repo: &str,
    name: &str,
    category: &str,
    title: &str,
    description: &str,
    icon: &str,
) -> Json {
    json!({
        "repo": repo, "name": name, "category": category, "displayName": title,
        "description": description, "icon": icon, "tag": "", "manual": false,
        "version": "", "image": "", "owner": "", "homepage": "", "labels": "",
        "ports": "", "publicPorts": "", "env": "", "secretEnv": "", "dependsOn": "", "volumes": "",
    })
}

pub async fn registry_new(wanted: Option<&str>, image: &str, name: &str) -> Result<Json> {
    let orgs = orgs_list().await?;
    let org = pick_org(&orgs, wanted).ok_or_else(|| anyhow!("no org yet: create one first"))?;
    // Official data images to start from; the search box asks for others.
    let (b, r) = (
        [
            "--org",
            org.as_str(),
            "registry",
            "search",
            "--category",
            "data",
            "--limit",
            "24",
        ],
        ["--org", org.as_str(), "registry", "list"],
    );
    let l = ["--org", org.as_str(), "registry", "logins"];
    let (browse, registry, logins) =
        tokio::join!(ik(&b), json_or(&r, json!([])), json_or(&l, json!([])));
    let existing: Vec<String> = arr(&registry).iter().map(|s| st(&s["name"])).collect();
    // As on the Services page: list the org's ghcr.io packages (after the page, from
    // /api/registry/ghcr) when it has a ghcr.io login or a ghcr.io image.
    let ghcr_expected = arr(&logins).iter().any(|l| l["host"] == "ghcr.io")
        || arr(&registry).iter().any(|s| {
            arr(&s["versions"])
                .iter()
                .any(|v| st(&v["image"]).starts_with("ghcr.io/"))
        });
    let (catalog, catalog_error) = match browse {
        Ok(found) => (catalog_rows(&found, &existing), String::new()),
        Err(e) => (
            vec![],
            format!("The image catalog didn't answer ({e}); type the image instead."),
        ),
    };
    // A ghcr.io image's owner's GitHub avatar, as its card had.
    let prefill_icon = image
        .strip_prefix("ghcr.io/")
        .and_then(|rest| rest.split('/').next())
        .filter(|o| !o.is_empty())
        .map(|o| format!("https://github.com/{o}.png?size=96"))
        .unwrap_or_default();
    Ok(json!({
        "org": org,
        "orgOptions": org_options(&orgs),
        "catalog": catalog,
        "catalogError": catalog_error,
        "existing": existing,
        "ghcrExpected": ghcr_expected,
        "prefill": { "repo": image, "name": name, "icon": prefill_icon },
        // The wizard's picks: images in the order picked, and each one's answers by image.
        "pickOrder": if image.is_empty() { json!([]) } else { json!([image]) },
        "pickItems": if image.is_empty() { json!({}) } else {
            json!({ image: pick_item(image, name, "app", "", "", &prefill_icon) })
        },
        "searchCategoryOptions": [
            { "value": "data", "label": "Data" },
            { "value": "platform", "label": "Platform" },
            { "value": "app", "label": "Any" },
        ],
        "categoryOptions": category_options(),
        "crumbs": [
            { "label": "Services", "href": format!("/registry?org={org}") },
            { "label": "Add a service" },
        ],
    }))
}

/// Edit a registry service: its details, and its versions (newest first) with what each
/// declares and which workloads run it.
pub async fn registry_edit(org: &str, name: &str) -> Result<Json> {
    let (a, u) = (
        ["--org", org, "registry", "show", name],
        ["--org", org, "registry", "usage", name],
    );
    let w = ["--org", org, "registry", "wire", name, "--dry-run"];
    let (entry, usage, env_history, wire) = tokio::join!(
        ik(&a),
        json_or(&u, json!([])),
        crate::env::registry_history(org, name),
        json_or(&w, json!([]))
    );
    let entry = entry?;
    let usage = arr(&usage);
    // Which environments set a value for each var: the services of every workload on it.
    let mut wls: Vec<String> = usage.iter().map(|u| st(&u["workload"])).collect();
    wls.sort();
    wls.dedup();
    let mut services = std::collections::HashMap::new();
    for wl in wls {
        let a = ["--org", org, "--wl", wl.as_str(), "wl", "show"];
        let show = json_or(&a, Json::Null).await;
        services.insert(wl, arr(&show["services"]));
    }
    let mut versions = arr(&entry["versions"]);
    versions.sort_by_key(|v| std::cmp::Reverse(v["id"].as_i64().unwrap_or(0)));
    let rows: Vec<Json> = versions
        .iter()
        .map(|v| {
            let version = st(&v["version"]);
            let users: Vec<String> = usage
                .iter()
                .filter(|u| st(&u["version"]) == version)
                .map(|u| format!("{}/{}", st(&u["workload"]), st(&u["service"])))
                .collect();
            let env: Vec<String> = arr(&v["spec"]["env"])
                .iter()
                .map(|e| {
                    let n = st(&e["name"]);
                    if e["secret"] == true {
                        format!("{n} (secret)")
                    } else if let Some(d) = e["default"].as_str() {
                        format!("{n}={d}")
                    } else {
                        n
                    }
                })
                .collect();
            let ports: Vec<String> = arr(&v["spec"]["ports"])
                .iter()
                .map(|p| {
                    let port = match p["name"].as_str() {
                        Some(n) => format!("{}:{n}", p["container"]),
                        None => p["container"].to_string(),
                    };
                    if p["public"] == true {
                        format!("{port} (browsers)")
                    } else {
                        port
                    }
                })
                .collect();
            json!({
                "version": version,
                "image": v["image"],
                "pinned": pin_label(v),
                "deprecated": v["deprecated"] == true,
                "state": if v["deprecated"] == true { "Deprecated" } else { "Active" },
                "env": env.join(", "),
                "envNames": arr(&v["spec"]["env"]).iter().map(|e| e["name"].clone()).collect::<Vec<_>>(),
                "ports": ports.join(", "),
                "volumes": arr(&v["spec"]["volumes"]).iter().map(|x| format!("{}:{}", st(&x["name"]), st(&x["path"]))).collect::<Vec<_>>().join(", "),
                "notes": v["release_notes"].as_str().unwrap_or(""),
                "usedBy": users.join(", "),
                "envRows": crate::env::version_rows(v, &usage, &services),
            })
        })
        .collect();
    let options: Vec<Json> = rows
        .iter()
        .map(|r| json!({ "value": r["version"], "label": format!("{}  {}", st(&r["version"]), st(&r["image"])) }))
        .collect();
    let env_by_version: serde_json::Map<String, Json> = rows
        .iter()
        .map(|r| (st(&r["version"]), r["envRows"].clone()))
        .collect();
    let newest = rows
        .first()
        .map(|r| r["version"].clone())
        .unwrap_or(Json::Null);
    // The newest version's image without its tag or digest: where new versions come from.
    let repo = rows
        .first()
        .map(|r| {
            let image = st(&r["image"]);
            let image = image.split('@').next().unwrap_or("").to_string();
            match image.rsplit_once(':') {
                Some((base, tag)) if !tag.contains('/') => base.to_string(),
                _ => image,
            }
        })
        .unwrap_or_default();
    Ok(json!({
        "org": org,
        "service": {
            "name": entry["name"],
            "displayName": entry["display_name"].as_str().unwrap_or(""),
            "description": entry["description"].as_str().unwrap_or(""),
            "category": entry["category"],
            "owner": entry["owner"].as_str().unwrap_or(""),
            "homepage": entry["homepage"].as_str().unwrap_or(""),
            "tags": arr(&entry["tags"]).iter().map(st).collect::<Vec<_>>().join(", "),
            "source": entry["source"],
            "icon": entry["icon"].as_str().unwrap_or(""),
            "glyph": glyph(&st(&entry["category"])),
        },
        "versions": rows,
        "versionOptions": options,
        "newest": newest,
        "repo": repo,
        "envByVersion": env_by_version,
        "envHistory": env_history,
        "inUse": usage.len(),
        "wire": wire_card(&wire, &entry),
        "categoryOptions": category_options(),
        "crumbs": [
            { "label": "Services", "href": format!("/registry?org={org}") },
            { "label": st(&entry["name"]) },
        ],
    }))
}

/// The service page's "Values ikit can set" card, from `ikit registry wire --dry-run`: what
/// ikit would set (and how), what stays asked, what's ruled out (`kept`: ikit leaves them,
/// `--keep`), and hints; `show` is false with nothing to set or ruled out. A row the
/// service declares (`own`) can be ruled out; the others (DB_NAME, …) come with one.
fn wire_card(report: &Json, entry: &Json) -> Json {
    let r = arr(report).into_iter().next().unwrap_or(Json::Null);
    let newest = arr(&entry["versions"])
        .into_iter()
        .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
        .unwrap_or(Json::Null);
    let declared = |n: &Json| arr(&newest["spec"]["env"]).iter().any(|e| e["name"] == *n);
    let set: Vec<Json> = arr(&r["set"])
        .iter()
        .map(|w| json!({ "name": w["name"], "how": w["how"], "own": declared(&w["name"]) }))
        .collect();
    let kept: Vec<String> = arr(&r["kept"]).iter().map(st).collect();
    let asked: Vec<String> = arr(&r["asked"])
        .iter()
        .map(st)
        .filter(|n| !kept.contains(n))
        .collect();
    let can_set = set.iter().any(|w| w["own"] == true);
    json!({
        // Hints show alone too: why a value (a database URL) stays as it is.
        "show": can_set || !kept.is_empty() || !arr(&r["hints"]).is_empty(),
        "canSet": can_set,
        "set": set,
        "asked": asked.join(", "),
        "kept": kept,
        "hints": arr(&r["hints"]),
        "versions": arr(&r["versions"]).len(),
    })
}

// ───────────────────────────── delete

/// What can be deleted from the console, and the words for it.
pub const DELETE_KINDS: &[&str] = &[
    "org", "target", "registry", "version", "service", "group", "route", "hook", "script",
    "workload",
];

/// The Delete page: what goes, what it leaves alone, and what has to go first (a blocker
/// keeps the Delete button off: ikit would refuse anyway, this says why and where).
pub async fn delete(kind: &str, org: &str, wl: &str, name: &str, version: &str) -> Result<Json> {
    let back_wl = format!("/workloads/{wl}?org={org}");
    let mut blockers: Vec<Json> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let deployed = if wl.is_empty() {
        false
    } else {
        let a = ["--org", org, "wl", "list"];
        arr(&json_or(&a, json!([])).await)
            .iter()
            .any(|w| w["name"] == wl && w["status"] == "applied")
    };
    let (title, what, back) = match kind {
        "org" => {
            let a = ["--org", name, "wl", "list"];
            let wls: Vec<String> = arr(&json_or(&a, json!([])).await)
                .iter()
                .map(|w| st(&w["name"]))
                .collect();
            if !wls.is_empty() {
                notes.push(format!(
                    "Takes down {} first: destroys their containers and volumes (all data), and deletes the buckets, queues and IAM users ikit created for them.",
                    wls.join(", ")
                ));
            }
            notes.push(
                "Its targets are forgotten, not touched: nothing on those machines is removed."
                    .into(),
            );
            (
                format!("Delete org {name}"),
                "Deletes the org's folder: its state, registry, targets, scripts and profiles, and its secrets (its encrypted files, and any keychain leftovers).".to_string(),
                "/orgs".to_string(),
            )
        }
        "target" => {
            let a = ["--org", org, "wl", "list"];
            for w in arr(&json_or(&a, json!([])).await)
                .iter()
                .filter(|w| w["target"] == name)
            {
                let n = st(&w["name"]);
                blockers.push(json!({ "text": format!("Workload {n} runs on it"), "href": format!("/workloads/{n}?org={org}"), "cta": "Open" }));
            }
            (
                format!("Detach target {name}"),
                format!(
                    "Removes {name} from {org}. The machine itself isn't touched: nothing on it is stopped or deleted."
                ),
                format!("/targets?org={org}"),
            )
        }
        "registry" | "version" => {
            let a = ["--org", org, "registry", "usage", name];
            for u in arr(&json_or(&a, json!([])).await)
                .iter()
                .filter(|u| version.is_empty() || u["version"] == version)
            {
                let w = st(&u["workload"]);
                blockers.push(json!({ "text": format!("{w} uses it ({} {})", st(&u["service"]), st(&u["version"])), "href": format!("/workloads/{w}?org={org}"), "cta": "Open" }));
            }
            if kind == "version" {
                (
                    format!("Delete {name} {version}"),
                    format!(
                        "Removes version {version} of {name} from {org}'s registry. Other versions stay."
                    ),
                    format!("/registry?org={org}"),
                )
            } else {
                (
                    format!("Delete service {name}"),
                    format!(
                        "Removes {name} and all its versions from {org}'s registry. Images in image registries aren't touched."
                    ),
                    format!("/registry?org={org}"),
                )
            }
        }
        "service" => {
            if deployed {
                notes.push(
                    "Its container keeps running until the workload is deployed again.".into(),
                );
            }
            // ikit lets a service go while others depend on it; say which would lose it.
            let (a, r) = (
                ["--org", org, "--wl", wl, "wl", "show"],
                ["--org", org, "registry", "list"],
            );
            let (show, registry) = tokio::join!(json_or(&a, Json::Null), json_or(&r, json!([])));
            let svc = arr(&show["services"])
                .into_iter()
                .find(|s| s["name"] == name)
                .map(|s| st(&s["registry_service"]))
                .unwrap_or_else(|| name.to_string());
            let users: Vec<String> = arr(&show["services"])
                .iter()
                .filter(|s| s["name"] != name)
                .filter(|s| {
                    arr(&registry)
                        .iter()
                        .find(|r| r["name"] == s["registry_service"])
                        .map(|r| arr(&newest(r)["spec"]["depends_on"]))
                        .unwrap_or_default()
                        .iter()
                        .any(|d| st(d).split('@').next() == Some(svc.as_str()))
                })
                .map(|s| st(&s["name"]))
                .collect();
            if !users.is_empty() {
                notes.push(format!(
                    "{} depend{} on {name}, and won't work without it.",
                    users.join(", "),
                    if users.len() == 1 { "s" } else { "" }
                ));
            }
            (
                format!("Remove {name} from {wl}"),
                format!(
                    "Removes the {name} service from {wl}, with its settings and its secrets. Its volumes and data are kept."
                ),
                back_wl.clone(),
            )
        }
        "group" => {
            if deployed {
                notes.push(
                    "Its containers keep running until the workload is deployed again.".into(),
                );
            }
            (
                format!("Remove the {name} group from {wl}"),
                format!(
                    "Removes every {name} service of {wl}, with their settings and secrets. Volumes and data are kept."
                ),
                back_wl.clone(),
            )
        }
        "route" => (
            format!("Remove route {name}"),
            format!("Stops routing {name} to {wl}. Takes effect on the next deploy."),
            back_wl.clone(),
        ),
        "hook" => (
            format!("Remove hook {name}"),
            format!(
                "{wl} stops running {name} around its deploys. What it already did (a SQL hook's ledger, say) stays."
            ),
            back_wl.clone(),
        ),
        // Only a draft (never deployed): anything else is destroyed and removed from its
        // own page, which backs up its data first.
        "workload" => {
            let a = ["--org", org, "wl", "list"];
            let list = json_or(&a, json!([])).await;
            let w = arr(&list).into_iter().find(|w| w["name"] == name);
            let back = format!("/workloads?org={org}");
            match w {
                None => blockers.push(json!({ "text": format!("{org} has no workload {name}"), "href": back, "cta": "Workloads" })),
                Some(w) if w["status"] != "draft" => blockers.push(json!({
                    "text": format!("{name} isn't a draft ({}): destroy or remove it from its own page", status_label(&st(&w["status"]))),
                    "href": format!("/workloads/{name}?org={org}"),
                    "cta": "Open",
                })),
                Some(w) => {
                    // A destroyed workload is a draft again, and may have kept its volumes.
                    let r = ["--org", org, "wl", "runs", name, "--limit", "1"];
                    if !arr(&json_or(&r, json!([])).await).is_empty() {
                        notes.push(format!(
                            "{name} was deployed before. Volumes it kept on {} stay there: to delete them too, use Remove workload on its page.",
                            st(&w["target"])
                        ));
                    }
                }
            }
            (
                format!("Delete draft {name}"),
                format!(
                    "Deletes the draft workload {name} from {org}: its services, their settings and secrets. Nothing of it is running, so no containers are touched."
                ),
                back,
            )
        }
        "script" => (
            format!("Delete script {name}"),
            format!(
                "Removes {name} and its run history from {org}'s script library. ikit refuses while a hook runs it."
            ),
            "/".to_string(),
        ),
        _ => return Err(anyhow!("nothing to delete")),
    };
    Ok(json!({
        "kind": kind,
        "org": org,
        "wl": wl,
        "name": name,
        "version": version,
        "heading": title,
        "what": what,
        "notes": notes,
        "blockers": blockers,
        "back": back,
        "confirmWord": if kind == "version" { format!("{name}@{version}") } else { name.to_string() },
    }))
}

/// Badge for a registry version's image: `Pinned` with a stored digest, `Moving tag` for
/// `:latest` or no tag (mirrors `ikit_core::registry::is_moving_tag`), else `Not pinned`.
fn pin_label(v: &Json) -> &'static str {
    let image = v["image"].as_str().unwrap_or("");
    if !v["digest"].is_null() || image.contains('@') {
        return "Pinned";
    }
    let last = image.rsplit('/').next().unwrap_or(image);
    match last.split_once(':') {
        None => "Moving tag",
        Some((_, "latest")) => "Moving tag",
        Some(_) => "Not pinned",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_commands_drop_how_they_ran() {
        assert_eq!(
            short_command("ikit --home /tmp/x --no-input storage add dr"),
            "ikit storage add dr"
        );
        assert_eq!(short_command(&"a ".repeat(50)).chars().count(), 40);
        assert_eq!(
            short_who("me@Kaushiks-MacBook-Pro.local"),
            "me@Kaushiks-MacBook-Pro"
        );
    }

    #[test]
    fn start_after_keeps_picks_and_refuses_loops() {
        let registry = json!([
            { "name": "postgres", "versions": [ { "id": 1, "version": "16.0.0", "spec": {} } ] },
            { "name": "api", "versions": [ { "id": 2, "version": "1.0.0", "spec": { "depends_on": ["postgres@^16"] } } ] },
        ]);
        let chosen = vec![
            json!({ "name": "postgres", "version": "16.0.0", "label": "PostgreSQL" }),
            json!({ "name": "api", "version": "1.0.0", "label": "API" }),
            json!({ "name": "worker", "service": "api", "instance": true, "version": "1.0.0", "label": "worker" }),
        ];
        let opts = start_options(&registry, &chosen);
        assert_eq!(opts[1]["registry"], json!(["postgres"]));
        assert_eq!(opts[1]["others"], json!(["worker"]));
        assert_eq!(opts[2]["registry"], json!(["postgres"]));

        // Duplicates, unknown picks and the registry's own are dropped.
        let got = start_after(
            &opts,
            &json!([
                "worker>api",
                "worker>api",
                "worker>nope",
                "api>postgres",
                "gone>api"
            ]),
        )
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got["worker"], ["api"]);

        let e = start_after(&opts, &json!(["worker>api", "api>worker"])).unwrap_err();
        assert!(e.contains("loop"), "{e}");
        // Through the registry's: api waits for postgres already.
        let e = start_after(&opts, &json!(["postgres>api"])).unwrap_err();
        assert!(e.contains("postgres → api → postgres"), "{e}");
    }

    #[test]
    fn several_postgres_ask_each_app_for_its_database() {
        let v = |image: &str| json!([{ "id": 1, "image": image }]);
        let registry = json!([
            { "name": "postgres", "versions": v("postgres:17") },
            { "name": "api", "versions": v("acme/api:1") },
            { "name": "api-worker", "versions": v("acme/api:1") },
        ]);
        let url = json!({ "from": "postgresql://{{service:postgres.host}}/x" });
        let api = json!({ "name": "api", "label": "API", "version": "1", "handled": [url] });
        let worker = json!({ "name": "api-worker", "label": "W", "version": "1",
            "handled": [url, { "from": "service:api.env.DB_PASSWORD" }] });
        let pg = json!({ "name": "postgres", "version": "17", "handled": [] });
        let pg2 = json!({ "name": "pg2", "service": "postgres", "instance": true, "version": "17", "handled": [] });
        let (apps, opts) = db_picks(&registry, &[pg.clone(), api.clone(), worker.clone()]);
        assert!(
            apps.is_empty() && opts.is_empty(),
            "one postgres: nothing to pick"
        );
        let (apps, opts) = db_picks(&registry, &[pg, api, worker, pg2]);
        assert_eq!(db_sig(&apps), "api", "the worker follows its app");
        assert_eq!(apps[0]["default"], "postgres");
        let values: Vec<_> = opts.iter().map(|o| st(&o["value"])).collect();
        assert_eq!(values, ["postgres", "pg2"]);
    }

    #[test]
    fn create_workload_offers_every_plain_var_after_the_asked_ones() {
        let registry = json!([
            { "name": "api", "category": "app", "versions": [{ "id": 1, "version": "1.0.0", "spec": {
                "ports": [{ "container": 3000 }],
                "env": [
                    { "name": "LOG_LEVEL", "default": "info" },
                    { "name": "TOKEN", "required": true },
                    { "name": "WORKER_URL" },
                    { "name": "DB_URL", "from": "template:{{service:worker.host}}" },
                    { "name": "SALT", "generate": "hex32" },
                    { "name": "PASS", "default": "x", "secret": true }
                ] } }] },
            { "name": "worker", "category": "app", "versions": [{ "id": 2, "version": "1.0.0", "spec": {
                "ports": [{ "container": 8077 }] } }] }
        ]);
        let (chosen, needs) =
            workload_needs(&registry, &["api".into(), "worker".into()], &[]).unwrap();
        let rows: Vec<(String, bool, String)> = needs
            .iter()
            .map(|n| (st(&n["id"]), n["optional"] == true, st(&n["default"])))
            .collect();
        // The asked value first, then all the others; a secret's default isn't shown, and
        // what ikit builds or generates starts empty (left so, ikit fills it).
        assert_eq!(
            rows,
            [
                ("api.TOKEN".into(), false, "".into()),
                ("api.LOG_LEVEL".into(), true, "info".into()),
                ("api.WORKER_URL".into(), true, "".into()),
                ("api.DB_URL".into(), true, "".into()),
                ("api.SALT".into(), true, "".into()),
                ("api.PASS".into(), true, "".into()),
            ]
        );
        assert_eq!(needs[3]["auto"], "built from worker");
        assert_eq!(needs[4]["auto"], "generated, kept in the org's secrets");
        assert_eq!(needs[5]["secret"], true);
        assert_eq!(
            (needs[0]["first"].clone(), needs[5]["last"].clone()),
            (json!(true), json!(true))
        );
        assert_eq!(
            needs[1]["count"], 1,
            "the header counts only the asked ones"
        );
        // Each pick can link a value to the others' internal URLs.
        let links = new_link_options(&registry, &chosen);
        assert_eq!(
            links["api"][1]["value"],
            "template:{{service:worker.internal_url}}"
        );
        assert_eq!(links["api"][1]["label"], "worker · http://worker:8077");
    }

    #[test]
    fn a_database_url_can_be_given_its_own_database_on_a_picked_postgres() {
        let registry = json!([
            { "name": "freightflow-hawkd", "category": "app", "versions": [{ "id": 1, "version": "1.0.0", "spec": {
                "env": [{ "name": "HAWK_DATABASE_URL" }] } }] },
            { "name": "postgres", "category": "data", "versions": [{ "id": 2, "version": "17.0.0", "spec": {
                "ports": [{ "container": 5432 }] } }] }
        ]);
        let (chosen, needs) = workload_needs(
            &registry,
            &["freightflow-hawkd".into(), "postgres".into()],
            &[],
        )
        .unwrap();
        let url = needs
            .iter()
            .find(|n| n["key"] == "HAWK_DATABASE_URL")
            .unwrap();
        assert_eq!(url["dbUrl"], true);
        let hawk = chosen
            .iter()
            .find(|c| c["name"] == "freightflow-hawkd")
            .unwrap();
        assert!(
            !has_db_user(&registry, hawk),
            "it gets one when the workload is created"
        );
        let opts = db_url_options(&registry, &chosen);
        assert_eq!(
            opts["freightflow-hawkd"][1]["value"],
            postgres_url("postgres")
        );
        assert_eq!(
            opts["freightflow-hawkd"][1]["label"],
            "postgres: own database freightflow_hawkd, user freightflow_hawkd_app · postgresql://freightflow_hawkd_app:•••@postgres:5432/freightflow_hawkd"
        );
        assert!(is_db_url("DATABASE_URL") && !is_db_url("LOG_LEVEL"));
        let url = shared_postgres_url("freightflow-freightd", "postgres");
        assert_eq!(
            shared_postgres_parts(&url),
            Some(("freightflow-freightd".into(), "postgres".into()))
        );
        assert_eq!(shared_postgres_parts(&postgres_url("postgres")), None);
    }

    #[test]
    fn named_instances_resolve_with_their_deps_values_and_names() {
        let registry = json!([
            { "name": "service-kit", "category": "app", "versions": [
                { "id": 1, "version": "0.1.0", "spec": { "depends_on": ["postgres@^16"],
                  "env": [{ "name": "OLD_KEY", "required": true }] } },
                { "id": 2, "version": "0.1.1", "spec": { "depends_on": ["postgres@^16"],
                  "env": [{ "name": "API_KEY", "required": true }] } }
            ] },
            { "name": "postgres", "category": "data", "versions": [{ "id": 1, "version": "16.4.0", "spec": {} }] }
        ]);
        let inst = parse_instances(&json!("core1=service-kit@0.1.0,core2=service-kit"));
        assert_eq!(inst[1].version, "latest");
        assert_eq!(inst[0].token(), "core1=service-kit@0.1.0");
        let (chosen, needs) = resolve_instances(&registry, &[], &inst, &[], &[], &[], "").unwrap();
        let names: Vec<String> = chosen.iter().map(|c| st(&c["name"])).collect();
        // The dependency comes along; service-kit itself doesn't, only its two instances.
        assert_eq!(names, ["postgres", "core1", "core2"]);
        assert_eq!(chosen[0]["added"], true);
        // Each instance asks for its own version's values, keyed by its name.
        let ids: Vec<String> = needs.iter().map(|n| st(&n["id"])).collect();
        assert_eq!(ids, ["core1.OLD_KEY", "core2.API_KEY"]);
        // A name a pick or the workload has, or a version that doesn't exist, is refused.
        let clash = parse_instances(&json!("postgres=service-kit"));
        assert!(resolve_instances(&registry, &[], &clash, &[], &[], &[], "").is_err());
        assert!(
            resolve_instances(&registry, &[], &inst[..1], &[], &["core1".into()], &[], "w")
                .is_err()
        );
        let gone = parse_instances(&json!("core3=service-kit@9.9.9"));
        assert!(resolve_instances(&registry, &[], &gone, &[], &[], &[], "").is_err());
        assert_eq!(
            instances_query(&inst),
            "core1%3Dservice-kit%400.1.0,core2%3Dservice-kit%40latest"
        );
    }

    #[test]
    fn says_how_ikit_sets_what_it_does_not_ask() {
        let how = |v: Json| set_by_ikit(&v);
        assert_eq!(
            how(json!({ "generate": "password" })).unwrap(),
            "generated, kept in the org's secrets"
        );
        assert_eq!(
            how(json!({ "from": "template:postgresql://{{env.DB_USER}}@{{service:postgres.host}}:{{service:postgres.port}}/x" })).unwrap(),
            "built from postgres"
        );
        assert_eq!(
            how(json!({ "from": "service:ui.public_url" })).unwrap(),
            "ui's public URL"
        );
        assert_eq!(
            how(json!({ "from": "service:authrs.internal_url" })).unwrap(),
            "authrs's address"
        );
        assert_eq!(
            how(json!({ "from": "resource:assets.name" })).unwrap(),
            "from the bucket ikit makes"
        );
        assert!(how(json!({ "default": "x" })).is_none());
    }

    #[test]
    fn store_choices_offer_backends_speaking_the_need() {
        let registry = json!([{
            "name": "relay",
            "versions": [{ "id": 1, "spec": { "needs": [
                { "name": "jobs", "apis": ["amqp", "sqs"] },
                { "name": "assets", "api": "s3" },
                { "name": "shared", "use": "sim.jobs" },
                { "name": "nowhere", "api": "amqp" },
            ] } }],
        }]);
        let backends = json!({
            "backends": [
                { "name": "aws-sqs", "api": "sqs" },
                { "name": "nas-sqs", "api": "sqs" },
                { "name": "aws-s3", "api": "s3" },
            ],
            "bindings": [{ "env": "dev", "api": "sqs", "backend": "aws-sqs" }],
        });
        let got = store_choices(&registry, &[json!({ "name": "relay" })], &backends, "dev");
        let needs: Vec<String> = got.iter().map(|s| st(&s["need"])).collect();
        // `use` needs follow their owner; a need no backend speaks isn't offered.
        assert_eq!(needs, ["jobs", "assets"]);
        assert_eq!(got[0]["apis"], "amqp|sqs");
        assert_eq!(got[0]["kind"], "queue");
        let options: Vec<String> = arr(&got[0]["options"])
            .iter()
            .map(|o| st(&o["value"]))
            .collect();
        assert_eq!(options, ["", "aws-sqs", "nas-sqs"]);
        assert_eq!(got[0]["options"][0]["label"], "dev's default: aws-sqs");
        assert_eq!(
            got[1]["options"][0]["label"],
            "dev's default (none bound yet)"
        );
    }
}
