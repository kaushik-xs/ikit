//! What the console knows about itself and its environments: a snapshot kept fresh in the
//! background and read by the overview, the header's status and Ask.
//!
//! - Containers of workloads on this machine come from one `docker ps` / `docker inspect`
//!   (which also gives restarts); those on SSH targets from `ikit status`.
//! - SSH targets are asked only while someone has the console open, at most once a minute.
//! - CPU, memory and disk are this machine's, sampled once a minute and kept for 24 hours
//!   in `~/.ikit-console/metrics.json`, so the trend only covers times the console ran.

use crate::ikit::{json as ik, json_or};
use crate::jobs::{Jobs, Status};
use crate::pages::{ago, st, status_label};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SSH_EVERY: Duration = Duration::from_secs(60);
const DAY: i64 = 86_400;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Container {
    pub service: String,
    pub state: String,
    pub health: String,
    pub restarts: u64,
    /// Seconds since it last started, when known.
    pub up: Option<i64>,
}

impl Container {
    /// Restarted a lot, and lately: it comes up and falls over again. (A container that was
    /// restarted long ago and has been up since is fine.)
    pub fn looping(&self) -> bool {
        self.state == "restarting" || (self.restarts >= 5 && self.up.is_some_and(|s| s < 3600))
    }
    pub fn ok(&self) -> bool {
        self.state == "running" && self.health != "unhealthy" && !self.looping()
    }
    fn word(&self) -> (&'static str, String) {
        if self.looping() {
            ("a", format!("restarted {}×", self.restarts))
        } else if self.state == "running" && self.health == "starting" {
            ("a", "starting".into())
        } else if self.state == "running" && self.health == "unhealthy" {
            ("b", "unhealthy".into())
        } else if self.state == "running" {
            (
                "",
                if self.health == "healthy" {
                    "healthy".into()
                } else {
                    "running".into()
                },
            )
        } else if self.state == "created" {
            ("n", "waiting".into())
        } else {
            ("b", self.state.clone())
        }
    }
    pub fn view(&self) -> Json {
        let (dot, text) = self.word();
        json!({ "name": self.service, "dot": dot, "text": text })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Service {
    pub name: String,
    pub group: String,
    /// Host ports it publishes on every interface.
    pub exposed: Vec<u64>,
    /// No user of its own (profiles never set one), so it runs as the image's, root.
    pub root: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Workload {
    pub org: String,
    pub name: String,
    pub env: String,
    pub target: String,
    pub status: String,
    pub services: Vec<Service>,
    pub containers: Vec<Container>,
    /// Whether `containers` was read (an unreachable target's are unknown, not down).
    pub known: bool,
    pub gw_url: String,
    /// Ports other containers reach this workload at: "bind:port" of platform-gw.
    pub gw_at: Vec<String>,
    pub gw_hosts: Vec<String>,
    pub ui_port: Option<u64>,
    pub last_error: String,
    pub last_run: String,
    pub runs: Vec<Json>,
}

/// The number of a workload in `env` with a generated name: `<env>-<prefix>-<nnnnn>`, or
/// `<prefix>-<env>-<nnn>` from before (and named ones of those forms); others have none.
pub(crate) fn wl_number<'a>(name: &'a str, env: &str) -> Option<&'a str> {
    let (rest, n) = name.rsplit_once('-')?;
    if !n.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let current = n.len() >= 5
        && rest
            .strip_prefix(env)
            .is_some_and(|p| p.len() > 1 && p.starts_with('-'));
    let legacy = (3..5).contains(&n.len()) && rest.rsplit_once('-').is_some_and(|(_, e)| e == env);
    (current || legacy).then_some(n)
}

impl Workload {
    /// `<env>-<number>`, or the whole name if it isn't a generated one.
    pub fn short(&self) -> String {
        match wl_number(&self.name, &self.env) {
            Some(n) => format!("{}-{n}", self.env),
            None => self.name.clone(),
        }
    }

