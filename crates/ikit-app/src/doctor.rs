//! What needs someone: failed deploys, targets that don't answer, containers that keep
//! restarting or aren't up. Read-only.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use ikit_core::{Category, PublishedPort, ServiceInstance, Workload, WorkloadStatus};
use serde::Serialize;

use crate::deploy::{Place, sh};
use crate::{App, Result};

/// How long a target gets to answer.
const ANSWER: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Warning,
    Error,
}

/// One thing that needs someone, and the command that helps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub severity: Severity,
    pub org: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub title: String,
    pub detail: String,
    /// What the fix does, e.g. `deploy again`.
    pub fix: String,
    /// Its arguments to `ikit`.
    pub fix_args: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ContainerHealth {
    pub service: String,
    pub state: String,
    pub health: String,
    pub restarts: u64,
    /// Seconds since it last started.
    pub up_seconds: Option<i64>,
}

impl ContainerHealth {
    /// Restarted a lot, and lately. One that restarted long ago and stayed up is fine.
    pub fn looping(&self) -> bool {
        self.state == "restarting"
            || (self.restarts >= 5 && self.up_seconds.is_some_and(|s| s < 3600))
    }

    pub fn ok(&self) -> bool {
        self.state == "running" && self.health != "unhealthy" && !self.looping()
    }
}

/// A workload as `doctor` and `env list` see it.
#[derive(Debug, Clone, Serialize)]
pub struct WorkloadHealth {
    #[serde(flatten)]
    pub workload: Workload,
    #[serde(skip)]
    pub services: Vec<ServiceInstance>,
    pub containers: Vec<ContainerHealth>,
    /// Why its containers are unknown (the target doesn't answer), if they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreachable: Option<String>,
    /// The last run's error when it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<DateTime<Utc>>,
}

impl WorkloadHealth {
    fn has(&self, group: Category) -> bool {
        self.services.iter().any(|s| s.group == group)
    }

    pub fn is_app(&self) -> bool {
        self.has(Category::App)
    }

    pub fn is_platform(&self) -> bool {
        self.has(Category::Platform) && !self.is_app()
    }

    pub fn up(&self) -> usize {
        self.containers.iter().filter(|c| c.ok()).count()
    }

    pub fn expected(&self) -> usize {
        self.containers.len().max(self.services.len())
    }

    /// Its state in a few words.
    pub fn word(&self) -> String {
        match self.workload.status {
            WorkloadStatus::Failed => return "last deploy failed".into(),
            WorkloadStatus::Draft => return "not deployed".into(),
            WorkloadStatus::Applied => {}
        }
        if self.unreachable.is_some() {
            return "target not answering".into();
        }
        if let Some(c) = self.containers.iter().find(|c| c.looping()) {
            return format!("{} keeps restarting", c.service);
        }
        if self.up() < self.expected() {
            return format!("{} of {} up", self.up(), self.expected());
        }
        format!("running, {} of {}", self.up(), self.expected())
    }
}

/// The platform workload an app uses: the one that publishes a port, on the same target, at
/// an address one of the app's env values names.
pub fn platform_of<'a>(
    app: &WorkloadHealth,
    all: &'a [WorkloadHealth],
) -> Option<&'a WorkloadHealth> {
    let values: Vec<&str> = app
        .services
        .iter()
        .flat_map(|s| s.env.values())
        .map(|v| {
            let v = v.split_once("://").map_or(v.as_str(), |(_, r)| r);
            v.split('/').next().unwrap_or(v)
        })
        .collect();
    let at = |p: &PublishedPort| format!("{}:{}", p.bind.as_deref().unwrap_or("0.0.0.0"), p.host);
    all.iter().find(|p| {
        p.is_platform()
            && p.workload.target == app.workload.target
            && p.services.iter().any(|s| {
                // Loopback addresses inside a container are the container's own.
                s.publish
                    .iter()
                    .filter(|p| !p.bind.as_deref().unwrap_or("").starts_with("127."))
                    .any(|p| values.contains(&at(p).as_str()))
            })
    })
}

