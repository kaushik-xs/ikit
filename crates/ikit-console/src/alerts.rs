//! Alerts (`/alerts`): the console tells a Slack channel (or any webhook) when something
//! starts needing someone and when it's fixed: the problems the Operations page lists
//! (failed deploys, containers that keep restarting or aren't up, targets that don't
//! answer, a full disk), and databases whose newest backup is older than a limit.
//!
//! It only runs while the console does. The settings are kept owner-only in
//! `~/.ikit-console/alerts.json`; the URL is a secret (it lets anyone post), so the page
//! never shows it back. What was sent is kept in memory (the last 50).

use crate::ikit::json_or;
use crate::watch::Watch;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub enabled: bool,
    /// Incoming-webhook URL.
    #[serde(default)]
    pub url: String,
    /// `slack` (`{ text }`) or `json` (`{ event, title, detail, … }`).
    #[serde(default = "slack")]
    pub format: String,
    #[serde(default = "yes")]
    pub problems: bool,
    #[serde(default = "yes")]
    pub resolved: bool,
    #[serde(default = "yes")]
    pub backups: bool,
    /// A database's newest backup older than this is stale.
    #[serde(default = "day")]
    pub backup_hours: u64,
}

fn slack() -> String {
    "slack".into()
}
fn yes() -> bool {
    true
}
fn day() -> u64 {
    26
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: false,
            url: String::new(),
            format: slack(),
            problems: true,
            resolved: true,
            backups: true,
            backup_hours: day(),
        }
    }
}

fn file() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
        .join(".ikit-console/alerts.json")
}

pub fn load() -> Settings {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn store(s: &Settings) -> Result<()> {
    let f = file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    crate::manage::write_private(&f, &serde_json::to_string_pretty(s)?)
}

/// What was sent (or failed to be), newest first.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<Json>>>);

impl Log {
    fn push(&self, title: &str, ok: Result<(), String>) {
        let mut l = self.0.lock().unwrap_or_else(|e| e.into_inner());
        l.insert(
            0,
            json!({
                "at": chrono::Utc::now().to_rfc3339(),
                "title": title,
                "result": if ok.is_ok() { "Sent" } else { "Failed" },
                "error": ok.err().unwrap_or_default(),
            }),
        );
        l.truncate(50);
    }
    pub fn list(&self) -> Vec<Json> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn url_ok(u: &str) -> bool {
    (u.starts_with("https://")
        || u.starts_with("http://localhost")
        || u.starts_with("http://127.0.0.1"))
        && !u.chars().any(char::is_whitespace)
}

/// Posts one message.
async fn post(
    s: &Settings,
    event: &str,
    title: &str,
    detail: &str,
    href: &str,
) -> Result<(), String> {
    if !url_ok(&s.url) {
        return Err("no webhook URL".into());
    }
    let icon = match event {
        "resolved" => "✅",
        "backup" => "🟠",
        "test" => "🔔",
        _ => "🔴",
    };
    let body = if s.format == "json" {
        json!({ "event": event, "title": title, "detail": detail, "link": href, "source": "ikit console" })
    } else {
        let text = if detail.is_empty() {
            format!("{icon} {title}")
        } else {
            format!("{icon} *{title}*\n{detail}")
        };
        json!({ "text": text })
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let r = client
        .post(&s.url)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("the webhook answered {}", r.status()));
    }
    Ok(())
}

pub async fn send(s: &Settings, log: &Log, event: &str, title: &str, detail: &str, href: &str) {
    let r = post(s, event, title, detail, href).await;
    if let Err(e) = &r {
        tracing::warn!("alert not sent: {e}");
    }
    log.push(title, r);
}

/// Databases (workload/service) whose newest backup is older than the limit, in every org.
async fn stale_backups(watch: &Watch, hours: u64) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let now = chrono::Utc::now();
    for w in watch.workloads() {
        let args = [
            "--org",
            w.org.as_str(),
            "--wl",
            w.name.as_str(),
            "backup",
            "list",
        ];
        let list = json_or(&args, json!([])).await;
        let mut newest: BTreeMap<String, chrono::DateTime<chrono::Utc>> = BTreeMap::new();
        for b in list.as_array().into_iter().flatten() {
            let (Some(svc), Some(at)) = (b["service"].as_str(), b["created_at"].as_str()) else {
                continue;
            };
            let Ok(at) = chrono::DateTime::parse_from_rfc3339(at) else {
                continue;
            };
            let at = at.with_timezone(&chrono::Utc);
            let e = newest.entry(svc.to_string()).or_insert(at);
            if at > *e {
                *e = at;
            }
        }
        for (svc, at) in newest {
            let age = (now - at).num_hours();
            if age >= hours as i64 {
                out.insert(
                    format!("{}/{}/{svc}", w.org, w.name),
                    format!("{}: {svc}'s newest backup is {age} h old.", w.short()),
                );
            }
        }
    }
    out
}

