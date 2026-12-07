//! Hardening screens: a workload's Security tab, one service's security page, an env's
//! security defaults, and the Home panel. Read from `ikit svc security` and
//! `ikit env hardening`; changes go through `ikit svc harden` and `ikit env hardening`.

use serde_json::{Value as Json, json};

use crate::ikit::json_or;
use crate::pages::{arr, st};

/// The controls a service is scored on, in order: (check id, label, the fields it reads).
const CONTROLS: &[(&str, &str, &[&str])] = &[
    ("user", "Run as a non-root user", &["user"]),
    (
        "read_only",
        "Read-only root filesystem",
        &["read_only", "tmpfs"],
    ),
    (
        "cap_drop_all",
        "Drop all capabilities",
        &["cap_drop_all", "cap_add"],
    ),
    (
        "no_new_privileges",
        "No new privileges",
        &["no_new_privileges"],
    ),
    ("pids_limit", "Process limit", &["pids_limit"]),
    ("memory", "Memory limit", &["memory"]),
    ("cpus", "CPU limit", &["cpus"]),
    ("logs", "Log rotation", &["log_max_size", "log_max_file"]),
    ("ports", "No port on every interface", &[]),
];

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// A setting as words: `—` when unset.
fn shown(h: &Json, field: &str) -> String {
    match &h[field] {
        Json::Null => "—".into(),
        Json::Bool(b) => if *b { "yes" } else { "no" }.into(),
        Json::Array(a) => a.iter().map(st).collect::<Vec<_>>().join(", "),
        Json::String(v) => v.clone(),
        v => v.to_string(),
    }
}

fn value(h: &Json, fields: &[&str]) -> String {
    let parts: Vec<String> = fields
        .iter()
        .map(|f| shown(h, f))
        .filter(|v| v != "—")
        .collect();
    if parts.is_empty() {
        "—".into()
    } else {
        parts.join(" · ")
    }
}

/// What a service runs with, in a few words (`root, rw fs, default caps, …`).
fn summary(h: &Json) -> String {
    let user = h["user"]
        .as_str()
        .filter(|u| !matches!(*u, "" | "0" | "root"));
    [
        user.map_or("root".to_owned(), |u| format!("user {u}")),
        if h["read_only"] == true {
            "ro fs"
        } else {
            "rw fs"
        }
        .into(),
        if h["cap_drop_all"] == true {
            "caps dropped"
        } else {
            "default caps"
        }
        .into(),
        if h["no_new_privileges"] == true {
            "NNP"
        } else {
            "no NNP"
        }
        .into(),
        if h["memory"].is_null() && h["pids_limit"].is_null() {
            "no limits"
        } else {
            "limits"
        }
        .into(),
    ]
    .join(", ")
}

fn tone(score: u64) -> &'static str {
    match score {
        90.. => "success",
        50.. => "warning",
        _ => "destructive",
    }
}

fn runs_as_root(h: &Json) -> bool {
    h["user"]
        .as_str()
        .is_none_or(|u| matches!(u.split(':').next(), Some("" | "0" | "root")))
}

/// A workload's hardening: its env's profile and each service now and after the next deploy.
pub async fn workload(org: &str, wl: &str) -> Json {
    let r = json_or(&["--org", org, "--wl", wl, "svc", "security"], Json::Null).await;
    if r.is_null() {
        return json!({ "known": false, "services": [] });
    }
    let svcs = arr(&r["services"]);
    let n = svcs.len().max(1) as u64;
    let avg = |k: &str| svcs.iter().map(|s| s[k].as_u64().unwrap_or(0)).sum::<u64>() / n;
    let root_next = svcs.iter().filter(|s| runs_as_root(&s["next"])).count();
    let root_now = svcs.iter().filter(|s| runs_as_root(&s["now"])).count();
    let exposed = svcs.iter().filter(|s| s["exposed"] == true).count();
    let services: Vec<Json> = svcs
        .iter()
        .map(|s| {
            let name = st(&s["service"]);
            let own = arr(&s["own"]).len();
            let (now, next) = (s["score_now"].as_u64().unwrap_or(0), s["score_next"].as_u64().unwrap_or(0));
            json!({
                "name": name, "scoreNow": format!("{now}%"), "scoreNext": format!("{next}%"),
                "toneNow": tone(now), "toneNext": tone(next),
                "root": runs_as_root(&s["next"]), "exposed": s["exposed"],
                "runs": summary(&s["now"]),
                "from": if own == 0 { "inherits the profile".to_owned() } else { format!("{own} set on {name}") },
                "href": format!("/services/security?org={org}&wl={wl}&svc={name}"),
            })
        })
        .collect();
    let (now, next) = (avg("score_now"), avg("score_next"));
    json!({
        "known": true,
        "env": r["env"],
        "profile": r["profile"],
        "profileLabel": cap(&st(&r["profile"])),
        "settings": r["profile_settings"],
        "recommended": [
            "no-new-privileges, so a process can't gain privileges",
            "a limit of 512 processes",
            "log rotation: 10 MB × 3 files",
            "every capability dropped",
            "a read-only root with /tmp in memory",
            "512 MB memory and 1 CPU",
        ],
        "now": format!("{now}%"), "next": format!("{next}%"),
        "toneNow": tone(now), "toneNext": tone(next),
        "nowValue": now, "nextValue": next,
        "rootNow": root_now, "rootNext": root_next, "count": svcs.len(),
        "exposed": exposed,
        "needsAttention": root_now > 0 || now < 50,
        "services": services,
    })
}