/// The env var a failed run says has no value, with the hook that wanted it.
fn missing_value(error: &str) -> Option<(String, String)> {
    let (_, rest) = error.split_once("param ")?;
    if !error.contains("has no value") {
        return None;
    }
    let var = rest.split(':').next()?.to_owned();
    let hook = error.split('`').nth(1).unwrap_or("hook").to_owned();
    Some((hook, var))
}

pub fn problems(org: &str, all: &[WorkloadHealth]) -> Vec<Problem> {
    let mut out = Vec::new();
    let scoped = |wl: &str, args: &[&str]| -> Vec<String> {
        ["--org", org, "--wl", wl]
            .iter()
            .chain(args)
            .map(|s| s.to_string())
            .collect()
    };
    for w in all {
        let name = w.workload.name.as_str();
        let problem = |severity, title: String, detail: String, fix: &str, fix_args| Problem {
            severity,
            org: org.to_owned(),
            workload: Some(name.to_owned()),
            service: None,
            title,
            detail,
            fix: fix.to_owned(),
            fix_args,
        };
        if w.workload.status == WorkloadStatus::Failed {
            let error = w.last_error.as_deref().unwrap_or("");
            let missing = missing_value(error);
            let mut detail = match &missing {
                Some((hook, var)) => format!("Its {hook} script needs {var}, which is empty."),
                None => first_line(error).unwrap_or_else(|| "The last run failed.".into()),
            };
            if w.containers.iter().any(ContainerHealth::ok) {
                detail.push_str(" Containers still run the old version.");
            }
            let connect = w.is_app()
                && missing.is_some()
                && platform_of(w, all).is_none()
                && all
                    .iter()
                    .any(|p| p.is_platform() && p.workload.target == w.workload.target);
            let title = format!("{name}: the last deploy failed");
            out.push(if connect {
                problem(
                    Severity::Error,
                    title,
                    detail,
                    "connect it to a platform",
                    ["--org", org, "env", "connect", name]
                        .map(String::from)
                        .to_vec(),
                )
            } else {
                problem(
                    Severity::Error,
                    title,
                    detail,
                    "deploy again",
                    scoped(name, &["apply"]),
                )
            });
        }
        let looping: Vec<_> = w.containers.iter().filter(|c| c.looping()).collect();
        if let Some(c) = looping.iter().max_by_key(|c| c.restarts) {
            let what = match looping.len() {
                1 => format!("{} restarted {} times", c.service, c.restarts),
                n => format!(
                    "{n} containers keep restarting, {} up to {} times",
                    c.service, c.restarts
                ),
            };
            let mut p = problem(
                Severity::Warning,
                format!("{name}: {what}"),
                "It starts, fails and starts again. Its log says why.".into(),
                "read the log",
                scoped(name, &["logs", &c.service, "--tail", "200"]),
            );
            p.service = Some(c.service.clone());
            out.push(p);
        }
        let down = w.expected().saturating_sub(w.up() + looping.len());
        if w.workload.status == WorkloadStatus::Applied && w.unreachable.is_none() && down > 0 {
            out.push(problem(
                Severity::Warning,
                format!("{name}: {down} of {} containers not up", w.expected()),
                "They should be running.".into(),
                "start them again",
                scoped(name, &["apply", "--force"]),
            ));
        }
    }
    let mut seen = BTreeSet::new();
    for w in all {
        if let Some(why) = &w.unreachable
            && seen.insert(&w.workload.target)
        {
            let t = w.workload.target.as_str();
            out.push(Problem {
                severity: Severity::Warning,
                org: org.to_owned(),
                workload: None,
                service: None,
                title: format!("{t} isn't answering"),
                detail: first_line(why).unwrap_or_default(),
                fix: "test it again".into(),
                fix_args: ["--org", org, "target", "test", t]
                    .map(String::from)
                    .to_vec(),
            });
        }
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.severity));
    out
}

fn first_line(s: &str) -> Option<String> {
    let l = s.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(l.chars().take(240).collect())
}

