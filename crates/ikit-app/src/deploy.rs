//! Deploying workloads to their target with Docker Compose: plan, apply, status, destroy.
//!
//! The compose project for a workload lives in `orgs/<org>/deploy/<workload>/` for a local
//! target and in `~/.ikit/<org>/<workload>/` on an SSH target. Those files are the record of
//! what was last applied, so `plan` diffs against what the target actually has.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use ikit_core::{
    Connection, HookPhase, Network, Run, RunAction, RunResult, Target, Workload, WorkloadStatus,
};
use ikit_net::Member;
use ikit_provider::compose::{
    self, COMPOSE_FILE, LinkedWorkload, Plan, Rendered, SECRETS_FILE, ServiceInput, WorkloadInput,
    ZT_SIDECAR, ZtSidecar,
};
use ikit_state::NewRun;
use serde::{Deserialize, Serialize};

use crate::hooks::{HookOutcome, HookPlan};
use crate::ports::ClaimScope;
use crate::targets::ssh_args;
use crate::{App, AppError, ExecOutput, Result};

pub(crate) const QUICK: Duration = Duration::from_secs(60);
/// `docker compose up --wait` pulls images and waits for health checks.
const DEPLOY: Duration = Duration::from_secs(15 * 60);
/// How long the ZeroTier sidecar gets to start answering `zerotier-cli`.
const SIDECAR_ATTEMPTS: u32 = 15;
const SIDECAR_INTERVAL: Duration = Duration::from_secs(2);
/// A lock older than this belongs to a run that died.
const STALE_LOCK: chrono::Duration = chrono::Duration::minutes(30);

#[derive(Debug, Clone, Serialize)]
pub struct DeployPlan {
    pub workload: String,
    pub target: String,
    /// The workload's status before this plan; a failed apply is retried even without changes.
    pub status: WorkloadStatus,
    pub plan: Plan,
    /// Hook scripts and whether they would run.
    pub hooks: Vec<HookPlan>,
    /// Reasons `apply` will refuse to run, e.g. unpinned images in a prod env.
    pub blockers: Vec<String>,
    /// The workload's site on the target's reverse proxy, if it has routes (or had).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<crate::EdgePlan>,
    /// Buckets and queues `apply` creates before deploying.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<crate::ResourcePlan>,
    /// IAM users, policies and keys of services on backends with per-service keys.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub identities: Vec<crate::IdentityPlan>,
    /// Things that won't stop the apply but likely need attention.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Another run (an apply or destroy) holds the lock: the target is changing, so this
    /// plan may be out of date the moment it finishes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked_by: Option<String>,
    #[serde(skip)]
    pub rendered: Rendered,
}

impl DeployPlan {
    /// Whether `apply` would do anything.
    pub fn needs_apply(&self) -> bool {
        !self.plan.is_empty()
            || !self.resources.is_empty()
            || !self.identities.is_empty()
            || self.status != WorkloadStatus::Applied
            || self.edge.as_ref().is_some_and(|e| !e.changes.is_empty())
            || self
                .hooks
                .iter()
                .any(|h| h.pending() > 0 || !h.changed().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContainerStatus {
    pub service: String,
    #[serde(default)]
    pub image: String,
    pub state: String,
    pub health: String,
    pub status: String,
    pub ports: Vec<String>,
    /// Compose's hash of the service config the container was created from.
    #[serde(skip)]
    pub config_hash: String,
    /// The container's name, for `docker inspect`.
    #[serde(skip)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyReport {
    pub run_id: i64,
    pub plan: DeployPlan,
    pub containers: Vec<ContainerStatus>,
    /// Hook steps that ran (pre-apply and post-apply).
    pub hooks_ran: Vec<HookOutcome>,
    /// The ZeroTier sidecar's member, authorized by the apply, if the workload runs one.
    pub zerotier: Option<Member>,
    /// Images pulled by `apply --pull`, with the image each service ran before and after.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pulled: Vec<PulledImage>,
}

/// How `deploy_apply_with` runs.
#[derive(Debug, Clone, Default)]
pub struct ApplyOptions {
    /// Re-run hook scripts that changed after being applied.
    pub allow_changed: bool,
    /// Pull these services' images before starting them (`docker compose pull`), so a
    /// floating tag such as `:latest` picks up what was pushed since. `Some(vec![])` pulls
    /// every service. Refused in envs that require digest-pinned images.
    pub pull: Option<Vec<String>>,
}

/// A service's image around an `apply --pull`: the image ID its container ran before the
/// pull and after the apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PulledImage {
    pub service: String,
    pub image: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl PulledImage {
    /// Whether the service now runs a different image than before the pull.
    pub fn changed(&self) -> bool {
        self.before != self.after
    }
}

/// The program and arguments of `docker compose <args>` for `project` at `place`.
pub(crate) fn compose_argv(
    place: &Place,
    project: &str,
    args: &[&str],
) -> (&'static str, Vec<String>) {
    match place {
        Place::Local(dir) => {
            let d = dir.display().to_string();
            let mut all: Vec<String> = vec![
                "compose".into(),
                "--project-directory".into(),
                d.clone(),
                "-p".into(),
                project.into(),
            ];
            for f in [COMPOSE_FILE, SECRETS_FILE] {
                all.extend(["-f".to_owned(), format!("{d}/{f}")]);
            }
            all.extend(args.iter().map(|a| a.to_string()));
            ("docker", all)
        }
        Place::Ssh { args: ssh, dir } => {
            let script = format!(
                "cd {} && docker compose -p {} -f {COMPOSE_FILE} -f {SECRETS_FILE} {}",
                sh(dir),
                sh(project),
                args.iter()
                    .map(|a| sh_word(a))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let mut all = ssh.clone();
            all.push(script);
            ("ssh", all)
        }
    }
}

/// Image IDs of the project's containers by service, from `docker compose images --format
/// json`. Container names are `<project>-<service>-<n>`.
pub(crate) fn parse_compose_images(
    project: &str,
    json: &str,
) -> BTreeMap<String, (String, String)> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "ID")]
        id: String,
        #[serde(rename = "ContainerName")]
        container: String,
        #[serde(rename = "Repository", default)]
        repository: String,
        #[serde(rename = "Tag", default)]
        tag: String,
    }
    let rows: Vec<Row> = serde_json::from_str(json.trim()).unwrap_or_default();
    let prefix = format!("{project}-");
    let mut out = BTreeMap::new();
    for r in rows {
        let Some(rest) = r.container.strip_prefix(&prefix) else {
            continue;
        };
        let service = match rest.rsplit_once('-') {
            Some((svc, n)) if n.chars().all(|c| c.is_ascii_digit()) => svc,
            _ => rest,
        };
        let image = if r.tag.is_empty() {
            r.repository
        } else {
            format!("{}:{}", r.repository, r.tag)
        };
        out.entry(service.to_owned()).or_insert((r.id, image));
    }
    out
}

/// Where a workload's compose project lives.
pub(crate) enum Place {
    Local(PathBuf),
    Ssh { args: Vec<String>, dir: String },
}

/// The process id in a lock holder such as `cli:me (pid 123)`.
fn holder_pid(holder: &str) -> Option<i32> {
    let (_, pid) = holder.rsplit_once("(pid ")?;
    pid.trim_end_matches(')').parse().ok().filter(|p| *p > 0)
}

/// Whether a process runs on this machine (assumed where that can't be told).
#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    // Signal 0 only checks; EPERM means it exists but isn't ours.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn process_alive(_pid: i32) -> bool {
    true
}

/// The org's `remote.yaml`, if its state is shared.
fn org_remote_path(org: &crate::OrgPaths) -> Option<PathBuf> {
    Some(org.dir.join("remote.yaml")).filter(|p| p.exists())
}

/// Single-quotes `s` for a POSIX shell.
pub(crate) fn sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `s` as one shell word: unchanged when it is plainly safe, single-quoted otherwise.
pub(crate) fn sh_word(s: &str) -> String {
    let safe = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,".contains(c));
    if safe { s.to_owned() } else { sh(s) }
}

pub(crate) fn failed(what: &str, out: &ExecOutput) -> AppError {
    let tail: Vec<&str> = out
        .stderr
        .lines()
        .chain(out.stdout.lines())
        .filter(|l| !l.trim().is_empty())
        .collect();
    let tail = tail[tail.len().saturating_sub(15)..].join("\n");
    let detail = if out.timed_out {
        "timed out".to_owned()
    } else if let Some(hint) = bind_hint(&out.stderr).or_else(|| bind_hint(&out.stdout)) {
        format!("{hint}\n{tail}")
    } else {
        tail
    };
    AppError::Invalid(format!("{what} failed: {detail}"))
}

/// What Docker means by `listen tcp4 172.17.0.1:10001: bind: can't assign requested address`:
/// a port is published on an address the host doesn't have.
fn bind_hint(text: &str) -> Option<String> {
    let line = text.lines().find(|l| {
        let l = l.to_ascii_lowercase();
        l.contains("assign requested address")
    })?;
    // `listen tcp4 IP:PORT:` or `listen udp IP:PORT:`; `[v6]:PORT` too.
    let addr = line
        .split("listen ")
        .nth(1)
        .and_then(|r| r.split_whitespace().nth(1))
        .map(|a| a.trim_end_matches(':'));
    let Some((ip, port)) = addr.and_then(|a| a.rsplit_once(':')) else {
        return Some(
            "a port is published on an address the target's host doesn't have (bind IP not present on host)"
                .into(),
        );
    };
    let ip = ip.trim_matches(['[', ']']);
    let why = if ip == "172.17.0.1" {
        " It is Docker's bridge on a Linux host; under Docker Desktop, OrbStack or Colima the engine runs in a VM and the host has no such address."
    } else {
        ""
    };
    Some(format!(
        "bind IP not present on host: port {port} is published on {ip}, which isn't an address of the target's host.{why} \
         Publish it on 127.0.0.1 instead (`ikit svc publish <service> 127.0.0.1:{port}:<container port> --remove {port}`)."
    ))
}

/// `docker compose ps --format json` prints one object per line (newer) or one array (older).
pub(crate) fn parse_ps(stdout: &str) -> Vec<ContainerStatus> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Publisher {
        #[serde(rename = "URL", default)]
        url: String,
        target_port: u16,
        published_port: u16,
        protocol: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Ps {
        service: String,
        #[serde(default)]
        image: String,
        state: String,
        #[serde(default)]
        health: String,
        /// `k=v,k=v`; label values may contain commas, so look keys up by prefix.
        #[serde(default)]
        labels: String,
        #[serde(default)]
        status: String,
        #[serde(default)]
        publishers: Option<Vec<Publisher>>,
        #[serde(default)]
        name: String,
    }
    let trimmed = stdout.trim();
    let rows: Vec<Ps> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).unwrap_or_default()
    } else {
        trimmed
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    };
    let mut out: Vec<ContainerStatus> = rows
        .into_iter()
        .map(|r| ContainerStatus {
            ports: r
                .publishers
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p.published_port != 0)
                .map(|p| {
                    format!(
                        "{}:{}->{}/{}",
                        p.url, p.published_port, p.target_port, p.protocol
                    )
                })
                .collect(),
            config_hash: r
                .labels
                .split(',')
                .find_map(|l| l.strip_prefix("com.docker.compose.config-hash="))
                .unwrap_or_default()
                .to_owned(),
            name: r.name,
            service: r.service,
            image: r.image,
            state: r.state,
            health: r.health,
            status: r.status,
        })
        .collect();
    out.sort_by(|a, b| a.service.cmp(&b.service));
    out
}

impl App {
    pub(crate) fn place(&self, target: &Target, workload: &str) -> Result<Place> {
        match &target.connection {
            Connection::Local => Ok(Place::Local(self.org.dir.join("deploy").join(workload))),
            Connection::Ssh { .. } => Ok(Place::Ssh {
                args: ssh_args(&target.connection),
                dir: format!(".ikit/{}/{workload}", self.org.name),
            }),
            Connection::K8s { .. } => Err(AppError::Invalid(format!(
                "target `{}` is a Kubernetes cluster; deploying to clusters arrives in Phase 5 (use a VM target for now)",
                target.name
            ))),
        }
    }

    pub(crate) async fn ssh(
        &self,
        args: &[String],
        script: &str,
        stdin: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let mut all = args.to_vec();
        all.push(script.to_owned());
        Ok(self.exec.run("ssh", &all, stdin, timeout).await?)
    }

    /// `docker <args>` on the target: here, or over ssh.
    pub(crate) async fn docker(&self, place: &Place, args: &[&str]) -> Result<ExecOutput> {
        match place {
            Place::Local(_) => {
                let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
                Ok(self.exec.run("docker", &args, None, QUICK).await?)
            }
            Place::Ssh { args: ssh, .. } => {
                let script = std::iter::once("docker".to_owned())
                    .chain(args.iter().map(|a| sh_word(a)))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.ssh(ssh, &script, None, QUICK).await
            }
        }
    }

