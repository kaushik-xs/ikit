//! The script editor (`/scripts/edit`): a script of the org's library, its whole file
//! (the `# ikit:` header says its name, where it runs and its params), edited in the
//! browser and saved with `ikit script add`. The file is written to
//! `~/.ikit-console/scripts/<org>/<name>.<ext>` (owner-only), or, when asked, back to the
//! file it was last added from, so a script kept in a repo stays the same as the org's.

use crate::jobs::Jobs;
use crate::{ikit, manage, pages};
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};

/// Languages, with the extension `ikit script add` reads the interpreter from
/// (`.sql`, else the `#!` line).
const LANGS: &[(&str, &str, &str)] = &[
    ("sh", "sh", "Shell (sh)"),
    ("bash", "sh", "Bash"),
    ("python3", "py", "Python 3"),
    ("sql", "sql", "SQL"),
];

fn ext(interpreter: &str) -> &'static str {
    LANGS
        .iter()
        .find(|(i, _, _)| *i == interpreter)
        .map_or("sh", |(_, e, _)| e)
}

/// A new script's file: the header with what ikit needs, and a body to replace.
fn template(interpreter: &str) -> String {
    match interpreter {
        "sql" => "-- ikit:\n--   name: my-script\n--   description: What it does\n--   runs_on: service:postgres\n--\n-- Runs inside the database service, in its database (or --database).\nSELECT now();\n".into(),
        "python3" => "#!/usr/bin/env python3\n# ikit:\n#   name: my-script\n#   description: What it does\n#   runs_on: target\n#   params:\n#     PGHOST: service.postgres.host\n#   timeout: 600\n#\nimport os\nprint(\"host:\", os.environ[\"PGHOST\"])\n".into(),
        "bash" => "#!/usr/bin/env bash\n# ikit:\n#   name: my-script\n#   description: What it does\n#   runs_on: target\n#   params:\n#     PGPASSWORD: service.postgres.env.POSTGRES_PASSWORD\n#     PGUSER: { from: service.postgres.env.POSTGRES_USER, default: postgres }\n#   timeout: 600\n#\n# A normal comment ends the header.\nset -euo pipefail\ndc() { docker compose -p \"$IKIT_WORKLOAD\" -f compose.yaml -f secrets.compose.yaml \"$@\"; }\necho \"running in $IKIT_WORKLOAD\"\n".into(),
        _ => "#!/bin/sh\n# ikit:\n#   name: my-script\n#   description: What it does\n#   runs_on: service:postgres\n#   params:\n#     PGUSER: { from: service.postgres.env.POSTGRES_USER, default: postgres }\n#   timeout: 300\n#\n# A normal comment ends the header.\nset -eu\npsql -X -v ON_ERROR_STOP=1 -d postgres -c 'select version()'\n".into(),
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

/// Where the console keeps the files it adds scripts from.
fn console_file(org: &str, name: &str, interpreter: &str) -> PathBuf {
    home()
        .join(".ikit-console/scripts")
        .join(org)
        .join(format!("{name}.{}", ext(interpreter)))
}

/// Whether the file a script was added from can be written back: it exists, is a plain
/// file, and isn't one the console wrote itself.
fn writable_source(source: &str) -> bool {
    let p = Path::new(source);
    !source.is_empty()
        && !p.starts_with(home().join(".ikit-console"))
        && p.is_file()
        && std::fs::OpenOptions::new().append(true).open(p).is_ok()
}

pub async fn page(wanted: Option<&str>, name: Option<&str>, lang: Option<&str>) -> Result<Json> {
    let orgs = pages::orgs_list().await?;
    let org = pages::pick_org(&orgs, wanted)
        .ok_or_else(|| anyhow!("no org yet: create one on the Orgs page"))?;
    let list = ikit::json(&["--org", &org, "script", "list"]).await?;
    let names: Vec<String> = list
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let workloads: Vec<Json> = ikit::json_or(&["--org", &org, "wl", "list"], json!([]))
        .await
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|w| json!({ "value": w["name"], "label": w["name"] }))
        .collect();
    let langs: Vec<Json> = LANGS
        .iter()
        .map(|(v, _, l)| json!({ "value": v, "label": l }))
        .collect();
    let base = json!({
        "org": org,
        "orgOptions": pages::org_options(&orgs),
        "langOptions": langs,
        "taken": names,
        "workloads": workloads,
        "crumbs": [
            { "label": "Scripts", "href": format!("/manage/scripts?org={org}") },
            { "label": name.filter(|n| !n.is_empty()).unwrap_or("New script") },
        ],
        "firstWorkload": workloads.first().map(|w| w["value"].clone()).unwrap_or(json!("")),
    });
    let mut d = base;
    match name.filter(|n| !n.is_empty()) {
        Some(n) => {
            let s = list
                .as_array()
                .and_then(|a| a.iter().find(|s| s["name"] == n))
                .cloned()
                .ok_or_else(|| anyhow!("not found: no script {n} in {org}"))?;
            let source = s["source"].as_str().unwrap_or("").to_string();
            // The whole file as it was added, header included (what `script export` prints).
            let body = s["body"].as_str().unwrap_or("").to_string();
            let interp = s["interpreter"].as_str().unwrap_or("sh");
            let hooks: Vec<String> = hooks_using(&org, n).await;
            // Saved versions, newest (the current one) first; older ikits have none.
            let versions: Vec<Json> = ikit::json_or(&["--org", &org, "script", "versions", n, "--limit", "30"], json!([]))
                .await
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let when = pages::ago(v["saved_at"].as_str().unwrap_or(""));
                    let by = v["saved_by"].as_str().filter(|b| !b.is_empty()).unwrap_or("someone");
                    json!({
                        "id": v["id"],
                        "current": i == 0,
                        "label": if i == 0 { format!("Current · {when}") } else { format!("{when} · {by}") },
                        "when": when,
                        "by": by,
                        "lines": v["body"].as_str().map_or(0, |b| b.lines().count()),
                        "checksum": v["checksum"].as_str().unwrap_or("").chars().take(12).collect::<String>(),
                        "body": v["body"],
                    })
                })
                .collect();
            let m = d.as_object_mut().expect("object");
            m.insert("isNew".into(), json!(false));
            m.insert("name".into(), json!(n));
            m.insert("interpreter".into(), json!(interp));
            m.insert(
                "langLabel".into(),
                json!(LANGS.iter().find(|l| l.0 == interp).map_or(interp, |l| l.2)),
            );
            m.insert("body".into(), json!(body));
            m.insert("description".into(), s["description"].clone());
            m.insert("runsOn".into(), s["runs_on"].clone());
            m.insert("source".into(), json!(source));
            m.insert("canWriteSource".into(), json!(writable_source(&source)));
            m.insert(
                "updated".into(),
                json!(pages::ago(s["updated_at"].as_str().unwrap_or(""))),
            );
            m.insert(
                "checksum".into(),
                json!(
                    s["checksum"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(12)
                        .collect::<String>()
                ),
            );
            m.insert("hooks".into(), json!(hooks.join(", ")));
            m.insert("versions".into(), json!(versions));
            m.insert(
                "params".into(),
                json!(
                    s["spec"]["params"]
                        .as_array()
                        .map(|p| p
                            .iter()
                            .map(|x| json!({
                                "name": x["name"],
                                "from": x["from"].as_str().or(x["value"].as_str()).unwrap_or(""),
                                "default": x["default"].as_str().unwrap_or(""),
                            }))
                            .collect::<Vec<_>>())
                        .unwrap_or_default()
                ),
            );
        }
        None => {
            let interp = lang
                .filter(|l| LANGS.iter().any(|x| x.0 == *l))
                .unwrap_or("bash");
            let m = d.as_object_mut().expect("object");
            m.insert("isNew".into(), json!(true));
            m.insert("name".into(), json!(""));
            m.insert("interpreter".into(), json!(interp));
            m.insert("langLabel".into(), json!(""));
            m.insert("body".into(), json!(template(interp)));
            m.insert(
                "templates".into(),
                json!(
                    LANGS
                        .iter()
                        .map(|(i, _, _)| (i.to_string(), json!(template(i))))
                        .collect::<serde_json::Map<String, Json>>()
                ),
            );
            m.insert("description".into(), json!(""));
            m.insert("runsOn".into(), json!(""));
            m.insert("source".into(), json!(""));
            m.insert("canWriteSource".into(), json!(false));
            m.insert("hooks".into(), json!(""));
            m.insert("versions".into(), json!([]));
            m.insert("params".into(), json!([]));
        }
    }
    Ok(d)
}