/// Reads `docker inspect` of a compose project's containers.
fn parse_inspect(json: &str, now: DateTime<Utc>) -> Vec<ContainerHealth> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    let mut out: Vec<ContainerHealth> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["Config"]["Labels"]["com.docker.compose.oneoff"] != "True")
        .map(|c| ContainerHealth {
            service: text(&c["Config"]["Labels"]["com.docker.compose.service"]),
            state: text(&c["State"]["Status"]),
            health: text(&c["State"]["Health"]["Status"]),
            restarts: c["RestartCount"].as_u64().unwrap_or(0),
            up_seconds: DateTime::parse_from_rfc3339(&text(&c["State"]["StartedAt"]))
                .ok()
                .map(|t| (now - t.with_timezone(&Utc)).num_seconds()),
        })
        .collect();
    out.sort_by(|a, b| a.service.cmp(&b.service));
    out
}

impl App {
    /// The state of every workload in the org. Targets are asked at the same time; the other
    /// workloads of one that doesn't answer aren't tried.
    pub async fn workload_health(&self) -> Result<Vec<WorkloadHealth>> {
        let workloads = self.workload_list(None).await?;
        let mut by_target: BTreeMap<&str, Vec<&Workload>> = BTreeMap::new();
        for w in &workloads {
            if w.status != WorkloadStatus::Draft {
                by_target.entry(&w.target).or_default().push(w);
            }
        }
        let asked = futures::future::join_all(by_target.into_values().map(|list| async move {
            let mut out = Vec::new();
            let mut silent: Option<String> = None;
            for w in list {
                let r = match &silent {
                    Some(why) => Err(why.clone()),
                    None => self.inspect_containers(w).await.map_err(|e| e.to_string()),
                };
                silent = r.as_ref().err().cloned();
                out.push((w.id, r));
            }
            out
        }))
        .await;
        let mut seen: BTreeMap<i64, std::result::Result<Vec<ContainerHealth>, String>> =
            asked.into_iter().flatten().collect();
        let mut out = Vec::new();
        for wl in workloads {
            let services = self.services_list(&wl.name).await?;
            let last = self.workload_runs(&wl.name, 1).await?.into_iter().next();
            let (containers, unreachable) = match seen.remove(&wl.id) {
                Some(Ok(c)) => (c, None),
                Some(Err(why)) => (vec![], Some(why)),
                None => (vec![], None),
            };
            out.push(WorkloadHealth {
                last_run: last.as_ref().map(|r| r.started_at),
                last_error: last.and_then(|r| r.error),
                workload: wl,
                services,
                containers,
                unreachable,
            });
        }
        Ok(out)
    }

    async fn inspect_containers(&self, wl: &Workload) -> Result<Vec<ContainerHealth>> {
        let target = self.target_show(&wl.target).await?;
        let place = self.place(&target, &wl.name)?;
        let script = format!(
            "ids=$(docker ps -aq --filter {}) || exit 1; [ -z \"$ids\" ] && echo '[]' || docker inspect $ids",
            sh(&format!("label=com.docker.compose.project={}", wl.name))
        );
        let (program, args) = match &place {
            Place::Local(_) => ("sh", vec!["-c".to_owned(), script]),
            Place::Ssh { args, .. } => {
                let mut a = args.clone();
                a.push(script);
                ("ssh", a)
            }
        };
        let out = self.exec.run(program, &args, None, ANSWER).await?;
        if !out.success() {
            return Err(crate::AppError::Invalid(out.failure_detail()));
        }
        Ok(parse_inspect(&out.stdout, Utc::now()))
    }