    /// The number, or the whole name if it isn't a generated one.
    pub fn number(&self) -> String {
        wl_number(&self.name, &self.env)
            .unwrap_or(&self.name)
            .to_string()
    }
    pub fn href(&self) -> String {
        format!("/workloads/{}?org={}", self.name, self.org)
    }
    fn has(&self, group: &str) -> bool {
        self.services.iter().any(|s| s.group == group)
    }
    pub fn is_app(&self) -> bool {
        self.has("app")
    }
    pub fn is_platform(&self) -> bool {
        self.has("platform") && !self.has("app")
    }
    fn up(&self) -> usize {
        self.containers.iter().filter(|c| c.ok()).count()
    }
    fn expected(&self) -> usize {
        self.containers.len().max(self.services.len())
    }
    fn looping(&self) -> Vec<&Container> {
        self.containers.iter().filter(|c| c.looping()).collect()
    }
    /// Its dot and one short line for the map and the environments list.
    fn word(&self, reachable: bool) -> (&'static str, String) {
        if !reachable {
            return ("a", "target not answering".into());
        }
        match self.status.as_str() {
            "failed" => return ("b", "last deploy failed".into()),
            "draft" => return ("n", "not deployed".into()),
            "destroyed" => return ("n", "stopped".into()),
            _ => {}
        }
        if !self.known {
            return ("n", "not checked yet".into());
        }
        let l = self.looping();
        if let Some(c) = l.first() {
            return ("a", format!("{} restarts", c.service));
        }
        if self.up() < self.expected() {
            return ("a", format!("{} / {} up", self.up(), self.expected()));
        }
        ("", format!("{} / {} healthy", self.up(), self.expected()))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Target {
    pub org: String,
    pub name: String,
    pub local: bool,
    pub ok: bool,
    pub problem: String,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Sample {
    pub t: i64,
    pub cpu: f64,
    pub mem: f64,
    pub disk: f64,
}

#[derive(Default)]
struct Inner {
    workloads: Vec<Workload>,
    targets: Vec<Target>,
    samples: Vec<Sample>,
    cpu_prev: Option<(u64, u64)>,
    ssh_at: HashMap<String, Instant>,
    looked: Option<Instant>,
    ready: bool,
    docker_error: String,
    disk_free: u64,
    /// Each database's newest backup, read every few minutes (`backup list` per workload).
    backups: Vec<BackupAge>,
    backups_at: Option<Instant>,
}

/// How old a database service's newest backup is.
#[derive(Clone, Debug)]
pub struct BackupAge {
    pub org: String,
    pub wl: String,
    pub short: String,
    pub service: String,
    pub hours: i64,
}

/// How often backup ages are read again.
const BACKUPS_EVERY: Duration = Duration::from_secs(600);

/// Newest backup per database service of each deployed workload.
async fn backup_ages(wls: &[Workload]) -> Vec<BackupAge> {
    let now = chrono::Utc::now();
    let mut out = Vec::new();
    for w in wls.iter().filter(|w| w.status == "applied") {
        let args = [
            "--org",
            w.org.as_str(),
            "--wl",
            w.name.as_str(),
            "backup",
            "list",
        ];
        let mut newest: BTreeMap<String, chrono::DateTime<chrono::Utc>> = BTreeMap::new();
        for b in json_or(&args, json!([]))
            .await
            .as_array()
            .into_iter()
            .flatten()
        {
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
        for (service, at) in newest {
            out.push(BackupAge {
                org: w.org.clone(),
                wl: w.name.clone(),
                short: w.short(),
                service,
                hours: (now - at).num_hours(),
            });
        }
    }
    out
}

#[derive(Clone)]
pub struct Watch {
    inner: Arc<Mutex<Inner>>,
    file: Option<PathBuf>,
    wake: Arc<tokio::sync::Notify>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// This machine's CPU counters (busy, total), memory use and disk use of `/` in percent,
/// and the disk's free bytes.
fn cpu_counters() -> Option<(u64, u64)> {
    let s = std::fs::read_to_string("/proc/stat").ok()?;
    let v: Vec<u64> = s
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .take(8)
        .filter_map(|x| x.parse().ok())
        .collect();
    let total: u64 = v.iter().sum();
    let idle = v.get(3)? + v.get(4)?;
    Some((total - idle, total))
}

fn memory_percent() -> Option<f64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let get = |k: &str| {
        s.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|x| x.parse::<f64>().ok())
    };
    let (total, avail) = (get("MemTotal:")?, get("MemAvailable:")?);
    Some((total - avail) * 100.0 / total)
}

/// Percent used and bytes free, from `df` (its percentage, which counts reserved blocks).
async fn disk() -> Option<(f64, u64)> {
    let out = tokio::process::Command::new("df")
        .args(["-P", "-k", "/"])
        .output()
        .await
        .ok()?;
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

fn parse_df(text: &str) -> Option<(f64, u64)> {
    let f: Vec<&str> = text.lines().nth(1)?.split_whitespace().collect();
    Some((
        f.get(4)?.trim_end_matches('%').parse().ok()?,
        f.get(3)?.parse::<u64>().ok()? * 1024,
    ))
}

/// Containers of every compose project on this machine, by project.
pub async fn local_containers() -> anyhow::Result<HashMap<String, Vec<Container>>> {
    use anyhow::Context;
    let docker = |args: Vec<String>| async move {
        let out = tokio::time::timeout(
            Duration::from_secs(15),
            tokio::process::Command::new("docker")
                .args(&args)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("docker didn't answer")?
        .context("running docker")?;
        if !out.status.success() {
            anyhow::bail!(
                "{}",
                crate::ikit::last_lines(&String::from_utf8_lossy(&out.stderr), 2)
            );
        }
        Ok::<_, anyhow::Error>(String::from_utf8_lossy(&out.stdout).to_string())
    };
    let ids = docker(
        [
            "ps",
            "-aq",
            "--filter",
            "label=com.docker.compose.project",
            "--filter",
            "label=com.docker.compose.oneoff=False",
        ]
        .map(String::from)
        .to_vec(),
    )
    .await?;
    let ids: Vec<String> = ids.split_whitespace().map(String::from).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut args = vec!["inspect".to_string()];
    args.extend(ids);
    // A container removed between the two calls makes inspect fail: the next round has it right.
    let text = docker(args).await?;
    Ok(parse_inspect(
        &serde_json::from_str(&text).unwrap_or(Json::Null),
        chrono::Utc::now(),
    ))
}

fn parse_inspect(v: &Json, now: chrono::DateTime<chrono::Utc>) -> HashMap<String, Vec<Container>> {
    let mut out: HashMap<String, Vec<Container>> = HashMap::new();
    for c in v.as_array().into_iter().flatten() {
        let label = |k: &str| st(&c["Config"]["Labels"][format!("com.docker.compose.{k}")]);
        let up = chrono::DateTime::parse_from_rfc3339(&st(&c["State"]["StartedAt"]))
            .ok()
            .map(|t| (now - t.with_timezone(&chrono::Utc)).num_seconds());
        out.entry(label("project")).or_default().push(Container {
            service: label("service"),
            state: st(&c["State"]["Status"]),
            health: st(&c["State"]["Health"]["Status"]),
            restarts: c["RestartCount"].as_u64().unwrap_or(0),
            up,
        });
    }
    for v in out.values_mut() {
        v.sort_by(|a, b| a.service.cmp(&b.service));
    }
    out
}

fn status_containers(v: &Json) -> Vec<Container> {
    v["containers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| Container {
            service: st(&c["service"]),
            state: st(&c["state"]),
            health: st(&c["health"]),
            restarts: 0,
            up: None,
        })
        .collect()
}

async fn status_of(org: &str, wl: &str) -> anyhow::Result<Vec<Container>> {
    let args = ["--org", org, "--wl", wl, "status"];
    let v = tokio::time::timeout(Duration::from_secs(20), ik(&args))
        .await
        .map_err(|_| anyhow::anyhow!("no answer in 20 s"))??;
    Ok(status_containers(&v))
}

async fn read_workload(org: String, row: Json) -> Workload {
    let name = st(&row["name"]);
    let w = ["--org", org.as_str(), "--wl", name.as_str()];
    let (a, b) = (
        [&w[..], &["wl", "show"]].concat(),
        [&w[..], &["wl", "runs"]].concat(),
    );
    let (show, runs) = tokio::join!(json_or(&a, Json::Null), json_or(&b, json!([])));
    let svcs = show["services"].as_array().cloned().unwrap_or_default();
    let find = |n: &str| svcs.iter().find(|s| s["name"] == n);
    let ports = |n: &str| {
        find(n)
            .and_then(|s| s["publish"].as_array().cloned())
            .unwrap_or_default()
    };
    let runs: Vec<Json> = runs
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .take(10)
        .collect();
    let last = runs.first().cloned().unwrap_or(Json::Null);
    let failed = last["result"] == "failed";
    let hosts = {
        let r = [&w[..], &["route", "list"]].concat();
        let routes = if find("platform-gw").is_some() {
            json_or(&r, Json::Null).await
        } else {
            Json::Null
        };
        routes["routes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["service"] == "platform-gw")
            .map(|r| st(&r["host"]))
            .collect()
    };
    Workload {
        env: st(&row["env"]),
        target: st(&row["target"]),
        status: st(&row["status"]),
        services: svcs
            .iter()
            .map(|s| Service {
                name: st(&s["name"]),
                group: st(&s["group"]),
                exposed: s["publish"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| {
                        ikit_core::Exposure::of(p["bind"].as_str()) == ikit_core::Exposure::All
                    })
                    .filter_map(|p| p["host"].as_u64())
                    .collect(),
                root: s["hardening"]["user"]
                    .as_str()
                    .is_none_or(|u| matches!(u.split(':').next(), Some("" | "0" | "root"))),
            })
            .collect(),
        gw_url: find("launchpad")
            .map(|s| st(&s["env"]["PLATFORM_GW_URL"]))
            .unwrap_or_default(),
        gw_at: ports("platform-gw")
            .iter()
            .filter_map(|p| {
                Some(format!(
                    "{}:{}",
                    p["bind"].as_str().unwrap_or("0.0.0.0"),
                    p["host"].as_u64()?
                ))
            })
            .collect(),
        gw_hosts: hosts,
        ui_port: ports("dwigital-shell")
            .iter()
            .find_map(|p| p["host"].as_u64()),
        last_error: if failed {
            st(&last["error"])
        } else {
            String::new()
        },
        last_run: st(&last["started_at"]),
        runs,
        org,
        name,
        ..Default::default()
    }
}

impl Watch {
    pub fn load() -> Watch {
        let file = std::env::var("IKIT_CONSOLE_JOBS")
            .map(PathBuf::from)
            .ok()
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".ikit-console/jobs.json"))
            });
        let file = file.map(|f| {
            f.with_file_name(format!(
                "{}-metrics.json",
                f.file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default()
            ))
        });
        let samples: Vec<Sample> = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Watch {
            inner: Arc::new(Mutex::new(Inner {
                samples,
                ..Default::default()
            })),
            file,
            wake: Default::default(),
        }
    }

    /// Someone has a page open: keep things fresh.
    pub fn looked(&self) {
        let first = {
            let mut i = self.inner.lock().unwrap();
            let idle = i
                .looked
                .is_none_or(|t| t.elapsed() > Duration::from_secs(60));
            i.looked = Some(Instant::now());
            idle
        };
        if first {
            self.wake.notify_one();
        }
    }

    /// Something changed (a job finished): look again now, SSH targets too.
    pub fn refresh(&self) {
        self.inner.lock().unwrap().ssh_at.clear();
        self.wake.notify_one();
    }

    pub fn spawn(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.round().await;
                let watched = me
                    .inner
                    .lock()
                    .unwrap()
                    .looked
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(60));
                let pause = Duration::from_secs(if watched { 8 } else { 60 });
                tokio::select! { _ = tokio::time::sleep(pause) => {}, _ = me.wake.notified() => {} }
            }
        });
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.sample().await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    async fn sample(&self) {
        // The first reading needs two CPU counters.
        if self.inner.lock().unwrap().cpu_prev.is_none() {
            self.inner.lock().unwrap().cpu_prev = cpu_counters();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let (Some(cpu), Some(mem), Some((disk, free))) =
            (cpu_counters(), memory_percent(), disk().await)
        else {
            return;
        };
        let save = {
            let mut i = self.inner.lock().unwrap();
            let prev = i.cpu_prev.replace(cpu).unwrap_or((0, 0));
            let total = cpu.1.saturating_sub(prev.1).max(1);
            let busy = cpu.0.saturating_sub(prev.0);
            let t = now();
            i.samples.push(Sample {
                t,
                cpu: busy as f64 * 100.0 / total as f64,
                mem,
                disk,
            });
            i.samples.retain(|s| t - s.t <= DAY);
            i.disk_free = free;
            serde_json::to_vec(&i.samples).unwrap_or_default()
        };
        if let Some(f) = &self.file {
            let tmp = f.with_extension("tmp");
            if std::fs::write(&tmp, save).is_ok() {
                let _ = std::fs::rename(&tmp, f);
            }
        }
    }

    async fn round(&self) {
        let (orgs, rows) = tokio::join!(
            json_or(&["org", "list"], json!([])),
            json_or(&["wl", "list", "--all-orgs"], json!([]))
        );
        let mut targets = Vec::new();
        for o in orgs.as_array().into_iter().flatten() {
            let org = st(&o["name"]);
            let a = ["--org", org.as_str(), "target", "list"];
            for t in json_or(&a, json!([]))
                .await
                .as_array()
                .into_iter()
                .flatten()
            {
                let bad: Vec<String> = t["last_checks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| c["ok"] != true)
                    .map(|c| st(&c["detail"]))
                    .collect();
                targets.push(Target {
                    org: org.clone(),
                    name: st(&t["name"]),
                    local: t["connection"]["type"] == "local",
                    ok: t["status"] != "failed" && t["status"] != "unreachable",
                    problem: bad.join("; "),
                });
            }
        }
        let reads = rows
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|r| tokio::spawn(read_workload(st(&r["org"]), r["workload"].clone())));
        let mut workloads = Vec::new();
        for r in reads.collect::<Vec<_>>() {
            if let Ok(w) = r.await {
                workloads.push(w);
            }
        }
        let local = local_containers().await;
        let docker_error = local
            .as_ref()
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        let local = local.unwrap_or_default();
        let (old, watched) = {
            let i = self.inner.lock().unwrap();
            (
                i.workloads.clone(),
                i.looked
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(60)),
            )
        };
        let is_local = |w: &Workload, ts: &[Target]| {
            ts.iter()
                .any(|t| t.org == w.org && t.name == w.target && t.local)
        };
        for t in targets.iter_mut().filter(|t| t.local) {
            t.ok = docker_error.is_empty();
            t.problem = docker_error.clone();
        }
        // Local containers now; SSH ones carried over, then asked below.
        let mut ask: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for (n, w) in workloads.iter_mut().enumerate() {
            if is_local(w, &targets) {
                w.containers = local.get(&w.name).cloned().unwrap_or_default();
                w.known = docker_error.is_empty();
            } else {
                if let Some(o) = old.iter().find(|o| o.org == w.org && o.name == w.name) {
                    w.containers = o.containers.clone();
                    w.known = o.known;
                }
                if w.status == "applied" || w.status == "failed" {
                    ask.entry((w.org.clone(), w.target.clone()))
                        .or_default()
                        .push(n);
                }
            }
        }
        {
            // Show what's known before asking slow targets.
            let mut i = self.inner.lock().unwrap();
            for t in targets.iter_mut().filter(|t| !t.local) {
                if let Some(o) = i
                    .targets
                    .iter()
                    .find(|o| o.org == t.org && o.name == t.name)
                {
                    (t.ok, t.problem) = (o.ok, o.problem.clone());
                }
            }
            i.workloads = workloads.clone();
            i.targets = targets.clone();
            i.docker_error = docker_error;
            i.ready = true;
        }
        let due = self
            .inner
            .lock()
            .unwrap()
            .backups_at
            .is_none_or(|t| t.elapsed() > BACKUPS_EVERY);
        if due {
            let ages = backup_ages(&workloads).await;
            let mut i = self.inner.lock().unwrap();
            i.backups = ages;
            i.backups_at = Some(Instant::now());
        }
        if !watched {
            return;
        }
        let me = self.clone();
        // Not awaited: an unreachable host takes long to say so.
        tokio::spawn(async move {
            for ((org, target), list) in ask {
                let key = format!("{org}/{target}");
                {
                    let mut i = me.inner.lock().unwrap();
                    if i.ssh_at.get(&key).is_some_and(|t| t.elapsed() < SSH_EVERY) {
                        continue;
                    }
                    i.ssh_at.insert(key, Instant::now());
                }
                let me = me.clone();
                let names: Vec<String> = list.iter().map(|n| workloads[*n].name.clone()).collect();
                tokio::spawn(async move {
                    for name in names {
                        let r = status_of(&org, &name).await;
                        let mut i = me.inner.lock().unwrap();
                        if let Some(t) = i
                            .targets
                            .iter_mut()
                            .find(|t| t.org == org && t.name == target)
                        {
                            t.ok = r.is_ok();
                            t.problem = r
                                .as_ref()
                                .err()
                                .map(|e| format!("{e:#}"))
                                .unwrap_or_default();
                        }
                        if let Some(w) = i
                            .workloads
                            .iter_mut()
                            .find(|w| w.org == org && w.name == name)
                        {
                            w.known = r.is_ok();
                            match r {
                                Ok(c) => w.containers = c,
                                // The other workloads on it would only wait as long again.
                                Err(_) => break,
                            }
                        }
                    }
                });
            }
        });
    }

    pub fn workloads(&self) -> Vec<Workload> {
        self.inner.lock().unwrap().workloads.clone()
    }

    pub fn targets(&self) -> Vec<Target> {
        self.inner.lock().unwrap().targets.clone()
    }

    pub fn disk_free(&self) -> u64 {
        self.inner.lock().unwrap().disk_free
    }

    pub fn ready(&self) -> bool {
        self.inner.lock().unwrap().ready
    }

    fn samples(&self) -> Vec<Sample> {
        self.inner.lock().unwrap().samples.clone()
    }

    /// Everything that needs someone, worst first: one sentence, why, and what to do.
    pub fn problems(&self) -> Vec<Json> {
        let mut out = problems(
            &self.workloads(),
            &self.targets(),
            self.samples().last().copied(),
            self.disk_free(),
        );
        let limit = crate::alerts::load().backup_hours as i64;
        for b in self.backups().iter().filter(|b| b.hours >= limit) {
            out.push(json!({
                "id": format!("backup:{}/{}/{}", b.org, b.wl, b.service),
                "dot": "a",
                "title": format!("{}: {}'s newest backup is {} old.", b.short, b.service, age_text(b.hours)),
                "detail": format!("Backups older than {limit} h count as stale (set on Alerts)."),
                "show": format!("/manage/backups?org={}&wl={}", b.org, b.wl),
                "org": b.org, "wl": b.wl, "svc": b.service,
                "fix": "Back it up", "fixHref": format!("/manage/backups?org={}&wl={}", b.org, b.wl),
                "action": "",
            }));
        }
        out
    }

    /// Each database's newest backup (empty until first read).
    pub fn backups(&self) -> Vec<BackupAge> {
        self.inner.lock().unwrap().backups.clone()
    }

    /// The header's line.
    pub fn status(&self) -> Json {
        if !self.ready() {
            return json!({ "text": "Looking…", "tone": "mut" });
        }
        let n = self.problems().len();
        let exposed: usize = self
            .workloads()
            .iter()
            .flat_map(|w| &w.services)
            .map(|s| s.exposed.len())
            .sum();
        match n {
            // Nothing broken, but a port is open to every network: not "operational".
            0 if exposed > 0 => json!({
                "text": format!("{exposed} port{} open on every interface", if exposed == 1 { "" } else { "s" }),
                "tone": "warn",
            }),
            0 => json!({ "text": "All systems operational", "tone": "ok" }),
            1 => json!({ "text": "1 thing needs you", "tone": "warn" }),
            _ => json!({ "text": format!("{n} things need you"), "tone": "warn" }),
        }
    }

    /// The Home panel's security summary: ports on every interface and services as root.
    pub fn security(&self) -> Json {
        let wls = self.workloads();
        let mut exposed = Vec::new();
        let (mut root, mut total) = (0, 0);
        for w in &wls {
            for s in &w.services {
                total += 1;
                root += usize::from(s.root);
                for p in &s.exposed {
                    exposed.push(json!({
                        "id": format!("{}/{}/{}/{p}", w.org, w.name, s.name),
                        "title": format!("{} · {} listens on 0.0.0.0:{p} + [::]:{p}", w.name, s.name),
                        "href": format!("/workloads/{}?org={}&openTab=network", w.name, w.org),
                        "org": w.org, "wl": w.name, "key": format!("{}:{p}", s.name),
                    }));
                }
            }
        }
        json!({
            "exposed": exposed,
            "exposedCount": exposed.len(),
            "root": root,
            "total": total,
            "any": total > 0,
            "rootHref": wls.first().map(|w| format!("/environments/security?org={}&env={}", w.org, w.env)).unwrap_or_default(),
        })
    }

    pub fn overview(&self, jobs: &Jobs) -> Json {
        let (wls, targets, samples) = (self.workloads(), self.targets(), self.samples());
        let problems = self.problems();
        let reachable = |w: &Workload| {
            targets
                .iter()
                .find(|t| t.org == w.org && t.name == w.target)
                .is_none_or(|t| t.ok)
        };
        let known: Vec<&Workload> = wls.iter().filter(|w| w.known && reachable(w)).collect();
        let (up, all) = (
            known.iter().map(|w| w.up()).sum::<usize>(),
            known.iter().map(|w| w.expected()).sum::<usize>(),
        );
        let deployed: Vec<&Workload> = wls
            .iter()
            .filter(|w| w.status == "applied" || w.status == "failed")
            .collect();
        let fine = deployed.iter().filter(|w| w.status == "applied").count();
        // Targets nothing runs on aren't asked, so nothing is said about them.
        let used: Vec<&Target> = targets
            .iter()
            .filter(|t| wls.iter().any(|w| w.org == t.org && w.target == t.name))
            .collect();
        let answering = used.iter().filter(|t| t.ok).count();
        let events = events(&wls, jobs);
        let last_bad = events
            .iter()
            .find(|e| e["dot"] == "b" || e["dot"] == "a")
            .map(|e| st(&e["when"]))
            .unwrap_or_else(|| "none".into());
        let tone = |good: usize, of: usize| {
            if of == 0 {
                "mut"
            } else if good == of {
                "ok"
            } else {
                "warn"
            }
        };
        let services: Vec<Json> = ["app", "platform", "data"]
            .iter()
            .map(|g| {
                let (mut good, mut total, mut loops) = (0, 0, 0);
                for w in &known {
                    let names: Vec<&str> = w.services.iter().filter(|s| s.group == *g).map(|s| s.name.as_str()).collect();
                    let cs: Vec<&Container> = w.containers.iter().filter(|c| names.contains(&c.service.as_str())).collect();
                    good += cs.iter().filter(|c| c.ok()).count();
                    loops += cs.iter().filter(|c| c.looping()).count();
                    total += cs.len().max(names.len());
                }
                let (dot, word, tone) = if total == 0 {
                    ("n", "None yet", "mut")
                } else if loops > 0 {
                    ("a", "Restarting", "warn")
                } else if good < total {
                    ("a", "Some down", "warn")
                } else {
                    ("", "Healthy", "ok")
                };
                json!({ "name": status_label(g), "dot": dot, "word": word, "tone": tone, "count": format!("{good} / {total}") })
            })
            .collect();
        let last = samples.last().copied();
        let ring = |v: Option<f64>, color: &str, label: &str| {
            let p = v.map(|v| v.round()).unwrap_or(0.0);
            // Monochrome; red only at 90 % and over.
            let color = if p >= 90.0 { "var(--k-bad)" } else { color };
            json!({ "label": label, "text": v.map(|_| format!("{p}%")).unwrap_or_else(|| "…".into()), "dash": format!("{:.1} 213.6", p * 2.136), "color": color, "track": "var(--k-line)" })
        };
        json!({
            "ready": self.ready(),
            "empty": self.ready() && wls.is_empty(),
            "problem": problems.first().cloned().unwrap_or(Json::Null),
            "problems": problems,
            "more": problems.len().saturating_sub(1),
            "status": self.status(),
            "topo": topology(&wls, &reachable),
            "stats": [
                { "icon": "laptop", "label": "Targets answering", "value": format!("{answering} / {}", used.len()), "tone": tone(answering, used.len()) },
                { "icon": "box", "label": "Containers up", "value": format!("{up} / {all}"), "tone": tone(up, all) },
                { "icon": "layers", "label": "Deploys healthy", "value": format!("{fine} / {}", deployed.len()), "tone": tone(fine, deployed.len()) },
                { "icon": "bell", "label": "Last problem", "value": last_bad, "tone": "" },
            ],
            "security": self.security(),
            "rings": [ring(last.map(|s| s.cpu), "var(--k-fg)", "CPU"), ring(last.map(|s| s.mem), "var(--k-fg)", "Memory"), ring(last.map(|s| s.disk), "var(--k-fg)", "Disk")],
            "services": services,
            "events": events.into_iter().take(3).collect::<Vec<_>>(),
            "envs": environments(&wls, &reachable),
            "trend": trend(&samples, now()),
        })
    }

    /// Answers a question from the snapshot (no AI, nothing leaves this machine).
    pub fn ask(&self, q: &str, jobs: &Jobs) -> Json {
        answer(
            q,
            &self.workloads(),
            &self.targets(),
            &self.problems(),
            &events(&self.workloads(), jobs),
            self.samples().last().copied(),
        )
    }
}

