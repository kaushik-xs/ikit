//! Drift: differences between what was last applied and what actually runs on the target.
//!
//! Compose labels each container with a hash of the service config it was created from, so
//! comparing those labels with `docker compose config --hash` over the applied files finds
//! containers someone changed or recreated by hand. Missing, stopped, unhealthy and orphan
//! containers are reported too. Definition changes not yet applied are not drift; they are
//! counted in `unapplied` and shown by `ikit plan`.

use std::collections::BTreeMap;

use ikit_core::WorkloadStatus;
use ikit_provider::compose::{COMPOSE_FILE, FieldChange, FieldKind};
use serde::Serialize;

use crate::deploy::{QUICK, failed, parse_ps};
use crate::{App, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DriftKind {
    /// The workload is applied but its compose files are gone from the target.
    Undeployed,
    /// A service in the applied files has no container.
    Missing,
    /// Its container exists but is not running.
    Stopped,
    Unhealthy,
    /// The container was created from a different config than the applied files.
    Modified,
    /// A container in the project that the applied files do not define.
    Extra,
    /// The target's reverse proxy is gone or stopped, or the workload's site is missing.
    Proxy,
    /// A host port the workload publishes is held by something else on the target.
    Port,
}

impl std::fmt::Display for DriftKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Undeployed => "undeployed",
            Self::Missing => "missing",
            Self::Stopped => "stopped",
            Self::Unhealthy => "unhealthy",
            Self::Modified => "modified",
            Self::Extra => "extra",
            Self::Proxy => "proxy",
            Self::Port => "port",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DriftItem {
    pub service: String,
    pub kind: DriftKind,
    pub detail: String,
    /// `modified`: the fields that differ, `from` as in ikit's applied files and `to` as
    /// the container runs. Secret env values never.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldChange>,
}

/// Fields of a running container (`docker inspect`) that differ from its service in the
/// applied compose file: image, user, read-only root, capabilities, security options, pids
/// limit, restart policy and the plain env the file sets.
pub fn field_drift(
    applied: &serde_yaml_ng::Value,
    inspect: &serde_json::Value,
) -> Vec<FieldChange> {
    use serde_json::Value as J;
    use serde_yaml_ng::Value as Y;
    let y = |k: &str| applied.get(k).filter(|v| !v.is_null());
    let ystr = |v: Option<&Y>| match v {
        Some(Y::String(s)) => Some(s.clone()),
        Some(Y::Number(n)) => Some(n.to_string()),
        Some(Y::Bool(b)) => Some(b.to_string()),
        _ => None,
    };
    let ylist = |v: Option<&Y>| -> Vec<String> {
        let mut l: Vec<String> = v
            .and_then(Y::as_sequence)
            .map(|s| s.iter().filter_map(|x| ystr(Some(x))).collect())
            .unwrap_or_default();
        l.sort();
        l
    };
    let (cfg, host) = (&inspect["Config"], &inspect["HostConfig"]);
    let jlist = |v: &J| -> Vec<String> {
        let mut l: Vec<String> = v
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        l.sort();
        l
    };
    let none = |s: Option<String>| s.filter(|s| !s.is_empty() && s != "false" && s != "0");
    let shown = |s: &Option<String>| s.clone().unwrap_or_else(|| "—".to_owned());
    let list = |l: &[String]| {
        if l.is_empty() {
            "—".to_owned()
        } else {
            l.join(", ")
        }
    };
    let restart = match (
        host["RestartPolicy"]["Name"].as_str().unwrap_or(""),
        host["RestartPolicy"]["MaximumRetryCount"]
            .as_u64()
            .unwrap_or(0),
    ) {
        ("" | "no", _) => None,
        ("on-failure", n) if n > 0 => Some(format!("on-failure:{n}")),
        (name, _) => Some(name.to_owned()),
    };
    let mut out = Vec::new();
    let mut one = |field: &str, ikit: String, running: String| {
        if ikit != running {
            out.push(FieldChange {
                field: field.to_owned(),
                from: ikit,
                to: running,
                kind: FieldKind::of(field),
            });
        }
    };
    one(
        "image",
        shown(&ystr(y("image"))),
        cfg["Image"].as_str().unwrap_or("—").to_owned(),
    );
    one(
        "user",
        shown(&none(ystr(y("user")))),
        shown(&none(cfg["User"].as_str().map(str::to_owned))),
    );
    one(
        "read_only",
        shown(&none(ystr(y("read_only")))),
        shown(&none(
            host["ReadonlyRootfs"].as_bool().map(|b| b.to_string()),
        )),
    );
    one(
        "cap_add",
        list(&ylist(y("cap_add"))),
        list(&jlist(&host["CapAdd"])),
    );
    one(
        "cap_drop",
        list(&ylist(y("cap_drop"))),
        list(&jlist(&host["CapDrop"])),
    );
    one(
        "security_opt",
        list(&ylist(y("security_opt"))),
        list(&jlist(&host["SecurityOpt"])),
    );
    one(
        "pids_limit",
        shown(&none(ystr(y("pids_limit")))),
        shown(&none(
            host["PidsLimit"]
                .as_i64()
                .filter(|n| *n > 0)
                .map(|n| n.to_string()),
        )),
    );
    one(
        "restart",
        shown(&none(ystr(y("restart")).filter(|r| r != "no"))),
        shown(&restart),
    );
    // Plain env only: what the applied file sets, so secrets (another file) never show.
    let running: std::collections::BTreeMap<&str, &str> = cfg["Env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str()?.split_once('='))
        .collect();
    if let Some(env) = y("environment").and_then(Y::as_mapping) {
        for (k, v) in env {
            let (Some(k), Some(v)) = (k.as_str(), ystr(Some(v))) else {
                continue;
            };
            let v = v.replace("$$", "$");
            let now = running
                .get(k)
                .map_or_else(|| "—".to_owned(), |r| (*r).to_owned());
            if now != v {
                out.push(FieldChange {
                    field: format!("env {k}"),
                    from: v,
                    to: now,
                    kind: FieldKind::Env,
                });
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct DriftReport {
    pub workload: String,
    pub target: String,
    pub status: WorkloadStatus,
    /// Service changes in the definition that `apply` has not made yet.
    pub unapplied: usize,
    pub items: Vec<DriftItem>,
}

impl DriftReport {
    pub fn drifted(&self) -> bool {
        !self.items.is_empty()
    }
}

/// `docker compose config --hash '*'` prints `<service> <hash>` per line.
fn parse_hashes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|l| {
            let (svc, hash) = l.trim().split_once(' ')?;
            Some((svc.to_owned(), hash.trim().to_owned()))
        })
        .collect()
}

impl App {
    /// Compares the workload's containers with the files last applied to its target.
    pub async fn deploy_drift(&self, workload: &str) -> Result<DriftReport> {
        let wl = self.workload_get(workload).await?;
        let target = self.target_show(&wl.target).await?;
        let place = self.place(&target, workload)?;
        let unapplied = self.deploy_plan(workload).await?.plan.changes.len();
        let mut report = DriftReport {
            workload: workload.to_owned(),
            target: target.name.clone(),
            status: wl.status,
            unapplied,
            items: vec![],
        };
        for detail in self.edge_drift(&wl, &target).await? {
            report.items.push(DriftItem {
                service: "*".into(),
                kind: DriftKind::Proxy,
                detail,
                fields: vec![],
            });
        }
        for (service, detail) in self.port_drift(&wl).await? {
            report.items.push(DriftItem {
                service,
                kind: DriftKind::Port,
                detail,
                fields: vec![],
            });
        }
        let Some(applied) = self.read_file(&place, COMPOSE_FILE).await? else {
            if wl.status == WorkloadStatus::Applied {
                report.items.push(DriftItem {
                    service: "*".into(),
                    kind: DriftKind::Undeployed,
                    detail: format!("the compose files are missing on {}", target.name),
                    fields: vec![],
                });
            }
            return Ok(report);
        };
        let applied: serde_yaml_ng::Value = serde_yaml_ng::from_str(&applied).unwrap_or_default();

        let out = self
            .compose(&place, workload, &["config", "--hash", "*"], QUICK)
            .await?;
        if !out.success() {
            return Err(failed("docker compose config --hash", &out));
        }
        let expected = parse_hashes(&out.stdout);
        let out = self
            .compose(
                &place,
                workload,
                &["ps", "--all", "--format", "json"],
                QUICK,
            )
            .await?;
        if !out.success() {
            return Err(failed("docker compose ps", &out));
        }
        let containers = parse_ps(&out.stdout);

        let mut item = |service: &str, kind, detail: String| {
            report.items.push(DriftItem {
                service: service.to_owned(),
                kind,
                detail,
                fields: vec![],
            })
        };
        let mut modified: Vec<(String, String)> = Vec::new();
        for (service, hash) in &expected {
            let mine: Vec<_> = containers
                .iter()
                .filter(|c| &c.service == service)
                .collect();
            if mine.is_empty() {
                item(service, DriftKind::Missing, "no container".into());
                continue;
            }
            for c in mine {
                if c.state != "running" {
                    item(
                        service,
                        DriftKind::Stopped,
                        format!("{} ({})", c.state, c.status),
                    );
                } else if c.health == "unhealthy" {
                    item(service, DriftKind::Unhealthy, c.status.clone());
                }
                if !c.config_hash.is_empty() && &c.config_hash != hash {
                    modified.push((service.clone(), c.name.clone()));
                    item(
                        service,
                        DriftKind::Modified,
                        format!(
                            "container runs {} with a config that differs from the applied files",
                            c.image
                        ),
                    );
                }
            }
        }
        for c in containers
            .iter()
            .filter(|c| !expected.contains_key(&c.service))
        {
            item(
                &c.service,
                DriftKind::Extra,
                format!("{} is not in the applied files", c.image),
            );
        }
        // What differs, field by field, for the modified ones.
        for (service, name) in modified {
            if name.is_empty() {
                continue;
            }
            let out = self.docker(&place, &["inspect", &name]).await?;
            let Some(inspect) = serde_json::from_str::<serde_json::Value>(&out.stdout)
                .ok()
                .and_then(|v| v.get(0).cloned())
            else {
                continue;
            };
            let fields = field_drift(&applied["services"][service.as_str()], &inspect);
            if let Some(i) = report.items.iter_mut().find(|i| {
                i.service == service && i.kind == DriftKind::Modified && i.fields.is_empty()
            }) {
                i.fields = fields;
            }
        }
        Ok(report)
    }

    /// Drift of every workload in the org that has been applied (or failed to apply).
    pub async fn deploy_drift_all(&self) -> Result<Vec<DriftReport>> {
        let mut reports = Vec::new();
        for wl in self.workload_list(None).await? {
            if wl.status != WorkloadStatus::Draft {
                reports.push(self.deploy_drift(&wl.name).await?);
            }
        }
        Ok(reports)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn field_drift_names_what_runs_differently() {
        let applied: serde_yaml_ng::Value = serde_yaml_ng::from_str(
            "image: nginx:1.27\nuser: '101'\ncap_drop: [ALL]\nrestart: unless-stopped\nenvironment:\n  LOG_LEVEL: info\n  PRICE: a$$b\n",
        )
        .unwrap();
        let inspect = serde_json::json!({
            "Config": { "Image": "nginx:1.27", "User": "", "Env": ["LOG_LEVEL=debug", "PRICE=a$b", "DB_PASS=s3cret"] },
            "HostConfig": { "CapDrop": ["ALL"], "RestartPolicy": { "Name": "always", "MaximumRetryCount": 0 }, "PidsLimit": null, "ReadonlyRootfs": false }
        });
        let f = field_drift(&applied, &inspect);
        let got: Vec<(&str, &str, &str)> = f
            .iter()
            .map(|c| (c.field.as_str(), c.from.as_str(), c.to.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("user", "101", "—"),
                ("restart", "unless-stopped", "always"),
                ("env LOG_LEVEL", "info", "debug")
            ]
        );
        assert!(!format!("{f:?}").contains("s3cret"));
    }

    use std::io;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use ikit_core::{Category, Connection};

    use super::*;
    use crate::testing::app;
    use crate::{Exec, ExecOutput, ServiceRequest};

    /// Answers `config --hash` and `ps` with canned output; every other command succeeds.
    #[derive(Default)]
    struct Docker {
        hashes: Mutex<String>,
        ps: Mutex<String>,
    }

    #[async_trait]
    impl Exec for Docker {
        async fn run(
            &self,
            _: &str,
            args: &[String],
            _: Option<&[u8]>,
            _: Duration,
        ) -> io::Result<ExecOutput> {
            let line = args.join(" ");
            let stdout = if line.contains("config --hash") {
                self.hashes.lock().unwrap().clone()
            } else if line.contains(" ps ") {
                self.ps.lock().unwrap().clone()
            } else {
                String::new()
            };
            Ok(ExecOutput {
                code: Some(0),
                stdout,
                ..Default::default()
            })
        }
    }

    fn ps(service: &str, state: &str, health: &str, hash: &str) -> String {
        serde_json::json!({
            "Service": service, "Image": format!("{service}:1"), "State": state,
            "Health": health, "Status": "Up 1 minute",
            "Labels": format!("com.docker.compose.service={service},com.docker.compose.config-hash={hash},x=a,b"),
        })
        .to_string()
    }

    #[tokio::test]
    async fn finds_modified_stopped_missing_and_extra_containers() {
        let (_dir, app, _) = app().await;
        let docker = Arc::new(Docker::default());
        let app = app.with_exec(docker.clone());
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        for svc in ["redis", "nginx"] {
            let req = ServiceRequest {
                name: None,
                registry: svc.into(),
                constraint: "latest".parse().unwrap(),
                group: Category::Data,
                env: BTreeMap::new(),
                backends: Vec::new(),
            };
            app.services_add("dev-wl-acme-00001", vec![req])
                .await
                .unwrap();
        }
        let wl = "dev-wl-acme-00001";
        let none = app.deploy_drift(wl).await.unwrap();
        assert!(
            !none.drifted(),
            "a draft with nothing deployed has no drift"
        );
        assert_eq!(none.unapplied, 2);

        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        *docker.hashes.lock().unwrap() = "nginx aaa\nredis bbb\n".into();
        *docker.ps.lock().unwrap() = [
            ps("nginx", "running", "", "aaa"),
            ps("redis", "running", "healthy", "bbb"),
        ]
        .join("\n");
        let clean = app.deploy_drift(wl).await.unwrap();
        assert!(!clean.drifted() && clean.unapplied == 0, "{clean:?}");

        *docker.ps.lock().unwrap() = [
            ps("nginx", "exited", "", "zzz"),
            ps("adminer", "running", "", "ccc"),
        ]
        .join("\n");
        let drift = app.deploy_drift(wl).await.unwrap();
        let kinds: Vec<_> = drift
            .items
            .iter()
            .map(|i| (i.service.as_str(), i.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("nginx", DriftKind::Stopped),
                ("nginx", DriftKind::Modified),
                ("redis", DriftKind::Missing),
                ("adminer", DriftKind::Extra),
            ]
        );

        std::fs::remove_dir_all(app.org().dir.join("deploy").join(wl)).unwrap();
        let gone = app.deploy_drift_all().await.unwrap();
        assert_eq!(gone[0].items[0].kind, DriftKind::Undeployed);
    }
}
