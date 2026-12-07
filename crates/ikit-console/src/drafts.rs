//! Drafts of Create a workload: the plain values typed in its Values step, kept so a long
//! form can be left and picked up again. One draft per set of picks (org, env, target,
//! services, named instances, name), in `~/.ikit-console/workload-drafts.json`
//! (owner-only). Values are kept by service and key, not by form slot, so a registry edit
//! since can't put one under another variable. Its secrets aren't in that file: they go in
//! the org's encrypted secrets file (the env's own when it has one), through
//! `ikit org secrets draft-put`, and come back only to a POST, never in a page.

use anyhow::Result;
use serde_json::{Value as Json, json};
use std::path::PathBuf;
use std::sync::Mutex;

/// The most drafts kept; the oldest go first.
const MAX: usize = 50;

/// Reads and writes of the file, one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn file() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
        .join(".ikit-console/workload-drafts.json")
}

fn load() -> Vec<Json> {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<Json>>(&s).ok())
        .unwrap_or_default()
}

fn store(all: &[Json]) -> Result<()> {
    let f = file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    crate::manage::write_private(&f, &serde_json::to_string_pretty(all)?)
}

/// What a draft is found by: the picks, with the services in any order.
pub fn key(
    org: &str,
    env: &str,
    target: &str,
    services: &[String],
    instances: &str,
    name: &str,
) -> String {
    let mut s: Vec<&str> = services.iter().map(String::as_str).collect();
    s.sort_unstable();
    s.dedup();
    format!("{org}|{env}|{target}|{}|{instances}|{name}", s.join(","))
}

/// A draft's id in the org's secrets (`ikit org secrets draft-put --id`): its key, hashed.
pub fn id(key: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(key.as_bytes())
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The ikit arguments for a draft's secrets: `draft-put`, `draft-get` or `draft-rm`.
pub fn secrets_args(draft: &Json, what: &str) -> Vec<String> {
    let s = |k: &str| draft[k].as_str().unwrap_or_default().to_string();
    vec![
        "--org".into(),
        s("org"),
        "org".into(),
        "secrets".into(),
        what.into(),
        "--env".into(),
        s("env"),
        "--id".into(),
        id(&s("key")),
    ]
}

/// How many secrets `draft` keeps in the org's secrets file.
pub fn secret_count(draft: &Json) -> u64 {
    draft["secrets"].as_u64().unwrap_or(0)
}

/// Where a value is kept in a draft.
pub fn slot_id(service: &str, key: &str) -> String {
    format!("{service}/{key}")
}

pub fn find(key: &str) -> Option<Json> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load().into_iter().find(|d| d["key"] == key)
}

/// The org's drafts, newest first.
pub fn of_org(org: &str) -> Vec<Json> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load().into_iter().filter(|d| d["org"] == org).collect()
}

/// Keeps `draft` (it has its `key`), in place of an earlier one of the same picks.
pub fn save(mut draft: Json) -> Result<Json> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    draft["saved"] = json!(chrono::Utc::now().to_rfc3339());
    let mut all = load();
    all.retain(|d| d["key"] != draft["key"]);
    all.insert(0, draft.clone());
    all.truncate(MAX);
    store(&all)?;
    Ok(draft)
}

/// Forgets the draft of `key`; nothing to forget is fine.
pub fn remove(key: &str) -> Result<()> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load();
    let before = all.len();
    all.retain(|d| d["key"] != key);
    if all.len() != before {
        store(&all)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_ignores_service_order() {
        let a = key("o", "prod", "t", &["b".into(), "a".into()], "", "");
        let b = key(
            "o",
            "prod",
            "t",
            &["a".into(), "b".into(), "a".into()],
            "",
            "",
        );
        assert_eq!(a, b);
        assert_ne!(a, key("o", "dev", "t", &["a".into(), "b".into()], "", ""));
    }
}