/// The platform an app uses: the one whose platform-gw answers at the app's PLATFORM_GW_URL.
pub fn platform_of<'a>(app: &Workload, all: &'a [Workload]) -> Option<&'a Workload> {
    let at = app
        .gw_url
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    if at.is_empty() {
        return None;
    }
    let host = at.split(['/', ':']).next().unwrap_or("");
    // Under Docker Desktop the app reaches a platform on its own machine at
    // host.docker.internal, which is the platform's loopback publish.
    let loopback = host
        .eq_ignore_ascii_case(crate::launch::DESKTOP_HOST)
        .then(|| format!("127.0.0.1{}", &at[host.len()..]));
    all.iter().find(|p| {
        p.org == app.org
            && p.is_platform()
            && (p.gw_at.iter().any(|g| g == at)
                || p.gw_hosts.iter().any(|h| h == host)
                || loopback
                    .as_ref()
                    .is_some_and(|l| p.target == app.target && p.gw_at.iter().any(|g| g == l)))
    })
}

/// Whether a platform's gateway publish (`bind:port`) is open to apps on its machine: on
/// the Docker bridge, or on loopback (Docker Desktop, reached at host.docker.internal).
pub fn open_to_same_host(gw_at: &str) -> bool {
    gw_at.starts_with("172.17.") || gw_at.starts_with("127.0.0.1:")
}

