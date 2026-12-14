//! What `apply` would change: desired compose files vs the ones last applied on the target.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_yaml_ng::Value;

use super::render::Rendered;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum Change {
    Add {
        service: String,
        image: String,
    },
    Remove {
        service: String,
    },
    /// `details` are human-readable lines; secret values never appear in them. `env` is
    /// the env part again, one entry per variable, for tools.
    Update {
        service: String,
        details: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        env: Vec<EnvChange>,
        /// Every compose field that differs, env vars one by one; secret values never.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<FieldChange>,
        /// The service's compose YAML on the target now and after the apply (the plain
        /// compose file only: secrets live in another file).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        before: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        after: String,
    },
}

/// One compose field of a service that the apply changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldChange {
    /// e.g. `cap_drop`, `deploy.resources.limits` or `env LOG_LEVEL`.
    pub field: String,
    /// What it is now, compact; `—` when unset, `(secret)` for a secret.
    pub from: String,
    pub to: String,
    pub kind: FieldKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Image,
    Env,
    Security,
    Resources,
    Network,
    Storage,
    Runtime,
    Metadata,
}

impl FieldKind {
    /// The kind of a compose service key.
    pub fn of(field: &str) -> Self {
        match field {
            "image" | "build" | "platform" | "pull_policy" => Self::Image,
            "environment" | "env_file" => Self::Env,
            "user" | "read_only" | "tmpfs" | "cap_add" | "cap_drop" | "security_opt"
            | "privileged" | "userns_mode" | "group_add" | "devices" | "sysctls" => Self::Security,
            "deploy" | "pids_limit" | "mem_limit" | "memswap_limit" | "cpus" | "cpu_shares"
            | "ulimits" | "shm_size" | "oom_score_adj" => Self::Resources,
            "ports" | "expose" | "networks" | "network_mode" | "extra_hosts" | "dns"
            | "hostname" | "links" => Self::Network,
            "volumes" | "volumes_from" | "working_dir" => Self::Storage,
            "labels" | "container_name" | "profiles" => Self::Metadata,
            _ => Self::Runtime,
        }
    }
}

/// How one env var of a service differs from what was last applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvChange {
    pub name: String,
    pub change: EnvChangeKind,
    /// From the secrets file: `from` and `to` are never given.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// The applied value (plain vars only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The value the next apply sets (plain vars only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvChangeKind {
    Added,
    Removed,
    Changed,
}

impl Change {
    pub fn service(&self) -> &str {
        match self {
            Change::Add { service, .. }
            | Change::Remove { service }
            | Change::Update { service, .. } => service,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// Nothing has been applied to the target yet.
    pub first_apply: bool,
    pub changes: Vec<Change>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

fn parse(yaml: &str) -> Result<Value, serde_yaml_ng::Error> {
    if yaml.trim().is_empty() {
        Ok(Value::Null)
    } else {
        serde_yaml_ng::from_str(yaml)
    }
}

fn services(doc: &Value) -> BTreeMap<String, Value> {
    doc.get("services")
        .and_then(Value::as_mapping)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_owned(), v.clone())))
                .collect()
        })
        .unwrap_or_default()
}