    pub(crate) async fn read_file(&self, place: &Place, name: &str) -> Result<Option<String>> {
        match place {
            Place::Local(dir) => match std::fs::read_to_string(dir.join(name)) {
                Ok(s) => Ok(Some(s)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            },
            Place::Ssh { args, dir } => {
                let path = sh(&format!("{dir}/{name}"));
                let out = self
                    .ssh(
                        args,
                        &format!("if [ -f {path} ]; then cat {path}; else exit 3; fi"),
                        None,
                        QUICK,
                    )
                    .await?;
                match out.code {
                    Some(0) => Ok(Some(out.stdout)),
                    Some(3) => Ok(None),
                    _ => Err(failed("reading the applied files over ssh", &out)),
                }
            }
        }
    }

    /// Writes the compose files. Both are owner-only; the secrets file must be.
    async fn write_files(&self, place: &Place, rendered: &Rendered) -> Result<()> {
        let secrets = if rendered.secrets.is_empty() {
            "services: {}\n".to_owned()
        } else {
            rendered.secrets.clone()
        };
        let files = [
            (COMPOSE_FILE, rendered.compose.as_str()),
            (SECRETS_FILE, secrets.as_str()),
        ];
        match place {
            Place::Local(dir) => {
                std::fs::create_dir_all(dir)?;
                for (name, content) in files {
                    write_private(&dir.join(name), content)?;
                }
            }
            Place::Ssh { args, dir } => {
                for (name, content) in files {
                    let script =
                        format!("umask 077 && mkdir -p {d} && cat > {d}/{name}", d = sh(dir));
                    let out = self
                        .ssh(args, &script, Some(content.as_bytes()), QUICK)
                        .await?;
                    if !out.success() {
                        return Err(failed(&format!("writing {name} over ssh"), &out));
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn compose(
        &self,
        place: &Place,
        project: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<ExecOutput> {
        self.compose_with(place, project, args, None, timeout).await
    }

    /// `docker compose` for the workload's project, locally or over ssh, feeding `stdin`.
    pub(crate) async fn compose_with(
        &self,
        place: &Place,
        project: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let (program, all) = compose_argv(place, project, args);
        Ok(self.exec.run(program, &all, stdin, timeout).await?)
    }

    /// The command that runs `docker compose <args>` for the selected workload on its target
    /// (`docker …` locally, `ssh … 'cd … && docker compose …'` remotely), for callers that
    /// run it themselves with the terminal attached, such as `ikit logs --follow`.
    pub async fn compose_command(
        &self,
        workload: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>)> {
        let wl = self.workload_get(workload).await?;
        let target = self.target_show(&wl.target).await?;
        let place = self.place(&target, workload)?;
        let (program, argv) = compose_argv(&place, workload, args);
        Ok((program.to_owned(), argv))
    }

    async fn docker_login(
        &self,
        place: &Place,
        host: &str,
        username: &str,
        password: &str,
    ) -> Result<()> {
        let out = match place {
            Place::Local(_) => {
                let args: Vec<String> = ["login", host, "--username", username, "--password-stdin"]
                    .map(str::to_owned)
                    .to_vec();
                self.exec
                    .run("docker", &args, Some(password.as_bytes()), QUICK)
                    .await?
            }
            Place::Ssh { args, .. } => {
                let script = format!(
                    "docker login {} --username {} --password-stdin",
                    sh(host),
                    sh(username)
                );
                self.ssh(args, &script, Some(password.as_bytes()), QUICK)
                    .await?
            }
        };
        if !out.success() {
            return Err(failed(&format!("docker login to {host}"), &out));
        }
        Ok(())
    }

    /// The workload's compose files, with secret values read from the keychain.
    pub async fn render_workload(&self, workload: &str) -> Result<Rendered> {
        let input = self.workload_input(workload).await?;
        compose::render(&input).map_err(|e| AppError::Invalid(e.to_string()))
    }

    /// Everything the renderer needs about a workload, with secret values from the keychain.
    pub(crate) async fn workload_input(&self, workload: &str) -> Result<WorkloadInput> {
        let detail = self.workload_show(workload).await?;
        let services = self.service_inputs(workload, true).await?;
        let zerotier = self.zt_sidecar_network(workload).await?.map(|n| ZtSidecar {
            network_id: n.network_id,
        });
        let external_networks = self
            .store
            .networks()
            .docker_networks(detail.workload.id)
            .await?;
        let providers = self
            .store
            .networks()
            .providers_of(detail.workload.id)
            .await?;
        let consumers = self
            .store
            .networks()
            .consumers_of(detail.workload.id)
            .await?;
        let mut host_aliases = self.route_hosts(workload).await?;
        let mut linked = Vec::new();
        for provider in providers {
            host_aliases.extend(self.route_hosts(&provider).await?);
            linked.push(LinkedWorkload {
                services: self.service_inputs(&provider, false).await?,
                workload: provider,
            });
        }
        host_aliases.sort();
        host_aliases.dedup();
        Ok(WorkloadInput {
            org: self.org.name.clone(),
            workload: workload.to_owned(),
            env: detail.workload.env.clone(),
            services,
            zerotier,
            external_networks,
            linked,
            offers_link: !consumers.is_empty(),
            host_aliases,
        })
    }

    /// Everything the renderer needs about a workload's services. `publish` adds the
    /// loopback ports its routes need (only the workload being rendered publishes).
    async fn service_inputs(&self, workload: &str, publish: bool) -> Result<Vec<ServiceInput>> {
        let detail = self.workload_show(workload).await?;
        let mut route_publishes = if publish {
            self.route_publishes(&detail.workload).await?
        } else {
            BTreeMap::new()
        };
        let mut urls = self.route_urls(workload).await?;
        let mut resources = self.resource_inputs(&detail.workload).await?;
        let mut specs = BTreeMap::new();
        for entry in self.store.registry().list().await? {
            specs.extend(entry.versions.into_iter().map(|v| (v.id, v.spec)));
        }
        let mut services = Vec::new();
        for mut instance in detail.services {
            // Routed ports are published on the host's loopback for the reverse proxy.
            instance
                .publish
                .extend(route_publishes.remove(&instance.name).unwrap_or_default());
            // What renders is the service's own hardening over its env's profile.
            instance.hardening =
                self.effective_hardening(&detail.workload.env, &instance.hardening)?;
            let secrets: BTreeMap<String, String> = if instance.secret_env.is_empty() {
                BTreeMap::new()
            } else {
                let key = self.service_secret_key(workload, &instance.name);
                let json = self.secrets.get(&key)?.ok_or_else(|| {
                    AppError::Invalid(format!(
                        "secret {key} is missing; set the secrets again with `ikit svc set {} --secret ... --wl {workload}`",
                        instance.name
                    ))
                })?;
                serde_json::from_str(&json).map_err(|e| {
                    AppError::Invalid(format!("secret {key} is not valid JSON: {e}"))
                })?
            };
            // Two instances of one version share its spec.
            let spec = specs.get(&instance.version_id).cloned().unwrap_or_default();
            services.push(ServiceInput {
                urls: urls.remove(&instance.name).unwrap_or_default(),
                resources: resources.remove(&instance.name).unwrap_or_default(),
                instance,
                spec,
                secrets,
            });
        }
        Ok(services)
    }

    /// What `apply` would change on the target.
    /// Attaches the hooks the workload needs (`auto_hooks`), then plans: what an apply
    /// should carry out.
    pub async fn deploy_plan_for_apply(&self, workload: &str) -> Result<DeployPlan> {
        if self.ensure_service_dbs_script(false).await? {
            tracing::info!("updated script create-service-dbs to ikit's current version");
        }
        for name in self.ensure_builtin_scripts().await? {
            tracing::info!("added ikit's built-in script {name}");
        }
        self.sync_auto_hooks(workload).await?;
        for made in self.fill_missing_generated(workload).await? {
            tracing::info!("generated {made}");
        }
        for line in self.move_auto_ports(workload, true).await? {
            tracing::info!("{line}");
        }
        self.deploy_plan(workload).await
    }

    /// Host ports ikit picked (`auto`) that something else now holds: each moved to a free
    /// one (with `write`), or what would move. Ports a person chose stay blockers.
    pub async fn move_auto_ports(&self, workload: &str, write: bool) -> Result<Vec<String>> {
        let wl = self.workload_get(workload).await?;
        let mine = self.store.workloads().services(wl.id).await?;
        if !mine.iter().any(|s| s.publish.iter().any(|p| p.auto)) {
            return Ok(vec![]);
        }
        let scope = ClaimScope {
            except: Some(&wl.name),
            skip_drafts: true,
            probe: true,
        };
        let ports = self.host_ports(&wl.target, scope).await?;
        let mut out = Vec::new();
        for s in &mine {
            for p in s.publish.iter().filter(|p| p.auto) {
                let Some(c) = ports.clash(p) else { continue };
                let why = format!("host port {} is {}", p.host, c.owner);
                if !write {
                    out.push(format!(
                        "`{}`: {why}; apply moves it to a free port",
                        s.name
                    ));
                    continue;
                }
                // Moving keeps where it is reachable from (no bind: every interface).
                let bind = p.bind.clone().unwrap_or_else(|| "0.0.0.0".to_owned());
                let req = ikit_core::PortRequest {
                    bind: Some(bind.clone()),
                    host: None,
                    container: p.container,
                    udp: p.udp,
                };
                let moved = self
                    .service_publish(workload, &s.name, vec![req], &[p.host])
                    .await?;
                let to = moved
                    .publish
                    .iter()
                    .find(|q| {
                        q.container == p.container
                            && q.udp == p.udp
                            && q.bind.as_ref() == Some(&bind)
                    })
                    .map_or_else(|| "?".to_owned(), |q| q.host.to_string());
                out.push(format!("`{}`: {why}; moved to {to}", s.name));
            }
        }
        Ok(out)
    }

    pub async fn deploy_plan(&self, workload: &str) -> Result<DeployPlan> {
        let wl = self.workload_get(workload).await?;
        let target = self.target_show(&wl.target).await?;
        let place = self.place(&target, workload)?;
        let rendered = self.render_workload(workload).await?;
        let applied_compose = self.read_file(&place, COMPOSE_FILE).await?;
        let applied_secrets = self
            .read_file(&place, SECRETS_FILE)
            .await?
            .unwrap_or_default();
        let plan = compose::diff(
            applied_compose
                .as_deref()
                .map(|c| (c, applied_secrets.as_str())),
            &rendered,
        )
        .map_err(|e| {
            AppError::Invalid(format!(
                "the applied compose file on {} is unreadable: {e}",
                target.name
            ))
        })?;
        let hooks = self.hook_plans(workload, wl.status, &place).await?;
        let mut blockers = Vec::new();
        let unpinned = self.unpinned_for_env(workload).await?;
        if !unpinned.is_empty() {
            blockers.push(format!(
                "`{}` deploys need digest-pinned images; pin {} with `ikit registry version pin <service> <version>`",
                wl.env,
                unpinned.join(", ")
            ));
        }
        let (port_blockers, port_notes) = self.port_clashes(&wl).await?;
        blockers.extend(port_blockers);
        blockers.extend(self.docker_network_blockers(&wl, &place).await?);
        let (edge, edge_blockers) = self.edge_plan(&wl, &target).await?;
        blockers.extend(edge_blockers);
        let (resources, resource_blockers) = self.resource_plans(&wl).await?;
        blockers.extend(resource_blockers);
        let identities = self.identity_plans(&wl).await?;
        let mut warnings = self.boundary_warnings(&wl).await?;
        // Hooks scripts attach themselves that this workload doesn't have yet: apply
        // attaches them first (`deploy_plan_for_apply`).
        for (hook, script) in self.auto_hooks_pending(workload).await?.added {
            warnings.push(format!(
                "apply attaches hook `{hook}` first: it runs `{script}`, which this workload needs"
            ));
        }
        warnings.extend(port_notes);
        let (exposed_blockers, exposed) = self.exposure_notes(&wl).await?;
        blockers.extend(exposed_blockers);
        warnings.extend(exposed);
        warnings.extend(self.move_auto_ports(workload, false).await?);
        warnings.extend(self.link_notes(&wl).await?);
        warnings.extend(self.shared_key_notes(&wl).await?);
        Ok(DeployPlan {
            workload: workload.to_owned(),
            target: target.name,
            status: wl.status,
            plan,
            hooks,
            blockers,
            edge,
            resources,
            identities,
            warnings,
            locked_by: self.lock_holder(&wl).await?,
            rendered,
        })
    }

    /// Ports `wl` publishes on every interface: blockers in envs listed in
    /// `ports.refuse_all_interfaces`, warnings elsewhere.
    async fn exposure_notes(&self, wl: &Workload) -> Result<(Vec<String>, Vec<String>)> {
        let refused = self.config()?.ports.refuse_all_interfaces.contains(&wl.env);
        let mut notes = Vec::new();
        for s in self.store.workloads().services(wl.id).await? {
            for p in s
                .publish
                .iter()
                .filter(|p| p.exposure() == ikit_core::Exposure::All)
            {
                let fix = format!(
                    "ikit svc publish {} 127.0.0.1:{}:{} --remove {}",
                    s.name, p.host, p.container, p.host
                );
                notes.push(if refused {
                    format!(
                        "`{}` is published on all interfaces (0.0.0.0:{h} and [::]:{h}), which `{}` refuses; bind it to one address: `{fix}`",
                        s.name, wl.env, h = p.host
                    )
                } else {
                    format!(
                        "`{}` is published on all interfaces (0.0.0.0:{h} and [::]:{h}): reachable from every network, past UFW and the INPUT chain; to keep it on this machine: `{fix}`",
                        s.name, h = p.host
                    )
                });
            }
        }
        Ok(if refused {
            (notes, vec![])
        } else {
            (vec![], notes)
        })
    }

    /// Host ports `wl` publishes that are reserved in the org config, that another workload
    /// on its target, one that may have containers there (not a draft), already publishes or
    /// routes to, or that the host shows in use (a listening process, another container).
    /// `wl`'s own running containers do not count: apply replaces them.
    ///
    /// Also returns why the host's listeners could not be checked, if they could not.
    async fn port_clashes(&self, wl: &Workload) -> Result<(Vec<String>, Vec<String>)> {
        let mine = self.store.workloads().services(wl.id).await?;
        if mine.iter().all(|s| s.publish.is_empty()) {
            return Ok((vec![], vec![]));
        }
        let scope = ClaimScope {
            except: Some(&wl.name),
            skip_drafts: true,
            probe: true,
        };
        let ports = self.host_ports(&wl.target, scope).await?;
        let mut clashes = Vec::new();
        let mut notes = ports.notes.clone();
        for s in &mine {
            for p in &s.publish {
                if let Some(r) = ports.policy.reserved_by_org(p.host) {
                    clashes.push(format!(
                        "`{}` publishes {p}, but host port {} is reserved in config.yaml (ports.reserved: {r}); \
                         move it with `ikit svc publish {} <port>:{} --remove {} --wl {}`",
                        s.name, p.host, s.name, p.container, p.host, wl.name,
                    ));
                    continue;
                }
                if let Some(why) = p.bind.as_deref().and_then(|b| ports.missing_address(b)) {
                    clashes.push(format!(
                        "`{}` publishes {p}, but {why}, so Docker can't bind it; \
                         publish it on loopback with `ikit svc publish {} 127.0.0.1:{}:{}{} --remove {} --wl {}`",
                        s.name,
                        s.name,
                        p.host,
                        p.container,
                        if p.udp { "/udp" } else { "" },
                        p.host,
                        wl.name,
                    ));
                    continue;
                }
                let Some(c) = ports.clash(p) else {
                    if let Some(c) = ports.proxy_upstream(p).filter(|_| !p.auto) {
                        notes.push(format!(
                            "`{}` publishes {p}; host port {} on `{}` is {}: fine if that \
                             route is meant for this service",
                            s.name, p.host, ports.target, c.owner
                        ));
                    }
                    continue;
                };
                // ikit's own pick: apply moves it (`move_auto_ports`).
                if p.auto {
                    continue;
                }
                let free = c
                    .owner
                    .workload()
                    .map(|w| format!(", or free it in {w}"))
                    .unwrap_or_default();
                clashes.push(format!(
                    "`{}` publishes {p}, but host port {} on `{}` is already {} ({}); \
                     move it with `ikit svc publish {} <port>:{} --remove {} --wl {}`{free}",
                    s.name,
                    p.host,
                    ports.target,
                    c.owner,
                    c.describe_port(),
                    s.name,
                    p.container,
                    p.host,
                    wl.name,
                ));
            }
        }
        Ok((clashes, notes))
    }

    pub(crate) async fn lock(&self, wl: &Workload, holder: &str) -> Result<()> {
        let locks = self.store.workloads();
        let stale = chrono::Utc::now() - STALE_LOCK;
        let Some(mut by) = locks.try_lock(wl.id, holder, stale).await? else {
            return Ok(());
        };
        // A run that was killed leaves its lock. Its pid is this machine's unless the org's
        // state is shared; if that process is gone, so is its claim.
        if org_remote_path(&self.org).is_none()
            && holder_pid(&by).is_some_and(|pid| !process_alive(pid))
        {
            match locks.try_lock(wl.id, holder, chrono::Utc::now()).await? {
                None => {
                    tracing::warn!("took over the lock of a run that was killed ({by})");
                    return Ok(());
                }
                Some(other) => by = other,
            }
        }
        Err(AppError::Locked(format!(
            "{} is locked by another run ({by}); try again when it finishes",
            wl.name
        )))
    }

    /// Who holds `wl`'s lock, unless that run was killed (its process is gone).
    pub async fn lock_holder(&self, wl: &Workload) -> Result<Option<String>> {
        let by = self.store.workloads().lock_holder(wl.id).await?;
        Ok(by.filter(|by| {
            org_remote_path(&self.org).is_some() || holder_pid(by).is_none_or(process_alive)
        }))
    }

    /// Applies `expected` (from [`App::deploy_plan`]). Refused if the plan changed since.
    /// `allow_changed` re-runs hook scripts that changed after being applied.
    pub async fn deploy_apply(
        &self,
        expected: &DeployPlan,
        actor: &str,
        allow_changed: bool,
    ) -> Result<ApplyReport> {
        let opts = ApplyOptions {
            allow_changed,
            ..Default::default()
        };
        self.deploy_apply_with(expected, actor, &opts).await
    }

    /// [`App::deploy_apply`] with options, such as pulling images first.
    pub async fn deploy_apply_with(
        &self,
        expected: &DeployPlan,
        actor: &str,
        opts: &ApplyOptions,
    ) -> Result<ApplyReport> {
        let wl = self.workload_get(&expected.workload).await?;
        if let Some(services) = &opts.pull {
            self.check_pull(&wl, services).await?;
        }
        let holder = format!("{actor} (pid {})", std::process::id());
        self.lock(&wl, &holder).await?;
        let result = self.apply_locked(&wl, expected, actor, opts).await;
        self.store.workloads().unlock(wl.id, &holder).await?;
        result
    }

    /// Whether `apply --pull` may run on `workload` for `services` (empty: all of them).
    pub async fn deploy_check_pull(&self, workload: &str, services: &[String]) -> Result<()> {
        let wl = self.workload_get(workload).await?;
        self.check_pull(&wl, services).await
    }

    /// `apply --pull` floats on tags, which envs that require digest-pinned images refuse;
    /// the services named must be in the workload.
    pub(crate) async fn check_pull(&self, wl: &Workload, services: &[String]) -> Result<()> {
        if self.config()?.require_digest_envs.contains(&wl.env) {
            return Err(AppError::Invalid(format!(
                "`{}` deploys use digest-pinned images, so there is nothing to pull: deploy a version with `ikit svc deploy <service> --version <x.y.z>`",
                wl.env
            )));
        }
        let known: BTreeSet<String> = self
            .services_list(&wl.name)
            .await?
            .into_iter()
            .map(|s| s.name)
            .collect();
        if let Some(unknown) = services.iter().find(|s| !known.contains(*s)) {
            return Err(AppError::NotFound(format!(
                "service `{unknown}` in {} (its services: {})",
                wl.name,
                known.into_iter().collect::<Vec<_>>().join(", ")
            )));
        }
        Ok(())
    }

    /// Image IDs the project's containers run, by service (empty if none run yet).
    async fn container_images(
        &self,
        place: &Place,
        project: &str,
    ) -> Result<BTreeMap<String, (String, String)>> {
        let out = self
            .compose(place, project, &["images", "--format", "json"], QUICK)
            .await?;
        if !out.success() {
            return Ok(Default::default());
        }
        Ok(parse_compose_images(project, &out.stdout))
    }

    async fn apply_locked(
        &self,
        wl: &Workload,
        expected: &DeployPlan,
        actor: &str,
        opts: &ApplyOptions,
    ) -> Result<ApplyReport> {
        let allow_changed = opts.allow_changed;
        let plan = self.deploy_plan(&wl.name).await?;
        if let Some(b) = plan.blockers.first() {
            return Err(AppError::Invalid(b.clone()));
        }
        // Keep this org's claim file on the host current before the ports go live.
        self.share_port_claims(&wl.target).await;
        if plan.plan != expected.plan
            || plan.rendered != expected.rendered
            || plan.resources != expected.resources
            || plan.identities != expected.identities
            || plan.edge.as_ref().map(|e| &e.changes) != expected.edge.as_ref().map(|e| &e.changes)
        {
            return Err(AppError::Invalid(format!(
                "{} changed since it was planned; run `ikit plan` and apply again",
                wl.name
            )));
        }
        let target = self.target_show(&wl.target).await?;
        let place = self.place(&target, &wl.name)?;
        let plan_json = serde_json::to_string(&plan.plan).expect("plan serializes");
        let run = NewRun {
            action: RunAction::Apply,
            actor,
            plan_json: &plan_json,
            compose_yaml: Some(&plan.rendered.compose),
        };
        let run_id = self.store.workloads().start_run(wl.id, run).await?;

        let outcome = async {
            // Resources first: services read their names and URLs from the compose file.
            let created = !self.ensure_resources(wl).await?.is_empty();
            // Then the services' own IAM users, which need the resources' ARNs.
            let keyed = self.ensure_identities(wl).await?;
            let rendered = if created || keyed || !plan.identities.is_empty() {
                self.render_workload(&wl.name).await?
            } else {
                plan.rendered.clone()
            };
            let mut ran = self
                .run_phase(
                    wl,
                    &place,
                    HookPhase::PreApply,
                    Some(run_id),
                    allow_changed,
                    None,
                )
                .await?;
            self.write_files(&place, &rendered).await?;
            self.ensure_link_networks(wl, &place).await?;
            let logins = self.store.registry().logins().await?;
            let hosts: BTreeSet<String> = rendered
                .images
                .iter()
                .map(|i| compose::image_registry(i))
                .collect();
            for login in logins.iter().filter(|l| hosts.contains(&l.host)) {
                let password = self.registry_password(&login.host)?;
                self.docker_login(&place, &login.host, &login.username, &password)
                    .await?;
            }
            // `apply --pull`: fetch what the tags point at now; `up` below then recreates
            // only the containers whose image changed.
            let before = match &opts.pull {
                Some(services) => {
                    let before = self.container_images(&place, &wl.name).await?;
                    let mut args = vec!["pull", "--quiet"];
                    args.extend(services.iter().map(String::as_str));
                    let out = self.compose(&place, &wl.name, &args, DEPLOY).await?;
                    if !out.success() {
                        return Err(failed("docker compose pull", &out));
                    }
                    Some(before)
                }
                None => None,
            };
            // Data services first when hooks must prepare them (databases, roles) before
            // the services that use them start.
            let services = self.store.workloads().services(wl.id).await?;
            let data: Vec<&str> = services
                .iter()
                .filter(|s| s.group == ikit_core::Category::Data)
                .map(|s| s.name.as_str())
                .collect();
            let has_post_data = self
                .hook_list(&wl.name)
                .await?
                .iter()
                .any(|h| h.phase == HookPhase::PostData);
            if has_post_data && !data.is_empty() {
                let mut args = vec!["up", "--detach", "--wait", "--wait-timeout", "600"];
                args.extend(&data);
                let out = self.compose(&place, &wl.name, &args, DEPLOY).await?;
                if !out.success() {
                    return Err(failed("docker compose up (data services)", &out));
                }
                let data_up = Workload {
                    status: WorkloadStatus::Applied,
                    ..wl.clone()
                };
                ran.extend(
                    self.run_phase(
                        &data_up,
                        &place,
                        HookPhase::PostData,
                        Some(run_id),
                        allow_changed,
                        None,
                    )
                    .await?,
                );
            }
            // A workload with only static or address routes has no containers; Compose
            // refuses `up` without services, and `down` clears any it had before.
            let no_services = self.store.workloads().services(wl.id).await?.is_empty();
            let args: &[&str] = if no_services {
                &["down", "--remove-orphans"]
            } else {
                &[
                    "up",
                    "--detach",
                    "--remove-orphans",
                    "--wait",
                    "--wait-timeout",
                    "600",
                ]
            };
            let out = self.compose(&place, &wl.name, args, DEPLOY).await?;
            if !out.success() {
                return Err(failed(&format!("docker compose {}", args[0]), &out));
            }
            let pulled = match (&before, &opts.pull) {
                (Some(before), Some(services)) => {
                    let after = self.container_images(&place, &wl.name).await?;
                    let names: Vec<String> = if services.is_empty() {
                        after.keys().cloned().collect()
                    } else {
                        services.clone()
                    };
                    names
                        .into_iter()
                        .map(|service| {
                            let b = before.get(&service);
                            let a = after.get(&service);
                            PulledImage {
                                image: a.or(b).map(|(_, i)| i.clone()).unwrap_or_default(),
                                before: b.map(|(id, _)| id.clone()),
                                after: a.map(|(id, _)| id.clone()),
                                service,
                            }
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
            // Services run with their new keys now; the rotated-out ones can go.
            self.retire_keys(wl).await?;
            // The proxy switches over once the services are up and healthy.
            if let Some(edge) = &plan.edge {
                self.edge_apply(&target, &wl.name, edge).await?;
            }
            // Authorized before post-apply hooks, which may reach the workload over ZeroTier.
            let zerotier = match self.zt_sidecar_network(&wl.name).await? {
                Some(network) => Some(self.authorize_sidecar(&place, &wl.name, &network).await?),
                None => None,
            };
            // Post-apply hooks see the workload as applied (services are up).
            let up = Workload {
                status: WorkloadStatus::Applied,
                ..wl.clone()
            };
            ran.extend(
                self.run_phase(
                    &up,
                    &place,
                    HookPhase::PostApply,
                    Some(run_id),
                    allow_changed,
                    None,
                )
                .await?,
            );
            Ok((ran, zerotier, pulled))
        }
        .await;

        match outcome {
            Ok((hooks_ran, zerotier, pulled)) => {
                self.store
                    .workloads()
                    .set_status(wl.id, WorkloadStatus::Applied)
                    .await?;
                self.store
                    .workloads()
                    .finish_run(run_id, RunResult::Ok, None)
                    .await?;
                let containers = self.deploy_status(&wl.name).await.unwrap_or_default();
                Ok(ApplyReport {
                    run_id,
                    plan,
                    containers,
                    hooks_ran,
                    zerotier,
                    pulled,
                })
            }
            Err(e) => {
                self.store
                    .workloads()
                    .set_status(wl.id, WorkloadStatus::Failed)
                    .await?;
                self.store
                    .workloads()
                    .finish_run(run_id, RunResult::Failed, Some(&e.to_string()))
                    .await?;
                Err(e)
            }
        }
    }

    /// Containers of the workload on its target (empty if nothing is deployed).
    pub async fn deploy_status(&self, workload: &str) -> Result<Vec<ContainerStatus>> {
        let wl = self.workload_get(workload).await?;
        let target = self.target_show(&wl.target).await?;
        let place = self.place(&target, workload)?;
        if self.read_file(&place, COMPOSE_FILE).await?.is_none() {
            return Ok(vec![]);
        }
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
        Ok(parse_ps(&out.stdout))
    }

    /// Stops and removes the workload's containers, and its volumes (data) if `volumes`.
    /// The workload definition stays, back in `draft`.
    pub async fn deploy_destroy(&self, workload: &str, volumes: bool, actor: &str) -> Result<i64> {
        let wl = self.workload_get(workload).await?;
        let holder = format!("{actor} (pid {})", std::process::id());
        self.lock(&wl, &holder).await?;
        let result = async {
            let target = self.target_show(&wl.target).await?;
            let place = self.place(&target, workload)?;
            let plan_json = serde_json::json!({ "volumes": volumes }).to_string();
            let run = NewRun {
                action: RunAction::Destroy,
                actor,
                plan_json: &plan_json,
                compose_yaml: None,
            };
            let run_id = self.store.workloads().start_run(wl.id, run).await?;
            let outcome = async {
                if self.read_file(&place, COMPOSE_FILE).await?.is_some() {
                    for o in self
                        .run_phase(
                            &wl,
                            &place,
                            HookPhase::PreDestroy,
                            Some(run_id),
                            false,
                            None,
                        )
                        .await?
                    {
                        if let Some(w) = o.warning {
                            tracing::warn!(hook = %o.hook, "{w}");
                        }
                    }
                    // Deleting the volumes deletes the sidecar's identity; revoke it too.
                    let sidecar = match self.zt_sidecar_network(workload).await? {
                        Some(n) if volumes => self
                            .sidecar_node(&place, workload)
                            .await
                            .ok()
                            .map(|node| (n, node)),
                        _ => None,
                    };
                    // Stop sending traffic before the containers go.
                    self.edge_remove_site(&target, workload).await?;
                    let mut args = vec!["down", "--remove-orphans"];
                    if volumes {
                        args.push("--volumes");
                    }
                    let out = self.compose(&place, workload, &args, DEPLOY).await?;
                    if !out.success() {
                        return Err(failed("docker compose down", &out));
                    }
                    if let Some((network, node)) = sidecar
                        && let Err(e) = self.zt_authorize(&network.name, &node, false, None).await
                    {
                        tracing::warn!(
                            "could not deauthorize ZeroTier node {node} on `{}`: {e}",
                            network.name
                        );
                    }
                }
                match &place {
                    Place::Local(dir) => match std::fs::remove_dir_all(dir) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                        _ => {}
                    },
                    Place::Ssh { args, dir } => {
                        let out = self
                            .ssh(args, &format!("rm -rf {}", sh(dir)), None, QUICK)
                            .await?;
                        if !out.success() {
                            return Err(failed("removing the compose files over ssh", &out));
                        }
                    }
                }
                Ok(())
            }
            .await;
            match outcome {
                Ok(()) => {
                    self.store
                        .workloads()
                        .set_status(wl.id, WorkloadStatus::Draft)
                        .await?;
                    self.store
                        .workloads()
                        .finish_run(run_id, RunResult::Ok, None)
                        .await?;
                    Ok(run_id)
                }
                Err(e) => {
                    self.store
                        .workloads()
                        .set_status(wl.id, WorkloadStatus::Failed)
                        .await?;
                    self.store
                        .workloads()
                        .finish_run(run_id, RunResult::Failed, Some(&e.to_string()))
                        .await?;
                    Err(e)
                }
            }
        }
        .await;
        self.store.workloads().unlock(wl.id, &holder).await?;
        result
    }

    /// The network whose ZeroTier sidecar `workload` runs, if any.
    pub(crate) async fn zt_sidecar_network(&self, workload: &str) -> Result<Option<Network>> {
        Ok(self
            .zt_for_workload(workload)
            .await?
            .filter(|n| n.sidecars.iter().any(|w| w == workload)))
    }

    /// The node ID of the workload's running ZeroTier sidecar.
    async fn sidecar_node(&self, place: &Place, workload: &str) -> Result<String> {
        let args = ["exec", "-T", ZT_SIDECAR, "zerotier-cli", "-j", "info"];
        let out = self.compose(place, workload, &args, QUICK).await?;
        if !out.success() {
            return Err(failed("zerotier-cli info in the sidecar", &out));
        }
        let info = ikit_net::parse_info(&out.stdout).map_err(crate::zerotier::net)?;
        Ok(info.address)
    }

    /// Waits for the sidecar's ZeroTier service, then authorizes its node on `network`,
    /// named after the workload.
    async fn authorize_sidecar(
        &self,
        place: &Place,
        workload: &str,
        network: &Network,
    ) -> Result<Member> {
        let mut attempt = 0;
        let node = loop {
            attempt += 1;
            match self.sidecar_node(place, workload).await {
                Ok(node) => break node,
                Err(e) if attempt >= SIDECAR_ATTEMPTS => {
                    return Err(AppError::Invalid(format!(
                        "the ZeroTier sidecar did not start: {e}. On the target, \
                         `/dev/net/tun` must exist and ZeroTier must not already run on the host"
                    )));
                }
                Err(_) => tokio::time::sleep(SIDECAR_INTERVAL).await,
            }
        };
        let (member, _) = self
            .zt_authorize_with_address(network, &node, workload)
            .await?;
        Ok(member)
    }

    pub async fn workload_runs(&self, workload: &str, limit: i64) -> Result<Vec<Run>> {
        let wl = self.workload_get(workload).await?;
        Ok(self.store.workloads().runs(wl.id, limit).await?)
    }
}

/// Writes `content` readable by the owner only (0600 on Unix).
pub(crate) fn write_private(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(0o600);
        let mut f = opts.open(path)?;
        // `mode` only applies to new files; tighten files that already existed.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(content.as_bytes())
    }
    #[cfg(not(unix))]
    {
        opts.open(path)?.write_all(content.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use ikit_core::Category;

    use super::*;
    use crate::testing::app;
    use crate::{Exec, ServiceRequest};

    #[test]
    fn compose_images_are_keyed_by_service() {
        let json = r#"[
          {"ID":"sha256:aa","ContainerName":"dev-wl-x-00001-web-1","Repository":"ghcr.io/acme/web","Tag":"latest"},
          {"ID":"sha256:bb","ContainerName":"dev-wl-x-00001-sim-worker-2","Repository":"ghcr.io/acme/sim-worker","Tag":"1.0"},
          {"ID":"sha256:cc","ContainerName":"dev-wl-x-00001-sim-worker-1","Repository":"ghcr.io/acme/sim-worker","Tag":"1.0"},
          {"ID":"sha256:dd","ContainerName":"other-project-web-1","Repository":"web","Tag":"latest"}
        ]"#;
        let images = parse_compose_images("dev-wl-x-00001", json);
        assert_eq!(images.len(), 2);
        assert_eq!(
            images["web"],
            ("sha256:aa".to_owned(), "ghcr.io/acme/web:latest".to_owned())
        );
        assert_eq!(images["sim-worker"].0, "sha256:bb");
        assert!(parse_compose_images("p", "not json").is_empty());
    }

    #[test]
    fn lock_holders_name_their_process() {
        assert_eq!(holder_pid("cli:me (pid 123)"), Some(123));
        assert_eq!(holder_pid("mcp"), None);
        assert!(process_alive(std::process::id() as i32));
        assert!(!process_alive(i32::MAX));
    }

    #[tokio::test]
    async fn a_killed_runs_lock_is_taken_over_unless_state_is_shared() {
        let (_tmp, app, _) = crate::testing::app().await;
        app.target_attach("box", ikit_core::Connection::Local)
            .await
            .unwrap();
        let wl = app.workload_create("dev", "box", None).await.unwrap();
        let dead = format!("cli:me (pid {})", i32::MAX);
        let mine = format!("cli:me (pid {})", std::process::id());
        app.lock(&wl, &dead).await.unwrap();
        // A killed run's lock doesn't count as a run in progress.
        assert_eq!(app.lock_holder(&wl).await.unwrap(), None);
        // Shared state: the process may be on another machine.
        let remote = app.org.dir.join("remote.yaml");
        std::fs::write(&remote, "").unwrap();
        assert!(app.lock(&wl, &mine).await.is_err());
        std::fs::remove_file(&remote).unwrap();
        app.lock(&wl, &mine).await.unwrap();
        // A live one keeps it, and the workload can't be removed under it.
        let err = app.lock(&wl, &dead).await.unwrap_err();
        assert!(matches!(err, AppError::Locked(_)), "{err}");
        assert_eq!(app.lock_holder(&wl).await.unwrap(), Some(mine.clone()));
        let err = app
            .workload_remove(&wl.name, Default::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("locked by another run"), "{err}");
    }

    /// Answers docker commands like a healthy daemon and records them.
    #[derive(Default)]
    struct FakeDocker {
        calls: Mutex<Vec<String>>,
        fail_up: Mutex<VecDeque<bool>>,
        /// Rows of `_ikit_hook_ledger`: (hook, script) → checksum.
        ledger: Mutex<BTreeMap<(String, String), String>>,
        /// SQL piped into `exec` calls.
        sql: Mutex<Vec<String>>,
        /// What the host listener probe prints, or why it fails.
        listeners: Mutex<String>,
        listeners_fail: Mutex<Option<String>>,
        /// Claim files written to the host.
        claims: Mutex<Vec<String>>,
        /// Whether `compose pull` ran: `compose images` then reports a newer image.
        pulled: Mutex<bool>,
        /// What the edge probe prints (`@@adapt` …), empty: no proxy on the host.
        edge: Mutex<String>,
    }

    impl FakeDocker {
        /// Plays the database for `compose exec ... psql`: answers ledger reads, records
        /// script runs, and fails scripts containing `FAIL`.
        fn exec_sql(&self, input: &str) -> ExecOutput {
            self.sql.lock().unwrap().push(input.to_owned());
            let ok = |stdout: String| ExecOutput {
                code: Some(0),
                stdout,
                ..Default::default()
            };
            if let Some(rest) = input.split("WHERE hook = '").nth(1) {
                let hook = rest.split('\'').next().unwrap();
                let rows: Vec<String> = self
                    .ledger
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((h, _), _)| h == hook)
                    .map(|((_, s), c)| format!("{s}|{c}"))
                    .collect();
                return ok(rows.join("\n"));
            }
            if input.contains("FAIL") {
                return ExecOutput {
                    code: Some(3),
                    stderr: "ERROR:  syntax error at or near \"FAIL\"".into(),
                    ..Default::default()
                };
            }
            if let Some(values) = input.split("VALUES ('").nth(1) {
                let parts: Vec<&str> = values.split('\'').collect();
                let (hook, script, sum) = (parts[0], parts[2], parts[4]);
                self.ledger
                    .lock()
                    .unwrap()
                    .insert((hook.into(), script.into()), sum.into());
            }
            ok(String::new())
        }
    }

    #[async_trait]
    impl Exec for FakeDocker {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            stdin: Option<&[u8]>,
            _: Duration,
        ) -> io::Result<ExecOutput> {
            let line = format!("{program} {}", args.join(" "));
            self.calls.lock().unwrap().push(line.clone());
            if line.contains("FROM pg_database") {
                return Ok(ExecOutput {
                    code: Some(0),
                    stdout: "app\npostgres\n".into(),
                    ..Default::default()
                });
            }
            if line.contains("pg_dump") {
                let dump = b"PGDMP\x00binary\xff".to_vec();
                return Ok(ExecOutput {
                    code: Some(0),
                    raw_stdout: dump,
                    ..Default::default()
                });
            }
            if line.contains("pg_restore") {
                self.sql
                    .lock()
                    .unwrap()
                    .push(format!("RESTORE {:?}", stdin.unwrap_or_default()));
                return Ok(ExecOutput {
                    code: Some(0),
                    ..Default::default()
                });
            }
            if line.contains("/var/lib/ikit/ports") && line.contains("mv -f") {
                self.claims
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(stdin.unwrap_or_default()).into_owned());
                return Ok(ExecOutput {
                    code: Some(0),
                    ..Default::default()
                });
            }
            if line.contains("caddy adapt") {
                return Ok(ExecOutput {
                    code: Some(0),
                    stdout: self.edge.lock().unwrap().clone(),
                    ..Default::default()
                });
            }
            if line.contains("ss -Htulnp") {
                return Ok(match &*self.listeners_fail.lock().unwrap() {
                    None => ExecOutput {
                        code: Some(0),
                        stdout: self.listeners.lock().unwrap().clone(),
                        ..Default::default()
                    },
                    Some(e) => ExecOutput {
                        code: Some(1),
                        stderr: e.clone(),
                        ..Default::default()
                    },
                });
            }
            if line.contains("zerotier-cli -j info") {
                return Ok(ExecOutput {
                    code: Some(0),
                    stdout: r#"{"address":"f1e2d3c4b5","online":true,"version":"1.14.2"}"#.into(),
                    ..Default::default()
                });
            }
            if line.contains(" exec -T ") && line.contains("FAIL") {
                return Ok(ExecOutput {
                    code: Some(127),
                    stderr: "sh: syntax error: FAIL".into(),
                    ..Default::default()
                });
            }
            if line.contains(" exec -T ") {
                return Ok(self.exec_sql(&String::from_utf8_lossy(stdin.unwrap_or_default())));
            }
            let ok = |stdout: &str| {
                Ok(ExecOutput {
                    code: Some(0),
                    stdout: stdout.into(),
                    ..Default::default()
                })
            };
            if line.contains(" up ") && self.fail_up.lock().unwrap().pop_front().unwrap_or(false) {
                return Ok(ExecOutput {
                    code: Some(1),
                    stderr: "container redis is unhealthy".into(),
                    ..Default::default()
                });
            }
            if line.contains(" pull --quiet") {
                *self.pulled.lock().unwrap() = true;
                return ok("");
            }
            if line.contains(" images --format json") {
                let id = if *self.pulled.lock().unwrap() {
                    "sha256:new"
                } else {
                    "sha256:old"
                };
                let project = args
                    .iter()
                    .position(|a| a == "-p")
                    .map(|i| args[i + 1].clone())
                    .unwrap_or_default();
                return ok(&format!(
                    r#"[{{"ID":"{id}","ContainerName":"{project}-redis-1","Repository":"redis","Tag":"7.4.1"}}]"#
                ));
            }
            if line.contains(" ps ") {
                return ok(
                    r#"{"Service":"redis","State":"running","Health":"healthy","Status":"Up 3 seconds","Publishers":[{"URL":"0.0.0.0","TargetPort":6379,"PublishedPort":16379,"Protocol":"tcp"}]}"#,
                );
            }
            ok("")
        }
    }

    async fn setup() -> (tempfile::TempDir, App, Arc<FakeDocker>) {
        let (dir, app, _) = app().await;
        let docker = Arc::new(FakeDocker::default());
        let app = app.with_exec(docker.clone());
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let req = ServiceRequest {
            name: None,
            registry: "redis".into(),
            constraint: "7".parse().unwrap(),
            group: Category::Data,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add("dev-wl-acme-00001", vec![req])
            .await
            .unwrap();
        (dir, app, docker)
    }

    #[tokio::test]
    async fn apply_pull_pulls_before_up_and_reports_new_images() {
        let (_dir, app, docker) = setup().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        // Nothing changed in the plan, yet a pull still runs and recreates what changed.
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert!(!plan.needs_apply());
        assert!(
            app.deploy_check_pull("dev-wl-acme-00001", &["nope".into()])
                .await
                .unwrap_err()
                .to_string()
                .contains("nope")
        );
        let opts = ApplyOptions {
            pull: Some(vec!["redis".into()]),
            ..Default::default()
        };
        let report = app.deploy_apply_with(&plan, "test", &opts).await.unwrap();
        assert_eq!(report.pulled.len(), 1, "{:?}", report.pulled);
        let p = &report.pulled[0];
        assert_eq!(p.service, "redis");
        assert_eq!(p.before.as_deref(), Some("sha256:old"));
        assert_eq!(p.after.as_deref(), Some("sha256:new"));
        assert!(p.changed());
        let calls = docker.calls.lock().unwrap().clone();
        let pull = calls.iter().position(|c| c.contains(" pull --quiet redis"));
        let up = calls.iter().rposition(|c| c.contains(" up --detach"));
        assert!(pull.is_some() && pull < up, "{calls:?}");
    }

    fn release(version: &str, digest: Option<char>) -> crate::VersionDeploy {
        crate::VersionDeploy {
            service: "redis".into(),
            version: version.parse().unwrap(),
            image: None,
            digest: digest.map(|c| format!("sha256:{}", c.to_string().repeat(64))),
            rollback: true,
        }
    }

    #[tokio::test]
    async fn svc_deploy_registers_pins_and_applies_a_version() {
        let (_dir, app, _) = setup().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();

        let report = app
            .service_deploy_version("dev-wl-acme-00001", &release("7.9.0", Some('a')), "test")
            .await
            .unwrap();
        let p = &report.prepared;
        assert!(p.registered && p.pinned);
        assert_eq!(p.previous.to_string(), "7.4.1");
        assert_eq!(p.image, "redis:7.9.0");
        assert!(report.apply.is_some());
        let svc = &app.services_list("dev-wl-acme-00001").await.unwrap()[0];
        assert_eq!(svc.version.to_string(), "7.9.0");
        assert_eq!(svc.constraint.to_string(), "7.9.0");
        let compose = app
            .render_workload("dev-wl-acme-00001")
            .await
            .unwrap()
            .compose;
        assert!(compose.contains("redis:7.9.0@sha256:aaaa"), "{compose}");

        // Again with the same digest: nothing to do. With another one: the tag moved.
        let again = app
            .service_deploy_version("dev-wl-acme-00001", &release("7.9.0", Some('a')), "test")
            .await
            .unwrap();
        assert!(!again.prepared.registered && again.apply.is_none());
        let err = app
            .service_deploy_version("dev-wl-acme-00001", &release("7.9.0", Some('b')), "test")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("must never move"), "{err}");
        let err = app
            .service_deploy_version("dev-wl-acme-00001", &release("7.9.1", Some('z')), "test")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("not of the form"), "{err}");
    }

    #[tokio::test]
    async fn svc_deploy_rolls_back_when_the_apply_fails() {
        let (_dir, app, docker) = setup().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();

        docker.fail_up.lock().unwrap().push_back(true);
        let err = app
            .service_deploy_version("dev-wl-acme-00001", &release("7.9.0", Some('c')), "test")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("rolled back to 7.4.1"), "{err}");
        assert!(err.contains("removed from the registry"), "{err}");
        let entry = app.registry_show("redis").await.unwrap();
        assert!(entry.version(&"7.9.0".parse().unwrap()).is_none());
        let svc = &app.services_list("dev-wl-acme-00001").await.unwrap()[0];
        assert_eq!(svc.version.to_string(), "7.4.1");
        assert_eq!(
            app.workload_get("dev-wl-acme-00001").await.unwrap().status,
            WorkloadStatus::Applied
        );
    }

    #[tokio::test]
    async fn prune_keeps_the_newest_and_versions_in_use() {
        let (_dir, app, _) = setup().await;
        for v in ["7.5.0", "7.6.0"] {
            let add = crate::registry::AddVersion {
                version: v.parse().unwrap(),
                image: format!("redis:{v}"),
                digest: None,
                release_notes: None,
                spec: None,
                copy_from: None,
            };
            app.registry_version_add("redis", add).await.unwrap();
        }
        let names = |vs: &[semver::Version]| vs.iter().map(ToString::to_string).collect::<Vec<_>>();
        let (dry, _) = app.registry_version_prune("redis", 1, true).await.unwrap();
        assert_eq!(names(&dry), ["7.5.0"]);
        assert_eq!(app.registry_show("redis").await.unwrap().versions.len(), 3);
        let (removed, in_use) = app.registry_version_prune("redis", 1, false).await.unwrap();
        assert_eq!(names(&removed), ["7.5.0"]);
        assert_eq!(names(&in_use), ["7.4.1"]);
        let left: Vec<String> = app
            .registry_show("redis")
            .await
            .unwrap()
            .versions
            .iter()
            .map(|v| v.version.to_string())
            .collect();
        assert_eq!(left, ["7.6.0", "7.4.1"]);
    }

    #[tokio::test]
    async fn apply_pull_is_refused_where_digests_are_required() {
        let (_dir, app, _) = app().await;
        let app = app.with_exec(Arc::new(FakeDocker::default()));
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("prod", "laptop", None).await.unwrap();
        let err = app
            .deploy_check_pull("prod-wl-acme-00001", &[])
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("svc deploy"), "{err}");
    }

    #[tokio::test]
    async fn plan_apply_then_nothing_to_do() {
        let (_dir, app, docker) = setup().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert!(plan.plan.first_apply && plan.needs_apply());

        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        assert_eq!(report.containers[0].ports, ["0.0.0.0:16379->6379/tcp"]);
        let dir = app.org().dir.join("deploy/dev-wl-acme-00001");
        assert!(dir.join(COMPOSE_FILE).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(SECRETS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let calls = docker.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("-p dev-wl-acme-00001") && c.contains(" up --detach")),
            "{calls:?}"
        );
        assert_eq!(
            app.workload_get("dev-wl-acme-00001").await.unwrap().status,
            WorkloadStatus::Applied
        );

        let again = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert!(!again.needs_apply(), "{:?}", again.plan);
        assert_eq!(
            app.workload_runs("dev-wl-acme-00001", 5).await.unwrap()[0].result,
            RunResult::Ok
        );
    }

    #[tokio::test]
    async fn zerotier_sidecar_is_deployed_and_authorized() {
        let (_dir, app, docker) = setup().await;
        crate::testing::zt_profile(&app).await;
        let n = app
            .zt_create("dev-net", "zt", None, Some("dev-wl-acme-00001"))
            .await
            .unwrap();
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert!(
            !plan.rendered.compose.contains(ZT_SIDECAR),
            "off by default"
        );

        app.zt_sidecar("dev-wl-acme-00001", true).await.unwrap();
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert!(
            plan.plan.changes.iter().any(|c| c.service() == ZT_SIDECAR),
            "{:?}",
            plan.plan
        );
        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        let member = report.zerotier.unwrap();
        assert_eq!(member.node_id, "f1e2d3c4b5");
        assert!(member.authorized);
        assert_eq!(member.name, "dev-wl-acme-00001");
        assert!(!member.ips.is_empty());

        app.deploy_destroy("dev-wl-acme-00001", true, "test")
            .await
            .unwrap();
        let members = app.zt_members(&n.name).await.unwrap();
        assert!(!members[0].authorized, "destroy --volumes revokes the node");
        let calls = docker.calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("exec -T ikit-zerotier zerotier-cli -j info"))
        );
    }

    #[tokio::test]
    async fn stale_plan_is_refused() {
        let (_dir, app, _) = setup().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        let publish = vec!["16379:6379".parse().unwrap()];
        app.service_publish("dev-wl-acme-00001", "redis", publish, &[])
            .await
            .unwrap();
        let err = app.deploy_apply(&plan, "test", false).await.unwrap_err();
        assert!(
            err.to_string().contains("changed since it was planned"),
            "{err}"
        );
    }

    #[test]
    fn bind_failures_say_the_address_is_missing() {
        let err = "Error response from daemon: ports are not available: exposing port TCP 172.17.0.1:10001 -> 127.0.0.1:0: \
                   listen tcp4 172.17.0.1:10001: bind: can't assign requested address";
        let hint = bind_hint(err).unwrap();
        assert!(hint.starts_with("bind IP not present on host"), "{hint}");
        assert!(
            hint.contains("port 10001 is published on 172.17.0.1"),
            "{hint}"
        );
        assert!(hint.contains("Docker Desktop"), "{hint}");
        let v6 =
            bind_hint("listen tcp6 [fd00::5]:8080: bind: cannot assign requested address").unwrap();
        assert!(
            v6.contains("published on fd00::5") && !v6.contains("Docker Desktop"),
            "{v6}"
        );
        assert!(bind_hint("bind: cannot assign requested address").is_some());
        assert_eq!(
            bind_hint("Bind for 0.0.0.0:80 failed: port is already allocated"),
            None
        );
    }

    #[tokio::test]
    async fn failed_apply_is_recorded_and_retried() {
        let (_dir, app, docker) = setup().await;
        docker.fail_up.lock().unwrap().push_back(true);
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        let err = app.deploy_apply(&plan, "test", false).await.unwrap_err();
        assert!(err.to_string().contains("unhealthy"), "{err}");
        assert_eq!(
            app.workload_get("dev-wl-acme-00001").await.unwrap().status,
            WorkloadStatus::Failed
        );

        // Files are already on the target, but a failed workload still needs an apply.
        let retry = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert!(retry.plan.is_empty() && retry.needs_apply());
        app.deploy_apply(&retry, "test", false).await.unwrap();
        let runs = app.workload_runs("dev-wl-acme-00001", 5).await.unwrap();
        assert_eq!(
            runs.iter().map(|r| r.result).collect::<Vec<_>>(),
            [RunResult::Ok, RunResult::Failed]
        );
    }

    #[tokio::test]
    async fn destroy_removes_project_and_returns_to_draft() {
        let (_dir, app, docker) = setup().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        assert!(
            app.workload_remove("dev-wl-acme-00001", crate::ResourcePolicy::Refuse)
                .await
                .is_err(),
            "applied workloads must be destroyed first"
        );

        app.deploy_destroy("dev-wl-acme-00001", false, "test")
            .await
            .unwrap();
        assert!(!app.org().dir.join("deploy/dev-wl-acme-00001").exists());
        assert_eq!(
            app.workload_get("dev-wl-acme-00001").await.unwrap().status,
            WorkloadStatus::Draft
        );
        let calls = docker.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|c| c.ends_with("down --remove-orphans")),
            "{calls:?}"
        );
        app.workload_remove("dev-wl-acme-00001", crate::ResourcePolicy::Refuse)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn kubernetes_targets_are_not_deployable_yet() {
        let (_dir, app, _) = app().await;
        app.target_attach(
            "kind",
            Connection::K8s {
                context: "kind-kind".into(),
                kubeconfig: None,
            },
        )
        .await
        .unwrap();
        app.workload_create("dev", "kind", None).await.unwrap();
        let req = ServiceRequest {
            name: None,
            registry: "redis".into(),
            constraint: "latest".parse().unwrap(),
            group: Category::Data,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add("dev-wl-acme-00001", vec![req])
            .await
            .unwrap();
        assert!(
            app.deploy_plan("dev-wl-acme-00001")
                .await
                .unwrap_err()
                .to_string()
                .contains("Phase 5")
        );
    }

    #[tokio::test]
    async fn ssh_targets_get_files_and_compose_over_ssh() {
        let (_dir, app, _) = app().await;
        let docker = Arc::new(FakeDocker::default());
        let app = app.with_exec(docker.clone());
        let conn = Connection::Ssh {
            host: "10.0.0.5".into(),
            user: Some("ubuntu".into()),
            port: None,
            identity_file: None,
            zerotier: None,
        };
        app.target_attach("edge", conn).await.unwrap();
        app.workload_create("dev", "edge", None).await.unwrap();
        let req = ServiceRequest {
            name: None,
            registry: "redis".into(),
            constraint: "7".parse().unwrap(),
            group: Category::Data,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add("dev-wl-acme-00001", vec![req])
            .await
            .unwrap();
        app.registry_login("docker.io", "bot", "token")
            .await
            .unwrap();

        // The fake answers `cat` with an empty file, so this is a plan against an empty project.
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();

        let calls = docker.calls.lock().unwrap().clone();
        let dest = "ssh -o BatchMode=yes -o ConnectTimeout=10 ubuntu@10.0.0.5";
        assert!(calls.iter().all(|c| c.starts_with(dest)), "{calls:#?}");
        let dir = "'.ikit/acme/dev-wl-acme-00001'";
        assert!(
            calls.iter().any(|c| c.ends_with(&format!(
                "umask 077 && mkdir -p {dir} && cat > {dir}/secrets.compose.yaml"
            ))),
            "{calls:#?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c.ends_with("docker login 'docker.io' --username 'bot' --password-stdin")),
            "{calls:#?}"
        );
        let up = calls.iter().find(|c| c.contains(" up ")).unwrap();
        assert!(up.contains(&format!("cd {dir} && docker compose -p 'dev-wl-acme-00001' -f compose.yaml -f secrets.compose.yaml up --detach")), "{up}");
    }

    fn sql_hook(name: &str, service: &str, source: std::path::PathBuf) -> crate::NewHookRequest {
        crate::NewHookRequest {
            name: name.into(),
            phase: HookPhase::PostApply,
            fail_on_error: None,
            action: crate::HookRequest::Sql {
                service: service.into(),
                engine: None,
                database: None,
                source,
                via: ikit_core::SqlVia::Exec,
                store: false,
            },
        }
    }

    fn shell_hook(
        name: &str,
        phase: HookPhase,
        command: &str,
        service: Option<&str>,
    ) -> crate::NewHookRequest {
        crate::NewHookRequest {
            name: name.into(),
            phase,
            fail_on_error: None,
            action: crate::HookRequest::Shell {
                command: command.into(),
                service: service.map(Into::into),
            },
        }
    }

    #[tokio::test]
    async fn shell_hooks_run_in_their_phase() {
        let (_dir, app, docker) = setup().await;
        let wl = "dev-wl-acme-00001";
        app.hook_add(
            wl,
            shell_hook("warm", HookPhase::PreApply, "echo warm", Some("redis")),
        )
        .await
        .unwrap();
        app.hook_add(
            wl,
            shell_hook(
                "smoke",
                HookPhase::PostApply,
                "redis-cli ping",
                Some("redis"),
            ),
        )
        .await
        .unwrap();
        app.hook_add(
            wl,
            shell_hook(
                "bye",
                HookPhase::PreDestroy,
                "echo bye $IKIT_WORKLOAD",
                None,
            ),
        )
        .await
        .unwrap();

        let plan = app.deploy_plan(wl).await.unwrap();
        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        let steps: Vec<(&str, bool)> = report
            .hooks_ran
            .iter()
            .map(|o| (o.hook.as_str(), o.warning.is_some()))
            .collect();
        // On the first deploy the pre-apply in-service hook is skipped (nothing is running).
        assert_eq!(steps, [("warm", true), ("smoke", false)]);

        let calls = docker.calls.lock().unwrap().clone();
        let smoke = calls.iter().find(|c| c.contains("redis-cli ping")).unwrap();
        assert!(
            smoke.contains("exec -T -e IKIT_ENV=dev")
                && smoke.contains("-e IKIT_WORKLOAD=dev-wl-acme-00001"),
            "{smoke}"
        );

        // Second apply: pre-apply runs now that redis is up.
        let plan = app.deploy_plan(wl).await.unwrap();
        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        assert!(
            report.hooks_ran.iter().all(|o| o.warning.is_none()),
            "{:?}",
            report.hooks_ran
        );

        app.deploy_destroy(wl, false, "test").await.unwrap();
        let calls = docker.calls.lock().unwrap().clone();
        let bye = calls
            .iter()
            .position(|c| c.starts_with("env ") && c.contains("echo bye"))
            .expect("pre-destroy ran on the host");
        let down = calls
            .iter()
            .position(|c| c.ends_with("down --remove-orphans"))
            .unwrap();
        assert!(bye < down, "pre-destroy runs before down");
    }

    #[tokio::test]
    async fn post_data_hooks_run_between_the_data_and_the_rest() {
        let (_dir, app, docker) = setup().await;
        let wl = "dev-wl-acme-00001";
        app.hook_add(
            wl,
            shell_hook("dbs", HookPhase::PostData, "echo make-dbs", Some("redis")),
        )
        .await
        .unwrap();
        let plan = app.deploy_plan(wl).await.unwrap();
        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        assert_eq!(report.hooks_ran.len(), 1);
        assert!(
            report.hooks_ran[0].warning.is_none(),
            "{:?}",
            report.hooks_ran
        );

        let calls = docker.calls.lock().unwrap().clone();
        let data_up = calls
            .iter()
            .position(|c| c.contains("up --detach --wait --wait-timeout 600 redis"))
            .expect("data services start first");
        let hook = calls.iter().position(|c| c.contains("make-dbs")).unwrap();
        let all_up = calls
            .iter()
            .position(|c| c.contains("up --detach --remove-orphans"))
            .unwrap();
        assert!(data_up < hook && hook < all_up, "{calls:#?}");
    }

    #[tokio::test]
    async fn failing_hooks_follow_their_policy() {
        let (_dir, app, _) = setup().await;
        let wl = "dev-wl-acme-00001";
        // The fake answers `exec` with SQL semantics; a shell command containing FAIL fails.
        let mut soft = shell_hook("soft", HookPhase::PostApply, "FAIL soft", Some("redis"));
        soft.fail_on_error = Some(false);
        app.hook_add(wl, soft).await.unwrap();
        let plan = app.deploy_plan(wl).await.unwrap();
        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        assert!(
            report.hooks_ran[0]
                .warning
                .as_deref()
                .unwrap()
                .contains("syntax error"),
            "{:?}",
            report.hooks_ran
        );

        app.hook_add(
            wl,
            shell_hook("hard", HookPhase::PostApply, "FAIL hard", Some("redis")),
        )
        .await
        .unwrap();
        let plan = app.deploy_plan(wl).await.unwrap();
        let err = app.deploy_apply(&plan, "test", false).await.unwrap_err();
        assert!(
            err.to_string().contains("hook `hard` (shell) failed"),
            "{err}"
        );
        assert_eq!(
            app.workload_get(wl).await.unwrap().status,
            WorkloadStatus::Failed
        );
    }

    #[tokio::test]
    async fn http_hooks_keep_their_url_in_the_keychain() {
        let (_dir, app, secrets) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let req = crate::NewHookRequest {
            name: "slack".into(),
            phase: HookPhase::PostApply,
            fail_on_error: None,
            action: crate::HookRequest::Http {
                method: "post".into(),
                url: "https://hooks.slack.com/services/T0/B0/secret".into(),
                body: Some(r#"{"text":"{{workload}} applied"}"#.into()),
                headers: BTreeMap::new(),
            },
        };
        let hook = app.hook_add("dev-wl-acme-00001", req).await.unwrap();
        assert!(!hook.fail_on_error, "http hooks warn by default");
        let stored = serde_json::to_string(&hook).unwrap();
        assert!(
            !stored.contains("secret") && stored.contains("https://hooks.slack.com"),
            "{stored}"
        );
        let key = "org/acme/hook/dev-wl-acme-00001/slack";
        assert!(
            crate::SecretStore::get(secrets.as_ref(), key)
                .unwrap()
                .unwrap()
                .ends_with("/secret")
        );

        app.workload_remove("dev-wl-acme-00001", crate::ResourcePolicy::Refuse)
            .await
            .unwrap();
        assert_eq!(
            crate::SecretStore::get(secrets.as_ref(), key).unwrap(),
            None,
            "removed with the workload"
        );
    }

    async fn setup_postgres() -> (tempfile::TempDir, App, Arc<FakeDocker>, tempfile::TempDir) {
        let (dir, app, _) = app().await;
        let docker = Arc::new(FakeDocker::default());
        let app = app.with_exec(docker.clone());
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let req = ServiceRequest {
            name: None,
            registry: "postgres".into(),
            constraint: "16".parse().unwrap(),
            group: Category::Data,
            env: BTreeMap::from([("POSTGRES_PASSWORD".to_owned(), "pw".to_owned())]),
            backends: Vec::new(),
        };
        app.services_add("dev-wl-acme-00001", vec![req])
            .await
            .unwrap();
        let sql = tempfile::tempdir().unwrap();
        std::fs::write(
            sql.path().join("001_init.sql"),
            "CREATE TABLE orders (id int);",
        )
        .unwrap();
        std::fs::write(
            sql.path().join("R__views.sql"),
            "CREATE OR REPLACE VIEW v AS SELECT 1;",
        )
        .unwrap();
        let hook = sql_hook("schema", "postgres", sql.path().to_path_buf());
        app.hook_add("dev-wl-acme-00001", hook).await.unwrap();
        (dir, app, docker, sql)
    }

    #[tokio::test]
    async fn kept_sql_files_need_no_source_and_change_in_place() {
        let (_dir, app, _docker, _sql) = setup_postgres().await;
        let wl = "dev-wl-acme-00001";
        app.hook_remove(wl, "schema").await.unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("002_seed.sql"), "INSERT INTO t VALUES (1);").unwrap();
        std::fs::write(
            src.path().join("001_ext.sql"),
            "CREATE EXTENSION IF NOT EXISTS citext;",
        )
        .unwrap();
        let mut req = sql_hook("initdb", "postgres", src.path().to_path_buf());
        if let crate::HookRequest::Sql { store, .. } = &mut req.action {
            *store = true;
        }
        req.phase = HookPhase::PostData;
        app.hook_add(wl, req).await.unwrap();
        drop(src);

        // The files live in the hook: the folder is gone and the plan still has both, in order.
        let plan = app.deploy_plan(wl).await.unwrap();
        let names: Vec<&str> = plan.hooks[0]
            .scripts
            .iter()
            .map(|s| s.script.as_str())
            .collect();
        assert_eq!(names, ["001_ext.sql", "002_seed.sql"]);
        assert!(plan.hooks[0].note.is_none(), "{:?}", plan.hooks[0].note);

        // Add one, replace one, remove one; its place among the hooks stays.
        let more = tempfile::tempdir().unwrap();
        std::fs::write(more.path().join("003_more.sql"), "SELECT 3;").unwrap();
        std::fs::write(
            more.path().join("001_ext.sql"),
            "CREATE EXTENSION IF NOT EXISTS hstore;",
        )
        .unwrap();
        let hook = app
            .hook_files(
                wl,
                "initdb",
                &[more.path().to_path_buf()],
                &["002_seed.sql".into()],
            )
            .await
            .unwrap();
        let ikit_core::HookAction::Sql(a) = &hook.action else {
            panic!()
        };
        let files: Vec<(&str, &str)> = a
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.sql.as_str()))
            .collect();
        assert_eq!(
            files,
            [
                ("001_ext.sql", "CREATE EXTENSION IF NOT EXISTS hstore;"),
                ("003_more.sql", "SELECT 3;")
            ]
        );
        assert_eq!(
            app.hook_list(wl).await.unwrap()[0].phase,
            HookPhase::PostData
        );

        // Removing the last file, or a database statement, is refused.
        assert!(
            app.hook_files(
                wl,
                "initdb",
                &[],
                &["001_ext.sql".into(), "003_more.sql".into()]
            )
            .await
            .is_err()
        );
        let bad = tempfile::tempdir().unwrap();
        std::fs::write(bad.path().join("009.sql"), "create   database x;").unwrap();
        let err = app
            .hook_files(wl, "initdb", &[bad.path().to_path_buf()], &[])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("create-service-dbs"), "{err}");
    }