    /// Everything in the org that needs someone, worst first.
    pub async fn doctor(&self) -> Result<Vec<Problem>> {
        Ok(problems(&self.org.name, &self.workload_health().await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ikit_core::VersionConstraint;
    use serde_json::json;

    fn service(name: &str, group: Category) -> ServiceInstance {
        ServiceInstance {
            id: 1,
            name: name.into(),
            group,
            registry_service: name.into(),
            constraint: VersionConstraint::Latest,
            version_id: 1,
            version: "1.0.0".parse().unwrap(),
            image: "x".into(),
            digest: None,
            deprecated: false,
            env: Default::default(),
            secret_env: vec![],
            publish: vec![],
            hardening: Default::default(),
            replicas: None,
            uses: Default::default(),
            depends_on: vec![],
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn wl(name: &str, services: Vec<ServiceInstance>) -> WorkloadHealth {
        let workload: Workload = Workload {
            id: 1,
            name: name.into(),
            env: "dev".into(),
            seq: 1,
            target: "laptop".into(),
            target_kind: ikit_core::TargetKind::Vm,
            status: WorkloadStatus::Applied,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let containers = services
            .iter()
            .map(|s| ContainerHealth {
                service: s.name.clone(),
                state: "running".into(),
                up_seconds: Some(90_000),
                ..Default::default()
            })
            .collect();
        WorkloadHealth {
            workload,
            services,
            containers,
            unreachable: None,
            last_error: None,
            last_run: None,
        }
    }

    fn pair() -> (WorkloadHealth, WorkloadHealth) {
        let mut gw = service("platform-gw", Category::Platform);
        gw.publish = vec![PublishedPort {
            bind: Some("172.17.0.1".into()),
            host: 10003,
            container: 8080,
            udp: false,
            auto: false,
        }];
        (
            wl("dev-wl-o-00002", vec![service("launchpad", Category::App)]),
            wl("dev-wl-o-00001", vec![gw]),
        )
    }

    #[test]
    fn an_app_is_paired_by_the_address_it_calls() {
        let (mut app, pf) = pair();
        assert!(platform_of(&app, std::slice::from_ref(&pf)).is_none());
        app.services[0]
            .env
            .insert("GW".into(), "http://172.17.0.1:10003/x".into());
        assert_eq!(
            platform_of(&app, std::slice::from_ref(&pf)).map(|p| p.workload.name.as_str()),
            Some("dev-wl-o-00001")
        );
        // Not on another machine, where the address means something else.
        app.workload.target = "other".into();
        assert!(platform_of(&app, &[pf]).is_none());
    }

    #[test]
    fn a_failed_app_without_a_platform_is_connected_not_just_redeployed() {
        let (mut app, pf) = pair();
        app.workload.status = WorkloadStatus::Failed;
        app.last_error = Some("hook `seed` (script:seed-app) failed: param GW_URL: `service.launchpad.env.GW_URL` has no value in dev-wl-o-00002".into());
        let p = problems("o", &[app.clone(), pf]);
        assert_eq!(p.len(), 1);
        assert_eq!(
            p[0].detail,
            "Its seed script needs GW_URL, which is empty. Containers still run the old version."
        );
        assert_eq!(
            p[0].fix_args,
            ["--org", "o", "env", "connect", "dev-wl-o-00002"]
        );
        assert_eq!(problems("o", &[app])[0].fix, "deploy again");
    }

    #[test]
    fn restarts_missing_containers_and_silent_targets() {
        let (mut app, mut pf) = pair();
        pf.containers[0].restarts = 51;
        assert!(
            problems("o", std::slice::from_ref(&pf)).is_empty(),
            "up for a day since"
        );
        pf.containers[0].up_seconds = Some(60);
        let p = problems("o", std::slice::from_ref(&pf));
        assert!(p[0].title.contains("restarted 51 times"), "{p:?}");
        assert_eq!(p[0].service.as_deref(), Some("platform-gw"));
        app.containers.clear();
        assert!(
            problems("o", std::slice::from_ref(&app))[0]
                .title
                .contains("1 of 1")
        );
        // Unknown is not down.
        app.unreachable = Some("Connection timed out".into());
        let p = problems("o", &[app.clone(), app]);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].title, "laptop isn't answering");
    }

    #[test]
    fn inspect_output() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T04:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let v = json!([
            { "RestartCount": 7, "State": { "Status": "running", "StartedAt": "2026-12-01T03:59:00Z" }, "Config": { "Labels": { "com.docker.compose.service": "a" } } },
            { "State": { "Status": "exited" }, "Config": { "Labels": { "com.docker.compose.service": "b", "com.docker.compose.oneoff": "True" } } },
        ]);
        let c = parse_inspect(&v.to_string(), now);
        assert_eq!(c.len(), 1);
        assert!(c[0].looping() && c[0].up_seconds == Some(60));
    }
}