/// A failed run's error in words, when it's one the console knows.
fn plain(w: &Workload) -> (String, String) {
    let e = &w.last_error;
    let first = e
        .split(" / ")
        .next()
        .unwrap_or(e)
        .chars()
        .take(220)
        .collect::<String>();
    if let Some((_, rest)) = e.split_once("param ")
        && e.contains("has no value")
    {
        let var = rest.split(':').next().unwrap_or("a value");
        let hook = e.split('`').nth(1).unwrap_or("seed");
        return (
            format!("Its {hook} script needs {var}, which is empty."),
            var.to_string(),
        );
    }
    if first.is_empty() {
        ("The last run failed.".into(), String::new())
    } else {
        (first, String::new())
    }
}

fn age_text(hours: i64) -> String {
    if hours < 48 {
        format!("{hours} h")
    } else {
        format!("{} days", hours / 24)
    }
}

fn problems(wls: &[Workload], targets: &[Target], last: Option<Sample>, free: u64) -> Vec<Json> {
    let mut out: Vec<Json> = Vec::new();
    for w in wls.iter().filter(|w| w.status == "failed") {
        let (why, var) = plain(w);
        let still = if w.containers.iter().any(Container::ok) {
            " Containers still run the old version."
        } else {
            ""
        };
        // An app without a platform can be connected to one; anything else is tried again.
        let connect = var.starts_with("PLATFORM_GW")
            && w.is_app()
            && wls
                .iter()
                .any(|p| p.org == w.org && p.target == w.target && p.is_platform());
        out.push(json!({
            "id": format!("wl:{}", w.name), "dot": "b", "title": format!("{}: the last deploy failed.", w.short()), "detail": format!("{why}{still}"),
            "show": w.href(), "org": w.org, "wl": w.name,
            "fix": if connect { "Fix it" } else { "Deploy again" },
            "fixHref": if connect { format!("/connect/{}?org={}", w.name, w.org) } else { String::new() },
            "action": if connect { "" } else { "apply" },
        }));
    }
    for t in targets
        .iter()
        .filter(|t| !t.ok && (t.local || wls.iter().any(|w| w.org == t.org && w.target == t.name)))
    {
        let why: String = if t.problem.is_empty() {
            "It didn't answer the last time it was asked.".into()
        } else {
            t.problem.chars().take(160).collect()
        };
        out.push(json!({ "id": format!("t:{}/{}", t.org, t.name), "dot": "a", "title": format!("{} isn't answering.", t.name), "detail": why, "show": format!("/targets?org={}", t.org), "org": t.org, "target": t.name, "fix": "Test again", "fixHref": "", "action": "test" }));
    }
    for w in wls {
        let l = w.looping();
        if let Some(c) = l.iter().max_by_key(|c| c.restarts) {
            let what = if l.len() > 1 {
                format!(
                    "{} containers keep restarting, {} up to {} times",
                    l.len(),
                    c.service,
                    c.restarts
                )
            } else {
                format!("{} restarted {} times", c.service, c.restarts)
            };
            out.push(json!({ "id": format!("loop:{}", w.name), "dot": "a", "title": format!("{}: {}.", w.short(), what), "detail": "It starts, fails and starts again. Its log says why.", "show": w.href(), "org": w.org, "wl": w.name, "svc": c.service, "fix": "Read the log", "fixHref": format!("/logs/{}/{}?org={}", w.name, c.service, w.org), "action": "" }));
        }
        let down = w.expected().saturating_sub(w.up() + l.len());
        if w.known && w.status == "applied" && down > 0 {
            out.push(json!({ "id": format!("down:{}", w.name), "dot": "a", "title": format!("{}: {down} of {} not up.", w.short(), w.expected()), "detail": "They should be running.", "show": w.href(), "org": w.org, "wl": w.name, "fix": "Start them again", "fixHref": "", "action": "redeploy" }));
        }
    }
    if let Some(s) = last.filter(|s| s.disk >= 90.0) {
        out.push(json!({ "id": "disk", "dot": "a", "title": format!("This machine's disk is {:.0}% full.", s.disk), "detail": format!("{} GB left. New images may not fit.", free / 1_000_000_000), "show": "", "fix": "", "fixHref": "", "action": "" }));
    }
    out
}

