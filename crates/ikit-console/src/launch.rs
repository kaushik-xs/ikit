//! Launch environment: the regere app + platform pair, end to end, as one job.
//!
//! The same steps as `deploy/regere/env-up.sh` in the ikit repo, but for one target or two:
//! a platform workload (data + platform groups) and an app workload (data + app groups)
//! that share no network. The app reaches the platform only through platform-gw, with a key
//! derived from the platform's `APP_KEY_SEED` and usable only from the app's address.
//!
//! - Gateway on the Docker bridge (one target) or on the platform host's private IP (two).
//! - Browsers reach the UI over loopback ports (SSH tunnels) or domains (Caddy + ACME).
//! - Buckets and the simulation queue on AWS or an S3/SQS-compatible server, or as already
//!   bound for the env.

use crate::jobs::Ctx;
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};

const PLATFORM_SERVICES: &str = "common-services,load-optimizer,message-flow,platform-gw,sockudo,yard-recom,simulation-service,simulation-worker";
const APP_SERVICES: &str = "authrs,core,launchpad,workflow-engine,decision-hub,dwigital-shell";
pub const NEEDED: &[&str] = &[
    "postgres",
    "redis",
    "rabbitmq",
    "common-services",
    "load-optimizer",
    "message-flow",
    "platform-gw",
    "sockudo",
    "yard-recom",
    "simulation-service",
    "simulation-worker",
    "authrs",
    "core",
    "launchpad",
    "workflow-engine",
    "decision-hub",
    "dwigital-shell",
];
pub const DOCKER_NETS: &str = "172.16.0.0/12,192.168.0.0/16";
const VAPID_IMAGE: &str = "ghcr.io/regere-ai/message-flow:1.0.2";

fn default_bridge() -> String {
    "172.17.0.1".into()
}
fn default_tenant() -> String {
    recipe_defaults(&deploy_dir()).tenant
}
fn default_tenant_name() -> String {
    recipe_defaults(&deploy_dir()).tenant_name
}
fn default_logo() -> String {
    recipe_defaults(&deploy_dir()).logo_url
}

/// What the recipe (`<deploy>/recipe.yaml`) answers by default for the first tenant: the
/// same values `ikit up` and `env-up.sh` use. Empty when the recipe or an answer is missing.
#[derive(Debug, Default, PartialEq)]
pub struct RecipeDefaults {
    pub tenant: String,
    pub tenant_name: String,
    pub logo_url: String,
}

