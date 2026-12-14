//! Env history: every change to env, at both levels, with who made it and when.
//!
//! - an environment's: a value a workload service sets (`svc set`, `svc env-restore`),
//!   plain or secret;
//! - the image's: a var a registry version declares, its kind and default (`registry
//!   version set`).
//!
//! A secret's value is never kept: only that it was set, changed, generated or unset.
//! One action (an import of several vars, one version and every later one) shares a
//! `batch`, so it reads, and is undone, as one.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::registry::EnvVar;

string_enum! {
    "env change",
    /// What happened to one var.
    pub enum EnvChangeKind {
        /// An environment gave it a value, or another one.
        Set => "set",
        /// An environment's value was removed (the image's default, if any, applies again).
        Unset => "unset",
        /// ikit generated a secret's value.
        Generated => "generated",
        /// The image started declaring it.
        Declared => "declared",
        /// The image changed how it declares it (kind, default, description …).
        Changed => "changed",
        /// The image stopped declaring it.
        Removed => "removed",
        /// Its value left ikit in a `.env` with the secrets (`svc env --secrets`).
        Exported => "exported",
    }
}

/// A change to record. Environment level when `workload` is given, else the image's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvChangeEntry {
    pub workload: Option<String>,
    /// The workload's service; `None` at the image level.
    pub service: Option<String>,
    pub registry: String,
    /// The registry version it was on (environment) or that changed (image).
    pub version: String,
    pub name: String,
    pub change: EnvChangeKind,
    pub secret: bool,
    /// Before and after: an environment's values, an image's defaults. Always `None` for
    /// secrets.
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    /// What else changed, in words, e.g. `optional → required`.
    pub detail: Option<String>,
}

/// A recorded change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvChangeRecord {
    pub id: i64,
    pub batch: String,
    /// `None`: the image's.
    pub workload: Option<String>,
    pub service: Option<String>,
    pub registry: String,
    pub version: String,
    pub name: String,
    pub change: EnvChangeKind,
    pub secret: bool,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub detail: Option<String>,
    /// Who made it, e.g. `cli:alice`, `console:alice`.
    pub actor: String,
    pub at: DateTime<Utc>,
}

/// How one var differs between two states of the same env (an environment's values, or
/// an image's declarations).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvDiff {
    pub name: String,
    pub change: EnvChangeKind,
    pub secret: bool,
    /// Plain values (or defaults) only.
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub detail: Option<String>,
}

impl EnvDiff {
    fn new(name: &str, change: EnvChangeKind, secret: bool) -> Self {
        Self {
            name: name.to_owned(),
            change,
            secret,
            old_value: None,
            new_value: None,
            detail: None,
        }
    }
}

/// Which changes to list, newest first.
#[derive(Debug, Clone, Default)]
pub struct EnvHistoryQuery<'a> {
    /// One environment's (with `service`), else every level's.
    pub workload: Option<&'a str>,
    pub service: Option<&'a str>,
    /// One registry service's: its image changes and every environment's values of it.
    pub registry: Option<&'a str>,
    /// Only the image's changes (no environment's).
    pub image_only: bool,
    pub name: Option<&'a str>,
    /// Only changes from this one on (by id), for undoing.
    pub since_id: Option<i64>,
    pub limit: i64,
}

/// The value changes between an environment's `old` and `new` env (plain values, then
/// secrets by name). `generated` names secrets ikit made rather than someone gave.
pub fn service_changes(
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
    old_secrets: &[String],
    new_secrets: &[String],
    changed_secrets: &[String],
    generated: &[String],
) -> Vec<EnvDiff> {
    let mut out = Vec::new();
    let names: std::collections::BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    for n in names {
        match (old.get(n), new.get(n)) {
            (a, Some(b)) if a != Some(b) => out.push(EnvDiff {
                old_value: a.cloned(),
                new_value: Some(b.clone()),
                ..EnvDiff::new(n, EnvChangeKind::Set, false)
            }),
            (Some(a), None) => out.push(EnvDiff {
                old_value: Some(a.clone()),
                ..EnvDiff::new(n, EnvChangeKind::Unset, false)
            }),
            _ => {}
        }
    }
    let secrets: std::collections::BTreeSet<&String> =
        old_secrets.iter().chain(new_secrets).collect();
    for n in secrets {
        let (was, is) = (old_secrets.contains(n), new_secrets.contains(n));
        let kind = if was && !is {
            EnvChangeKind::Unset
        } else if generated.contains(n) {
            EnvChangeKind::Generated
        } else if !was || changed_secrets.contains(n) {
            EnvChangeKind::Set
        } else {
            continue;
        };
        out.push(EnvDiff::new(n, kind, true));
    }
    out
}