/// The latest things that happened: deploys (from any machine), console jobs that aren't
/// deploys, and containers that keep restarting.
fn events(wls: &[Workload], jobs: &Jobs) -> Vec<Json> {
    let mut all: Vec<(i64, Json)> = Vec::new();
    let at = |t: &str| {
        chrono::DateTime::parse_from_rfc3339(t)
            .map(|t| t.timestamp())
            .unwrap_or(0)
    };
    for w in wls {
        for r in &w.runs {
            let ok = r["result"] != "failed";
            let verb = if r["action"] == "destroy" {
                if ok { "stopped" } else { "stop failed" }
            } else if ok {
                "deployed"
            } else {
                "deploy failed"
            };
            let t = st(&r["started_at"]);
            all.push((at(&t), json!({ "dot": if ok { "" } else { "b" }, "text": format!("{} {verb}", w.short()), "when": ago(&t), "href": w.href() })));
        }
        if let Some(c) = w.looping().iter().max_by_key(|c| c.restarts) {
            let t = now() - c.up.unwrap_or(0);
            let iso = chrono::DateTime::from_timestamp(t, 0)
                .map(|t| t.to_rfc3339())
                .unwrap_or_default();
            all.push((t, json!({ "dot": "a", "text": format!("{} restarted {}×", c.service, c.restarts), "when": ago(&iso), "href": format!("/logs/{}/{}?org={}", w.name, c.service, w.org) })));
        }
    }
    for j in jobs
        .list()
        .iter()
        .filter(|j| j.kind != "workload" && j.status != Status::Running)
        .take(20)
    {
        let ok = j.status == Status::Succeeded;
        all.push((at(&j.started), json!({ "dot": if ok { "" } else { "b" }, "text": if ok { j.title.clone() } else { format!("{} failed", j.title) }, "when": ago(&j.started), "href": format!("/jobs/{}", j.id) })));
    }
    all.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    // The same thing again and again (a container per replica) is said once.
    let mut seen = std::collections::HashSet::new();
    all.into_iter()
        .map(|(_, e)| e)
        .filter(|e| seen.insert(format!("{}{}", e["text"], e["when"])))
        .collect()
}