/// Watches for changes once a minute (backups every 10 minutes) and posts them.
pub fn spawn(watch: Watch, log: Log) {
    tokio::spawn(async move {
        // What was already wrong when the console started isn't news.
        let mut known: Option<HashSet<String>> = None;
        let mut titles: BTreeMap<String, String> = BTreeMap::new();
        let mut stale: Option<BTreeMap<String, String>> = None;
        let mut tick: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            tick += 1;
            let s = load();
            if !watch.ready() {
                continue;
            }
            let problems = watch.problems();
            let now: HashSet<String> = problems
                .iter()
                .filter_map(|p| p["id"].as_str().map(String::from))
                .collect();
            if let Some(before) = &known
                && s.enabled
            {
                if s.problems {
                    for p in problems
                        .iter()
                        .filter(|p| p["id"].as_str().is_some_and(|i| !before.contains(i)))
                    {
                        let href = p["show"].as_str().unwrap_or("");
                        send(
                            &s,
                            &log,
                            "problem",
                            p["title"].as_str().unwrap_or(""),
                            p["detail"].as_str().unwrap_or(""),
                            href,
                        )
                        .await;
                    }
                }
                if s.resolved {
                    for id in before.difference(&now) {
                        let t = titles.get(id).cloned().unwrap_or_else(|| id.clone());
                        send(&s, &log, "resolved", &format!("Fixed: {t}"), "", "").await;
                    }
                }
            }
            for p in &problems {
                if let (Some(i), Some(t)) = (p["id"].as_str(), p["title"].as_str()) {
                    titles.insert(i.into(), t.into());
                }
            }
            known = Some(now);
            if s.backups && (tick % 10 == 1) {
                let found = stale_backups(&watch, s.backup_hours.max(1)).await;
                if let Some(before) = &stale
                    && s.enabled
                {
                    for (k, t) in &found {
                        if !before.contains_key(k) {
                            send(
                                &s,
                                &log,
                                "backup",
                                t,
                                &format!(
                                    "Back it up from Backups; the limit is {} h.",
                                    s.backup_hours
                                ),
                                "/manage/backups",
                            )
                            .await;
                        }
                    }
                }
                stale = Some(found);
            }
        }
    });
}

/// The settings page's data. The URL is never sent back, only whether one is set.
pub fn page(log: &Log) -> Json {
    let s = load();
    json!({
        "enabled": s.enabled,
        "hasUrl": !s.url.is_empty(),
        "urlHint": s.url.split('/').take(3).collect::<Vec<_>>().join("/"),
        "format": s.format,
        "problems": s.problems,
        "resolved": s.resolved,
        "backups": s.backups,
        "backupHours": s.backup_hours.to_string(),
        "sent": log.list().into_iter().map(|mut e| {
            let at = e["at"].as_str().unwrap_or("").to_string();
            e["when"] = json!(crate::pages::ago(&at));
            e
        }).collect::<Vec<_>>(),
    })
}

#[derive(Deserialize)]
pub struct Save {
    pub enabled: bool,
    /// Blank keeps the URL already set.
    #[serde(default)]
    pub url: String,
    pub format: String,
    pub problems: bool,
    pub resolved: bool,
    pub backups: bool,
    pub backup_hours: String,
    /// Send a test message after saving.
    #[serde(default)]
    pub test: bool,
}

pub async fn save(log: &Log, req: Save) -> Result<String> {
    let mut s = load();
    let url = req.url.trim();
    if !url.is_empty() {
        if !url_ok(url) {
            bail!("the webhook URL must start with https://");
        }
        s.url = url.to_string();
    }
    if req.enabled && s.url.is_empty() {
        bail!("add the webhook URL to turn alerts on");
    }
    if !["slack", "json"].contains(&req.format.as_str()) {
        bail!("pick a format");
    }
    s.enabled = req.enabled;
    s.format = req.format;
    s.problems = req.problems;
    s.resolved = req.resolved;
    s.backups = req.backups;
    s.backup_hours = req
        .backup_hours
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|h| (1..=24 * 60).contains(h))
        .ok_or_else(|| anyhow::anyhow!("hours: a number from 1 to 1440"))?;
    store(&s)?;
    if req.test {
        let r = post(
            &s,
            "test",
            "Test from the ikit console",
            "Alerts reach this channel.",
            "",
        )
        .await;
        log.push("Test from the ikit console", r.clone());
        if let Err(e) = r {
            bail!("saved, but the test didn't arrive: {e}");
        }
        return Ok("Saved, and the test was sent.".into());
    }
    Ok("Saved.".into())
}