/// How an image's declaration of a var changed, in words: `None` when it didn't.
pub fn declaration_change(old: &EnvVar, new: &EnvVar) -> Option<String> {
    let mut parts = Vec::new();
    let (was, is) = (kind_words(old), kind_words(new));
    if was != is {
        parts.push(format!("{was} → {is}"));
    }
    if old.default != new.default {
        if old.secret || new.secret {
            parts.push("default changed".to_string());
        } else {
            let d = |v: &Option<String>| v.clone().unwrap_or_else(|| "none".into());
            parts.push(format!("default {} → {}", d(&old.default), d(&new.default)));
        }
    }
    if old.allowed != new.allowed {
        parts.push("allowed values changed".to_string());
    }
    if old.from != new.from && old.from.is_some() && new.from.is_some() {
        parts.push("source changed".to_string());
    }
    if old.description != new.description {
        parts.push("description changed".to_string());
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// The declaration changes between two states of an image's env (one version, before and
/// after): old and new values are the defaults of plain vars.
pub fn image_changes(old: &[EnvVar], new: &[EnvVar]) -> Vec<EnvDiff> {
    let mut out = Vec::new();
    let plain = |e: &EnvVar| if e.secret { None } else { e.default.clone() };
    for n in new {
        match old.iter().find(|o| o.name == n.name) {
            None => out.push(EnvDiff {
                new_value: plain(n),
                detail: Some(kind_words(n)),
                ..EnvDiff::new(&n.name, EnvChangeKind::Declared, n.secret)
            }),
            Some(o) => {
                if let Some(detail) = declaration_change(o, n) {
                    out.push(EnvDiff {
                        old_value: plain(o),
                        new_value: plain(n),
                        detail: Some(detail),
                        ..EnvDiff::new(&n.name, EnvChangeKind::Changed, n.secret || o.secret)
                    });
                }
            }
        }
    }
    for o in old.iter().filter(|o| !new.iter().any(|n| n.name == o.name)) {
        out.push(EnvDiff {
            old_value: plain(o),
            ..EnvDiff::new(&o.name, EnvChangeKind::Removed, o.secret)
        });
    }
    out
}

/// A var's kind in words: `optional`, `required secret`, `generated` …
fn kind_words(e: &EnvVar) -> String {
    let k = if e.generate.is_some() {
        "generated"
    } else if e.from.is_some() {
        "filled at deploy"
    } else if e.required {
        "required"
    } else {
        "optional"
    };
    if e.secret && e.generate.is_none() {
        format!("{k} secret")
    } else {
        k.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str) -> EnvVar {
        EnvVar {
            name: name.into(),
            required: false,
            secret: false,
            default: None,
            allowed: vec![],
            from: None,
            when: None,
            description: None,
            generate: None,
            ask: None,
            ask_key: None,
            ask_scope: None,
            keep: false,
        }
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn service_changes_never_carry_a_secret_value() {
        let old = map(&[("LOG_LEVEL", "info"), ("GONE", "x")]);
        let new = map(&[("LOG_LEVEL", "warn"), ("NEW", "1")]);
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let out = service_changes(
            &old,
            &new,
            &s(&["KEPT", "DROPPED", "ROTATED"]),
            &s(&["KEPT", "ROTATED", "ADDED", "MADE"]),
            &s(&["ROTATED"]),
            &s(&["MADE"]),
        );
        let find = |n: &str| out.iter().find(|c| c.name == n).cloned();
        assert_eq!(
            find("LOG_LEVEL").unwrap(),
            EnvDiff {
                old_value: Some("info".into()),
                new_value: Some("warn".into()),
                ..EnvDiff::new("LOG_LEVEL", EnvChangeKind::Set, false)
            }
        );
        assert_eq!(find("GONE").unwrap().change, EnvChangeKind::Unset);
        assert_eq!(find("NEW").unwrap().old_value, None);
        assert!(find("KEPT").is_none(), "an untouched secret isn't a change");
        assert_eq!(find("DROPPED").unwrap().change, EnvChangeKind::Unset);
        assert_eq!(find("ROTATED").unwrap().change, EnvChangeKind::Set);
        assert_eq!(find("ADDED").unwrap().change, EnvChangeKind::Set);
        assert_eq!(find("MADE").unwrap().change, EnvChangeKind::Generated);
        assert!(
            out.iter()
                .filter(|c| c.secret)
                .all(|c| c.old_value.is_none() && c.new_value.is_none()),
            "{out:?}"
        );
    }

    #[test]
    fn image_changes_say_what_changed() {
        let old = vec![
            EnvVar {
                default: Some("info".into()),
                ..var("LOG_LEVEL")
            },
            var("FLAG"),
            var("GONE"),
        ];
        let new = vec![
            EnvVar {
                default: Some("warn".into()),
                ..var("LOG_LEVEL")
            },
            EnvVar {
                required: true,
                ..var("FLAG")
            },
            EnvVar {
                secret: true,
                ..var("TOKEN")
            },
        ];
        let out = image_changes(&old, &new);
        let find = |n: &str| out.iter().find(|c| c.name == n).cloned().unwrap();
        assert_eq!(
            find("LOG_LEVEL").detail.as_deref(),
            Some("default info → warn")
        );
        assert_eq!(find("FLAG").detail.as_deref(), Some("optional → required"));
        let token = find("TOKEN");
        assert_eq!(
            (token.change, token.detail.as_deref()),
            (EnvChangeKind::Declared, Some("optional secret"))
        );
        assert_eq!(find("GONE").change, EnvChangeKind::Removed);
        assert!(image_changes(&new, &new).is_empty());
    }
}