fn environments(wls: &[Workload], reachable: &dyn Fn(&Workload) -> bool) -> Vec<Json> {
    let mut used = Vec::new();
    let mut out = Vec::new();
    let num = Workload::number;
    let rank = |d: &str| match d {
        "b" => 3,
        "a" => 2,
        "n" => 1,
        _ => 0,
    };
    let label = |dot: &str, text: &str| match dot {
        "" => "Running".to_string(),
        "b" => "Failed".into(),
        _ => text.to_string(),
    };
    for a in wls.iter().filter(|w| w.is_app()) {
        let p = platform_of(a, wls);
        let mut states = vec![a.word(reachable(a))];
        if let Some(p) = p {
            states.push(p.word(reachable(p)));
            used.push(p.name.clone());
        }
        let (dot, text) = states
            .into_iter()
            .max_by_key(|(d, _)| rank(d))
            .unwrap_or(("n", String::new()));
        let name = match p {
            Some(p) => format!("{} · {} + {}", a.env, num(a), num(p)),
            None => format!("{} · {} (no platform)", a.env, num(a)),
        };
        out.push((rank(dot), json!({ "name": name, "dot": dot, "word": label(dot, &text), "tone": match dot { "" => "ok", "b" => "bad", "a" => "warn", _ => "mut" }, "href": a.href() })));
        used.push(a.name.clone());
    }
    for w in wls.iter().filter(|w| !used.contains(&w.name)) {
        let (dot, text) = w.word(reachable(w));
        let what = if w.is_platform() {
            format!("{} · {} (platform only)", w.env, num(w))
        } else {
            format!("{} · {}", w.env, num(w))
        };
        out.push((rank(dot), json!({ "name": what, "dot": dot, "word": label(dot, &text), "tone": match dot { "" => "ok", "b" => "bad", "a" => "warn", _ => "mut" }, "href": w.href() })));
    }
    out.sort_by_key(|(r, _)| std::cmp::Reverse(*r));
    out.into_iter().map(|(_, e)| e).collect()
}