    #[tokio::test]
    async fn hooks_run_once_after_apply_and_repeatables_rerun() {
        let (_dir, app, docker, sql) = setup_postgres().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert_eq!(plan.hooks[0].pending(), 2);

        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        let ran: Vec<&str> = report.hooks_ran.iter().map(|r| r.step.as_str()).collect();
        assert_eq!(ran, ["001_init.sql", "R__views.sql"]);
        let piped = docker.sql.lock().unwrap().clone();
        assert!(
            piped[0].starts_with("CREATE TABLE IF NOT EXISTS _ikit_hook_ledger"),
            "ledger created before running"
        );
        let calls = docker.calls.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.contains("exec -T postgres sh -c exec psql -X -q -v ON_ERROR_STOP=1 -1")), "{calls:#?}");

        // Nothing left to do.
        let again = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert!(!again.needs_apply(), "{:?}", again.hooks);

        // A repeatable script reruns when changed; a new script runs; nothing else does.
        std::fs::write(
            sql.path().join("R__views.sql"),
            "CREATE OR REPLACE VIEW v AS SELECT 2;",
        )
        .unwrap();
        std::fs::write(
            sql.path().join("002_more.sql"),
            "ALTER TABLE orders ADD total int;",
        )
        .unwrap();
        let ran = app
            .hook_run("dev-wl-acme-00001", None, false, "test")
            .await
            .unwrap();
        let ran: Vec<(&str, Option<ikit_core::ScriptStatus>)> =
            ran.iter().map(|r| (r.step.as_str(), r.reason)).collect();
        assert_eq!(
            ran,
            [
                ("002_more.sql", Some(ikit_core::ScriptStatus::New)),
                ("R__views.sql", Some(ikit_core::ScriptStatus::Rerun))
            ]
        );
        assert_eq!(
            app.hook_history("dev-wl-acme-00001", Some("schema"), 10)
                .await
                .unwrap()
                .len(),
            4
        );
    }

    #[tokio::test]
    async fn changed_scripts_are_refused_unless_allowed() {
        let (_dir, app, _, sql) = setup_postgres().await;
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();

        std::fs::write(
            sql.path().join("001_init.sql"),
            "CREATE TABLE orders (id bigint);",
        )
        .unwrap();
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        assert_eq!(plan.hooks[0].changed(), ["001_init.sql"]);
        assert!(plan.needs_apply());
        let err = app.deploy_apply(&plan, "test", false).await.unwrap_err();
        assert!(err.to_string().contains("--allow-changed"), "{err}");
        assert_eq!(
            app.workload_get("dev-wl-acme-00001").await.unwrap().status,
            WorkloadStatus::Failed
        );

        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        let report = app.deploy_apply(&plan, "test", true).await.unwrap();
        assert_eq!(
            report.hooks_ran[0].reason,
            Some(ikit_core::ScriptStatus::Changed)
        );
    }

    #[tokio::test]
    async fn failing_script_fails_the_apply_and_is_retried() {
        let (_dir, app, docker, sql) = setup_postgres().await;
        std::fs::write(sql.path().join("002_bad.sql"), "FAIL;").unwrap();
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        let err = app.deploy_apply(&plan, "test", false).await.unwrap_err();
        assert!(
            err.to_string().contains("002_bad.sql failed (rolled back)"),
            "{err}"
        );
        assert!(
            docker
                .ledger
                .lock()
                .unwrap()
                .contains_key(&("schema".into(), "001_init.sql".into()))
        );
        let history = app
            .hook_history("dev-wl-acme-00001", None, 10)
            .await
            .unwrap();
        assert_eq!(history[0].result, RunResult::Failed);

        std::fs::write(sql.path().join("002_bad.sql"), "SELECT 1;").unwrap();
        let plan = app.deploy_plan("dev-wl-acme-00001").await.unwrap();
        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        let ran: Vec<&str> = report.hooks_ran.iter().map(|r| r.step.as_str()).collect();
        // The run stopped at the failure, so the script after it had not run either.
        assert_eq!(
            ran,
            ["002_bad.sql", "R__views.sql"],
            "001_init.sql is not run again"
        );
    }

    #[tokio::test]
    async fn hook_add_validates_and_protects_its_service() {
        let (_dir, app, _, sql) = setup_postgres().await;
        let mut req = sql_hook("seed", "nope", sql.path().to_path_buf());
        assert!(matches!(
            app.hook_add("dev-wl-acme-00001", req.clone()).await,
            Err(AppError::NotFound(_))
        ));
        req = sql_hook("schema", "postgres", sql.path().to_path_buf());
        assert!(matches!(
            app.hook_add("dev-wl-acme-00001", req.clone()).await,
            Err(AppError::AlreadyExists(_))
        ));
        req = sql_hook("seed", "postgres", sql.path().join("missing.sql"));
        assert!(app.hook_add("dev-wl-acme-00001", req).await.is_err());

        let err = app
            .services_remove("dev-wl-acme-00001", &["postgres".into()])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("hook `schema`"), "{err}");
        app.hook_remove("dev-wl-acme-00001", "schema")
            .await
            .unwrap();
        app.services_remove("dev-wl-acme-00001", &["postgres".into()])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn backups_round_trip_through_storage() {
        let (dir, app, docker, _sql) = setup_postgres().await;
        let wl = "dev-wl-acme-00001";
        assert!(
            app.backup_run(wl, "postgres", None, None, "test")
                .await
                .is_err(),
            "not deployed yet"
        );
        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        let req = crate::NewStorageRequest {
            name: "nas".into(),
            provider: ikit_core::StorageProvider::Local,
            bucket: "local".into(),
            prefix: "backups".into(),
            profile: None,
            options: ikit_core::StorageOptions {
                root: Some(dir.path().join("blobs")),
                ..Default::default()
            },
        };
        app.storage_add(req).await.unwrap();

        let backups = app
            .backup_run(wl, "postgres", None, None, "test")
            .await
            .unwrap()
            .backups;
        let dbs: Vec<_> = backups.iter().map(|b| b.database.as_deref()).collect();
        assert_eq!(
            dbs,
            [Some("app"), Some("postgres")],
            "one backup per database"
        );
        let first = backups[0].clone();
        assert!(
            first
                .object_key
                .starts_with("backups/acme/dev-wl-acme-00001/postgres/app-"),
            "{}",
            first.object_key
        );
        assert!(first.object_key.ends_with(".pgdump.zst"));
        let calls = docker.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("exec -T -e IKIT_DB=app postgres sh -c exec pg_dump")),
            "{calls:#?}"
        );
        assert!(
            app.backup_run(wl, "redis-nope", None, None, "test")
                .await
                .is_err()
        );

        app.backup_restore(first.id, "test").await.unwrap();
        let calls = docker.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("exec -T -e IKIT_DB=app postgres sh -c createdb")),
            "restores into its own database: {calls:#?}"
        );
        let restored = docker
            .sql
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.starts_with("RESTORE"))
            .cloned()
            .unwrap();
        assert!(
            restored.contains("80, 71, 68, 77, 80, 0"),
            "the exact dump bytes are restored: {restored}"
        );

        // Retention keeps the newest.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let report = app
            .backup_run(wl, "postgres", Some("nas"), Some(1), "test")
            .await
            .unwrap();
        assert_eq!(
            report.pruned.iter().map(|b| b.id).collect::<Vec<_>>(),
            [backups[1].id, first.id],
            "keep applies to each database"
        );
        assert_eq!(app.backup_list(Some(wl), None).await.unwrap().len(), 2);
        assert!(
            app.storage_remove("nas").await.is_err(),
            "storage with backups is protected"
        );

        // A tampered object is refused.
        let latest = report.backups[0].clone();
        std::fs::write(
            dir.path().join("blobs").join(&latest.object_key),
            b"tampered",
        )
        .unwrap();
        let err = app.backup_restore(latest.id, "test").await.unwrap_err();
        assert!(err.to_string().contains("checksum"), "{err}");
    }

    const SIM_REGISTRY: &str = r#"