/// One service's controls (running now, next deploy, where the value comes from) and its own
/// settings for the form.
pub async fn service(org: &str, wl: &str, svc: &str) -> anyhow::Result<Json> {
    let r = crate::ikit::json(&["--org", org, "--wl", wl, "svc", "security", svc]).await?;
    let s = arr(&r["services"]).first().cloned().unwrap_or(Json::Null);
    let env = st(&r["env"]);
    let profile = cap(&st(&r["profile"]));
    let own: Vec<String> = arr(&s["own"]).iter().map(st).collect();
    let restricted = recommended();
    let checks = arr(&s["checks"]);
    let mut changes = 0;
    let controls: Vec<Json> = CONTROLS
        .iter()
        .map(|(id, label, fields)| {
            let pass = checks.iter().find(|c| c["id"] == *id).is_some_and(|c| c["pass"] == true);
            let (now, next) = if *id == "ports" {
                let v = if s["exposed"] == true { "published on every interface" } else { "none on every interface" };
                (v.to_owned(), v.to_owned())
            } else {
                (value(&s["now"], fields), value(&s["next"], fields))
            };
            let now_pass = *id == "ports" && s["exposed"] != true
                || (*id != "ports" && now != "—" && !(*id == "user" && runs_as_root(&s["now"])));
            let changed = now != next;
            changes += usize::from(changed);
            let below = *id != "ports" && *id != "user" && !pass && value(&restricted, fields) != "—";
            let from = if *id == "ports" {
                "Network tab".to_owned()
            } else if fields.iter().any(|f| own.iter().any(|o| o == f)) {
                format!("Set on {svc}")
            } else if next != "—" {
                format!("{env} · {profile}")
            } else {
                "not set".to_owned()
            };
            json!({
                "id": id, "label": label, "now": now, "next": next,
                "nowMark": if now_pass { "✓" } else { "✕" }, "nextMark": if pass { "✓" } else { "✕" },
                "badge": if changed { "changes" } else if below { "below recommended" } else { "" },
                "badgeTone": if changed { "info" } else { "warning" },
                "from": from,
            })
        })
        .collect();
    let (now, next) = (
        s["score_now"].as_u64().unwrap_or(0),
        s["score_next"].as_u64().unwrap_or(0),
    );
    let mine = |f: &str| own.iter().any(|o| o == f);
    let field = |f: &str| {
        json!({
            "own": mine(f),
            "value": if mine(f) { form_value(&s["next"][f]) } else { String::new() },
            "profile": shown(&r["profile_settings"], f),
            "source": if mine(f) { format!("Set on {svc}") } else { format!("From {env} · {profile}") },
        })
    };
    Ok(json!({
        "org": org, "svc": svc, "env": env, "profile": profile,
        "wl": { "name": wl },
        "crumbs": [
            { "label": "Workloads", "href": "/workloads" },
            { "label": wl, "href": format!("/workloads/{wl}?org={org}&openTab=security") },
            { "label": format!("Security of {svc}") },
        ],
        "scoreNow": now, "scoreNext": next, "toneNow": tone(now), "toneNext": tone(next),
        "changes": changes,
        "controls": controls,
        "fields": {
            "user": field("user"), "read_only": field("read_only"), "tmpfs": field("tmpfs"),
            "cap_drop_all": field("cap_drop_all"), "cap_add": field("cap_add"),
            "no_new_privileges": field("no_new_privileges"), "pids_limit": field("pids_limit"),
            "memory": field("memory"), "cpus": field("cpus"),
            "log_max_size": field("log_max_size"), "log_max_file": field("log_max_file"),
        },
    }))
}