/// The map: browser → ports → apps → platform-gw → platforms, laid out on 800 × 232 (the
/// same numbers as the boxes' positions, in percent, so lines and boxes line up).
fn topology(wls: &[Workload], reachable: &dyn Fn(&Workload) -> bool) -> Json {
    const MAX: usize = 4;
    let apps: Vec<&Workload> = wls.iter().filter(|w| w.is_app()).collect();
    let pfs: Vec<&Workload> = wls.iter().filter(|w| w.is_platform()).collect();
    // A pair's two boxes sit on the same row where they can.
    let mut left: Vec<&Workload> = Vec::new();
    let mut right: Vec<&Workload> = Vec::new();
    for a in &apps {
        if let Some(p) = platform_of(a, wls) {
            left.push(a);
            if !right.iter().any(|r| r.name == p.name) {
                right.push(
                    pfs.iter()
                        .find(|x| x.name == p.name && x.org == p.org)
                        .unwrap_or(&p),
                );
            }
        }
    }
    left.extend(apps.iter().filter(|a| platform_of(a, wls).is_none()));
    let extra: Vec<&Workload> = pfs
        .iter()
        .filter(|p| !right.iter().any(|r| r.name == p.name && r.org == p.org))
        .copied()
        .collect();
    right.extend(extra);
    let hidden = left.len().saturating_sub(MAX) + right.len().saturating_sub(MAX);
    left.truncate(MAX);
    right.truncate(MAX);
    let ys = |n: usize| -> Vec<f64> {
        match n {
            0 => vec![],
            1 => vec![116.0],
            2 => vec![48.0, 184.0],
            3 => vec![34.0, 116.0, 198.0],
            _ => (0..n).map(|i| 26.0 + i as f64 * 60.0).collect(),
        }
    };
    let mut d: BTreeMap<&str, String> = BTreeMap::from([
        ("ok", String::new()),
        ("warn", String::new()),
        ("bad", String::new()),
        ("off", String::new()),
    ]);
    let class = |dot: &str| match dot {
        "b" => "bad",
        "a" => "warn",
        "n" => "off",
        _ => "ok",
    };
    let mut boxes = Vec::new();
    let (ly, ry) = (ys(left.len()), ys(right.len()));
    for (w, y) in left.iter().zip(&ly) {
        let (dot, text) = w.word(reachable(w));
        let k = class(dot);
        d.get_mut(k)
            .unwrap()
            .push_str(&format!("M235 116H268V{y}H300"));
        let p = platform_of(w, wls);
        let k2 = if p.is_none() { "bad" } else { k };
        d.get_mut(k2)
            .unwrap()
            .push_str(&format!("M440 {y}H487V116H520"));
        let sub = match p {
            Some(p) if p.env == w.env => {
                format!("{text} · uses {}", p.number())
            }
            Some(p) => format!("{text} · uses {}", p.short()),
            None if dot.is_empty() => "no platform".into(),
            None => text,
        };
        boxes.push(json!({ "x": "37.5%", "y": format!("{:.2}%", (y - 23.0) / 2.32), "w": "17.5%", "title": format!("{} · app", w.short()), "sub": sub, "k": if p.is_none() && dot.is_empty() { "warn" } else { k }, "href": w.href() }));
    }
    for (w, y) in right.iter().zip(&ry) {
        let (dot, text) = w.word(reachable(w));
        let k = class(dot);
        let used = apps
            .iter()
            .any(|a| platform_of(a, wls).is_some_and(|p| p.name == w.name && p.org == w.org));
        d.get_mut(if used { k } else { "off" })
            .unwrap()
            .push_str(&format!("M605 116H638V{y}H660"));
        boxes.push(json!({ "x": "82.5%", "y": format!("{:.2}%", (y - 23.0) / 2.32), "w": "17.5%", "title": format!("{} · platform", w.short()), "sub": if used { text } else { format!("{text} · unused") }, "k": k, "href": w.href() }));
    }
    let any = !left.is_empty();
    json!({ "lines": d, "base": if any { "M85 116H150" } else { "" }, "boxes": boxes, "hidden": if hidden > 0 { format!("+{hidden} more") } else { String::new() }, "gw": !right.is_empty() })
}

/// The last 24 hours as SVG polylines (on 400 × 150: x 30–395, y 15 = 100 %, 125 = 0 %).
/// A gap of over 10 minutes (the console wasn't running) breaks the line.
fn trend(samples: &[Sample], now: i64) -> Json {
    let x = |t: i64| 30.0 + (365.0 * (DAY - (now - t)) as f64 / DAY as f64);
    let y = |v: f64| 125.0 - v.clamp(0.0, 100.0) * 1.1;
    let path = |f: &dyn Fn(&Sample) -> f64| {
        let mut out = String::new();
        let mut prev: Option<i64> = None;
        let step = (samples.len() / 240).max(1);
        for s in samples.iter().step_by(step) {
            let gap = prev.is_none_or(|p| s.t - p > 600.max(step as i64 * 120));
            out.push_str(&format!(
                "{}{:.1} {:.1}",
                if gap { "M" } else { "L" },
                x(s.t),
                y(f(s))
            ));
            prev = Some(s.t);
        }
        out
    };
    let labels: Vec<Json> = (0..=6)
        .map(|i| {
            let t = now - DAY + i * DAY / 6;
            let l = chrono::DateTime::from_timestamp(t, 0)
                .map(|t| t.with_timezone(&chrono::Local).format("%-I%p").to_string())
                .unwrap_or_default();
            json!(l)
        })
        .collect();
    let since = samples.first().map(|s| now - s.t).unwrap_or(0);
    let note = if since < 23 * 3600 {
        format!(
            "since {}",
            ago(&chrono::DateTime::from_timestamp(now - since, 0)
                .map(|t| t.to_rfc3339())
                .unwrap_or_default())
        )
    } else {
        String::new()
    };
    json!({ "cpu": path(&|s| s.cpu), "mem": path(&|s| s.mem), "disk": path(&|s| s.disk), "labels": labels, "note": note })
}

