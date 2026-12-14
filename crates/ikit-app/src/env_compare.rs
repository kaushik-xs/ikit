//! One registry service's env side by side in every environment that runs it: each var a
//! row, each workload service a column, so a value prod has and staging doesn't stands
//! out. Secrets show only whether they are set.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::{App, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvCompare {
    pub registry: String,
    pub columns: Vec<CompareColumn>,
    pub rows: Vec<CompareRow>,
}

/// One workload service running the registry service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompareColumn {
    pub workload: String,
    /// The workload's env (dev, staging, prod …).
    pub env: String,
    pub service: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompareRow {
    pub name: String,
    pub secret: bool,
    /// The columns don't all have the same value (or, for a secret, aren't all set or all
    /// unset). Columns whose version doesn't declare the var count as different.
    pub differs: bool,
    /// In column order.
    pub cells: Vec<CompareCell>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompareCell {
    /// What the service gets: the value set there or the image's default (plain vars), the
    /// `from:` it's filled from; never a secret's.
    pub value: Option<String>,
    /// `set`, `default`, `from`, `secret-set`, `generated`, `unset` or `undeclared`.
    pub source: &'static str,
}

impl App {
    /// `registry`'s env in every workload service running it, the org's envs in their
    /// order (`envs:` in config.yaml), then by workload name.
    pub async fn env_compare(&self, registry: &str) -> Result<EnvCompare> {
        self.registry_show(registry).await?;
        let order = self.config().map(|c| c.envs).unwrap_or_default();
        let mut columns = Vec::new();
        for u in self.registry_usage(registry).await? {
            let wl = self.workload_get(&u.workload).await?;
            let (svc, version) = self.service_show(&u.workload, &u.service).await?;
            columns.push((wl.env, u.workload, svc, version));
        }
        let rank = |env: &str| order.iter().position(|e| e == env).unwrap_or(usize::MAX);
        columns.sort_by(|a, b| {
            (rank(&a.0), &a.0, &a.1, &a.2.name).cmp(&(rank(&b.0), &b.0, &b.1, &b.2.name))
        });

        // Every var any of their versions declares, in the order the newest declares them.
        let mut names: Vec<(String, bool)> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut by_version: Vec<&ikit_core::RegistryVersion> =
            columns.iter().map(|c| &c.3).collect();
        by_version.sort_by(|a, b| b.version.cmp(&a.version));
        for v in by_version {
            for e in &v.spec.env {
                if seen.insert(e.name.clone()) {
                    names.push((e.name.clone(), e.secret));
                }
            }
        }

        let rows = names
            .into_iter()
            .map(|(name, secret)| {
                let cells: Vec<CompareCell> = columns
                    .iter()
                    .map(|(_, _, svc, version)| {
                        let Some(e) = version.spec.env_var(&name) else {
                            return CompareCell {
                                value: None,
                                source: "undeclared",
                            };
                        };
                        if let Some(from) = &e.from {
                            return CompareCell {
                                value: Some(from.clone()),
                                source: "from",
                            };
                        }
                        if e.secret {
                            let source = if svc.secret_env.contains(&name) {
                                "secret-set"
                            } else if e.generate.is_some() {
                                "generated"
                            } else {
                                "unset"
                            };
                            return CompareCell {
                                value: None,
                                source,
                            };
                        }
                        match (svc.env.get(&name), &e.default) {
                            (Some(v), _) => CompareCell {
                                value: Some(v.clone()),
                                source: "set",
                            },
                            (None, Some(d)) => CompareCell {
                                value: Some(d.clone()),
                                source: "default",
                            },
                            (None, None) => CompareCell {
                                value: None,
                                source: "unset",
                            },
                        }
                    })
                    .collect();
                // What each service ends up with: the value, or for a secret, set or not.
                let effective: BTreeSet<(Option<&str>, bool)> = cells
                    .iter()
                    .map(|c| {
                        let has = !matches!(c.source, "unset" | "undeclared");
                        (if secret { None } else { c.value.as_deref() }, has)
                    })
                    .collect();
                CompareRow {
                    name,
                    secret,
                    differs: effective.len() > 1,
                    cells,
                }
            })
            .collect();
        Ok(EnvCompare {
            registry: registry.to_owned(),
            columns: columns
                .into_iter()
                .map(|(env, workload, svc, version)| CompareColumn {
                    workload,
                    env,
                    service: svc.name.clone(),
                    version: version.version.to_string(),
                })
                .collect(),
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ikit_core::{Category, Connection};

    use crate::testing::app;
    use crate::{ServiceEdit, ServiceRequest};

    #[tokio::test]
    async fn compares_each_environment() {
        let (_dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        let dev = app.workload_create("dev", "laptop", None).await.unwrap();
        let prod = app.workload_create("prod", "laptop", None).await.unwrap();
        let entry = app.registry_show("redis").await.unwrap();
        let version = entry.versions.last().unwrap().version.clone();
        let var = |name: &str, default: Option<&str>| ikit_core::registry::EnvVar {
            name: name.into(),
            required: false,
            secret: false,
            default: default.map(str::to_owned),
            allowed: vec![],
            from: None,
            when: None,
            description: None,
            generate: None,
            ask: None,
            ask_key: None,
            ask_scope: None,
            keep: false,
        };
        let changes = crate::VersionChanges {
            env: vec![var("LOG_LEVEL", Some("info")), var("POOL", None)],
            ..Default::default()
        };
        app.registry_env_update("redis", &version, changes, false)
            .await
            .unwrap();
        for wl in [&prod.name, &dev.name] {
            app.services_add(
                wl,
                vec![ServiceRequest {
                    name: None,
                    registry: "redis".into(),
                    constraint: "*".parse().unwrap(),
                    group: Category::Data,
                    env: BTreeMap::new(),
                    backends: Vec::new(),
                }],
            )
            .await
            .unwrap();
        }
        let edit = ServiceEdit {
            set: BTreeMap::from([("LOG_LEVEL".into(), "warn".into())]),
            ..ServiceEdit::default()
        };
        app.service_edit(&dev.name, "redis", edit).await.unwrap();

        let c = app.env_compare("redis").await.unwrap();
        let envs: Vec<&str> = c.columns.iter().map(|c| c.env.as_str()).collect();
        assert_eq!(envs, ["dev", "prod"], "in the order of the org's envs");
        let row = |n: &str| c.rows.iter().find(|r| r.name == n).unwrap();
        let log = row("LOG_LEVEL");
        assert!(log.differs);
        assert_eq!(
            (log.cells[0].source, log.cells[0].value.as_deref()),
            ("set", Some("warn"))
        );
        assert_eq!(
            (log.cells[1].source, log.cells[1].value.as_deref()),
            ("default", Some("info"))
        );
        assert!(!row("POOL").differs, "unset everywhere is the same");
    }
}