/// Hooks of the org's workloads that run this script.
async fn hooks_using(org: &str, script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let wls = ikit::json_or(&["--org", org, "wl", "list"], json!([])).await;
    for w in wls.as_array().cloned().unwrap_or_default() {
        let wl = w["name"].as_str().unwrap_or("").to_string();
        let hooks = ikit::json_or(&["--org", org, "--wl", &wl, "hook", "list"], json!([])).await;
        for h in hooks.as_array().cloned().unwrap_or_default() {
            let uses = h["script"] == script
                || h["spec"]["script"] == script
                || h["kind"] == "script" && h["target"] == script;
            if uses {
                out.push(format!("{} ({wl})", h["name"].as_str().unwrap_or("")));
            }
        }
    }
    out
}

#[derive(Deserialize, serde::Serialize)]
pub struct Save {
    pub org: String,
    /// The script's name: a new one's, or the one being edited.
    pub name: String,
    #[serde(default)]
    pub is_new: bool,
    pub body: String,
    #[serde(default)]
    pub interpreter: String,
    /// Also write the file it was added from.
    #[serde(default)]
    pub write_source: bool,
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

pub async fn save(jobs: &Jobs, key: u64, req: Save) -> Result<u64> {
    if !name_ok(&req.org) {
        bail!("pick an org");
    }
    if !name_ok(&req.name) {
        bail!("the name takes letters, digits, '-', '_' and '.'");
    }
    if req.body.trim().is_empty() {
        bail!("the script is empty");
    }
    if req.body.len() > 512 * 1024 {
        bail!("the script is over 512 KB");
    }
    let list = ikit::json(&["--org", &req.org, "script", "list"]).await?;
    let existing = list
        .as_array()
        .and_then(|a| a.iter().find(|s| s["name"] == req.name.as_str()))
        .cloned();
    if req.is_new && existing.is_some() {
        bail!(
            "{} already has a script named {}: open it to edit it",
            req.org,
            req.name
        );
    }
    if !req.is_new && existing.is_none() {
        bail!("{} has no script {} any more", req.org, req.name);
    }
    let interp = match &existing {
        Some(s) => s["interpreter"].as_str().unwrap_or("sh").to_string(),
        None if LANGS.iter().any(|l| l.0 == req.interpreter) => req.interpreter.clone(),
        None => bail!("pick a language"),
    };
    let source = existing
        .as_ref()
        .and_then(|s| s["source"].as_str())
        .unwrap_or("")
        .to_string();
    let file = if req.write_source {
        if !writable_source(&source) {
            bail!("the file it was added from ({source}) can't be written");
        }
        PathBuf::from(&source)
    } else {
        console_file(&req.org, &req.name, &interp)
    };
    let title = if req.is_new {
        format!("Add script {}", req.name)
    } else {
        format!("Save script {}", req.name)
    };
    let back = format!("/scripts/edit?org={}&name={}", req.org, req.name);
    let id = jobs.start(
        key,
        &title,
        "script",
        &["Write the file", "Add it to the org", "Check it"],
        move |ctx| async move {
            ctx.about(&req.org, "");
            ctx.step("Write the file");
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
                #[cfg(unix)]
                if dir.starts_with(home().join(".ikit-console")) {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                }
            }
            if req.write_source {
                std::fs::write(&file, &req.body)?;
            } else {
                manage::write_private(&file, &req.body)?;
            }
            ctx.info(format!("wrote {}", file.display()));
            ctx.step("Add it to the org");
            let path = file.to_string_lossy().into_owned();
            // --name keeps it this script even if the header names another.
            ctx.ikit(&[
                "--org", &req.org, "script", "add", &path, "--name", &req.name,
            ])
            .await?;
            ctx.step("Check it");
            ctx.ikit(&["--org", &req.org, "script", "show", &req.name])
                .await?;
            ctx.link("Back to the script", back);
            ctx.link("Scripts", format!("/manage/scripts?org={}", req.org));
            Ok(())
        },
    );
    Ok(id)
}