fn answer(
    q: &str,
    wls: &[Workload],
    targets: &[Target],
    problems: &[Json],
    events: &[Json],
    last: Option<Sample>,
) -> Json {
    let q = q.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| q.contains(w));
    let line = |p: &Json| json!({ "text": format!("{} {}", st(&p["title"]), st(&p["detail"])), "href": p["show"] });
    let named = wls
        .iter()
        .find(|w| q.contains(&w.name.to_lowercase()) || q.contains(&w.short().to_lowercase()));
    if let Some(w) = named {
        let mut lines = Vec::new();
        if w.status == "failed" {
            let (why, _) = plain(w);
            lines.push(json!({ "text": format!("{} failed its last deploy ({}). {why}", w.short(), ago(&w.last_run)), "href": w.href() }));
        } else {
            lines.push(json!({ "text": format!("{} is {}; its last run was {}.", w.short(), w.status, if w.last_run.is_empty() { "never".into() } else { ago(&w.last_run) }), "href": w.href() }));
        }
        if w.known {
            lines.push(json!({ "text": format!("{} of {} containers are fine.", w.up(), w.expected()), "href": w.href() }));
        }
        for c in w.containers.iter().filter(|c| !c.ok()) {
            lines.push(json!({ "text": format!("{}: {}", c.service, c.word().1), "href": format!("/logs/{}/{}?org={}", w.name, c.service, w.org) }));
        }
        return json!({ "title": w.name, "lines": lines });
    }
    if has(&[
        "broken", "wrong", "problem", "fail", "error", "issue", "fix", "alert", "health", "status",
        "ok?",
    ]) {
        if problems.is_empty() {
            return json!({ "title": "Nothing is broken.", "lines": [] });
        }
        return json!({ "title": format!("{} thing(s) need you", problems.len()), "lines": problems.iter().map(line).collect::<Vec<_>>() });
    }
    if has(&[
        "change",
        "yesterday",
        "happen",
        "recent",
        "last",
        "deploy",
        "new",
    ]) {
        return json!({ "title": "Latest first", "lines": events.iter().take(6).map(|e| json!({ "text": format!("{} ({})", st(&e["text"]), st(&e["when"])), "href": e["href"] })).collect::<Vec<_>>() });
    }
    if has(&["open", "url", "link", "login", "where", "port"]) {
        let lines: Vec<Json> = wls.iter().filter_map(|w| Some(json!({ "text": format!("{}: http://localhost:{}", w.short(), w.ui_port?), "href": w.href() }))).collect();
        return json!({ "title": if lines.is_empty() { "No environment is published on a local port." } else { "Open them at" }, "lines": lines });
    }
    if has(&["target", "server", "machine", "vm"]) {
        return json!({ "title": "Targets", "lines": targets.iter().map(|t| json!({ "text": format!("{}: {}", t.name, if t.ok { "answering" } else { "not answering" }), "href": format!("/targets?org={}", t.org) })).collect::<Vec<_>>() });
    }
    if has(&["cpu", "memory", "ram", "disk", "space"])
        && let Some(s) = last
    {
        return json!({ "title": format!("CPU {:.0}%, memory {:.0}%, disk {:.0}%", s.cpu, s.mem, s.disk), "lines": [] });
    }
    json!({ "title": "I answer from what ikit knows: problems, deploys, links, targets, this machine, or an environment by name (e.g. dev-007).", "lines": [] })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wl(name: &str, groups: &[&str]) -> Workload {
        Workload {
            org: "o".into(),
            name: name.into(),
            env: "dev".into(),
            target: "laptop".into(),
            status: "applied".into(),
            known: true,
            services: groups
                .iter()
                .map(|g| Service {
                    name: format!("{g}-svc"),
                    group: g.to_string(),
                    exposed: vec![],
                    root: true,
                })
                .collect(),
            ..Default::default()
        }
    }
    fn run(service: &str) -> Container {
        Container {
            service: service.into(),
            state: "running".into(),
            up: Some(99_999),
            ..Default::default()
        }
    }

    #[test]
    fn inspect_is_read_by_project() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T04:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let v = json!([{ "RestartCount": 51, "State": { "Status": "running", "StartedAt": "2026-12-01T03:30:00.5Z", "Health": { "Status": "healthy" } }, "Config": { "Labels": { "com.docker.compose.project": "p", "com.docker.compose.service": "w" } } }]);
        let c = &parse_inspect(&v, now)["p"][0];
        assert_eq!(
            (c.service.as_str(), c.restarts, c.up),
            ("w", 51, Some(1799))
        );
        assert!(c.looping() && !c.ok());
        // Up for a day since: not a loop any more.
        assert!(
            Container {
                up: Some(90_000),
                ..c.clone()
            }
            .ok()
        );
    }

    #[test]
    fn df_output() {
        assert_eq!(
            parse_df(
                "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/x 100 94 5 95% /\n"
            ),
            Some((95.0, 5120))
        );
    }

    #[test]
    fn under_docker_desktop_apps_are_paired_through_host_docker_internal() {
        let pf = Workload {
            gw_at: vec!["127.0.0.1:10000".into()],
            ..wl("wl-o-dev-001", &["data", "platform"])
        };
        let app = Workload {
            gw_url: "http://host.docker.internal:10000".into(),
            ..wl("wl-o-dev-002", &["data", "app"])
        };
        let all = vec![pf.clone(), app.clone()];
        assert_eq!(
            platform_of(&app, &all).map(|p| p.short()),
            Some("dev-001".into())
        );
        // Not a platform on another machine with the same loopback port.
        let elsewhere = Workload {
            target: "other".into(),
            ..pf
        };
        assert!(platform_of(&app, &[elsewhere, app.clone()]).is_none());
    }

    #[test]
    fn apps_are_paired_by_gateway_address() {
        let pf = Workload {
            gw_at: vec!["172.17.0.1:10003".into()],
            ..wl("wl-o-dev-008", &["data", "platform"])
        };
        let app = Workload {
            gw_url: "http://172.17.0.1:10003".into(),
            ..wl("wl-o-dev-009", &["data", "app"])
        };
        let alone = wl("wl-o-dev-007", &["data", "app"]);
        let all = vec![pf, app.clone(), alone.clone()];
        assert_eq!(
            platform_of(&app, &all).map(|p| p.short()),
            Some("dev-008".into())
        );
        assert!(platform_of(&alone, &all).is_none());
        let byhost = Workload {
            gw_url: "https://gw.example.com/".into(),
            ..app.clone()
        };
        let pf2 = Workload {
            gw_hosts: vec!["gw.example.com".into()],
            ..wl("wl-o-dev-010", &["platform"])
        };
        assert!(platform_of(&byhost, &[pf2]).is_some());
    }

    #[test]
    fn a_missing_gateway_is_explained_and_offers_connect() {
        let mut app = wl("wl-o-dev-007", &["app"]);
        app.status = "failed".into();
        app.containers = vec![run("app-svc")];
        app.last_error = "hook `seed` (script:seed-app) failed: param PLATFORM_GW_URL: `service.launchpad.env.PLATFORM_GW_URL` has no value in wl-o-dev-007".into();
        let p = problems(
            &[app.clone(), wl("wl-o-dev-008", &["platform"])],
            &[],
            None,
            0,
        );
        assert_eq!(
            p[0]["detail"],
            "Its seed script needs PLATFORM_GW_URL, which is empty. Containers still run the old version."
        );
        assert_eq!(p[0]["fixHref"], "/connect/wl-o-dev-007?org=o");
        // With no platform to connect to, it can only be deployed again.
        assert_eq!(problems(&[app], &[], None, 0)[0]["action"], "apply");
    }

    #[test]
    fn looping_and_missing_containers_are_problems_unknown_ones_are_not() {
        let mut w = wl("wl-o-dev-008", &["platform", "data"]);
        w.containers = vec![
            Container {
                restarts: 51,
                up: Some(60),
                ..run("platform-svc")
            },
            run("data-svc"),
        ];
        let p = problems(&[w.clone()], &[], None, 0);
        assert_eq!(p.len(), 1);
        assert!(st(&p[0]["title"]).contains("restarted 51 times"));
        w.containers.pop();
        assert_eq!(problems(&[w.clone()], &[], None, 0).len(), 2);
        w.known = false;
        w.containers.clear();
        assert!(problems(&[w], &[], None, 0).is_empty());
    }

    #[test]
    fn the_trend_breaks_where_the_console_was_off() {
        let s = |t| Sample {
            t,
            cpu: 50.0,
            mem: 0.0,
            disk: 100.0,
        };
        let t = trend(&[s(1000), s(1060), s(9000)], 10_000);
        assert_eq!(st(&t["cpu"]).matches('M').count(), 2);
        assert!(st(&t["cpu"]).contains("70.0"));
    }

    #[test]
    fn ask_answers_from_the_snapshot() {
        let mut w = wl("wl-o-dev-007", &["app"]);
        w.ui_port = Some(10000);
        let a = |q: &str| answer(q, std::slice::from_ref(&w), &[], &[], &[], None);
        assert_eq!(
            a("What is broken right now?")["title"],
            "Nothing is broken."
        );
        assert_eq!(a("why did dev-007 fail?")["title"], "wl-o-dev-007");
        assert!(st(&a("what is the link")["lines"][0]["text"]).contains("localhost:10000"));
    }
}