pub fn recipe_defaults(deploy: &std::path::Path) -> RecipeDefaults {
    let Ok(text) = std::fs::read_to_string(deploy.join("recipe.yaml")) else {
        return RecipeDefaults::default();
    };
    let v: serde_json::Value = serde_yaml_ng::from_str(&text).unwrap_or_default();
    let ask = |name: &str| {
        v["asks"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == name))
            .and_then(|x| x["default"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    RecipeDefaults {
        tenant: ask("tenant"),
        tenant_name: ask("tenant_name"),
        logo_url: ask("logo_url"),
    }
}

/// What the wizard sends. Strings may come as numbers from the form; [`num`] reads either.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    // Org
    #[serde(default)]
    pub org_mode: String, // existing | new
    #[serde(default)]
    pub org: String,
    #[serde(default)]
    pub new_org: String,
    #[serde(default)]
    pub new_prefix: String,
    #[serde(default)]
    pub new_envs: String,
    #[serde(default)]
    pub env: String,
    // Registry
    #[serde(default)]
    pub import_registry: bool,
    #[serde(default)]
    pub registry_file: String,
    #[serde(default)]
    pub scripts_dir: String,
    #[serde(default)]
    pub ghcr_user: String,
    #[serde(default)]
    pub ghcr_token: String,
    // Targets and network
    #[serde(default)]
    pub platform_target: String,
    #[serde(default)]
    pub app_target: String,
    #[serde(default)]
    pub gateway: String, // bridge | private
    #[serde(default = "default_bridge")]
    pub bridge_ip: String,
    #[serde(default)]
    pub platform_ip: String,
    #[serde(default)]
    pub app_ip: String,
    #[serde(default)]
    pub gw_port: Json,
    #[serde(default)]
    pub rt_net_port: Json,
    // Exposure
    #[serde(default)]
    pub expose: String, // loopback | domains
    #[serde(default)]
    pub ui_port: Json,
    #[serde(default)]
    pub api_port: Json,
    #[serde(default)]
    pub rt_port: Json,
    #[serde(default)]
    pub ui_host: String,
    #[serde(default)]
    pub api_host: String,
    #[serde(default)]
    pub gw_host: String,
    #[serde(default)]
    pub acme_email: String,
    // Backends
    #[serde(default)]
    pub backends: String, // keep | aws | endpoint
    #[serde(default)]
    pub profile_name: String,
    #[serde(default)]
    pub aws_profile: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub s3_endpoint: String,
    #[serde(default)]
    pub sqs_endpoint: String,
    #[serde(default)]
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,
    // Secrets and tenant
    #[serde(default)]
    pub smtp_pass: String,
    #[serde(default)]
    pub vapid_mode: String, // generate | provide
    #[serde(default)]
    pub vapid_public: String,
    #[serde(default)]
    pub vapid_private: String,
    #[serde(default = "default_tenant")]
    pub tenant: String,
    #[serde(default = "default_tenant_name")]
    pub tenant_name: String,
    #[serde(default = "default_logo")]
    pub logo_url: String,
    #[serde(default)]
    pub apply: bool,
    /// Re-run on these workloads instead of creating new ones: their hooks and service
    /// groups are removed first (as `env-up.sh --reset` does).
    #[serde(default)]
    pub reuse_platform: String,
    #[serde(default)]
    pub reuse_app: String,
}

/// A port from the form: a number or a numeric string, else `default`.
pub fn num(v: &Json, default: u16) -> u16 {
    match v {
        Json::Number(n) => n
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(default),
        Json::String(s) => s.trim().parse().unwrap_or(default),
        _ => default,
    }
}

fn host_only(s: &str) -> String {
    s.trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string()
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

impl Launch {
    fn org_name(&self) -> String {
        if self.org_mode == "new" {
            self.new_org.trim().to_string()
        } else {
            self.org.trim().to_string()
        }
    }

    /// Everything that can be checked before anything is changed.
    pub fn validate(&self) -> Result<()> {
        let org = self.org_name();
        if !valid_name(&org) {
            bail!("pick an org, or name the new one (letters, digits and -)");
        }
        if !valid_name(self.env.trim()) {
            bail!("pick an environment (e.g. qa)");
        }
        if !valid_name(&self.platform_target) || !valid_name(&self.app_target) {
            bail!("pick a target for the platform and one for the app");
        }
        let two = self.platform_target != self.app_target;
        match self.gateway.as_str() {
            _ if self.expose == "domains" => {}
            "bridge" if two => bail!(
                "the platform and the app are on different targets: the gateway must use the platform host's private IP"
            ),
            "bridge" => {}
            "private" => {
                if self.platform_ip.trim().parse::<std::net::IpAddr>().is_err() {
                    bail!("enter the platform host's private IP (e.g. 172.31.0.226)");
                }
                if self.app_ip.trim().is_empty() {
                    bail!(
                        "enter the app host's IP or CIDR: the only address allowed to use the gateway key"
                    );
                }
            }
            _ => bail!("choose how the app reaches the gateway"),
        }
        match self.expose.as_str() {
            "loopback" => {}
            "domains" => {
                for (what, h) in [
                    ("UI", &self.ui_host),
                    ("launchpad", &self.api_host),
                    ("platform-gw", &self.gw_host),
                ] {
                    let h = host_only(h);
                    if h.is_empty() || !h.contains('.') {
                        bail!("enter the {what} domain (e.g. ikit-ui.example.com)");
                    }
                }
                if !self.acme_email.contains('@') {
                    bail!("enter an email for the certificates (Let's Encrypt)");
                }
            }
            _ => bail!("choose how browsers reach the UI"),
        }
        match self.backends.as_str() {
            "keep" => {}
            "aws" => {
                if !valid_name(&self.profile_name) || self.region.trim().is_empty() {
                    bail!("name the ikit AWS profile and its region");
                }
            }
            "endpoint" => {
                if self.s3_endpoint.trim().is_empty() || self.sqs_endpoint.trim().is_empty() {
                    bail!("enter the S3 and SQS endpoints");
                }
                if self.access_key.trim().is_empty() || self.secret_key.is_empty() {
                    bail!("enter the access key and secret for the S3/SQS server");
                }
            }
            _ => bail!("choose where buckets and queues go"),
        }
        // With domains, ikit reuses the password the org already holds.
        if self.smtp_pass.is_empty() && self.expose != "domains" {
            bail!("enter the SMTP password (authrs, common-services and message-flow send mail)");
        }
        if self.tenant.trim().is_empty() || self.tenant_name.trim().is_empty() {
            bail!("enter the first tenant's id and name (the recipe has no default)");
        }
        if self.vapid_mode == "provide"
            && (self.vapid_public.trim().is_empty() || self.vapid_private.trim().is_empty())
        {
            bail!("enter both VAPID keys, or let the console generate a pair");
        }
        let (rp, ra) = (self.reuse_platform.trim(), self.reuse_app.trim());
        if rp.is_empty() != ra.is_empty() {
            bail!("to re-run on existing workloads, name both the platform and the app workload");
        }
        if !rp.is_empty() && (!valid_name(rp) || !valid_name(ra) || rp == ra) {
            bail!("name two different existing workloads");
        }
        if self.import_registry && !Path::new(self.registry_file.trim()).is_file() {
            bail!("registry file not found: {}", self.registry_file);
        }
        Ok(())
    }

    pub fn steps(&self) -> Vec<&'static str> {
        if self.expose == "domains" {
            return vec![
                "Pre-flight checks",
                "Org",
                "Registry and scripts",
                "Resource backends",
                "ikit up",
            ];
        }
        let mut s = vec![
            "Pre-flight checks",
            "Org",
            "Registry and scripts",
            "Resource backends",
            "Web push keys",
            "Workloads",
            "Platform services",
            "Gateway key",
            "App services",
        ];
        s.push("Loopback ports");
        s.push("URLs");
        if self.apply {
            s.extend(["Deploy platform", "Deploy app", "Verify"]);
        }
        s
    }
}

/// The default location of the regere deploy files: `IKIT_DEPLOY_DIR`, else `deploy/regere`
/// in this folder or one above it (or in an `ikit` folder there).
pub fn deploy_dir() -> PathBuf {
    if let Ok(d) = std::env::var("IKIT_DEPLOY_DIR") {
        return PathBuf::from(d);
    }
    let here = std::env::current_dir().unwrap_or_default();
    here.ancestors()
        .flat_map(|d| [d.join("deploy/regere"), d.join("ikit/deploy/regere")])
        .find(|d| d.is_dir())
        .unwrap_or_else(|| PathBuf::from("deploy/regere"))
}

fn secret_env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The host port a service is published at on `bind`, from `svc list`.
/// Docker's bridge gateway on a Linux host: containers on that host reach it there.
pub const BRIDGE_IP: &str = "172.17.0.1";
/// What containers call the host under Docker Desktop.
pub const DESKTOP_HOST: &str = "host.docker.internal";

/// Whether a target (`ikit target show -o json`) runs Docker Desktop (macOS, Windows). Its
/// engine runs in a VM, so the bridge gateway isn't an address of the host and can't be
/// published on. Known from the target's last test (Desktop's compose reports a version like
/// `2.40.3-desktop.1`) and, for this machine, from its OS.
pub fn is_desktop(target: &Json) -> bool {
    let local = target["connection"]["type"] == "local";
    (local && !cfg!(target_os = "linux"))
        || target["last_checks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["detail"].as_str().unwrap_or("").contains("-desktop"))
}

/// Where a platform's gateway and sockudo are published for apps on the same machine
/// (`bind`), and the host those apps reach them at.
#[derive(Debug, PartialEq, Eq)]
pub struct SameHost {
    pub bind: String,
    pub host: String,
}

/// The Docker bridge on Linux; on Docker Desktop the host's loopback, reached from
/// containers as `host.docker.internal`. A bridge address other than the default is kept.
pub fn same_host(target: &Json, bridge_ip: &str) -> SameHost {
    let b = bridge_ip.trim();
    if is_desktop(target) && (b.is_empty() || b == BRIDGE_IP) {
        return SameHost {
            bind: "127.0.0.1".into(),
            host: DESKTOP_HOST.into(),
        };
    }
    let b = if b.is_empty() { BRIDGE_IP } else { b };
    SameHost {
        bind: b.into(),
        host: b.into(),
    }
}

/// A target as `ikit target show` gives it; `org` is `None` for the active org.
pub async fn target_json(ctx: &Ctx, org: Option<&str>, target: &str) -> Result<Json> {
    let mut a = vec![];
    if let Some(o) = org {
        a.extend(["--org", o]);
    }
    a.extend(["target", "show", target]);
    ctx.ikit_json(&a).await
}

/// The host ports of `svc` published on `bind` for `container`.
fn published(list: &Json, svc: &str, bind: &str, container: u64) -> Vec<u64> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["name"] == svc)
        .flat_map(|s| s["publish"].as_array().cloned().unwrap_or_default())
        .filter(|p| p["bind"].as_str() == Some(bind) && p["container"].as_u64() == Some(container))
        .filter_map(|p| p["host"].as_u64())
        .collect()
}

