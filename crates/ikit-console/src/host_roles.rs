//! A target's host roles (`/targets/roles`): pick the roles built into ikit (Docker, ufw,
//! fail2ban, tools), set their values, check what would run, then set the host up as a job
//! (`ikit target prepare`). What the org picked and every run come from its state.

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::ikit::json_or;
use crate::jobs::Jobs;
use crate::pages::{ago, arr, st};

/// Value fields on the form (state keys `v0`…).
pub const MAX_VALUES: usize = 10;

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn state_label(s: &Json) -> &'static str {
    match s.as_str() {
        Some("installed") => "Installed",
        Some("missing") => "Missing",
        _ => "Unknown",
    }
}

pub async fn page(org: &str, name: &str) -> Json {
    let a = ["--org", org, "target", "roles", name];
    let h = [
        "--org",
        org,
        "target",
        "role-history",
        name,
        "--limit",
        "100",
    ];
    let (roles, history) = tokio::join!(json_or(&a, Json::Null), json_or(&h, json!([])));
    let mut rows = Vec::new();
    let mut values = Vec::new();
    let mut selected = Vec::new();
    for r in arr(&roles["roles"]) {
        let role = st(&r["name"]);
        if r["selected"] == true {
            selected.push(json!(role));
        }
        let last = &r["last_run"];
        rows.push(json!({
            "name": role,
            "description": r["description"],
            "state": state_label(&r["state"]),
            "picked": if r["selected"] == true { "Picked" } else { "" },
            "removable": r["removable"] == true,
            "last": if last.is_null() {
                "never".to_string()
            } else {
                format!("{} {} {}", st(&last["action"]), st(&last["result"]), ago(&st(&last["ran_at"])))
            },
            "lastBad": last["result"] == "failed",
        }));
        for p in arr(&r["params"]) {
            values.push(json!({
                "key": format!("{role}.{}", st(&p["name"])),
                "role": role,
                "label": format!("{role} · {}", st(&p["name"])),
                "description": st(&p["description"]),
                "default": st(&p["default"]),
                "value": p["value"].as_str().unwrap_or(""),
                // A value with choices is a dropdown; blank until one is chosen.
                "choice": !arr(&p["choices"]).is_empty(),
                "options": std::iter::once(json!({ "value": "", "label": "Choose…" }))
                    .chain(arr(&p["choices"]).iter().map(|c| json!({ "value": c, "label": c })))
                    .collect::<Vec<_>>(),
            }));
        }
    }
    values.truncate(MAX_VALUES);
    // Each value field starts at what the role last ran with (the screen's state reads plain
    // names only).
    let inits: Vec<(String, Json)> = (0..MAX_VALUES)
        .map(|i| {
            let v = values
                .get(i)
                .map_or("", |v| v["value"].as_str().unwrap_or(""));
            (format!("init{i}"), json!(v))
        })
        .collect();
    let history: Vec<Json> = arr(&history)
        .iter()
        .map(|h| {
            json!({
                "id": h["id"],
                "role": h["role"],
                "action": h["action"],
                "result": crate::pages::status_label(&st(&h["result"])),
                "by": h["ran_by"],
                "when": ago(&st(&h["ran_at"])),
                "error": h["error"].as_str().unwrap_or(""),
                "output": h["output_tail"].as_str().unwrap_or(""),
            })
        })
        .collect();
    let host = &roles["host"];
    let mut page = json!({
        "org": org,
        "target": name,
        "error": if roles.is_null() { json!(format!("couldn't read the host roles of {name}")) } else { Json::Null },
        "problem": roles["problem"],
        "os": host["os"].as_str().unwrap_or(""),
        "loginUser": host["login_user"].as_str().unwrap_or(""),
        "root": host["root"] == true,
        "rows": rows,
        "selected": selected,
        "values": values,
        "valueCount": values.len(),
        "history": history,
        "crumbs": [ { "label": "Targets", "href": format!("/targets?org={org}") }, { "label": name }, { "label": "Host roles" } ],
    });
    if let Json::Object(m) = &mut page {
        m.extend(inits);
    }
    page
}

#[derive(Deserialize, serde::Serialize)]
pub struct Prepare {
    pub org: String,
    pub target: String,
    /// Comma-separated role names.
    pub roles: String,
    /// `install` (skip what the host has), `force` (run them again) or `remove`.
    #[serde(default)]
    pub mode: String,
    /// `role.PARAM` keys, in the order of the form's value fields.
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub values: Vec<String>,
    /// Only check the host and show what would run.
    #[serde(default)]
    pub dry: bool,
}

pub async fn start(jobs: &Jobs, key: u64, req: Prepare) -> Result<u64> {
    if !name_ok(&req.org) || !name_ok(&req.target) {
        bail!("pick a target");
    }
    let roles: Vec<String> = req
        .roles
        .split(',')
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    if roles.is_empty() {
        bail!("pick at least one role in the table");
    }
    if let Some(r) = roles.iter().find(|r| !name_ok(r)) {
        bail!("no role {r}");
    }
    let mut flags: Vec<String> = vec![format!("--roles={}", roles.join(","))];
    // Only the values of picked roles go; a blank keeps the saved value or the default.
    for (k, v) in req.keys.iter().zip(&req.values).take(MAX_VALUES) {
        let v = v.trim();
        let Some((role, param)) = k.split_once('.') else {
            continue;
        };
        if v.is_empty() || !roles.iter().any(|r| r == role) || !name_ok(param) {
            continue;
        }
        if v.chars().any(char::is_control) {
            bail!("{k} has a control character");
        }
        flags.push(format!("--param={k}={v}"));
    }
    match req.mode.as_str() {
        "" | "install" => {}
        "force" => flags.push("--force".into()),
        "remove" => flags.push("--remove".into()),
        m => bail!("unknown mode {m}"),
    }
    let args = |extra: &str| -> Vec<String> {
        let mut a = vec![
            "--org".into(),
            req.org.clone(),
            "target".into(),
            "prepare".into(),
            req.target.clone(),
        ];
        a.extend(flags.iter().cloned());
        a.push(extra.into());
        a
    };
    let check = args("--dry-run");
    let run = args("-y");
    let dry = req.dry;
    let verb = if req.mode == "remove" {
        "Remove"
    } else {
        "Set up"
    };
    let title = if dry {
        format!("Check {} on {}", roles.join(", "), req.target)
    } else {
        format!("{verb} {} on {}", roles.join(", "), req.target)
    };
    let steps: &[&str] = if dry {
        &["What would run"]
    } else {
        &["What would run", verb]
    };
    let (org, target) = (req.org.clone(), req.target.clone());
    let verb = verb.to_string();
    Ok(
        jobs.start(key, &title, "host-roles", steps, move |ctx| async move {
            ctx.step("What would run");
            let c: Vec<&str> = check.iter().map(String::as_str).collect();
            ctx.ikit(&c).await?;
            if !dry {
                ctx.step(&verb);
                let r: Vec<&str> = run.iter().map(String::as_str).collect();
                ctx.ikit(&r).await?;
            }
            ctx.link(
                "Back to the host roles",
                format!("/targets/roles?org={org}&name={target}"),
            );
            Ok(())
        }),
    )
}