services:
  - name: sim
    category: platform
    versions:
      - version: 1.0.0
        image: ghcr.io/acme/sim:1.0.0
        needs:
          - {name: assets, api: s3}
          - {name: jobs, api: sqs, options: {visibility_timeout: 300, dead_letter: {max_receive: 10}}}
        env:
          - {name: STORAGE_BUCKET, from: "resource:assets.name"}
          - {name: SQS_QUEUE_URL, from: "resource:jobs.url"}
          - {name: AWS_REGION, from: "resource:jobs.region"}
          - {name: AWS_ENDPOINT_URL, from: "resource:jobs.endpoint"}
          - {name: AWS_SECRET_ACCESS_KEY, from: "resource:jobs.secret_access_key"}
  - name: sim-worker
    category: platform
    versions:
      - version: 1.0.0
        image: ghcr.io/acme/sim-worker:1.0.0
        needs:
          - {name: jobs, use: sim.jobs}
        env:
          - {name: SQS_QUEUE_URL, from: "resource:jobs.url"}
"#;

    /// [`setup`] plus `sim` and `sim-worker` (sharing sim's queue) in the platform group,
    /// and an aws profile `acme` with static keys. No backends yet.
    async fn setup_sim() -> (
        tempfile::TempDir,
        App,
        Arc<FakeDocker>,
        Arc<crate::resources::tests::FakeDriver>,
    ) {
        let (dir, app, docker) = setup().await;
        let driver = Arc::new(crate::resources::tests::FakeDriver::default());
        let app = app.with_resource_driver(driver.clone());
        let file: ikit_core::registry::RegistryFile =
            serde_yaml_ng::from_str(SIM_REGISTRY).unwrap();
        app.registry_import(&file, ikit_core::registry::ImportMode::Merge)
            .await
            .unwrap();
        app.profile_add(crate::AddProfile {
            kind: ikit_core::ProfileKind::Aws,
            name: "acme".into(),
            values: [
                ("region", "ap-south-1"),
                ("access_key_id", "AKIATEST"),
                ("secret_access_key", "s3cret"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        })
        .await
        .unwrap();
        let req = |registry: &str| ServiceRequest {
            name: None,
            registry: registry.into(),
            constraint: "latest".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add("dev-wl-acme-00001", vec![req("sim"), req("sim-worker")])
            .await
            .unwrap();
        (dir, app, docker, driver)
    }

    async fn add_backends(app: &App) {
        for (name, api) in [
            ("aws-s3", ikit_core::ResourceApi::S3),
            ("aws-sqs", ikit_core::ResourceApi::Sqs),
        ] {
            app.resource_backend_add(crate::NewBackendRequest {
                name: name.into(),
                api,
                provider: ikit_core::ResourceProvider::Aws,
                profile: Some("acme".into()),
                options: Default::default(),
            })
            .await
            .unwrap();
            app.resource_bind_env("dev", name).await.unwrap();
        }
    }

    /// A backend `name` for `api` on the `acme` profile, at `endpoint` if given.
    async fn add_backend(
        app: &App,
        name: &str,
        api: ikit_core::ResourceApi,
        endpoint: Option<&str>,
    ) {
        app.resource_backend_add(crate::NewBackendRequest {
            name: name.into(),
            api,
            provider: ikit_core::ResourceProvider::Aws,
            profile: Some("acme".into()),
            options: ikit_core::BackendOptions {
                endpoint: endpoint.map(str::to_owned),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn each_service_picks_backends_for_its_needs() {
        let (_dir, app, _docker, driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        add_backends(&app).await;
        add_backend(
            &app,
            "nas-s3",
            ikit_core::ResourceApi::S3,
            Some("http://nas:9000"),
        )
        .await;
        add_backend(
            &app,
            "nas-sqs",
            ikit_core::ResourceApi::Sqs,
            Some("http://nas:9324"),
        )
        .await;
        let req = |name: &str, backends: &[(&str, &str)]| ServiceRequest {
            name: Some(name.into()),
            registry: "sim".into(),
            constraint: "latest".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: backends
                .iter()
                .map(|(need, backend)| crate::NeedBackend {
                    need: (*need).into(),
                    backend: (*backend).into(),
                })
                .collect(),
        };

        // Checked before anything is added: an unknown need, a backend of the wrong API,
        // a shared need.
        for (bad, wanted) in [
            (req("sim-b", &[("nope", "nas-s3")]), "no resource `nope`"),
            (req("sim-b", &[("jobs", "nas-s3")]), "speaks sqs"),
        ] {
            let err = app.services_add(wl, vec![bad]).await.unwrap_err();
            assert!(err.to_string().contains(wanted), "{err}");
        }
        assert!(
            app.services_list(wl)
                .await
                .unwrap()
                .iter()
                .all(|s| s.name != "sim-b")
        );

        // A second instance of the same registry service, its bucket and queue on the NAS;
        // the first stays on the env's binding.
        app.services_add(
            wl,
            vec![req("sim-b", &[("assets", "nas-s3"), ("jobs", "nas-sqs")])],
        )
        .await
        .unwrap();
        let plan = app.deploy_plan(wl).await.unwrap();
        let on: BTreeMap<&str, Option<&str>> = plan
            .resources
            .iter()
            .map(|r| (r.resource.as_str(), r.backend.as_deref()))
            .collect();
        assert_eq!(on["sim.jobs"], Some("aws-sqs"));
        assert_eq!(on["sim.assets"], Some("aws-s3"));
        assert_eq!(on["sim-b.jobs"], Some("nas-sqs"));
        assert_eq!(on["sim-b.assets"], Some("nas-s3"));
        assert!(
            plan.rendered
                .compose
                .contains("AWS_ENDPOINT_URL: http://nas:9324"),
            "{}",
            plan.rendered.compose
        );
        app.deploy_apply(&plan, "test", false).await.unwrap();
        assert!(
            driver
                .items
                .lock()
                .unwrap()
                .contains_key("wl-acme-dev-00001-sim-b-jobs")
        );
    }

    #[tokio::test]
    async fn needs_speaking_several_apis_take_the_env_default() {
        let (_dir, app, _docker, _driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        let file: ikit_core::registry::RegistryFile = serde_yaml_ng::from_str(
            r#"
services:
  - name: relay
    category: platform
    versions:
      - version: 1.0.0
        image: ghcr.io/acme/relay:1.0.0
        needs:
          - {name: jobs, apis: [amqp, sqs]}
        env:
          - {name: QUEUE_API, from: "resource:jobs.api"}
          - {name: SQS_QUEUE_URL, from: "resource:jobs.url", when: sqs}
          - {name: AMQP_URL, from: "resource:jobs.url", when: amqp, secret: true}
"#,
        )
        .unwrap();
        app.registry_import(&file, ikit_core::registry::ImportMode::Merge)
            .await
            .unwrap();
        // amqp needs a provider ikit doesn't have yet.
        let err = app
            .resource_backend_add(crate::NewBackendRequest {
                name: "mq".into(),
                api: ikit_core::ResourceApi::Amqp,
                provider: ikit_core::ResourceProvider::Aws,
                profile: None,
                options: Default::default(),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("amqp"), "{err}");

        add_backends(&app).await;
        app.services_add(
            wl,
            vec![ServiceRequest {
                name: None,
                registry: "relay".into(),
                constraint: "latest".parse().unwrap(),
                group: Category::Platform,
                env: BTreeMap::new(),
                backends: Vec::new(),
            }],
        )
        .await
        .unwrap();
        // The env binds sqs, not amqp: the first of its APIs the env binds.
        let jobs = app.resource_show(wl, "relay.jobs").await.unwrap();
        assert_eq!(jobs.resource.api, ikit_core::ResourceApi::Sqs);
        assert_eq!(jobs.bound_to.as_deref(), Some("aws-sqs"));
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        app.deploy_apply(&plan, "test", false).await.unwrap();
        let written =
            std::fs::read_to_string(app.org().dir.join("deploy").join(wl).join(COMPOSE_FILE))
                .unwrap();
        assert!(written.contains("QUEUE_API: sqs"), "{written}");
        assert!(written.contains("SQS_QUEUE_URL: https://sqs.test/1/wl-acme-dev-00001-relay-jobs"));
        assert!(!written.contains("AMQP_URL"));
    }

    #[tokio::test]
    async fn moving_an_existing_resource_replaces_it() {
        let (_dir, app, _docker, driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        add_backends(&app).await;
        add_backend(
            &app,
            "nas-sqs",
            ikit_core::ResourceApi::Sqs,
            Some("http://nas:9324"),
        )
        .await;
        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        let first = app.resource_show(wl, "sim.jobs").await.unwrap().resource;
        assert_eq!(first.status, ikit_core::ResourceStatus::Ready);

        // Wrong API, or where it already is.
        assert!(app.resource_bind(wl, "sim.jobs", "aws-s3").await.is_err());
        assert!(app.resource_bind(wl, "sim.jobs", "aws-sqs").await.is_err());

        // Moved, then back before any apply: the first queue is current again, and the row in
        // between (never created) is gone, so `rm --replaced` can't touch the live queue.
        let moved = app.resource_bind(wl, "sim.jobs", "nas-sqs").await.unwrap();
        assert_eq!(moved.status, ikit_core::ResourceStatus::Pending);
        assert_ne!(moved.id, first.id);
        assert_ne!(
            moved.external_id, first.external_id,
            "a replacement never reuses the name of what it replaces"
        );
        let back = app.resource_bind(wl, "sim.jobs", "aws-sqs").await.unwrap();
        assert_eq!(back.id, first.id);
        assert!(back.is_current() && !back.orphaned);
        let rows = app.resources_list(Some(wl)).await.unwrap();
        assert!(rows.iter().all(|r| r.resource.id != moved.id));
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(plan.resources.iter().all(|r| r.resource != "sim.jobs"));
        assert!(
            app.resource_remove(wl, "sim.jobs", false, true)
                .await
                .is_err(),
            "nothing replaced"
        );

        let moved = app.resource_bind(wl, "sim.jobs", "nas-sqs").await.unwrap();
        assert_ne!(moved.external_id, first.external_id);
        let plan = app.deploy_plan(wl).await.unwrap();
        let jobs = plan
            .resources
            .iter()
            .find(|r| r.resource == "sim.jobs")
            .unwrap();
        assert_eq!(jobs.backend.as_deref(), Some("nas-sqs"));
        let replaces = jobs.replaces.as_ref().unwrap();
        assert_eq!(replaces.external_id, first.external_id);
        assert_eq!(replaces.backend.as_deref(), Some("aws-sqs"));
        // Both sim and sim-worker (which uses it) move with it.
        assert_eq!(
            plan.rendered.compose.matches("http://nas:9324").count(),
            1,
            "sim's endpoint"
        );
        app.deploy_apply(&plan, "test", false).await.unwrap();
        let now = app.resource_show(wl, "sim.jobs").await.unwrap().resource;
        assert_eq!(now.backend.as_deref(), Some("nas-sqs"));
        assert_eq!(now.status, ikit_core::ResourceStatus::Ready);

        // The old queue is still there, listed as replaced; the spec shows only the new one.
        let listed = app.resources_list(Some(wl)).await.unwrap();
        let old = listed.iter().find(|r| r.resource.id == first.id).unwrap();
        assert_eq!(old.resource.replaced_by, Some(now.id));
        assert!(old.used_by.is_empty());
        assert!(
            driver
                .items
                .lock()
                .unwrap()
                .contains_key(&first.external_id)
        );

        // Back to aws-sqs: the old queue is current again, nothing new is created.
        let back = app.resource_bind(wl, "sim.jobs", "aws-sqs").await.unwrap();
        assert_eq!(back.id, first.id);
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(plan.resources.iter().all(|r| r.resource != "sim.jobs"));
        app.deploy_apply(&plan, "test", false).await.unwrap();

        // The current one can't go while what it replaced is recorded; --replaced removes those.
        app.services_remove(wl, &["sim-worker".into(), "sim".into()])
            .await
            .unwrap();
        let err = app
            .resource_remove(wl, "sim.jobs", false, false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("--replaced"), "{err}");
        assert_eq!(
            app.resource_remove(wl, "sim.jobs", false, true)
                .await
                .unwrap(),
            1
        );
        assert!(!driver.items.lock().unwrap().contains_key(&now.external_id));
        assert_eq!(
            app.resource_remove(wl, "sim.jobs", false, false)
                .await
                .unwrap(),
            1
        );
        assert!(
            !driver
                .items
                .lock()
                .unwrap()
                .contains_key(&first.external_id)
        );
    }

    #[tokio::test]
    async fn apply_brings_back_a_created_resource_that_was_deleted() {
        let (_dir, app, _docker, driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        add_backends(&app).await;
        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        let queue = "wl-acme-dev-00001-sim-jobs";
        assert!(driver.items.lock().unwrap().contains_key(queue));

        // Someone deletes the queue (or a mock backend restarts and forgets it).
        driver.items.lock().unwrap().remove(queue);
        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        assert!(
            driver.items.lock().unwrap().contains_key(queue),
            "the next apply recreates it"
        );
    }

    #[tokio::test]
    async fn resources_are_created_on_apply_and_passed_to_services() {
        let (_dir, app, _docker, driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        let listed = app.resources_list(Some(wl)).await.unwrap();
        let addresses: Vec<String> = listed.iter().map(|r| r.resource.address()).collect();
        assert_eq!(addresses, ["sim.assets", "sim.jobs"]);
        assert_eq!(listed[1].used_by, ["sim-worker"]);
        assert!(
            listed[0]
                .resource
                .external_id
                .starts_with("wl-acme-dev-00001-sim-assets-")
        );
        let spec =
            std::fs::read_to_string(app.org().dir.join("workloads").join(format!("{wl}.yaml")))
                .unwrap();
        assert!(spec.contains("id: wl-acme-dev-00001-sim-jobs"), "{spec}");

        // No backend bound: plan says so, apply refuses.
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.contains("sim.jobs needs a sqs backend")),
            "{:?}",
            plan.blockers
        );
        assert!(app.deploy_apply(&plan, "test", false).await.is_err());

        add_backends(&app).await;
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        // Shared profile keys on AWS: flagged once per backend, not blocked.
        let shared: Vec<&String> = plan
            .warnings
            .iter()
            .filter(|w| w.contains("keys: each can reach"))
            .collect();
        assert_eq!(shared.len(), 2, "{:?}", plan.warnings);
        assert!(
            shared[0].starts_with("sim share backend `aws-s3`'s keys"),
            "{shared:?}"
        );
        assert_eq!(plan.resources.len(), 2);
        assert_eq!(plan.resources[1].backend.as_deref(), Some("aws-sqs"));
        let compose = &plan.rendered.compose;
        assert!(
            compose.contains(&listed[0].resource.external_id),
            "{compose}"
        );
        assert!(
            compose.contains(crate::PENDING_VALUE),
            "queue URL is only known after apply"
        );
        assert!(compose.contains("AWS_REGION: ap-south-1"));
        assert!(
            !compose.contains("AWS_ENDPOINT_URL"),
            "AWS itself has no endpoint"
        );
        assert!(!compose.contains("s3cret") && plan.rendered.secrets.contains("s3cret"));

        let report = app.deploy_apply(&plan, "test", false).await.unwrap();
        let written =
            std::fs::read_to_string(app.org().dir.join("deploy").join(wl).join(COMPOSE_FILE))
                .unwrap();
        let url = "https://sqs.test/1/wl-acme-dev-00001-sim-jobs";
        assert_eq!(
            written.matches(url).count(),
            2,
            "sim and sim-worker get the real URL: {written}"
        );
        assert!(!written.contains(crate::PENDING_VALUE));
        assert_eq!(report.plan.resources.len(), 2);
        {
            let items = driver.items.lock().unwrap();
            let (_, outputs) = &items["wl-acme-dev-00001-sim-jobs"];
            assert_eq!(outputs["tag ikit:service"], "sim");
            assert!(outputs.contains_key("dlq_url"));
        }
        let jobs = app.resource_show(wl, "sim.jobs").await.unwrap().resource;
        assert_eq!(jobs.status, ikit_core::ResourceStatus::Ready);
        assert_eq!(jobs.backend.as_deref(), Some("aws-sqs"));
        assert_eq!(jobs.outputs["url"], url);

        // Nothing left to do; the applied files match.
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(!plan.needs_apply(), "{:?}", plan.plan);

        // A created resource outlives its service, and blocks `wl rm` until dealt with.
        app.services_remove(wl, &["sim-worker".into(), "sim".into()])
            .await
            .unwrap();
        let jobs = app.resource_show(wl, "sim.jobs").await.unwrap().resource;
        assert!(jobs.orphaned);
        assert!(
            app.resource_bind(wl, "sim.jobs", "aws-sqs").await.is_err(),
            "it already exists"
        );
        assert!(app.resource_backend_remove("aws-sqs").await.is_err());
        app.deploy_destroy(wl, false, "test").await.unwrap();
        let err = app
            .workload_remove(wl, crate::ResourcePolicy::Refuse)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("--delete-resources"), "{err}");
        assert_eq!(
            app.resource_remove(wl, "sim.jobs", false, false)
                .await
                .unwrap(),
            1
        );
        assert!(
            !driver
                .items
                .lock()
                .unwrap()
                .contains_key("wl-acme-dev-00001-sim-jobs")
        );
        app.workload_remove(wl, crate::ResourcePolicy::Delete)
            .await
            .unwrap();
        assert!(driver.items.lock().unwrap().is_empty());
        app.resource_unbind_env("dev", ikit_core::ResourceApi::Sqs)
            .await
            .unwrap();
        app.resource_backend_remove("aws-sqs").await.unwrap();
    }

    #[tokio::test]
    async fn per_service_keys_give_each_service_its_own_iam_user() {
        let (_dir, app, _docker, driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        add_backends(&app).await;
        let boundary = "arn:aws:iam::123456789012:policy/ikit-acme-boundary";
        // Needs a boundary.
        assert!(
            app.resource_backend_set(
                "aws-sqs",
                crate::BackendChanges {
                    per_service_keys: Some(true),
                    ..Default::default()
                }
            )
            .await
            .is_err()
        );
        for b in ["aws-s3", "aws-sqs"] {
            app.resource_backend_set(
                b,
                crate::BackendChanges {
                    per_service_keys: Some(true),
                    boundary: Some(Some(boundary.into())),
                },
            )
            .await
            .unwrap();
        }

        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(
            !plan
                .warnings
                .iter()
                .any(|w| w.contains("keys: each can reach")),
            "own keys: no shared-keys warning: {:?}",
            plan.warnings
        );
        let users: Vec<(&str, &[String])> = plan
            .identities
            .iter()
            .map(|i| (i.user_name.as_str(), i.covers.as_slice()))
            .collect();
        assert_eq!(
            users,
            [
                (
                    "dev-wl-acme-00001-sim",
                    &["sim.assets".to_owned(), "sim.jobs".to_owned()][..]
                ),
                ("dev-wl-acme-00001-sim-worker", &["sim.jobs".to_owned()][..]),
            ]
        );
        assert!(
            !plan.rendered.secrets.contains("s3cret"),
            "no backend keys for services"
        );

        app.deploy_apply(&plan, "test", false).await.unwrap();
        {
            let users = driver.users.lock().unwrap();
            let sim = &users["dev-wl-acme-00001-sim"];
            assert_eq!(sim.path, "/ikit/acme/");
            assert_eq!(sim.boundary, boundary);
            assert!(
                sim.policy
                    .contains("arn:aws:s3:::wl-acme-dev-00001-sim-assets-")
            );
            assert!(sim.policy.contains("wl-acme-dev-00001-sim-jobs-dlq"));
            let worker = &users["dev-wl-acme-00001-sim-worker"];
            assert!(
                !worker.policy.contains("s3:::"),
                "the worker only shares the queue"
            );
            assert_eq!(worker.keys.len(), 1);
        }
        let secrets_file =
            std::fs::read_to_string(app.org().dir.join("deploy").join(wl).join(SECRETS_FILE))
                .unwrap();
        let sim_key = driver.users.lock().unwrap()["dev-wl-acme-00001-sim"].keys[0]
            .1
            .clone();
        assert!(secrets_file.contains(&sim_key), "{secrets_file}");
        assert!(!secrets_file.contains("s3cret"));
        assert!(!app.deploy_plan(wl).await.unwrap().needs_apply());

        // A deploy-only machine: no provisioning keys (and an ~/.aws profile it doesn't have).
        // Plan and apply work, and make no IAM calls when nothing needs doing.
        app.profile_update(
            ikit_core::ProfileKind::Aws,
            "acme",
            BTreeMap::from([("aws_profile".to_owned(), "not-on-this-machine".to_owned())]),
            &["access_key_id".to_owned(), "secret_access_key".to_owned()],
        )
        .await
        .unwrap();
        let calls = driver.iam_calls.load(std::sync::atomic::Ordering::SeqCst);
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(!plan.needs_apply());
        assert!(plan.rendered.compose.contains("AWS_REGION: ap-south-1"));
        app.deploy_apply(&plan, "test", false).await.unwrap();
        assert_eq!(
            driver.iam_calls.load(std::sync::atomic::Ordering::SeqCst),
            calls
        );
        // Changing IAM needs them again.
        app.profile_update(
            ikit_core::ProfileKind::Aws,
            "acme",
            BTreeMap::from([
                ("access_key_id".to_owned(), "AKIATEST".to_owned()),
                ("secret_access_key".to_owned(), "s3cret".to_owned()),
            ]),
            &["aws_profile".to_owned()],
        )
        .await
        .unwrap();

        // Rotation: a second key now, the first deleted by the apply that redeploys.
        let rotated = app.identity_rotate(wl, "sim").await.unwrap();
        assert!(rotated[0].retiring_key_id.is_some());
        assert_eq!(
            driver.users.lock().unwrap()["dev-wl-acme-00001-sim"]
                .keys
                .len(),
            2
        );
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(
            plan.identities
                .iter()
                .any(|i| i.action == crate::IdentityAction::RetireKey)
        );
        assert!(
            plan.rendered.secrets.contains("secret3"),
            "the new key is deployed"
        );
        app.deploy_apply(&plan, "test", false).await.unwrap();
        let keys = driver.users.lock().unwrap()["dev-wl-acme-00001-sim"]
            .keys
            .clone();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].1, "secret3");

        // A lost secret (another machine with a keychain org): a new key replaces it.
        app.secrets
            .delete("org/acme/workload/dev-wl-acme-00001/identity/sim-worker")
            .unwrap();
        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        let keys = driver.users.lock().unwrap()["dev-wl-acme-00001-sim-worker"]
            .keys
            .clone();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].0, "AKIAFAKE4");

        // Removing the workload deletes the users with the resources.
        app.deploy_destroy(wl, false, "test").await.unwrap();
        let err = app
            .workload_remove(wl, crate::ResourcePolicy::Refuse)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("IAM user dev-wl-acme-00001-sim"),
            "{err}"
        );
        app.workload_remove(wl, crate::ResourcePolicy::Delete)
            .await
            .unwrap();
        assert!(driver.users.lock().unwrap().is_empty());
        assert!(
            app.secrets
                .get("org/acme/workload/dev-wl-acme-00001/identity/sim")
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn adopted_and_failed_resources() {
        let (_dir, app, _docker, driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        add_backends(&app).await;
        // An existing queue, adopted by URL.
        let existing = crate::resources::Want {
            api: ikit_core::ResourceApi::Sqs,
            name: "acme-dev-simulation-jobs",
            options: &Default::default(),
            tags: &BTreeMap::new(),
        };
        crate::resources::ResourceDriver::ensure(driver.as_ref(), &existing)
            .await
            .unwrap();
        let r = app
            .resource_adopt(
                wl,
                "sim.jobs",
                "https://sqs.test/1/acme-dev-simulation-jobs",
            )
            .await
            .unwrap();
        assert_eq!(r.external_id, "acme-dev-simulation-jobs");
        assert_eq!(r.origin, ikit_core::ResourceOrigin::Adopted);
        assert!(
            app.resource_adopt(wl, "sim.jobs", "acme-dev-simulation-jobs")
                .await
                .is_err()
        );
        assert!(
            app.resource_adopt(wl, "sim.assets", "no-such-bucket")
                .await
                .is_err()
        );

        // Creating the bucket fails: the run fails, the bucket stays pending and is retried.
        let bucket = app
            .resource_show(wl, "sim.assets")
            .await
            .unwrap()
            .resource
            .external_id;
        driver.fail.lock().unwrap().insert(bucket.clone());
        let plan = app.deploy_plan(wl).await.unwrap();
        assert_eq!(plan.resources.len(), 1, "the adopted queue exists already");
        assert!(app.deploy_apply(&plan, "test", false).await.is_err());
        let assets = app.resource_show(wl, "sim.assets").await.unwrap().resource;
        assert_eq!(assets.status, ikit_core::ResourceStatus::Pending);
        assert_eq!(
            app.workload_get(wl).await.unwrap().status,
            WorkloadStatus::Failed
        );
        driver.fail.lock().unwrap().clear();
        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();

        // Removing the workload keeps the adopted queue either way.
        app.deploy_destroy(wl, false, "test").await.unwrap();
        app.workload_remove(wl, crate::ResourcePolicy::Delete)
            .await
            .unwrap();
        let items = driver.items.lock().unwrap();
        assert!(items.contains_key("acme-dev-simulation-jobs"));
        assert!(!items.contains_key(&bucket));
    }

    #[tokio::test]
    async fn take_down_destroys_and_removes_every_workload_with_its_resources() {
        let (_dir, app, _docker, driver) = setup_sim().await;
        let wl = "dev-wl-acme-00001";
        add_backends(&app).await;
        let plan = app.deploy_plan(wl).await.unwrap();
        app.deploy_apply(&plan, "test", false).await.unwrap();
        assert_eq!(driver.items.lock().unwrap().len(), 2);

        let removed = app
            .workloads_take_down(crate::ResourcePolicy::DeleteEmptyingBuckets)
            .await
            .unwrap();
        assert_eq!(removed, [wl]);
        assert!(app.workload_list(None).await.unwrap().is_empty());
        assert!(driver.items.lock().unwrap().is_empty());
        let emptied = driver.emptied.lock().unwrap();
        assert!(
            emptied
                .iter()
                .any(|n| n.starts_with("wl-acme-dev-00001-sim-assets")),
            "{emptied:?}"
        );
    }

    #[tokio::test]
    async fn host_ports_cannot_clash_with_deployed_workloads_on_the_target() {
        let (_dir, app, _) = app().await;
        let app = app.with_exec(Arc::new(FakeDocker::default()));
        for t in ["box", "edge"] {
            app.target_attach(t, Connection::Local).await.unwrap();
        }
        let nginx = || ServiceRequest {
            name: None,
            registry: "nginx".into(),
            constraint: "*".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        let (a, b, c) = (
            "dev-wl-acme-00001",
            "dev-wl-acme-00002",
            "dev-wl-acme-00003",
        );
        for (wl, target) in [(a, "box"), (b, "box"), (c, "edge")] {
            app.workload_create("dev", target, None).await.unwrap();
            app.services_add(wl, vec![nginx()]).await.unwrap();
            app.service_publish(wl, "nginx", vec!["8080:80".parse().unwrap()], &[])
                .await
                .unwrap();
        }

        // A draft on the same target has no containers yet, so nothing clashes.
        assert!(app.deploy_plan(b).await.unwrap().blockers.is_empty());

        let id = app.workload_get(a).await.unwrap().id;
        app.store
            .workloads()
            .set_status(id, WorkloadStatus::Applied)
            .await
            .unwrap();
        let plan = app.deploy_plan(b).await.unwrap();
        assert_eq!(plan.blockers.len(), 1, "{:?}", plan.blockers);
        assert!(
            plan.blockers[0].contains("host port 8080 on `box`")
                && plan.blockers[0].contains(a)
                && plan.blockers[0].contains("--remove 8080 --wl dev-wl-acme-00002"),
            "{}",
            plan.blockers[0]
        );
        let e = app.deploy_apply(&plan, "test", false).await.unwrap_err();
        assert!(e.to_string().contains("host port 8080"), "{e}");
        assert!(
            app.deploy_plan(c).await.unwrap().blockers.is_empty(),
            "other targets are not affected"
        );

        // Different addresses do not clash; a new host port clears it.
        app.service_publish(
            a,
            "nginx",
            vec!["127.0.0.1:8080:80".parse().unwrap()],
            &[8080],
        )
        .await
        .unwrap();
        app.service_publish(
            b,
            "nginx",
            vec!["10.0.0.5:8080:80".parse().unwrap()],
            &[8080],
        )
        .await
        .unwrap();
        assert!(app.deploy_plan(b).await.unwrap().blockers.is_empty());
    }

    #[tokio::test]
    async fn reserved_host_ports_cannot_be_published() {
        let (_dir, app, _) = app().await;
        let app = app.with_exec(Arc::new(FakeDocker::default()));
        app.target_attach("box", Connection::Local).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.workload_create("dev", "box", None).await.unwrap();
        let nginx = ServiceRequest {
            name: None,
            registry: "nginx".into(),
            constraint: "*".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add(wl, vec![nginx]).await.unwrap();
        // Published before the port was reserved.
        app.service_publish(wl, "nginx", vec!["9050:80".parse().unwrap()], &[])
            .await
            .unwrap();
        std::fs::write(
            app.org.config_file(),
            "envs: [dev, prod]\nprefix: wl-acme\nports:\n  reserved: [5432, 9000-9100]\n",
        )
        .unwrap();

        let e = app
            .service_publish(wl, "nginx", vec!["5432:80".parse().unwrap()], &[])
            .await
            .unwrap_err();
        assert!(e.to_string().contains("ports.reserved: 5432"), "{e}");

        let plan = app.deploy_plan(wl).await.unwrap();
        assert_eq!(plan.blockers.len(), 1, "{:?}", plan.blockers);
        assert!(
            plan.blockers[0].contains("host port 9050 is reserved")
                && plan.blockers[0].contains("9000-9100"),
            "{}",
            plan.blockers[0]
        );

        // Built-in reservations only stop ikit from handing a port out.
        app.service_publish(wl, "nginx", vec!["80:80".parse().unwrap()], &[9050])
            .await
            .unwrap();
        assert!(app.deploy_plan(wl).await.unwrap().blockers.is_empty());
    }

    #[tokio::test]
    async fn every_interface_is_a_warning_and_refused_in_prod() {
        let (_dir, app, _) = app().await;
        let app = app.with_exec(Arc::new(FakeDocker::default()));
        app.target_attach("box", Connection::Local).await.unwrap();
        let svc = ServiceRequest {
            name: None,
            registry: "nginx".into(),
            constraint: "*".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        let (dev, prod) = ("dev-wl-acme-00001", "prod-wl-acme-00001");
        app.workload_create("dev", "box", None).await.unwrap();
        app.workload_create("prod", "box", None).await.unwrap();
        app.services_add(dev, vec![svc.clone()]).await.unwrap();
        app.services_add(prod, vec![svc]).await.unwrap();

        app.service_publish(dev, "nginx", vec!["0.0.0.0:18080:80".parse().unwrap()], &[])
            .await
            .unwrap();
        let plan = app.deploy_plan(dev).await.unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert!(
            plan.warnings.iter().any(|w| w.contains("all interfaces")
                && w.contains("ikit svc publish nginx 127.0.0.1:18080:80 --remove 18080")),
            "{:?}",
            plan.warnings
        );

        let e = app
            .service_publish(
                prod,
                "nginx",
                vec!["0.0.0.0:18081:80".parse().unwrap()],
                &[],
            )
            .await
            .unwrap_err();
        assert!(e.to_string().contains("every interface"), "{e}");
        // Loopback is fine in prod.
        app.service_publish(prod, "nginx", vec!["18081:80".parse().unwrap()], &[])
            .await
            .unwrap();
        // (prod's other blocker here is its unpinned image.)
        let plan = app.deploy_plan(prod).await.unwrap();
        assert!(
            !plan.blockers.iter().any(|b| b.contains("interfaces")),
            "{:?}",
            plan.blockers
        );
    }

    #[tokio::test]
    async fn ikit_picks_free_host_ports_and_keeps_them() {
        let (_dir, app, _) = app().await;
        let app = app.with_exec(Arc::new(FakeDocker::default()));
        app.target_attach("box", Connection::Local).await.unwrap();
        let svc = |registry: &str| ServiceRequest {
            name: None,
            registry: registry.into(),
            constraint: "*".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        let (a, b) = ("dev-wl-acme-00001", "dev-wl-acme-00002");
        app.workload_create("dev", "box", None).await.unwrap();
        app.workload_create("dev", "box", None).await.unwrap();
        app.services_add(a, vec![svc("nginx")]).await.unwrap();
        app.services_add(b, vec![svc("traefik")]).await.unwrap();
        std::fs::write(
            app.org.config_file(),
            "envs: [dev, prod]\nprefix: wl-acme\nports:\n  range: [30000, 30010]\n  reserved: [30001]\n",
        )
        .unwrap();
        let hosts = |s: &ikit_core::ServiceInstance| {
            s.publish.iter().map(|p| p.to_string()).collect::<Vec<_>>()
        };

        // Another workload on the target holds 30000; 30001 is reserved.
        app.service_publish(b, "traefik", vec!["30000:8080".parse().unwrap()], &[])
            .await
            .unwrap();
        let s = app
            .service_publish(a, "nginx", vec!["80".parse().unwrap()], &[])
            .await
            .unwrap();
        assert_eq!(
            hosts(&s),
            ["127.0.0.1:30002:80"],
            "no address: this machine only"
        );

        // Asking again keeps the host port; another address or UDP is a new mapping.
        let s = app
            .service_publish(
                a,
                "nginx",
                vec![
                    "80".parse().unwrap(),
                    "0.0.0.0::80".parse().unwrap(),
                    "80/udp".parse().unwrap(),
                ],
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            hosts(&s),
            [
                "127.0.0.1:30002:80",
                "0.0.0.0:30003:80",
                "127.0.0.1:30000:80/udp"
            ]
        );

        // --auto publishes the declared ports it does not publish yet.
        let s = app.service_publish_auto(b, "traefik", None).await.unwrap();
        assert_eq!(hosts(&s), ["127.0.0.1:30000:8080", "127.0.0.1:30004:80"]);
        let again = app.service_publish_auto(b, "traefik", None).await.unwrap();
        assert_eq!(hosts(&again), hosts(&s));

        // A removed port can be picked again in the same call.
        let s = app
            .service_publish(a, "nginx", vec!["8443".parse().unwrap()], &[30002])
            .await
            .unwrap();
        assert!(
            hosts(&s).contains(&"127.0.0.1:30002:8443".to_owned()),
            "{:?}",
            hosts(&s)
        );

        // The range runs out.
        let e = app
            .service_publish(
                a,
                "nginx",
                (1..=7)
                    .map(|i| format!("{}", 9000 + i).parse().unwrap())
                    .collect(),
                &[],
            )
            .await
            .unwrap_err();
        assert!(
            e.to_string().contains("no free host port in 30000-30010"),
            "{e}"
        );
        assert!(app.deploy_plan(a).await.unwrap().blockers.is_empty());
    }

    #[tokio::test]
    async fn a_hand_written_caddy_config_holds_its_ports_and_domains() {
        let (_dir, app, _) = app().await;
        let fake = Arc::new(FakeDocker::default());
        // legacy.foo.com → localhost:30000 (its backend is down), plus app:8080, a Docker
        // name that holds no host port.
        *fake.edge.lock().unwrap() = r#"@@adapt
{"apps":{"http":{"servers":{"srv0":{"listen":[":443"],"routes":[{"match":[{"host":["legacy.foo.com"]}],"handle":[{"handler":"reverse_proxy","upstreams":[{"dial":"localhost:30000"},{"dial":"app:30001"}]}]}]}}}}}
@@end
"#
        .into();
        let app = app.with_exec(fake);
        app.target_attach("box", Connection::Local).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.workload_create("dev", "box", None).await.unwrap();
        app.services_add(
            wl,
            vec![ServiceRequest {
                name: None,
                registry: "nginx".into(),
                constraint: "*".parse().unwrap(),
                group: Category::Platform,
                env: BTreeMap::new(),
                backends: Vec::new(),
            }],
        )
        .await
        .unwrap();
        std::fs::write(
            app.org.config_file(),
            "envs: [dev, prod]\nprefix: wl-acme\nports:\n  range: [30000, 30010]\n",
        )
        .unwrap();

        // Auto-picks skip the hand-written upstream.
        let s = app
            .service_publish(wl, "nginx", vec!["80".parse().unwrap()], &[])
            .await
            .unwrap();
        assert_eq!(s.publish[0].to_string(), "127.0.0.1:30001:80");
        let report = app.target_ports("box").await.unwrap();
        let held = report.ports.iter().find(|p| p.port == 30000).unwrap();
        assert_eq!(
            (held.kind.as_str(), held.holder.as_str()),
            ("proxy", "caddy config: legacy.foo.com")
        );

        // Chosen by hand it only warns: the route may be meant for this very service.
        app.service_publish(wl, "nginx", vec!["30000:8080".parse().unwrap()], &[])
            .await
            .unwrap();
        let w = app.workload_get(wl).await.unwrap();
        let (blockers, notes) = app.port_clashes(&w).await.unwrap();
        assert!(blockers.is_empty(), "{blockers:?}");
        assert!(
            notes.iter().any(|n| n.contains("legacy.foo.com")),
            "{notes:?}"
        );

        // Its domain can't get an ikit route: Caddy would refuse the host twice.
        let route = |host: &str| crate::RouteRequest {
            service: "nginx".into(),
            port: Some("80".into()),
            host: Some(host.into()),
            path: None,
            tls: None,
            static_dir: None,
            spa: false,
            to: None,
            keep_prefix: false,
        };
        let err = app
            .route_add(wl, route("legacy.foo.com"))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("hand-written Caddy config"),
            "{err}"
        );
        app.route_add(wl, route("new.foo.com")).await.unwrap();
    }

    #[tokio::test]
    async fn host_probe_finds_ports_in_use() {
        let (_dir, app, _) = app().await;
        let docker = Arc::new(FakeDocker::default());
        let app = app.with_exec(docker.clone());
        app.target_attach("box", Connection::Local).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.workload_create("dev", "box", None).await.unwrap();
        let traefik = ServiceRequest {
            name: None,
            registry: "traefik".into(),
            constraint: "*".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add(wl, vec![traefik]).await.unwrap();
        let config = "envs: [dev, prod]\nprefix: wl-acme\nports:\n  range: [30000, 30010]\n";
        std::fs::write(app.org.config_file(), config).unwrap();
        *docker.listeners.lock().unwrap() = format!(
            "## ss\n\
             tcp LISTEN 0 4096 0.0.0.0:30000 0.0.0.0:* users:((\"sshd\",pid=1,fd=3))\n\
             tcp LISTEN 0 4096 127.0.0.1:30003 0.0.0.0:*\n\
             ## docker\n\
             dev-wl-globex-00001|dev-wl-globex-00001-web-1|0.0.0.0:30001->80/tcp\n\
             {wl}|{wl}-traefik-1|0.0.0.0:30002->80/tcp\n"
        );
        let publish = |p: &'static str| {
            let app = &app;
            async move {
                app.service_publish(wl, "traefik", vec![p.parse().unwrap()], &[])
                    .await
                    .unwrap()
            }
        };

        // 30000 (sshd), 30001 (another org's container), 30002 (this workload's old
        // container) and 30003 (a process) are all skipped when picking.
        let s = publish("80").await;
        assert_eq!(s.publish[0].host, 30004);

        // plan blocks host ports in use, naming who holds them.
        publish("30000:8080").await;
        publish("30001:9000").await;
        let blockers = app.deploy_plan(wl).await.unwrap().blockers;
        assert_eq!(blockers.len(), 2, "{blockers:?}");
        assert!(
            blockers[0].contains("in use by `sshd` on the host"),
            "{}",
            blockers[0]
        );
        assert!(
            blockers[1].contains("container `dev-wl-globex-00001-web-1`"),
            "{}",
            blockers[1]
        );

        // The workload's own running containers do not block it: apply replaces them.
        app.service_publish(
            wl,
            "traefik",
            vec!["30002:8080".parse().unwrap()],
            &[30000, 30001],
        )
        .await
        .unwrap();
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);

        // A probe that fails only warns.
        *docker.listeners_fail.lock().unwrap() = Some("ss: permission denied".into());
        let plan = app.deploy_plan(wl).await.unwrap();
        assert!(plan.blockers.is_empty());
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("could not check the listening ports on `box`")),
            "{:?}",
            plan.warnings
        );

        // ports.probe: false turns it off: the listener on 30000 is not seen.
        *docker.listeners_fail.lock().unwrap() = None;
        *docker.listeners.lock().unwrap() =
            "## ss\ntcp LISTEN 0 1 0.0.0.0:30000 0.0.0.0:*\n".into();
        std::fs::write(app.org.config_file(), format!("{config}  probe: false\n")).unwrap();
        let s = publish("81").await;
        assert!(
            s.publish
                .iter()
                .any(|p| p.host == 30000 && p.container == 81),
            "{:?}",
            s.publish
        );
    }

    #[tokio::test]
    async fn orgs_sharing_a_host_see_each_others_claims() {
        let (_dir, app, _) = app().await;
        let docker = Arc::new(FakeDocker::default());
        let app = app.with_exec(docker.clone());
        app.target_attach("box", Connection::Local).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.workload_create("dev", "box", None).await.unwrap();
        let nginx = ServiceRequest {
            name: None,
            registry: "nginx".into(),
            constraint: "*".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add(wl, vec![nginx]).await.unwrap();
        std::fs::write(
            app.org.config_file(),
            "envs: [dev, prod]\nprefix: wl-acme\nports:\n  range: [30000, 30010]\n",
        )
        .unwrap();
        // globex has claimed 30000 and 30001 but runs nothing; our own old file is ignored.
        *docker.listeners.lock().unwrap() = "## ss\n## claims\n\
             @@file /var/lib/ikit/ports/globex.json\n\
             {\"org\":\"globex\",\"ports\":[\
             {\"workload\":\"dev-wl-globex-00001\",\"service\":\"web\",\"host\":30000,\"container\":80},\
             {\"workload\":\"dev-wl-globex-00001\",\"service\":\"api\",\"host\":30001,\"container\":8080}]}\n\
             @@file /var/lib/ikit/ports/acme.json\n\
             {\"org\":\"acme\",\"ports\":[{\"workload\":\"dev-wl-acme-00001\",\"service\":\"nginx\",\"host\":30002,\"container\":80}]}\n"
            .into();

        let s = app
            .service_publish(wl, "nginx", vec!["80".parse().unwrap()], &[])
            .await
            .unwrap();
        assert_eq!(s.publish[0].host, 30002);

        // Publishing wrote our claim file with the new port.
        let written = docker.claims.lock().unwrap().last().cloned().unwrap();
        let claims: ikit_provider::listeners::OrgClaims = serde_json::from_str(&written).unwrap();
        assert_eq!(claims.org, "acme");
        assert_eq!(claims.ports.len(), 1);
        assert_eq!(claims.ports[0].port.to_string(), "127.0.0.1:30002:80");

        // plan blocks a port another org claimed, even though nothing runs on it.
        app.service_publish(wl, "nginx", vec!["30001:81".parse().unwrap()], &[])
            .await
            .unwrap();
        let blockers = app.deploy_plan(wl).await.unwrap().blockers;
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert!(
            blockers[0].contains("claimed by org `globex` for `api` of dev-wl-globex-00001"),
            "{}",
            blockers[0]
        );
    }

    #[tokio::test]
    async fn target_ports_report_and_port_drift() {
        let (_dir, app, _) = app().await;
        let docker = Arc::new(FakeDocker::default());
        let app = app.with_exec(docker.clone());
        app.target_attach("box", Connection::Local).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.workload_create("dev", "box", None).await.unwrap();
        let nginx = ServiceRequest {
            name: None,
            registry: "nginx".into(),
            constraint: "*".parse().unwrap(),
            group: Category::Platform,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add(wl, vec![nginx]).await.unwrap();
        std::fs::write(
            app.org.config_file(),
            "envs: [dev, prod]\nprefix: wl-acme\nports:\n  range: [30000, 30009]\n  reserved: [30009]\n",
        )
        .unwrap();
        app.service_publish(wl, "nginx", vec!["30000:80".parse().unwrap()], &[])
            .await
            .unwrap();
        *docker.listeners.lock().unwrap() = format!(
            "## ss\n\
             tcp LISTEN 0 1 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=1,fd=3))\n\
             tcp LISTEN 0 1 0.0.0.0:30001 0.0.0.0:*\n\
             ## docker\n\
             {wl}|{wl}-nginx-1|0.0.0.0:30000->80/tcp\n\
             ## claims\n\
             @@file /var/lib/ikit/ports/globex.json\n\
             {{\"org\":\"globex\",\"ports\":[{{\"workload\":\"dev-wl-globex-00001\",\"service\":\"web\",\"host\":30002,\"container\":80}}]}}\n"
        );

        let r = app.target_ports("box").await.unwrap();
        let rows: Vec<(u16, &str, &str)> = r
            .ports
            .iter()
            .map(|p| (p.port, p.kind.as_str(), p.holder.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (22, "process", "sshd"),
                (30000, "service", "dev-wl-acme-00001 / nginx"),
                (30001, "process", "unknown process"),
                (30002, "org-claim", "org globex: dev-wl-globex-00001 / web"),
            ]
        );
        assert_eq!(
            (r.range.as_str(), r.free_in_range, r.next_free),
            ("30000-30009", 6, Some(30003))
        );
        assert!(
            r.reserved.contains(&"30009 (config.yaml)".to_owned()),
            "{:?}",
            r.reserved
        );
        assert_eq!(r.ports[1].workload.as_deref(), Some(wl));

        // Its own container on 30000 is not drift; sshd taking it over would be.
        let wl_row = app.workload_get(wl).await.unwrap();
        assert!(app.port_drift(&wl_row).await.unwrap().is_empty());
        *docker.listeners.lock().unwrap() =
            "## ss\ntcp LISTEN 0 1 0.0.0.0:30000 0.0.0.0:* users:((\"sshd\",pid=1,fd=3))\n".into();
        let drift = app.port_drift(&wl_row).await.unwrap();
        assert_eq!(drift.len(), 1, "{drift:?}");
        assert_eq!(drift[0].0, "nginx");
        assert!(
            drift[0].1.contains("in use by `sshd` on the host"),
            "{}",
            drift[0].1
        );
    }

    #[tokio::test]
    async fn prod_requires_pinned_images() {
        let (_dir, app, _) = app().await;
        let app = app.with_exec(Arc::new(FakeDocker::default()));
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("prod", "laptop", None).await.unwrap();
        let req = ServiceRequest {
            name: None,
            registry: "redis".into(),
            constraint: "7".parse().unwrap(),
            group: Category::Data,
            env: BTreeMap::new(),
            backends: Vec::new(),
        };
        app.services_add("prod-wl-acme-00001", vec![req])
            .await
            .unwrap();
        let plan = app.deploy_plan("prod-wl-acme-00001").await.unwrap();
        assert!(plan.blockers[0].contains("redis"), "{:?}", plan.blockers);
        assert!(
            app.deploy_apply(&plan, "test", false)
                .await
                .unwrap_err()
                .to_string()
                .contains("pin")
        );

        let changes = crate::VersionChanges {
            digest: Some(Some("sha256:0123".into())),
            ..Default::default()
        };
        app.registry_version_update("redis", &semver::Version::new(7, 4, 1), changes)
            .await
            .unwrap();
        let plan = app.deploy_plan("prod-wl-acme-00001").await.unwrap();
        assert!(plan.blockers.is_empty());
        assert!(
            plan.rendered.compose.contains("redis:7.4.1@sha256:0123"),
            "{}",
            plan.rendered.compose
        );
        app.deploy_apply(&plan, "test", false).await.unwrap();
    }

    #[test]
    fn parses_both_ps_formats() {
        let line =
            r#"{"Service":"a","State":"running","Health":"","Status":"Up","Publishers":null}"#;
        assert_eq!(parse_ps(line)[0].service, "a");
        assert_eq!(parse_ps(&format!("[{line}]"))[0].state, "running");
        assert!(parse_ps("").is_empty());
    }

    #[test]
    fn shell_quotes() {
        assert_eq!(sh("a b"), "'a b'");
        assert_eq!(sh("it's"), r"'it'\''s'");
    }
}