/// Publishes `container` of `svc` on `bind` unless it already is, and gives its host port.
/// Publishing on another address drops one on the Linux bridge address: on Docker Desktop
/// that can't be bound, and the whole deploy fails on it. Returns whether anything changed.
pub async fn ensure_published(
    ctx: &Ctx,
    org: &str,
    wl: &str,
    svc: &str,
    bind: &str,
    container: u64,
) -> Result<(u16, bool)> {
    let list_args = ["--org", org, "--wl", wl, "svc", "list"];
    let list = ctx.ikit_json(&list_args).await?;
    let mut changed = false;
    if bind != BRIDGE_IP {
        for port in published(&list, svc, BRIDGE_IP, container) {
            let port = port.to_string();
            ctx.info(format!(
                "{svc}: dropping its port on {BRIDGE_IP}, which this Docker can't bind"
            ));
            ctx.ikit(&[
                "--org", org, "--wl", wl, "svc", "publish", svc, "--remove", &port,
            ])
            .await?;
            changed = true;
        }
    }
    let list = if published(&list, svc, bind, container).is_empty() {
        let spec = format!("{bind}::{container}");
        ctx.ikit(&["--org", org, "--wl", wl, "svc", "publish", svc, &spec])
            .await?;
        changed = true;
        ctx.ikit_json(&list_args).await?
    } else {
        list
    };
    let port = published(&list, svc, bind, container)
        .first()
        .and_then(|p| u16::try_from(*p).ok())
        .ok_or_else(|| anyhow!("{svc} in {wl} has no port published on {bind}"))?;
    Ok((port, changed))
}

async fn vapid_pair(ctx: &Ctx) -> Result<(String, String)> {
    ctx.info(format!("$ docker run --rm {VAPID_IMAGE} gen-vapid"));
    let out = tokio::process::Command::new("docker")
        .args(["run", "--rm", VAPID_IMAGE, "gen-vapid"])
        .output()
        .await
        .context("running docker on this machine")?;
    if !out.status.success() {
        bail!(
            "generating the VAPID pair failed: {}",
            crate::ikit::last_lines(&String::from_utf8_lossy(&out.stderr), 3)
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let pick = |name: &str| {
        text.lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix(&format!("MF_CHANNELS__PUSH__{name}="))
            })
            .map(|v| v.trim().trim_matches('"').to_string())
    };
    match (pick("VAPID_PUBLIC_KEY"), pick("VAPID_PRIVATE_KEY")) {
        (Some(public), Some(private)) => Ok((public, private)),
        _ => bail!("gen-vapid printed no key pair"),
    }
}