fn string_map(v: Option<&Value>) -> BTreeMap<String, String> {
    v.and_then(Value::as_mapping)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| {
                    let v = match v {
                        Value::String(s) => s.clone(),
                        other => serde_yaml_ng::to_string(other).ok()?.trim().to_owned(),
                    };
                    Some((k.as_str()?.to_owned(), v.replace("$$", "$")))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn compact(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "none".to_owned(),
        Some(v) => serde_json::to_string(v).unwrap_or_default(),
    }
}

/// How a service's env differs, plain vars then secret ones (by name only).
fn env_changes(old: &Value, new: &Value, old_secret: &Value, new_secret: &Value) -> Vec<EnvChange> {
    let mut out = Vec::new();
    for (secret, a, b) in [(false, old, new), (true, old_secret, new_secret)] {
        let (a, b) = (
            string_map(a.get("environment")),
            string_map(b.get("environment")),
        );
        let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
        for k in keys {
            let change = match (a.get(k), b.get(k)) {
                (None, Some(_)) => EnvChangeKind::Added,
                (Some(_), None) => EnvChangeKind::Removed,
                (Some(x), Some(y)) if x != y => EnvChangeKind::Changed,
                _ => continue,
            };
            let shown = |v: Option<&String>| if secret { None } else { v.cloned() };
            out.push(EnvChange {
                name: k.clone(),
                change,
                secret,
                from: shown(a.get(k)),
                to: shown(b.get(k)),
            });
        }
    }
    out
}

/// Lines describing how `old` became `new` for one service, its env given as `env`
/// ([`env_changes`]): secret env only by key.
fn service_details(old: &Value, new: &Value, env: &[EnvChange]) -> Vec<String> {
    let mut out = Vec::new();
    if old.get("image") != new.get("image") {
        out.push(format!(
            "image {} → {}",
            compact(old.get("image")),
            compact(new.get("image"))
        ));
    }

    for e in env {
        match (&e.change, e.secret) {
            (_, true) => {}
            (EnvChangeKind::Added, _) => out.push(format!(
                "env +{}={}",
                e.name,
                e.to.as_deref().unwrap_or_default()
            )),
            (EnvChangeKind::Removed, _) => out.push(format!("env -{}", e.name)),
            (EnvChangeKind::Changed, _) => out.push(format!(
                "env {}: {} → {}",
                e.name,
                e.from.as_deref().unwrap_or_default(),
                e.to.as_deref().unwrap_or_default()
            )),
        }
    }
    let secrets: Vec<&str> = env
        .iter()
        .filter(|e| e.secret)
        .map(|e| e.name.as_str())
        .collect();
    if !secrets.is_empty() {
        out.push(format!("secret env changed: {}", secrets.join(", ")));
    }

    for f in field_changes(old, new) {
        out.push(format!("{} {} → {}", f.field, f.from, f.to));
    }
    out
}

/// Every key of the service (but `image` and `environment`, which have their own lines)
/// whose value differs, in key order.
fn field_changes(old: &Value, new: &Value) -> Vec<FieldChange> {
    let keys = |v: &Value| -> BTreeSet<String> {
        v.as_mapping()
            .map(|m| {
                m.keys()
                    .filter_map(|k| k.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let shown = |v: Option<&Value>| match v {
        None | Some(Value::Null) => "—".to_owned(),
        Some(v) => compact(Some(v)),
    };
    let mut all = keys(old);
    all.extend(keys(new));
    all.into_iter()
        .filter(|k| k != "image" && k != "environment")
        .filter(|k| old.get(k) != new.get(k))
        .map(|k| FieldChange {
            from: shown(old.get(&k)),
            to: shown(new.get(&k)),
            kind: FieldKind::of(&k),
            field: k,
        })
        .collect()
}

/// All of a service's field changes: image, env vars, then the other keys.
fn all_fields(old: &Value, new: &Value, env: &[EnvChange]) -> Vec<FieldChange> {
    let mut out = Vec::new();
    if old.get("image") != new.get("image") {
        out.push(FieldChange {
            field: "image".into(),
            from: compact(old.get("image")),
            to: compact(new.get("image")),
            kind: FieldKind::Image,
        });
    }
    for e in env {
        let v = |x: &Option<String>| match (e.secret, x) {
            (true, _) => "(secret)".to_owned(),
            (false, Some(x)) => x.clone(),
            (false, None) => "—".to_owned(),
        };
        out.push(FieldChange {
            field: format!("env {}", e.name),
            from: if e.change == EnvChangeKind::Added {
                "—".into()
            } else {
                v(&e.from)
            },
            to: if e.change == EnvChangeKind::Removed {
                "—".into()
            } else {
                v(&e.to)
            },
            kind: FieldKind::Env,
        });
    }
    out.extend(field_changes(old, new));
    out
}

/// One service as compose YAML (`<name>:` and its body), for showing side by side.
fn service_yaml(name: &str, v: &Value) -> String {
    let mut m = serde_yaml_ng::Mapping::new();
    m.insert(Value::String(name.to_owned()), v.clone());
    serde_yaml_ng::to_string(&m).unwrap_or_default()
}

/// Diffs `desired` against the files last applied (`None` when nothing was applied).
pub fn diff(
    applied: Option<(&str, &str)>,
    desired: &Rendered,
) -> Result<Plan, serde_yaml_ng::Error> {
    let first_apply = applied.is_none();
    let (old_compose, old_secrets) = applied.unwrap_or(("", ""));
    let (old, new) = (
        services(&parse(old_compose)?),
        services(&parse(&desired.compose)?),
    );
    let (old_sec, new_sec) = (
        services(&parse(old_secrets)?),
        services(&parse(&desired.secrets)?),
    );

    let mut changes = Vec::new();
    for (name, svc) in &new {
        match old.get(name) {
            None => changes.push(Change::Add {
                service: name.clone(),
                image: svc
                    .get("image")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }),
            Some(prev) => {
                let env = env_changes(
                    prev,
                    svc,
                    old_sec.get(name).unwrap_or(&Value::Null),
                    new_sec.get(name).unwrap_or(&Value::Null),
                );
                let details = service_details(prev, svc, &env);
                if !details.is_empty() {
                    changes.push(Change::Update {
                        service: name.clone(),
                        details,
                        fields: all_fields(prev, svc, &env),
                        env,
                        before: service_yaml(name, prev),
                        after: service_yaml(name, svc),
                    });
                }
            }
        }
    }
    for name in old.keys().filter(|n| !new.contains_key(*n)) {
        changes.push(Change::Remove {
            service: name.clone(),
        });
    }
    Ok(Plan {
        first_apply,
        changes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::render::render;
    use crate::compose::render::tests::sample;

    #[test]
    fn first_apply_adds_everything() {
        let r = render(&sample()).unwrap();
        let plan = diff(None, &r).unwrap();
        assert!(plan.first_apply);
        let added: Vec<&str> = plan.changes.iter().map(Change::service).collect();
        assert_eq!(added, ["orders-api", "postgres"]);
    }

    #[test]
    fn no_changes_when_nothing_differs() {
        let r = render(&sample()).unwrap();
        assert!(diff(Some((&r.compose, &r.secrets)), &r).unwrap().is_empty());
    }

    #[test]
    fn reports_updates_without_secret_values() {
        let before = render(&sample()).unwrap();
        let mut input = sample();
        input.services[0].instance.image = "postgres:17.2".into();
        input.services[0]
            .secrets
            .insert("POSTGRES_PASSWORD".into(), "new-secret".into());
        input.services[1]
            .instance
            .env
            .insert("LOG_LEVEL".into(), "warn".into());
        input.services[1].instance.publish.clear();
        let after = render(&input).unwrap();

        let plan = diff(Some((&before.compose, &before.secrets)), &after).unwrap();
        let text = serde_json::to_string(&plan).unwrap();
        assert!(
            !text.contains("new-secret") && !text.contains("pa$"),
            "{text}"
        );
        let details = |svc: &str| match plan.changes.iter().find(|c| c.service() == svc) {
            Some(Change::Update { details, .. }) => details.clone(),
            other => panic!("{other:?}"),
        };
        assert!(
            details("postgres").contains(&r#"image "postgres:16.6" → "postgres:17.2""#.to_owned())
        );
        assert!(details("postgres").contains(&"secret env changed: POSTGRES_PASSWORD".to_owned()));
        // orders-api reads the password by reference, so its secret env changes too.
        let api = details("orders-api");
        assert!(
            api.contains(&"env LOG_LEVEL: debug → warn".to_owned()),
            "{api:?}"
        );
        assert!(api.iter().any(|d| d.starts_with("ports ")), "{api:?}");

        // The same, per variable: plain ones with both values, secret ones by name only.
        let env = |svc: &str| match plan.changes.iter().find(|c| c.service() == svc) {
            Some(Change::Update { env, .. }) => env.clone(),
            other => panic!("{other:?}"),
        };
        assert!(env("orders-api").contains(&EnvChange {
            name: "LOG_LEVEL".into(),
            change: EnvChangeKind::Changed,
            secret: false,
            from: Some("debug".into()),
            to: Some("warn".into()),
        }));
        assert_eq!(
            env("postgres"),
            vec![EnvChange {
                name: "POSTGRES_PASSWORD".into(),
                change: EnvChangeKind::Changed,
                secret: true,
                from: None,
                to: None,
            }]
        );
    }

    #[test]
    fn removed_services_are_reported() {
        let before = render(&sample()).unwrap();
        let mut input = sample();
        input.services.truncate(1);
        input.services[0].spec.depends_on.clear();
        let plan = diff(
            Some((&before.compose, &before.secrets)),
            &render(&input).unwrap(),
        )
        .unwrap();
        assert_eq!(
            plan.changes,
            [Change::Remove {
                service: "orders-api".into()
            }]
        );
    }

    #[test]
    fn every_field_is_compared_and_classified() {
        let before = render(&sample()).unwrap();
        let old: Value = serde_yaml_ng::from_str(&before.compose).unwrap();
        let mut doc = old.clone();
        let api = doc["services"]["orders-api"].as_mapping_mut().unwrap();
        api.insert("shm_size".into(), "256m".into());
        api.insert("cap_drop".into(), serde_yaml_ng::from_str("[ALL]").unwrap());
        api.insert("labels".into(), serde_yaml_ng::from_str("{x: y}").unwrap());
        let after = Rendered {
            compose: serde_yaml_ng::to_string(&doc).unwrap(),
            ..before.clone()
        };
        let plan = diff(Some((&before.compose, &before.secrets)), &after).unwrap();
        let Some(Change::Update {
            fields,
            before: b,
            after: a,
            ..
        }) = plan.changes.iter().find(|c| c.service() == "orders-api")
        else {
            panic!("{plan:?}")
        };
        let kind = |f: &str| fields.iter().find(|x| x.field == f).map(|x| x.kind);
        assert_eq!(kind("shm_size"), Some(FieldKind::Resources));
        assert_eq!(kind("cap_drop"), Some(FieldKind::Security));
        assert_eq!(kind("labels"), Some(FieldKind::Metadata));
        let shm = fields.iter().find(|x| x.field == "shm_size").unwrap();
        assert_eq!((shm.from.as_str(), shm.to.as_str()), ("—", "\"256m\""));
        assert!(
            b.starts_with("orders-api:") && a.contains("shm_size: 256m"),
            "{a}"
        );
    }
}