/// A setting as the form shows it: what `ikit svc harden` takes back (`true`, `a, b`, `512`).
fn form_value(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => s.clone(),
        Json::Array(a) => a.iter().map(st).collect::<Vec<_>>().join(", "),
        v => v.to_string(),
    }
}

/// The restricted profile's settings, as ikit defines them.
fn recommended() -> Json {
    json!({
        "no_new_privileges": true, "pids_limit": 512, "log_max_size": "10m", "log_max_file": 3,
        "cap_drop_all": true, "read_only": true, "tmpfs": ["/tmp"], "memory": "512M", "cpus": "1.0",
    })
}

/// Every env's profile and settings side by side, for one env's defaults page, plus which
/// services of `env` set their own.
pub async fn env(org: &str, env: &str, workloads: &[String]) -> Json {
    let all = json_or(&["--org", org, "env", "hardening"], json!([])).await;
    let envs = arr(&all);
    let me = envs
        .iter()
        .find(|e| e["env"] == env)
        .cloned()
        .unwrap_or(Json::Null);
    let rows: Vec<Json> = CONTROLS
        .iter()
        .filter(|(id, ..)| *id != "ports")
        .map(|(id, label, fields)| {
            let mut row =
                json!({ "id": id, "label": label, "here": value(&me["settings"], fields) });
            for e in &envs {
                row[st(&e["env"])] = json!(value(&e["settings"], fields));
            }
            row
        })
        .collect();
    let mut own = Vec::new();
    for wl in workloads {
        let r = json_or(&["--org", org, "--wl", wl, "svc", "security"], Json::Null).await;
        for s in arr(&r["services"]) {
            let fields: Vec<String> = arr(&s["own"])
                .iter()
                .map(|f| format!("{} {}", st(f), shown(&s["next"], &st(f))))
                .collect();
            if !fields.is_empty() {
                own.push(json!({ "id": format!("{wl}/{}", st(&s["service"])), "workload": wl, "service": s["service"], "fields": fields.join(", ") }));
            }
        }
    }
    json!({
        "org": org, "env": env,
        "profile": me["profile"], "locked": me["locked"],
        "envs": envs.iter().map(|e| json!({ "env": e["env"], "profile": cap(&st(&e["profile"])) })).collect::<Vec<_>>(),
        "envNames": envs.iter().map(|e| e["env"].clone()).collect::<Vec<_>>(),
        "rows": rows,
        "own": own,
        "profileOptions": [
            { "value": "off", "label": "Off · Docker's defaults (today)", "disabled": me["locked"] == true },
            { "value": "baseline", "label": "Baseline · no-new-privileges, a process limit, log rotation", "disabled": me["locked"] == true },
            { "value": "restricted", "label": "Restricted · also every capability dropped, a read-only root, memory and CPU limits" },
            { "value": "custom", "label": "Custom · config.yaml hardening.custom", "disabled": me["locked"] == true },
        ],
        "crumbs": [
            { "label": "Environments", "href": "/environments" },
            { "label": env },
            { "label": "Security defaults" },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_and_values_read_like_the_mock() {
        let none = json!({});
        assert_eq!(
            summary(&none),
            "root, rw fs, default caps, no NNP, no limits"
        );
        let h = json!({ "user": "101", "read_only": true, "tmpfs": ["/tmp", "/var/run"], "pids_limit": 512 });
        assert_eq!(summary(&h), "user 101, ro fs, default caps, no NNP, limits");
        assert_eq!(value(&h, &["read_only", "tmpfs"]), "yes · /tmp, /var/run");
        assert_eq!(value(&h, &["pids_limit"]), "512");
        assert_eq!(value(&none, &["memory"]), "—");
        assert!(runs_as_root(&json!({ "user": "0:0" })));
    }
}