pub async fn run(ctx: Ctx, req: Launch) -> Result<()> {
    for s in [
        &req.smtp_pass,
        &req.secret_key,
        &req.ghcr_token,
        &req.vapid_private,
    ] {
        ctx.secret(s);
    }
    let org = req.org_name();
    let env = req.env.trim().to_string();
    let (pf_t, app_t) = (
        req.platform_target.trim().to_string(),
        req.app_target.trim().to_string(),
    );
    let org_args = ["--org", org.as_str()];

    // ── Pre-flight: the targets exist and answer; nothing is changed yet.
    ctx.step("Pre-flight checks");
    let orgs = ctx.ikit_json(&["org", "list"]).await?;
    for t in dedup(&[&pf_t, &app_t]) {
        // A new org has no targets yet: they're tested in the active org and copied over.
        let args: Vec<&str> = if req.org_mode == "new" {
            vec!["target", "test", t]
        } else {
            vec!["--org", org.as_str(), "target", "test", t]
        };
        ctx.ikit(&args)
            .await
            .with_context(|| format!("target `{t}` doesn't answer"))?;
    }
    // Decides where the platform's gateway is opened for an app on the same machine.
    let pf_target =
        target_json(&ctx, (req.org_mode != "new").then_some(org.as_str()), &pf_t).await?;
    let exists = orgs
        .as_array()
        .into_iter()
        .flatten()
        .any(|o| o["name"] == org.as_str());
    if req.org_mode == "new" && exists {
        bail!("org `{org}` already exists: pick it as an existing org instead");
    }
    if req.org_mode != "new" && !exists {
        bail!("org `{org}` doesn't exist");
    }

    // ── Org
    ctx.step("Org");
    if req.org_mode == "new" {
        // Targets are per org: carry the chosen ones over from the org that has them.
        let source = orgs
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["active"] == true)
            .and_then(|o| o["name"].as_str())
            .map(String::from);
        let mut args = vec!["org", "create", org.as_str()];
        let (prefix, envs) = (
            req.new_prefix.trim().to_string(),
            if req.new_envs.trim().is_empty() {
                env.clone()
            } else {
                req.new_envs.trim().to_string()
            },
        );
        if !prefix.is_empty() {
            args.extend(["--prefix", prefix.as_str()]);
        }
        args.extend(["--envs", envs.as_str()]);
        ctx.ikit(&args).await?;
        if let Some(src) = source {
            let targets = ctx
                .ikit_json(&["--org", &src, "target", "list"])
                .await
                .unwrap_or(Json::Null);
            for t in dedup(&[&pf_t, &app_t]) {
                let found = targets
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|x| x["name"] == t)
                    .cloned();
                match found.as_ref().map(|x| &x["connection"]) {
                    Some(c) if c["type"] == "local" => {
                        ctx.ikit(&["--org", &org, "target", "attach", "vm", t, "--local"])
                            .await?;
                    }
                    Some(c) if c["type"] == "ssh" => {
                        let host = c["host"].as_str().unwrap_or_default();
                        let user = c["user"]
                            .as_str()
                            .map(|u| format!("{u}@"))
                            .unwrap_or_default();
                        let port = c["port"]
                            .as_u64()
                            .filter(|p| *p != 22)
                            .map(|p| format!(":{p}"))
                            .unwrap_or_default();
                        let dest = format!("{user}{host}{port}");
                        let mut a = vec![
                            "--org",
                            org.as_str(),
                            "target",
                            "attach",
                            "vm",
                            t,
                            "--ssh",
                            dest.as_str(),
                        ];
                        let id;
                        if let Some(i) = c["identity"].as_str() {
                            id = i.to_string();
                            a.extend(["--identity", id.as_str()]);
                        }
                        ctx.ikit(&a).await?;
                    }
                    _ => bail!(
                        "target `{t}` isn't attached in org `{src}`: attach it on the Targets page first"
                    ),
                }
            }
        }
    } else {
        ctx.info(format!("using org `{org}`"));
    }
    if !req.env.is_empty() {
        let shown = ctx.ikit_json(&["--org", &org, "org", "show"]).await?;
        let envs: Vec<String> = shown["envs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e.as_str().map(String::from))
            .collect();
        if !envs.is_empty() && !envs.contains(&env) {
            bail!(
                "org `{org}` has no env `{env}` (it has {})",
                envs.join(", ")
            );
        }
    }

    // ── Registry and scripts
    ctx.step("Registry and scripts");
    if req.import_registry {
        ctx.ikit(
            &[
                &org_args[..],
                &["registry", "import", req.registry_file.trim()],
            ]
            .concat(),
        )
        .await?;
    }
    let scripts = Path::new(req.scripts_dir.trim());
    let mut added = 0;
    if scripts.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(scripts)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "sh"))
            .collect();
        files.sort();
        for f in files {
            let f = f.to_string_lossy().to_string();
            ctx.ikit(&[&org_args[..], &["script", "add", f.as_str()]].concat())
                .await?;
            added += 1;
        }
    }
    let lib = ctx.ikit_json(&["--org", &org, "script", "list"]).await?;
    for need in ["create-service-dbs", "seed-app", "seed-platform-gw"] {
        if !lib
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s["name"] == need)
        {
            bail!(
                "the org's script library has no `{need}`{}",
                if added == 0 {
                    " (point Scripts folder at deploy/regere/scripts)"
                } else {
                    ""
                }
            );
        }
    }
    let reg = ctx.ikit_json(&["--org", &org, "registry", "list"]).await?;
    let have: Vec<&str> = reg
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["name"].as_str())
        .collect();
    let missing: Vec<&&str> = NEEDED.iter().filter(|n| !have.contains(n)).collect();
    if !missing.is_empty() {
        bail!(
            "the registry has no {}: import a registry.yaml that defines them",
            missing
                .iter()
                .map(|s| format!("`{s}`"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !req.ghcr_token.is_empty() {
        let user = if req.ghcr_user.trim().is_empty() {
            "token"
        } else {
            req.ghcr_user.trim()
        };
        ctx.ikit_env(
            &[
                &org_args[..],
                &["registry", "login", "ghcr.io", "--username", user],
            ]
            .concat(),
            &secret_env(&[("IKIT_REGISTRY_PASSWORD", &req.ghcr_token)]),
        )
        .await?;
    }

    // ── Resource backends
    ctx.step("Resource backends");
    match req.backends.as_str() {
        "keep" => {
            let b = ctx
                .ikit_json(&["--org", &org, "res", "backend", "list"])
                .await?;
            let bound: Vec<&str> = b["bindings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|x| x["env"] == env.as_str())
                .filter_map(|x| x["api"].as_str())
                .collect();
            for api in ["s3", "sqs"] {
                if !bound.contains(&api) {
                    bail!(
                        "env `{env}` has no {api} backend bound: choose AWS or an S3/SQS-compatible server instead"
                    );
                }
            }
            ctx.info(format!("env `{env}` keeps its bound backends"));
        }
        kind => {
            let profiles = ctx.ikit_json(&["--org", &org, "profile", "list"]).await?;
            let name = req.profile_name.trim();
            let have = profiles
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p["kind"] == "aws" && p["name"] == name);
            let region = if req.region.trim().is_empty() {
                "us-east-1"
            } else {
                req.region.trim()
            };
            let region_set = format!("region={region}");
            if have {
                ctx.info(format!("aws profile `{name}` exists; using it"));
            } else if kind == "aws" {
                let mut a = vec![
                    "--org",
                    org.as_str(),
                    "profile",
                    "add",
                    "aws",
                    name,
                    "--set",
                    region_set.as_str(),
                ];
                let p;
                if !req.aws_profile.trim().is_empty() {
                    p = format!("aws_profile={}", req.aws_profile.trim());
                    a.extend(["--set", p.as_str()]);
                }
                ctx.ikit(&a).await?;
            } else {
                let k = format!("access_key_id={}", req.access_key.trim());
                ctx.ikit_env(
                    &[
                        "--org",
                        &org,
                        "profile",
                        "add",
                        "aws",
                        name,
                        "--set",
                        &region_set,
                        "--set",
                        &k,
                    ],
                    &secret_env(&[("IKIT_SECRET_SECRET_ACCESS_KEY", &req.secret_key)]),
                )
                .await?;
            }
            let backends = ctx
                .ikit_json(&["--org", &org, "res", "backend", "list"])
                .await?;
            let (s3, sqs) = (format!("{name}-s3"), format!("{name}-sqs"));
            for (b, api, endpoint) in [
                (&s3, "s3", req.s3_endpoint.trim()),
                (&sqs, "sqs", req.sqs_endpoint.trim()),
            ] {
                if backends["backends"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|x| x["name"] == b.as_str())
                {
                    ctx.info(format!("backend `{b}` exists"));
                    continue;
                }
                let mut a = vec![
                    "--org",
                    org.as_str(),
                    "res",
                    "backend",
                    "add",
                    b.as_str(),
                    "--api",
                    api,
                    "--profile",
                    name,
                ];
                if kind == "endpoint" {
                    a.extend(["--endpoint", endpoint]);
                } else {
                    a.extend(["--region", region]);
                }
                ctx.ikit(&a).await?;
            }
            ctx.ikit(&["--org", &org, "res", "backend", "bind", &env, &s3, &sqs])
                .await?;
        }
    }

    // ── Domains: ikit does the rest itself, from the regere recipe.
    if req.expose == "domains" {
        ctx.step("ikit up");
        return up(&ctx, &req, &org, &env, &pf_t, &app_t).await;
    }

    // ── Web push keys
    ctx.step("Web push keys");
    let (vapid_public, vapid_private) = if req.vapid_mode == "provide" {
        (
            req.vapid_public.trim().to_string(),
            req.vapid_private.trim().to_string(),
        )
    } else {
        vapid_pair(&ctx).await?
    };
    ctx.secret(&vapid_private);
    ctx.info("VAPID key pair ready");

    // ── Workloads: new ones, or the given ones emptied.
    ctx.step("Workloads");
    let (pf, app) = if req.reuse_platform.trim().is_empty() {
        let create = |t: String| {
            let (ctx, org, env) = (ctx.clone(), org.clone(), env.clone());
            async move {
                let v = ctx
                    .ikit_json(&["--org", &org, "wl", "create", "--env", &env, "--target", &t])
                    .await?;
                let name = v["name"]
                    .as_str()
                    .map(String::from)
                    .ok_or_else(|| anyhow!("wl create gave no name"))?;
                // Recorded at once, so a failure later can be cleaned up.
                ctx.meta_push("created", serde_json::json!({ "org": org, "wl": name }));
                Ok::<_, anyhow::Error>(name)
            }
        };
        let pf = create(pf_t.clone()).await?;
        let app = create(app_t.clone()).await?;
        (pf, app)
    } else {
        let (pf, app) = (
            req.reuse_platform.trim().to_string(),
            req.reuse_app.trim().to_string(),
        );
        let list = ctx.ikit_json(&["--org", &org, "wl", "list"]).await?;
        for (wl, t) in [(&pf, &pf_t), (&app, &app_t)] {
            let found = list
                .as_array()
                .into_iter()
                .flatten()
                .find(|w| w["name"] == wl.as_str())
                .cloned();
            match found {
                None => bail!("workload `{wl}` isn't in org `{org}`"),
                Some(w) if w["target"] != t.as_str() => bail!(
                    "workload `{wl}` is on target `{}`, not `{t}`",
                    w["target"].as_str().unwrap_or("?")
                ),
                Some(w) if w["env"] != env.as_str() => bail!(
                    "workload `{wl}` is in env `{}`, not `{env}`",
                    w["env"].as_str().unwrap_or("?")
                ),
                _ => {}
            }
            ctx.info(format!("emptying {wl}: hooks and service groups (deployed containers stay until the next deploy)"));
            let hooks = ctx
                .ikit_json(&["--org", &org, "--wl", wl, "hook", "list"])
                .await?;
            for h in hooks
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| h["name"].as_str())
            {
                ctx.ikit(&["--org", &org, "--wl", wl, "hook", "rm", h, "-y"])
                    .await?;
            }
            let svcs = ctx
                .ikit_json(&["--org", &org, "--wl", wl, "svc", "list"])
                .await?;
            let mut groups: Vec<String> = svcs
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s["group"].as_str().map(String::from))
                .collect();
            groups.sort();
            groups.dedup();
            for g in groups {
                ctx.ikit(&["--org", &org, "--wl", wl, "sg", "rm", &g, "-y"])
                    .await?;
            }
        }
        (pf, app)
    };
    ctx.meta_push("workloads", serde_json::json!({ "org": org, "wl": pf }));
    ctx.meta_push("workloads", serde_json::json!({ "org": org, "wl": app }));
    ctx.fact("Platform workload", &pf);
    ctx.fact("App workload", &app);
    ctx.link(
        &format!("Platform · {pf}"),
        format!("/workloads/{pf}?org={org}"),
    );
    ctx.link(
        &format!("App · {app}"),
        format!("/workloads/{app}?org={org}"),
    );
    ctx.info(format!("platform {pf} on {pf_t}, app {app} on {app_t}"));
    let w =
        |wl: &str| -> Vec<String> { vec!["--org".into(), org.clone(), "--wl".into(), wl.into()] };
    macro_rules! ik {
        ($wl:expr, [$($a:expr),* $(,)?]) => {{
            let mut v: Vec<String> = w($wl);
            $( v.push(String::from($a)); )*
            let refs: Vec<&str> = v.iter().map(String::as_str).collect();
            ctx.ikit(&refs).await
        }};
        ($wl:expr, env $env:expr, [$($a:expr),* $(,)?]) => {{
            let mut v: Vec<String> = w($wl);
            $( v.push(String::from($a)); )*
            let refs: Vec<&str> = v.iter().map(String::as_str).collect();
            ctx.ikit_env(&refs, &$env).await
        }};
    }

    // ── Platform services
    ctx.step("Platform services");
    ik!(&pf, ["sg", "add", "data", "--services", "postgres,redis"])?;
    let pf_env = secret_env(&[
        ("IKIT_SECRET_COMMON_SERVICES_SMTP_PASS", &req.smtp_pass),
        (
            "IKIT_SECRET_MESSAGE_FLOW_MF_CHANNELS__EMAIL__PASSWORD",
            &req.smtp_pass,
        ),
        (
            "IKIT_SECRET_MESSAGE_FLOW_MF_CHANNELS__PUSH__VAPID_PRIVATE_KEY",
            &vapid_private,
        ),
    ]);
    ik!(&pf, env pf_env, ["sg", "add", "platform", "--services", PLATFORM_SERVICES, "--set", format!("message-flow.MF_CHANNELS__PUSH__VAPID_PUBLIC_KEY={vapid_public}")])?;
    ik!(
        &pf,
        [
            "hook",
            "add",
            "service-dbs",
            "--script",
            "create-service-dbs",
            "--phase",
            "post-data"
        ]
    )?;
    let allowed = if req.gateway == "bridge" {
        DOCKER_NETS.to_string()
    } else {
        req.app_ip.trim().to_string()
    };
    ik!(
        &pf,
        [
            "svc",
            "set",
            "platform-gw",
            format!("APP_ALLOWED_IPS={allowed}")
        ]
    )?;
    ik!(
        &pf,
        [
            "hook",
            "add",
            "gw-seed",
            "--script",
            "seed-platform-gw",
            "--phase",
            "post-apply",
            "--param",
            format!("TENANT={}", req.tenant.trim())
        ]
    )?;
    // How the app's containers reach the gateway and sockudo.
    let (gw_url, sockudo_url) = if req.gateway == "bridge" {
        let at = same_host(&pf_target, &req.bridge_ip);
        if at.host == DESKTOP_HOST {
            ctx.info(format!(
                "{pf_t} runs Docker Desktop: the gateway is published on 127.0.0.1 and the app reaches it at {DESKTOP_HOST}"
            ));
        }
        let (gp, _) = ensure_published(&ctx, &org, &pf, "platform-gw", &at.bind, 8080).await?;
        let (sp, _) = ensure_published(&ctx, &org, &pf, "sockudo", &at.bind, 6002).await?;
        (
            format!("http://{}:{gp}", at.host),
            format!("http://{}:{sp}", at.host),
        )
    } else {
        let ip = req.platform_ip.trim().to_string();
        let (gp, sp) = (num(&req.gw_port, 18080), num(&req.rt_net_port, 16003));
        ik!(
            &pf,
            ["svc", "publish", "platform-gw", format!("{ip}:{gp}:8080")]
        )?;
        ik!(
            &pf,
            ["svc", "publish", "sockudo", format!("{ip}:{sp}:6002")]
        )?;
        (format!("http://{ip}:{gp}"), format!("http://{ip}:{sp}"))
    };
    ctx.fact("Gateway (from the app)", &gw_url);
    ctx.fact("Gateway key allowed from", &allowed);

    // ── Gateway key: pgw_<seed 1-8>_<seed 9-48>, as seed-platform-gw issues it.
    ctx.step("Gateway key");
    let key = gateway_key(&ctx, &org, &pf).await?;
    ctx.info("derived the app's gateway key");

    // ── App services
    ctx.step("App services");
    ik!(
        &app,
        ["sg", "add", "data", "--services", "postgres,redis,rabbitmq"]
    )?;
    let app_env = secret_env(&[("IKIT_SECRET_AUTHRS_SMTP_PASS", &req.smtp_pass)]);
    ik!(&app, env app_env, [
        "sg", "add", "app", "--services", APP_SERVICES,
        "--set", format!("dwigital-shell.TENANT={}", req.tenant.trim()),
        "--set", format!("dwigital-shell.LOGO_URL={}", req.logo_url.trim()),
        "--set", "authrs.FRONTEND_URL=http://pending",
        "--set", "dwigital-shell.BASE_URL=http://pending",
        "--set", format!("launchpad.PLATFORM_GW_URL={gw_url}"),
    ])?;
    ik!(&app, env secret_env(&[("IKIT_SECRET_LAUNCHPAD_PLATFORM_GW_API_KEY", &key)]), ["svc", "set", "launchpad", "--secret", "PLATFORM_GW_API_KEY"])?;
    ik!(
        &app,
        [
            "hook",
            "add",
            "service-dbs",
            "--script",
            "create-service-dbs",
            "--phase",
            "post-data"
        ]
    )?;
    ik!(
        &app,
        [
            "hook",
            "add",
            "seed",
            "--script",
            "seed-app",
            "--phase",
            "post-apply",
            "--param",
            format!("TENANT_NAME={}", req.tenant_name.trim()),
            "--param",
            format!("SOCKUDO_URL={sockudo_url}")
        ]
    )?;

    // ── How browsers reach it
    let (ui_url, lp_url);
    {
        ctx.step("Loopback ports");
        let (u, a, r) = (
            num(&req.ui_port, 13000),
            num(&req.api_port, 13001),
            num(&req.rt_port, 16002),
        );
        ik!(
            &app,
            [
                "svc",
                "publish",
                "dwigital-shell",
                format!("127.0.0.1:{u}:3000")
            ]
        )?;
        ik!(
            &app,
            ["svc", "publish", "launchpad", format!("127.0.0.1:{a}:3000")]
        )?;
        ik!(
            &pf,
            ["svc", "publish", "sockudo", format!("127.0.0.1:{r}:6002")]
        )?;
        ui_url = format!("http://localhost:{u}");
        lp_url = format!("http://localhost:{a}");
        // Tunnels only for targets that aren't this machine, named by their SSH host.
        let targets = ctx
            .ikit_json(&["--org", &org, "target", "list"])
            .await
            .unwrap_or(Json::Null);
        let ssh_host = |t: &str| {
            targets
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| x["name"] == t)
                .and_then(|x| {
                    (x["connection"]["type"] == "ssh")
                        .then(|| x["connection"]["host"].as_str().unwrap_or(t).to_string())
                })
        };
        let mut tunnels = Vec::new();
        if let Some(h) = ssh_host(&app_t) {
            tunnels.push(format!(
                "ssh -fN -L {u}:127.0.0.1:{u} -L {a}:127.0.0.1:{a} {h}"
            ));
        }
        if let Some(h) = ssh_host(&pf_t) {
            tunnels.push(format!("ssh -fN -L {r}:127.0.0.1:{r} {h}"));
        }
        if !tunnels.is_empty() {
            ctx.fact("Tunnels", tunnels.join("; "));
        }
    }
    ctx.fact("UI", &ui_url);
    ctx.fact("Launchpad", &lp_url);

    ctx.step("URLs");
    ik!(
        &app,
        ["svc", "set", "authrs", format!("FRONTEND_URL={ui_url}")]
    )?;
    ik!(
        &app,
        ["svc", "set", "dwigital-shell", format!("BASE_URL={ui_url}")]
    )?;
    ik!(
        &app,
        ["svc", "set", "launchpad", format!("PUBLIC_URL={lp_url}")]
    )?;
    ik!(
        &pf,
        [
            "svc",
            "set",
            "sockudo",
            format!("SOCKUDO_DEFAULT_APP_ALLOWED_ORIGINS={ui_url}")
        ]
    )?;

    if !req.apply {
        ctx.info(format!("configured; deploy {pf} first, then {app}"));
        return Ok(());
    }
    ctx.step("Deploy platform");
    ik!(&pf, ["apply", "-y"])?;
    ctx.step("Deploy app");
    ik!(&app, ["apply", "-y"])?;
    ctx.step("Verify");
    ik!(&pf, ["status", "--drift"])?;
    ik!(&app, ["status", "--drift"])?;
    ctx.link("Open the UI", ui_url.clone());
    ctx.info(format!("up: UI {ui_url}, launchpad {lp_url}; admin tech@regere.ai (password: authrs's SEED_ADMIN_PASSWORD on the app's Secrets tab)"));
    Ok(())
}

/// The app's key for a platform's gateway, as `seed-platform-gw` issues it.
pub async fn gateway_key(ctx: &Ctx, org: &str, pf: &str) -> Result<String> {
    let seed = ctx
        .ikit_quiet(&[
            "--org",
            org,
            "--wl",
            pf,
            "svc",
            "secret",
            "show",
            "platform-gw",
            "APP_KEY_SEED",
            "--yes",
        ])
        .await?;
    let seed = seed.trim().to_string();
    ctx.secret(&seed);
    if seed.len() < 48 || !seed.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("platform-gw's APP_KEY_SEED isn't 48+ hex characters");
    }
    let key = format!("pgw_{}_{}", &seed[..8], &seed[8..48]);
    ctx.secret(&key);
    Ok(key)
}

/// `ikit up` with the form's answers. It remembers them, so a failed run is simply run again.
async fn up(ctx: &Ctx, req: &Launch, org: &str, env: &str, pf_t: &str, app_t: &str) -> Result<()> {
    let recipe = deploy_dir();
    let recipe = recipe.to_string_lossy();
    let (ui, api, gw) = (
        host_only(&req.ui_host),
        host_only(&req.api_host),
        host_only(&req.gw_host),
    );
    let mut args: Vec<String> = ["--org", org, "up", &recipe, "--env", env]
        .map(String::from)
        .to_vec();
    let mut set = |k: &str, v: &str| args.extend(["--set".to_string(), format!("{k}={v}")]);
    set("target.platform", pf_t);
    set("target.app", app_t);
    set("ui_domain", &ui);
    set("api_domain", &api);
    set("gw_domain", &gw);
    set("acme_email", req.acme_email.trim());
    set("tenant", req.tenant.trim());
    set("tenant_name", req.tenant_name.trim());
    set("logo_url", req.logo_url.trim());
    for (role, wl) in [
        ("platform", req.reuse_platform.trim()),
        ("app", req.reuse_app.trim()),
    ] {
        if !wl.is_empty() {
            args.extend(["--workload".to_string(), format!("{role}={wl}")]);
        }
    }
    args.push(if req.apply { "--yes" } else { "--dry-run" }.to_string());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let secrets = if req.smtp_pass.is_empty() {
        Vec::new()
    } else {
        secret_env(&[("IKIT_SECRET_SMTP_PASS", &req.smtp_pass)])
    };
    ctx.ikit_env(&refs, &secrets).await?;
    if req.apply {
        for (name, host) in [("UI", &ui), ("Launchpad", &api), ("platform-gw", &gw)] {
            ctx.fact(name, format!("https://{host}"));
        }
        ctx.link("Open the UI", format!("https://{ui}"));
    }
    Ok(())
}

fn dedup<'a>(items: &[&'a String]) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for i in items {
        if !out.contains(&i.as_str()) {
            out.push(i.as_str());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(connection: &str, compose: &str) -> Json {
        serde_json::json!({
            "connection": { "type": connection },
            "last_checks": [
                { "name": "docker engine", "ok": true, "detail": "server 29.0.1" },
                { "name": "docker compose", "ok": true, "detail": compose },
            ],
        })
    }

    #[test]
    fn docker_desktop_is_reached_at_host_docker_internal() {
        let desktop = target("ssh", "compose 2.40.3-desktop.1");
        assert!(is_desktop(&desktop));
        assert_eq!(
            same_host(&desktop, BRIDGE_IP),
            SameHost {
                bind: "127.0.0.1".into(),
                host: DESKTOP_HOST.into()
            }
        );
        // A bridge address someone chose is kept.
        assert_eq!(same_host(&desktop, "10.0.0.2").bind, "10.0.0.2");
    }

    #[test]
    fn a_linux_server_keeps_the_docker_bridge() {
        let linux = target("ssh", "compose 2.39.1");
        assert!(!is_desktop(&linux));
        assert_eq!(
            same_host(&linux, ""),
            SameHost {
                bind: BRIDGE_IP.into(),
                host: BRIDGE_IP.into()
            }
        );
        // This machine: Desktop unless it's Linux.
        assert_eq!(
            is_desktop(&target("local", "compose 2.39.1")),
            !cfg!(target_os = "linux")
        );
    }

    #[test]
    fn finds_the_port_published_on_an_address() {
        let list = serde_json::json!([
            { "name": "sockudo", "publish": [
                { "bind": "172.17.0.1", "host": 10001, "container": 6002 },
                { "bind": "127.0.0.1", "host": 10002, "container": 6002 },
            ] },
        ]);
        assert_eq!(published(&list, "sockudo", "127.0.0.1", 6002), [10002]);
        assert_eq!(published(&list, "sockudo", BRIDGE_IP, 6002), [10001]);
        assert!(published(&list, "platform-gw", BRIDGE_IP, 8080).is_empty());
    }

    #[test]
    fn tenant_defaults_come_from_the_recipe() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/regere");
        let r = recipe_defaults(&repo);
        assert!(!r.tenant.is_empty() && !r.tenant_name.is_empty() && !r.logo_url.is_empty());

        let dir = std::env::temp_dir().join(format!("ikit-recipe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("recipe.yaml"),
            "asks:\n- {name: tenant, default: demo}\n- {name: tenant_name, default: Demo}\n",
        )
        .unwrap();
        let r = recipe_defaults(&dir);
        assert_eq!(
            (
                r.tenant.as_str(),
                r.tenant_name.as_str(),
                r.logo_url.as_str()
            ),
            ("demo", "Demo", "")
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(recipe_defaults(&dir), RecipeDefaults::default());
    }
}
