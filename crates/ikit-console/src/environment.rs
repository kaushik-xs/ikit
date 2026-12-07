//! New environment: three answers (name, where, who opens it), everything else worked out
//! from what the org already has, then `launch` does the work. Also what comes after:
//! stop, undo, retry, and connecting an app to a platform.

use crate::ikit::{json as ik, json_or};
use crate::jobs::{Ctx, Job, Jobs, Status};
use crate::launch::{self, Launch};
use crate::pages::st;
use crate::watch::Watch;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};

const SMTP_LATER: &str = "not-set-yet";
pub const ADMIN: &str = "tech@regere.ai";

/// The form. Fields left empty are worked out.
#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct New {
    pub org: String,
    pub new_org: String,
    pub name: String,
    /// `local` (this machine) or a target's name.
    pub target: String,
    /// `me` (loopback ports) or `team` (domains).
    pub access: String,
    pub ui_host: String,
    pub api_host: String,
    pub gw_host: String,
    pub acme_email: String,
    pub ui_port: String,
    pub api_port: String,
    pub rt_port: String,
    pub smtp_pass: String,
    pub ghcr_user: String,
    pub ghcr_token: String,
    /// `auto` (what the org has), `aws` or `endpoint`.
    pub buckets: String,
    pub aws_profile: String,
    pub region: String,
    pub s3_endpoint: String,
    pub sqs_endpoint: String,
    pub access_key: String,
    pub secret_key: String,
    pub tenant: String,
    pub tenant_name: String,
    /// Two servers: the app's target when it isn't `target` (which then runs the
    /// platform). With loopback ports the app reaches the gateway over the private network.
    pub app_target: String,
    pub platform_ip: String,
    pub app_ip: String,
    pub gw_port: String,
    pub rt_net_port: String,
    /// A web push (VAPID) pair to reuse, so existing push subscriptions keep working.
    /// Empty: a new pair is generated.
    pub vapid_public: String,
    pub vapid_private: String,
    /// Re-run on these existing workloads (after a failed launch, say) instead of
    /// creating new ones. Their hooks and service groups are removed first; they are
    /// never on the undo list.
    pub reuse_platform: String,
    pub reuse_app: String,
}

impl New {
    /// The app's target: `app_target`, or the one target.
    fn app_on(&self, target: &str) -> String {
        match self.app_target.trim() {
            "" => target.to_string(),
            t => t.to_string(),
        }
    }
}

pub fn env_ok(s: &str) -> bool {
    (1..=16).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// What the org has that decides the rest.
struct Facts {
    exists: bool,
    envs: Vec<String>,
    pinned: Vec<String>,
    config: PathBuf,
    targets: Vec<Json>,
    services: Vec<String>,
    scripts: Vec<String>,
    ghcr: Option<String>,
    backends: Json,
}

async fn facts(org: &str) -> Facts {
    let o = ["--org", org];
    let a = |rest: &'static [&'static str]| [&o[..], rest].concat();
    let orgs = json_or(&["org", "list"], json!([])).await;
    let exists = orgs
        .as_array()
        .into_iter()
        .flatten()
        .any(|x| x["name"] == org);
    if !exists {
        return Facts {
            exists,
            envs: vec![],
            pinned: vec![],
            config: PathBuf::new(),
            targets: vec![],
            services: vec![],
            scripts: vec![],
            ghcr: None,
            backends: Json::Null,
        };
    }
    let (show, targets, reg, scr, log, back) = (
        a(&["org", "show"]),
        a(&["target", "list"]),
        a(&["registry", "list"]),
        a(&["script", "list"]),
        a(&["registry", "logins"]),
        a(&["res", "backend", "list"]),
    );
    let (show, targets, reg, scr, log, back) = tokio::join!(
        json_or(&show, Json::Null),
        json_or(&targets, json!([])),
        json_or(&reg, json!([])),
        json_or(&scr, json!([])),
        json_or(&log, json!([])),
        json_or(&back, Json::Null)
    );
    let names = |v: &Json| {
        v.as_array()
            .into_iter()
            .flatten()
            .map(|x| st(&x["name"]))
            .collect::<Vec<_>>()
    };
    let config = PathBuf::from(st(&show["dir"])).join("config.yaml");
    let yaml: Json = std::fs::read_to_string(&config)
        .ok()
        .and_then(|s| serde_yaml_ng::from_str(&s).ok())
        .unwrap_or(Json::Null);
    let pinned = match yaml["require_digest_envs"].as_array() {
        Some(a) => a.iter().map(st).collect(),
        None => vec!["prod".into()],
    };
    Facts {
        exists,
        envs: show["envs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(st)
            .collect(),
        pinned,
        config,
        targets: targets.as_array().cloned().unwrap_or_default(),
        services: names(&reg),
        scripts: names(&scr),
        ghcr: log
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| l["host"] == "ghcr.io")
            .map(|l| st(&l["username"])),
        backends: back,
    }
}

impl Facts {
    fn local(&self) -> Option<String> {
        self.targets
            .iter()
            .find(|t| t["connection"]["type"] == "local")
            .map(|t| st(&t["name"]))
    }
    fn missing(&self) -> Vec<&'static str> {
        launch::NEEDED
            .iter()
            .filter(|n| !self.services.iter().any(|s| s == *n))
            .copied()
            .collect()
    }
    fn scripts_missing(&self) -> bool {
        ["create-service-dbs", "seed-app", "seed-platform-gw"]
            .iter()
            .any(|n| !self.scripts.iter().any(|s| s == n))
    }
    fn bound(&self, env: &str) -> bool {
        ["s3", "sqs"].iter().all(|api| {
            self.backends["bindings"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|b| b["env"] == env && b["api"] == *api)
        })
    }
    /// The org's S3 and SQS backends, when it has exactly one clear choice of each.
    fn backend(&self, api: &str) -> Option<String> {
        self.backends["backends"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["api"] == api)
            .map(|b| st(&b["name"]))
    }
}

/// Whether a registry.yaml defines `name` (its services are a list, or one per document).
fn recipe_has(text: &str, name: &str) -> bool {
    use serde::Deserialize;
    fn named(v: &Json, name: &str) -> bool {
        match v {
            Json::Array(a) => a.iter().any(|x| x["name"] == name),
            Json::Object(o) => {
                o.get("name").is_some_and(|n| n == name)
                    || o.get("services")
                        .is_some_and(|s| named(s, name) || s.get(name).is_some())
            }
            _ => false,
        }
    }
    serde_yaml_ng::Deserializer::from_str(text)
        .any(|d| Json::deserialize(d).is_ok_and(|v| named(&v, name)))
}

pub(crate) fn docker_login(host: &str) -> bool {
    let Ok(home) = std::env::var("HOME") else {
        return false;
    };
    let dir = std::env::var("DOCKER_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(home).join(".docker"));
    let v: Json = std::fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Json::Null);
    v["auths"].get(host).is_some() || v["credHelpers"].get(host).is_some()
}

async fn docker_version() -> Option<String> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new("docker")
            .args(["version", "--format", "{{.Server.Version}}"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether this ikit has `up` (domains go through it).
async fn has_up() -> bool {
    tokio::process::Command::new(crate::ikit::bin())
        .args(["up", "--help"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Three free host ports on the target, from ikit's own list.
async fn free_ports(org: &str, target: &str, local: bool) -> Vec<u16> {
    let a = ["--org", org, "target", "ports", target];
    let read = tokio::time::timeout(std::time::Duration::from_secs(8), json_or(&a, Json::Null))
        .await
        .unwrap_or(Json::Null);
    let used: Vec<u64> = read["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["port"].as_u64())
        .collect();
    let start = read["next_free"]
        .as_u64()
        .unwrap_or(10000)
        .clamp(1024, 65000) as u16;
    (start..=65000)
        .filter(|p| !used.contains(&(*p as u64)))
        .filter(|p| !local || std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
        .take(3)
        .collect()
}

/// Host names in `~/.ssh/config` (no patterns), to pick a new server from.
pub fn ssh_hosts() -> Vec<String> {
    let Ok(home) = std::env::var("HOME") else {
        return vec![];
    };
    parse_ssh_hosts(
        &std::fs::read_to_string(Path::new(&home).join(".ssh/config")).unwrap_or_default(),
    )
}

/// The text of `~/.aws/config` and `~/.aws/credentials`.
fn aws_files() -> String {
    let Ok(home) = std::env::var("HOME") else {
        return String::new();
    };
    let read = |f: &str| std::fs::read_to_string(Path::new(&home).join(".aws").join(f));
    format!(
        "{}\n{}",
        read("config").unwrap_or_default(),
        read("credentials").unwrap_or_default()
    )
}

/// Each profile's `region`, where it has one.
fn parse_aws_regions(text: &str) -> serde_json::Map<String, Json> {
    let mut out = serde_json::Map::new();
    let mut at: Option<String> = None;
    for l in text.lines().map(str::trim) {
        if let Some(h) = l.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            let h = h.trim();
            let h = h.strip_prefix("profile ").unwrap_or(h).trim();
            at = (!h.contains(' ')).then(|| h.to_string());
        } else if let (Some(p), Some((k, v))) = (&at, l.split_once('='))
            && k.trim() == "region"
            && !v.trim().is_empty()
        {
            out.entry(p.clone()).or_insert(json!(v.trim()));
        }
    }
    out
}

/// AWS's public regions with their names, for the Region picker.
const AWS_REGIONS: &[(&str, &str)] = &[
    ("us-east-1", "US East (N. Virginia)"),
    ("us-east-2", "US East (Ohio)"),
    ("us-west-1", "US West (N. California)"),
    ("us-west-2", "US West (Oregon)"),
    ("af-south-1", "Africa (Cape Town)"),
    ("ap-east-1", "Asia Pacific (Hong Kong)"),
    ("ap-east-2", "Asia Pacific (Taipei)"),
    ("ap-south-1", "Asia Pacific (Mumbai)"),
    ("ap-south-2", "Asia Pacific (Hyderabad)"),
    ("ap-southeast-1", "Asia Pacific (Singapore)"),
    ("ap-southeast-2", "Asia Pacific (Sydney)"),
    ("ap-southeast-3", "Asia Pacific (Jakarta)"),
    ("ap-southeast-4", "Asia Pacific (Melbourne)"),
    ("ap-southeast-5", "Asia Pacific (Malaysia)"),
    ("ap-southeast-6", "Asia Pacific (New Zealand)"),
    ("ap-southeast-7", "Asia Pacific (Thailand)"),
    ("ap-northeast-1", "Asia Pacific (Tokyo)"),
    ("ap-northeast-2", "Asia Pacific (Seoul)"),
    ("ap-northeast-3", "Asia Pacific (Osaka)"),
    ("ca-central-1", "Canada (Central)"),
    ("ca-west-1", "Canada West (Calgary)"),
    ("eu-central-1", "Europe (Frankfurt)"),
    ("eu-central-2", "Europe (Zurich)"),
    ("eu-west-1", "Europe (Ireland)"),
    ("eu-west-2", "Europe (London)"),
    ("eu-west-3", "Europe (Paris)"),
    ("eu-south-1", "Europe (Milan)"),
    ("eu-south-2", "Europe (Spain)"),
    ("eu-north-1", "Europe (Stockholm)"),
    ("il-central-1", "Israel (Tel Aviv)"),
    ("me-south-1", "Middle East (Bahrain)"),
    ("me-central-1", "Middle East (UAE)"),
    ("mx-central-1", "Mexico (Central)"),
    ("sa-east-1", "South America (São Paulo)"),
    ("us-gov-east-1", "AWS GovCloud (US-East)"),
    ("us-gov-west-1", "AWS GovCloud (US-West)"),
];

/// The AWS choices a form offers for buckets on AWS: the ~/.aws profiles (`awsProfiles`),
/// each one's region (`awsRegionOf`), the region picker's options, and the profile to
/// pick first for an org with `org_profiles` (`awsPick`) and its region.
pub(crate) fn aws_choices(org_profiles: &Json) -> Json {
    let text = aws_files();
    let local = parse_aws_profiles(&text);
    let regions = parse_aws_regions(&text);
    let pick = aws_pick(org_profiles, &local);
    let region = regions
        .get(&pick)
        .and_then(Json::as_str)
        .unwrap_or("us-east-1")
        .to_string();
    json!({
        "awsProfiles": local.iter().map(|p| json!({ "value": p, "label": p, "badge": regions.get(p).cloned().unwrap_or(json!("")) })).collect::<Vec<_>>(),
        "awsRegionOf": regions,
        "awsRegionOptions": region_options(&regions),
        "awsPick": pick,
        "awsPickRegion": region,
    })
}

/// The Region picker's options: every region by name and code, plus any a profile uses
/// that the list doesn't know yet.
fn region_options(profile_regions: &serde_json::Map<String, Json>) -> Vec<Json> {
    let mut out: Vec<Json> = AWS_REGIONS
        .iter()
        .map(
            |(code, name)| json!({ "value": code, "label": name, "badge": code, "keywords": code }),
        )
        .collect();
    for r in profile_regions.values().filter_map(Json::as_str) {
        if !AWS_REGIONS.iter().any(|(c, _)| *c == r) {
            out.push(json!({ "value": r, "label": r, "badge": r, "keywords": r }));
        }
    }
    out
}

/// The profiles in `~/.aws/config` and `~/.aws/credentials`, sorted, `default` first.
fn parse_aws_profiles(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix('[')?.strip_suffix(']'))
        .map(|h| h.trim())
        .map(|h| h.strip_prefix("profile ").unwrap_or(h).trim().to_string())
        // `[sso-session x]` and `[services x]` aren't profiles.
        .filter(|h| !h.is_empty() && !h.contains(' '))
        .collect();
    out.sort();
    out.dedup();
    if let Some(i) = out.iter().position(|p| p == "default") {
        let d = out.remove(i);
        out.insert(0, d);
    }
    out
}

/// The ~/.aws profile to pick first for an org: the one its ikit `aws` profile uses,
/// else `default`, else the first.
fn aws_pick(org_profiles: &Json, local: &[String]) -> String {
    org_profiles
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["kind"] == "aws")
        .map(|p| st(&p["config"]["aws_profile"]))
        .find(|p| local.contains(p))
        .or_else(|| local.first().cloned())
        .unwrap_or_default()
}

fn parse_ssh_hosts(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            l.trim()
                .strip_prefix("Host ")
                .or_else(|| l.trim().strip_prefix("host "))
        })
        .flat_map(|l| l.split_whitespace())
        .filter(|h| name_ok(h) && !h.contains(['*', '?', '!']))
        .map(String::from)
        .collect()
}

/// A launch check's message as a sentence.
fn launch_sentence(e: &str) -> String {
    let mut c = e.chars();
    match c.next() {
        Some(f) => format!("{}{}.", f.to_uppercase(), c.as_str().trim_end_matches('.')),
        None => String::new(),
    }
}

/// The page's data: orgs, and for each the places to run and its names.
pub async fn page(watch: &Watch, wanted: Option<&str>, jobs: &Jobs) -> Result<Json> {
    let orgs = ik(&["org", "list"]).await?;
    let list: Vec<Json> = orgs.as_array().cloned().unwrap_or_default();
    let active = list
        .iter()
        .find(|o| o["active"] == true)
        .or(list.first())
        .map(|o| st(&o["name"]))
        .unwrap_or_default();
    let org = wanted
        .filter(|w| list.iter().any(|o| o["name"] == *w))
        .map(String::from)
        .unwrap_or(active);
    let mut places = serde_json::Map::new();
    let mut envs = serde_json::Map::new();
    // For Advanced: the app's server (two servers), workloads to re-run on, and the org's
    // own aws profile, so buckets on AWS reuse it instead of adding a second one.
    let (mut servers, mut wls, mut aws) = (
        serde_json::Map::new(),
        serde_json::Map::new(),
        serde_json::Map::new(),
    );
    let all_wls = watch.workloads();
    let aws_text = aws_files();
    let local_aws = parse_aws_profiles(&aws_text);
    let aws_regions = parse_aws_regions(&aws_text);
    for o in &list {
        let name = st(&o["name"]);
        let here = places_of(&name, watch).await;
        servers.insert(
            name.clone(),
            json!(
                std::iter::once(json!({ "value": "", "label": "The same server" }))
                    .chain(
                        here.iter()
                            .filter(|p| p["value"] != "local")
                            .map(|p| json!({ "value": p["value"], "label": p["title"] }))
                    )
                    .collect::<Vec<_>>()
            ),
        );
        wls.insert(
            name.clone(),
            json!(
                std::iter::once(json!({ "value": "", "label": "New workloads" }))
                    .chain(
                        all_wls
                            .iter()
                            .filter(|w| w.org == name)
                            .map(|w| json!({ "value": w.name, "label": format!("{} · {} on {}", w.name, w.env, w.target) }))
                    )
                    .collect::<Vec<_>>()
            ),
        );
        let profiles = json_or(&["--org", &name, "profile", "list"], json!([])).await;
        aws.insert(name.clone(), json!(aws_pick(&profiles, &local_aws)));
        places.insert(name.clone(), json!(here));
        envs.insert(name, o["envs"].clone());
    }
    if list.is_empty() {
        aws.insert(String::new(), json!(aws_pick(&Json::Null, &local_aws)));
        places.insert(String::new(), json!([local_place()]));
        envs.insert(String::new(), json!([]));
        servers.insert(
            String::new(),
            json!([{ "value": "", "label": "The same server" }]),
        );
        wls.insert(
            String::new(),
            json!([{ "value": "", "label": "New workloads" }]),
        );
    }
    let first = places
        .get(&org)
        .and_then(|p| p.as_array())
        .and_then(|p| p.iter().find(|x| x["ready"] == true))
        .map(|x| x["value"].clone())
        .unwrap_or(json!("local"));
    let attached: Vec<String> = places
        .values()
        .flat_map(|p| p.as_array().cloned().unwrap_or_default())
        .map(|p| st(&p["host"]))
        .collect();
    Ok(json!({
        "org": org,
        "orgOptions": list.iter().map(|o| json!({ "value": o["name"], "label": o["name"] })).collect::<Vec<_>>(),
        "firstRun": list.is_empty(),
        "places": places,
        "envsByOrg": envs,
        "firstPlace": first,
        "sshHosts": ssh_hosts().into_iter().filter(|h| !attached.contains(h)).map(|h| json!({ "value": h, "label": h })).collect::<Vec<_>>(),
        "takes": takes(jobs),
        "serversByOrg": servers,
        "wlsByOrg": wls,
        // Buckets on AWS: the profiles in ~/.aws, and per org the one to pick first.
        "awsProfiles": local_aws.iter().map(|p| json!({ "value": p, "label": p, "badge": aws_regions.get(p).cloned().unwrap_or(json!("")) })).collect::<Vec<_>>(),
        // Each ~/.aws profile's region, picked when the profile is.
        "awsRegionOf": aws_regions,
        "awsRegionOptions": region_options(&aws_regions),
        "awsByOrg": aws,
    }))
}

fn local_place() -> Json {
    json!({ "value": "local", "host": "", "icon": "laptop", "title": "This laptop", "sub": "Runs in Docker here", "ready": true })
}

pub async fn places_of(org: &str, watch: &Watch) -> Vec<Json> {
    let a = ["--org", org, "target", "list"];
    let seen = watch.targets();
    let mut out = vec![local_place()];
    for t in json_or(&a, json!([]))
        .await
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["connection"]["type"] == "ssh")
    {
        let name = st(&t["name"]);
        let ok = seen
            .iter()
            .find(|s| s.org == org && s.name == name)
            .map(|s| s.ok)
            .unwrap_or(t["status"] == "ready");
        out.push(json!({ "value": name, "host": t["connection"]["host"], "icon": "server", "title": name, "sub": if ok { "Ready" } else { "Not answering" }, "ready": ok }));
    }
    out
}

/// "About 4 minutes", from launches that finished; empty before there are any.
fn takes(jobs: &Jobs) -> String {
    let secs: Vec<i64> = jobs
        .list()
        .iter()
        .filter(|j| j.kind == "launch" && j.status == Status::Succeeded)
        .filter_map(seconds)
        .take(5)
        .collect();
    match secs.len() {
        0 => "A few minutes.".into(),
        n => {
            let m = (secs.iter().sum::<i64>() / n as i64 + 30) / 60;
            format!("About {} minute{}.", m.max(1), if m > 1 { "s" } else { "" })
        }
    }
}

fn seconds(j: &Job) -> Option<i64> {
    let at = |t: &str| chrono::DateTime::parse_from_rfc3339(t).ok();
    Some((at(j.finished.as_deref()?)? - at(&j.started)?).num_seconds())
}

/// The ready check: one line per thing, and what (if anything) stops Create.
pub async fn ready(n: &New, watch: &Watch) -> Json {
    let fresh = n.org.is_empty() || !n.new_org.trim().is_empty();
    let org = if fresh {
        n.new_org.trim().to_string()
    } else {
        n.org.clone()
    };
    let f = facts(&org).await;
    let local = n.target.is_empty() || n.target == "local";
    let mut items: Vec<Json> = Vec::new();
    let mut stop = String::new();
    let mut row = |dot: &str, label: &str, value: String, sub: &str, blocks: bool| {
        items.push(json!({ "dot": dot, "label": label, "value": value, "sub": sub }));
        if blocks && stop.is_empty() {
            stop = if sub.is_empty() {
                format!("{label}: {value}")
            } else {
                sub.to_string()
            };
        }
    };
    let name = n.name.trim();
    if fresh && !crate::slug_ok(&org) {
        row(
            "b",
            "Org",
            "not allowed".into(),
            "Name the org under Advanced: letters, digits and - (spaces become -; no _).",
            true,
        );
    } else if fresh && f.exists {
        row(
            "b",
            "Org",
            "exists".into(),
            "That org exists already: pick it instead of a new one.",
            true,
        );
    }
    if name.is_empty() {
        row("n", "Name", "waiting".into(), "Give it a name.", true);
    } else if !env_ok(name) {
        row(
            "b",
            "Name",
            "not allowed".into(),
            "Lowercase letters and digits only, up to 16, starting with a letter.",
            true,
        );
    } else if f.pinned.iter().any(|p| p == name) {
        row(
            "b",
            "Name",
            name.into(),
            "This one only takes pinned releases, not a new environment from latest images.",
            true,
        );
    } else if f.exists && !f.envs.iter().any(|e| e == name) {
        row("", "Name", "new".into(), "", false);
    } else {
        row("", "Name", "free to use".into(), "", false);
    }
    if local {
        match docker_version().await {
            Some(v) => row("", "Docker on this laptop", v, "", false),
            None => row(
                "b",
                "Docker on this laptop",
                "not running".into(),
                "Start Docker, then this turns green.",
                true,
            ),
        }
    } else {
        let known = watch
            .targets()
            .into_iter()
            .find(|t| t.org == org && t.name == n.target);
        match known {
            Some(t) if t.ok => row("", "Server", format!("{} answers", t.name), "", false),
            Some(t) => row(
                "b",
                "Server",
                "not answering".into(),
                &format!("{} isn't answering: start it, or pick another.", t.name),
                true,
            ),
            None => row("b", "Server", "unknown".into(), "Pick where it runs.", true),
        }
    }
    let app_t = n.app_on(&n.target);
    if app_t != n.target {
        let known = watch
            .targets()
            .into_iter()
            .find(|t| t.org == org && t.name == app_t);
        match known {
            Some(t) if t.ok => row("", "App server", format!("{} answers", t.name), "", false),
            Some(t) => row(
                "b",
                "App server",
                "not answering".into(),
                &format!("{} isn't answering: start it, or pick another.", t.name),
                true,
            ),
            None => row(
                "b",
                "App server",
                "unknown".into(),
                "Pick the app's server under Advanced.",
                true,
            ),
        }
        if n.access != "team" {
            if n.platform_ip.trim().parse::<std::net::IpAddr>().is_err()
                || n.app_ip.trim().is_empty()
            {
                row(
                    "n",
                    "Private network",
                    "waiting".into(),
                    "Enter the platform host's private IP and the app host's IP under Advanced.",
                    true,
                );
            } else {
                row(
                    "",
                    "Private network",
                    format!("{} ← {}", n.platform_ip.trim(), n.app_ip.trim()),
                    "",
                    false,
                );
            }
        }
    }
    if !n.reuse_platform.trim().is_empty() || !n.reuse_app.trim().is_empty() {
        row(
            "a",
            "Workloads",
            "re-run".into(),
            "Re-runs on the workloads you named: their hooks and service groups are replaced.",
            false,
        );
    }
    if let Some(u) = &f.ghcr {
        row(
            "",
            "Images (ghcr.io)",
            format!("signed in as {u}"),
            "",
            false,
        );
    } else if !n.ghcr_token.is_empty() {
        row("", "Images (ghcr.io)", "with your token".into(), "", false);
    } else if local && docker_login("ghcr.io") {
        row(
            "",
            "Images (ghcr.io)",
            "Docker is signed in".into(),
            "",
            false,
        );
    } else {
        row(
            "b",
            "Images (ghcr.io)",
            "not signed in".into(),
            "Add a GitHub token with read:packages under Advanced.",
            true,
        );
    }
    let recipe = launch::deploy_dir().join("registry.yaml");
    let missing = f.missing();
    if f.exists && missing.is_empty() {
        row(
            "",
            "Service list",
            format!("{} found", f.services.len()),
            "",
            false,
        );
    } else if recipe.is_file() {
        // Only what neither the org nor the file has is missing.
        let text = std::fs::read_to_string(&recipe).unwrap_or_default();
        let short: Vec<&str> = missing
            .iter()
            .filter(|m| !recipe_has(&text, m))
            .copied()
            .collect();
        if short.is_empty() {
            row("", "Service list", "will be imported".into(), "", false);
        } else {
            row(
                "b",
                "Service list",
                "incomplete".into(),
                &format!(
                    "{} has no {}. Point IKIT_DEPLOY_DIR at one that does and start the console again.",
                    recipe.display(),
                    short.join(", ")
                ),
                true,
            );
        }
    } else {
        row(
            "b",
            "Service list",
            "missing".into(),
            "No registry.yaml found: set IKIT_DEPLOY_DIR and start the console again.",
            true,
        );
    }
    let mut ports = vec![];
    if n.access == "team" {
        if !has_up().await {
            row(
                "b",
                "Domains",
                "not in this ikit".into(),
                "Domains need a newer ikit (one with `ikit up`). Install it, or choose Just me.",
                true,
            );
        } else if [&n.ui_host, &n.api_host, &n.gw_host]
            .iter()
            .any(|h| !h.contains('.'))
            || !n.acme_email.contains('@')
        {
            row(
                "n",
                "Domains",
                "waiting".into(),
                "Enter the domain and an email for its certificate.",
                true,
            );
        } else {
            row("", "Domains", "3 names".into(), "", false);
        }
    } else {
        let t = if local {
            f.local().unwrap_or_else(|| "-".into())
        } else {
            n.target.clone()
        };
        ports = free_ports(&org, &t, local).await;
        let typed = [&n.ui_port, &n.api_port, &n.rt_port];
        if typed
            .iter()
            .any(|p| !p.trim().is_empty() && p.trim().parse::<u16>().map_or(true, |p| p < 1024))
        {
            row(
                "b",
                "Ports",
                "not valid".into(),
                "Ports are numbers from 1024 to 65535.",
                true,
            );
        } else if ports.len() == 3 {
            row(
                "",
                "Ports",
                format!("{}, {}, {} free", ports[0], ports[1], ports[2]),
                "",
                false,
            );
        } else {
            row(
                "b",
                "Ports",
                "none free".into(),
                "No free ports on that machine.",
                true,
            );
        }
    }
    if local {
        let gb = watch.disk_free() / 1_000_000_000;
        match gb {
            _ if watch.disk_free() == 0 => row("n", "Disk", "checking".into(), "", false),
            0..5 => row(
                "b",
                "Disk",
                format!("{gb} GB left"),
                "Too little room: free some disk space first.",
                true,
            ),
            5..20 => row(
                "a",
                "Disk",
                format!("{gb} GB left"),
                "Tight if images must be downloaded.",
                false,
            ),
            _ => row("", "Disk", format!("{gb} GB left"), "", false),
        }
    }
    match n.buckets.as_str() {
        "aws" if n.region.trim().is_empty() || n.aws_profile.trim().is_empty() => row(
            "a",
            "Buckets",
            "not set".into(),
            "Enter the AWS profile and region under Advanced.",
            true,
        ),
        "aws" => row(
            "",
            "Buckets",
            format!("AWS, {}", n.aws_profile.trim()),
            "",
            false,
        ),
        "endpoint"
            if [
                &n.s3_endpoint,
                &n.sqs_endpoint,
                &n.access_key,
                &n.secret_key,
            ]
            .iter()
            .any(|x| x.trim().is_empty()) =>
        {
            row(
                "a",
                "Buckets",
                "not set".into(),
                "Enter the storage server's details under Advanced.",
                true,
            )
        }
        "endpoint" => row("", "Buckets", "your server".into(), "", false),
        _ if f.bound(name) => row("", "Buckets", "ready".into(), "", false),
        _ => match (f.backend("s3"), f.backend("sqs")) {
            (Some(a), Some(b)) => row("", "Buckets", format!("{a}, {b}"), "", false),
            _ => row(
                "a",
                "Buckets",
                "not set".into(),
                "Choose where buckets go under Advanced.",
                true,
            ),
        },
    }
    if n.smtp_pass.is_empty() {
        row(
            "a",
            "Email password",
            "later".into(),
            "Emails stay off until it is set.",
            false,
        );
    } else {
        row("", "Email password", "given".into(), "", false);
    }
    // Last, the same rules the launch itself checks, for what the rows above don't cover.
    let t = if local {
        "laptop".to_string()
    } else {
        n.target.clone()
    };
    let check = as_launch(n, &org, &t, &[1024, 1025, 1026]).and_then(|l| l.validate());
    if let (true, Err(e)) = (stop.is_empty(), check) {
        stop = launch_sentence(&e.to_string());
        items.push(json!({ "dot": "b", "label": "Check", "value": "not ready", "sub": stop }));
    }
    let port = |typed: &str, i: usize| {
        typed
            .trim()
            .parse::<u16>()
            .ok()
            .or_else(|| ports.get(i).copied())
            .unwrap_or(0)
    };
    let prefix = if fresh {
        format!("wl-{org}")
    } else {
        prefix(&org).await
    };
    json!({
        "items": items, "ok": stop.is_empty(), "stop": stop,
        "ports": [port(&n.ui_port, 0), port(&n.api_port, 1), port(&n.rt_port, 2)],
        "becomes": if env_ok(name) { format!("becomes {name}-{prefix}-…") } else { String::new() },
        "url": if n.access == "team" { format!("https://{}", n.ui_host) } else { format!("http://localhost:{}", port(&n.ui_port, 0)) },
    })
}

async fn prefix(org: &str) -> String {
    let a = ["--org", org, "org", "show"];
    st(&json_or(&a, Json::Null).await["prefix"])
}

/// Adds `env` to the org's `envs:` in config.yaml (ikit has no command for it and says to
/// edit this file), leaving everything else in it as it is.
fn add_env(text: &str, env: &str) -> Result<String> {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let at = lines
        .iter()
        .position(|l| l.trim_end() == "envs:")
        .context("config.yaml has no envs list")?;
    let mut end = at + 1;
    while end < lines.len() && lines[end].trim_start().starts_with("- ") {
        end += 1;
    }
    if end == at + 1 {
        bail!("config.yaml's envs list isn't one per line");
    }
    let indent: String = lines[at + 1].chars().take_while(|c| *c == ' ').collect();
    lines.insert(end, format!("{indent}- {env}"));
    let out = lines.join("\n") + "\n";
    let v: Json = serde_yaml_ng::from_str(&out).context("config.yaml wouldn't parse")?;
    if !v["envs"]
        .as_array()
        .is_some_and(|a| a.iter().any(|e| e == env))
    {
        bail!("config.yaml didn't take the new name");
    }
    Ok(out)
}

pub fn steps(n: &New) -> Vec<&'static str> {
    let mut s = vec!["Get ready"];
    s.extend(
        as_launch(n, "x", "x", &[1, 2, 3])
            .map(|l| l.steps())
            .unwrap_or_default(),
    );
    s
}

fn as_launch(n: &New, org: &str, target: &str, ports: &[u16]) -> Result<Launch> {
    let or = |v: &str, d: &str| {
        if v.trim().is_empty() {
            d.to_string()
        } else {
            v.trim().to_string()
        }
    };
    let team = n.access == "team";
    let app_target = n.app_on(target);
    let two = app_target != target;
    let buckets = match n.buckets.as_str() {
        "aws" | "endpoint" => n.buckets.as_str(),
        _ => "keep",
    };
    let deploy = launch::deploy_dir();
    let mut v = json!({
        "orgMode": "existing", "org": org, "env": n.name.trim(),
        "platformTarget": target, "appTarget": app_target,
        "gateway": if two && !team { "private" } else { "bridge" },
        "platformIp": n.platform_ip.trim(), "appIp": n.app_ip.trim(),
        "gwPort": n.gw_port.trim(), "rtNetPort": n.rt_net_port.trim(),
        "reusePlatform": n.reuse_platform.trim(), "reuseApp": n.reuse_app.trim(),
        "expose": if team { "domains" } else { "loopback" },
        "uiPort": ports.first(), "apiPort": ports.get(1), "rtPort": ports.get(2),
        "uiHost": n.ui_host, "apiHost": n.api_host, "gwHost": n.gw_host, "acmeEmail": n.acme_email,
        "ghcrUser": n.ghcr_user, "ghcrToken": n.ghcr_token,
        "backends": buckets, "profileName": or(&n.aws_profile, "storage"), "awsProfile": n.aws_profile, "region": or(&n.region, "us-east-1"),
        "s3Endpoint": n.s3_endpoint, "sqsEndpoint": n.sqs_endpoint, "accessKey": n.access_key, "secretKey": n.secret_key,
        "smtpPass": if n.smtp_pass.is_empty() && !team { SMTP_LATER } else { n.smtp_pass.as_str() },
        "vapidMode": if n.vapid_public.trim().is_empty() && n.vapid_private.trim().is_empty() { "generate" } else { "provide" },
        "vapidPublic": n.vapid_public.trim(), "vapidPrivate": n.vapid_private.trim(),
        "apply": true,
        "registryFile": deploy.join("registry.yaml").to_string_lossy(),
    });
    if !n.tenant.trim().is_empty() {
        v["tenant"] = json!(n.tenant.trim());
    }
    if !n.tenant_name.trim().is_empty() {
        v["tenantName"] = json!(n.tenant_name.trim());
    }
    serde_json::from_value(v).map_err(|e| anyhow!("bad request: {e}"))
}

pub async fn run(ctx: Ctx, n: New, jobs: Jobs, undo: Vec<(String, String)>) -> Result<()> {
    for s in [&n.smtp_pass, &n.secret_key, &n.ghcr_token, &n.vapid_private] {
        ctx.secret(s);
    }
    ctx.step("Get ready");
    ctx.meta_push("environment", json!(n.name.trim()));
    // Trying a failed launch again (Retry, which asks nothing) replaces the workloads it made.
    // Their buckets and queues were made by that same launch, so they go too, or every try
    // would leave a set behind. No backup: undoing it with choices is what Undo is for.
    for (org, wl) in undo.iter().rev() {
        remove(&ctx, org, wl, true).await?;
    }
    let fresh = n.org.is_empty() || !n.new_org.trim().is_empty();
    let org = if fresh {
        n.new_org.trim().to_string()
    } else {
        n.org.clone()
    };
    let env = n.name.trim().to_string();
    let mut f = facts(&org).await;
    if !f.exists {
        ctx.ikit(&["org", "create", &org, "--envs", &env]).await?;
        ctx.ikit(&["org", "use", &org]).await?;
        f = facts(&org).await;
    }
    if !f.envs.contains(&env) {
        let remote = ctx
            .ikit_json(&["--org", &org, "org", "remote", "show"])
            .await
            .ok();
        if remote.is_some_and(|r| {
            r.as_object().is_some_and(|o| {
                o.get("storage").is_some_and(|s| !s.is_null())
                    || o.get("url").is_some_and(|s| !s.is_null())
            })
        }) {
            bail!(
                "org `{org}` is shared: add `{env}` to envs in {} and push it, then retry",
                f.config.display()
            );
        }
        let text = std::fs::read_to_string(&f.config)
            .with_context(|| format!("reading {}", f.config.display()))?;
        let new = add_env(&text, &env)?;
        let tmp = f.config.with_extension("yaml.tmp");
        std::fs::write(&tmp, new)?;
        std::fs::rename(&tmp, &f.config)?;
        ctx.info(format!("added {env} to {}", f.config.display()));
    }
    let local = n.target.is_empty() || n.target == "local";
    let target = if local {
        match f.local() {
            Some(t) => t,
            None => {
                let name = if f.targets.iter().any(|t| t["name"] == "laptop") {
                    "this-machine"
                } else {
                    "laptop"
                };
                ctx.ikit(&["--org", &org, "target", "attach", "vm", name, "--local"])
                    .await?;
                name.to_string()
            }
        }
    } else {
        n.target.clone()
    };
    // What the org has stays as it is; only what's missing is brought in.
    let deploy = launch::deploy_dir();
    let mut ports = vec![];
    if n.access != "team" {
        // The UI and launchpad are published on the app's host, realtime on the platform's.
        let app_t = n.app_on(&target);
        ports = free_ports(&org, &app_t, local && app_t == target).await;
        if app_t != target {
            let pf = free_ports(&org, &target, local).await;
            ports.truncate(2);
            if let Some(p) = pf.into_iter().find(|p| !ports.contains(p)) {
                ports.push(p);
            }
        }
        for (i, typed) in [&n.ui_port, &n.api_port, &n.rt_port].iter().enumerate() {
            if let Ok(p) = typed.trim().parse() {
                if ports.len() > i {
                    ports[i] = p
                } else {
                    ports.push(p)
                }
            }
        }
        if ports.len() < 3 {
            bail!("no free ports on {target}");
        }
    }
    let mut req = as_launch(&n, &org, &target, &ports)?;
    req.import_registry = !f.missing().is_empty();
    if req.backends == "aws" {
        let profiles = ctx
            .ikit_json(&["--org", &org, "profile", "list"])
            .await
            .unwrap_or(Json::Null);
        if let Some(p) = profiles
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["kind"] == "aws" && p["config"]["aws_profile"] == n.aws_profile.trim())
        {
            req.profile_name = st(&p["name"]);
        }
    }
    if f.scripts_missing() {
        req.scripts_dir = deploy.join("scripts").to_string_lossy().to_string();
    }
    if req.backends == "keep" && !f.bound(&env) {
        let (Some(s3), Some(sqs)) = (f.backend("s3"), f.backend("sqs")) else {
            bail!("choose where buckets go under Advanced")
        };
        ctx.ikit(&["--org", &org, "res", "backend", "bind", &env, &s3, &sqs])
            .await?;
    }
    req.validate()?;
    let _ = jobs;
    launch::run(ctx, req).await
}

/// What a remove asks besides "are you sure": whether the buckets and queues go too, and
/// whether the databases are backed up first.
#[derive(Debug, Clone, Default, Deserialize, Serialize, Hash)]
#[serde(default)]
pub struct RemoveOpts {
    /// Delete the buckets and queues ikit created. Otherwise they stay at their backend and
    /// ikit forgets them.
    pub resources: bool,
    /// Back up every database to this storage before anything is destroyed. Empty: no backup.
    pub storage: String,
}

impl RemoveOpts {
    /// Checks what came from a form; the error says what's wrong.
    pub fn check(&self) -> std::result::Result<(), &'static str> {
        if self.storage.is_empty() || name_ok(&self.storage) {
            Ok(())
        } else {
            Err("no such storage")
        }
    }
}

/// Whether ikit can back up a service of this registry service (as `SqlEngine::detect`).
pub fn is_database(registry_service: &str) -> bool {
    matches!(
        registry_service,
        "postgres" | "postgresql" | "timescaledb" | "postgis" | "mysql" | "mariadb"
    )
}

/// Backs up each database service of `wl` to `storage`. Asked for and not possible (ikit
/// backs up only an applied workload) is an error like a backup that fails: either stops the
/// job before anything is destroyed.
pub async fn backup(ctx: &Ctx, org: &str, wl: &str, storage: &str) -> Result<()> {
    let show = ctx.ikit_json(&["--org", org, "wl", "show", wl]).await?;
    let status = st(&show["status"]);
    if status != "applied" {
        bail!(
            "{wl} is {status}, and ikit backs up only a deployed (applied) workload, so nothing was destroyed: deploy it first, or remove it without a backup"
        );
    }
    let dbs: Vec<String> = show["services"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| is_database(s["registry_service"].as_str().unwrap_or("")))
        .map(|s| st(&s["name"]))
        .collect();
    if dbs.is_empty() {
        ctx.info(format!("{wl} has no databases to back up"));
    }
    for svc in &dbs {
        ctx.ikit(&[
            "--org",
            org,
            "--wl",
            wl,
            "backup",
            "run",
            svc,
            "--storage",
            storage,
        ])
        .await
        .with_context(|| format!("backing up {svc} failed, so nothing was destroyed"))?;
    }
    Ok(())
}

/// Removes a workload's definition after it's destroyed, deleting or keeping its buckets and
/// queues.
pub async fn forget(ctx: &Ctx, org: &str, wl: &str, delete_resources: bool) -> Result<()> {
    let policy = if delete_resources {
        "--delete-resources"
    } else {
        "--keep-resources"
    };
    let r = ctx
        .ikit(&["--org", org, "wl", "rm", wl, policy, "-y"])
        .await;
    if delete_resources {
        // A bucket with objects in it can't be deleted, and the containers and volumes are
        // gone by now: say how to finish.
        r.context(format!(
            "{wl} is destroyed but not removed: empty its buckets and remove it again, or remove it again keeping its buckets and queues"
        ))?;
    } else {
        r?;
    }
    Ok(())
}

/// Destroys a workload with its volumes and removes it with or without its buckets and
/// queues. Back up first ([`backup`]): every workload of a set before any is destroyed.
pub async fn remove(ctx: &Ctx, org: &str, wl: &str, delete_resources: bool) -> Result<()> {
    // Never deployed is fine (destroy then does nothing). A destroy that fails is not: removing
    // the workload would leave its containers running with nothing to find them.
    ctx.ikit(&["--org", org, "--wl", wl, "destroy", "--volumes", "-y"])
        .await?;
    forget(ctx, org, wl, delete_resources).await
}

/// The workloads a job created and nothing has removed yet.
pub fn created(job: &Job) -> Vec<(String, String)> {
    job.meta
        .get("created")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some((
                c["org"].as_str()?.to_string(),
                c["wl"].as_str()?.to_string(),
            ))
        })
        .filter(|(o, w)| name_ok(o) && name_ok(w))
        .collect()
}

/// Whether a failed launch got as far as deploying, so only that needs doing again.
pub fn configured(job: &Job) -> bool {
    job.steps
        .iter()
        .any(|s| s.label == "Deploy platform" && s.status != Status::Pending)
}

/// The deploy part of a launch again: both workloads are set up already.
pub async fn redeploy(
    ctx: Ctx,
    pair: Vec<(String, String)>,
    facts: Vec<(String, String)>,
) -> Result<()> {
    let [(org, pf), (_, app)] = pair.as_slice() else {
        bail!("the first try didn't create both workloads")
    };
    for (o, w) in &pair {
        ctx.meta_push("created", json!({ "org": o, "wl": w }));
        ctx.meta_push("workloads", json!({ "org": o, "wl": w }));
    }
    for (k, v) in facts {
        ctx.fact(&k, v);
    }
    for (step, wl) in [("Deploy platform", pf), ("Deploy app", app)] {
        ctx.step(step);
        ctx.ikit(&["--org", org, "--wl", wl, "apply", "-y"]).await?;
    }
    ctx.step("Verify");
    for wl in [pf, app] {
        ctx.ikit(&["--org", org, "--wl", wl, "status", "--drift"])
            .await?;
    }
    Ok(())
}

/// The friendly steps of a launch: each covers some of the job's own.
const STEPS: &[(&str, &[&str])] = &[
    ("Check everything", &["Get ready", "Pre-flight checks"]),
    (
        "Org and services",
        &[
            "Org",
            "Registry and scripts",
            "Resource backends",
            "Web push keys",
        ],
    ),
    ("Set up the platform", &["Workloads", "Platform services"]),
    ("Make the gateway key", &["Gateway key"]),
    (
        "Set up the app",
        &[
            "App services",
            "Loopback ports",
            "Reverse proxy and domains",
            "URLs",
        ],
    ),
    ("Start the platform", &["Deploy platform", "ikit up"]),
    ("Start the app", &["Deploy app"]),
    ("Check it works", &["Verify"]),
];

pub fn friendly(job: &Job) -> Vec<Json> {
    STEPS
        .iter()
        .filter_map(|(label, parts)| {
            let mine: Vec<Status> = job.steps.iter().filter(|s| parts.contains(&s.label.as_str())).map(|s| s.status).collect();
            if mine.is_empty() {
                return None;
            }
            let done = |s: &Status| matches!(s, Status::Succeeded | Status::Skipped);
            let status = if mine.contains(&Status::Failed) {
                "failed"
            } else if mine.iter().all(done) {
                "done"
            } else if mine.contains(&Status::Running) || mine.iter().any(done) {
                "running"
            } else {
                "pending"
            };
            Some(json!({ "label": label, "status": status, "dot": match status { "failed" => "b", "done" => "", "running" => "a", _ => "n" } }))
        })
        .collect()
}

/// A launch's error in one sentence, where it's a known one.
pub fn sentence(error: &str) -> String {
    let e = error.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| e.contains(x));
    // ikit names the port and who holds it.
    let held = error
        .split_once("host port ")
        .map(|(_, r)| r)
        .filter(|r| r.contains("already in use"));
    if let Some(r) = held {
        let port = r.split_whitespace().next().unwrap_or("");
        let by = r
            .split_once(" by `")
            .and_then(|(_, x)| x.split('`').next())
            .unwrap_or("something else");
        format!("Port {port} is taken by {by}. Free it, then retry.")
    } else if has(&["stopped by you"]) {
        "You stopped it.".into()
    } else if has(&[
        "doesn't answer",
        "connection timed out",
        "connection refused",
        "no route to host",
    ]) {
        "The machine it should run on isn't answering.".into()
    } else if has(&["no space left"]) {
        "The disk is full.".into()
    } else if has(&["denied", "unauthorized", "authentication required"]) {
        "The image registry refused: the GitHub token is missing or has no access.".into()
    } else if has(&["port is already allocated", "address already in use"]) {
        "One of the ports is taken by something else.".into()
    } else if has(&["unhealthy", "exited", "timed out waiting", "--wait"]) {
        "A container didn't come up. The log below says which.".into()
    } else if has(&["interrupted"]) {
        "The console was closed while it ran.".into()
    } else {
        error
            .lines()
            .next()
            .unwrap_or("It failed.")
            .chars()
            .take(200)
            .collect()
    }
}

/// A launch job for its building screen: friendly steps, the map, containers as they come up.
pub async fn view(job: &Job, can_retry: bool) -> Json {
    let mut v = job.view();
    let steps = friendly(job);
    let status = |label: &str| {
        steps
            .iter()
            .find(|s| s["label"] == label)
            .map(|s| st(&s["status"]))
            .unwrap_or_default()
    };
    let done = steps.iter().filter(|s| s["status"] == "done").count();
    let pair: Vec<(String, String)> = job
        .meta
        .get("workloads")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(|w| (st(&w["org"]), st(&w["wl"])))
        .collect();
    let local = crate::watch::local_containers().await.unwrap_or_default();
    let mut now: Vec<Json> = Vec::new();
    let mut counts = Vec::new();
    for (org, wl) in &pair {
        let a = ["--org", org.as_str(), "--wl", wl.as_str(), "svc", "list"];
        let names: Vec<String> = json_or(&a, json!([]))
            .await
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| st(&s["name"]))
            .collect();
        let have = local.get(wl).cloned().unwrap_or_default();
        let up = have.iter().filter(|c| c.ok()).count();
        counts.push((up, names.len().max(have.len())));
        let mut rows: Vec<Json> = have.iter().map(|c| c.view()).collect();
        rows.extend(
            names
                .iter()
                .filter(|n| !have.iter().any(|c| c.service == **n))
                .map(|n| json!({ "name": n, "dot": "n", "text": "waiting" })),
        );
        // The workload being started is the interesting one.
        if !rows.is_empty() && (now.is_empty() || up > 0) {
            now = rows;
        }
    }
    now.sort_by_key(|r| {
        if r["dot"] == "b" {
            0
        } else if r["dot"] == "a" {
            1
        } else if r["dot"] == "n" {
            2
        } else {
            3
        }
    });
    let more = now.len().saturating_sub(7);
    now.truncate(7);
    let short = |i: usize| {
        pair.get(i)
            // `<env>-<number>` of a generated name; the env isn't known here, so it is the
            // first part of `<env>-<prefix>-<nnnnn>` or the second to last of the older
            // `<prefix>-<env>-<nnn>`.
            .and_then(|(_, w)| {
                let (rest, n) = w.rsplit_once('-')?;
                if !n.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                let env = match n.len() {
                    5.. => rest.split_once('-')?.0,
                    3 | 4 => rest.rsplit_once('-')?.1,
                    _ => return None,
                };
                Some(format!("{env}-{n}"))
            })
    };
    let words = |s: &str, i: usize| match (s, counts.get(i)) {
        ("done", Some((u, a))) if *u > 0 => format!("{u} / {a} up"),
        ("done", _) => "ready".into(),
        ("running", Some((u, a))) => format!("starting {u} / {a}…"),
        ("running", None) => "starting…".into(),
        ("failed", _) => "failed".into(),
        _ => "waiting".into(),
    };
    let k = |s: &str| {
        match s {
            "done" => "ok",
            "running" => "run",
            "failed" => "bad",
            _ => "off",
        }
        .to_string()
    };
    let (pf, app, key, setup, net) = (
        status("Start the platform"),
        status("Start the app"),
        status("Make the gateway key"),
        status("Org and services"),
        status("Set up the app"),
    );
    // `ikit up` does it all in one step.
    let (app, key, net) = if app.is_empty() {
        (pf.clone(), pf.clone(), pf.clone())
    } else {
        (app, key, net)
    };
    let elapsed = {
        let at = |t: &str| {
            chrono::DateTime::parse_from_rfc3339(t)
                .map(|t| t.with_timezone(&chrono::Utc))
                .ok()
        };
        let end = job
            .finished
            .as_deref()
            .and_then(at)
            .unwrap_or_else(chrono::Utc::now);
        at(&job.started)
            .map(|s| (end - s).num_seconds().max(0))
            .unwrap_or(0)
    };
    let time = if elapsed < 60 {
        format!("{elapsed} s")
    } else {
        format!("{} min {:02} s", elapsed / 60, elapsed % 60)
    };
    let ui = job.facts.get("UI").cloned().unwrap_or_default();
    let ok = job.status == Status::Succeeded;
    let name = job
        .meta
        .get("environment")
        .and_then(|e| e[0].as_str())
        .map(String::from)
        .unwrap_or_else(|| {
            job.title
                .trim_start_matches("Launch ")
                .split(' ')
                .next()
                .unwrap_or("")
                .to_string()
        });
    v["name"] = json!(name);
    v["head"] = json!(match job.status {
        Status::Succeeded => format!("{name} is ready"),
        Status::Failed => format!("{name} didn't finish"),
        _ => format!("Building {name}"),
    });
    v["friendly"] = json!(steps);
    v["pill"] = json!(format!("{done} of {} · {time}", steps.len()));
    v["bar"] = json!(format!(
        "{}%",
        if ok {
            100
        } else {
            done * 100 / steps.len().max(1)
        }
    ));
    v["now"] = json!(now);
    v["nowMore"] = json!(if more > 0 {
        format!("+{more} more")
    } else {
        String::new()
    });
    v["sentence"] = json!(job.error.as_deref().map(sentence).unwrap_or_default());
    v["net"] = json!({
        "ports": { "k": k(&net), "text": words(&net, 9) }, "key": { "k": k(&key), "text": match key.as_str() { "done" => "key made", "failed" => "failed", "running" => "making the key", _ => "waiting" } },
        "pf": { "k": k(&pf), "title": short(0).map(|s| format!("{s} · platform")).unwrap_or_else(|| "platform".into()), "text": words(&pf, 0) },
        "app": { "k": k(&app), "title": short(1).map(|s| format!("{s} · app")).unwrap_or_else(|| "app".into()), "text": words(&app, 1) },
        "res": { "k": k(&setup), "text": match setup.as_str() { "done" => "ready", "failed" => "failed", "running" => "connecting", _ => "waiting" } },
    });
    v["result"] = json!({
        "url": if ui.is_empty() { "…".into() } else { ui }, "ready": ok, "admin": ADMIN,
        "org": pair.get(1).map(|p| p.0.clone()).unwrap_or_default(), "wl": pair.get(1).map(|p| p.1.clone()).unwrap_or_default(),
        "tunnels": job.facts.get("Tunnels").cloned().unwrap_or_default(),
        "manage": pair.get(1).map(|(o, w)| format!("/workloads/{w}?org={o}")).unwrap_or_else(|| "/".into()),
    });
    let undoable = !created(job).is_empty() && job.meta.get("cleanedBy").is_none();
    v["canUndo"] = json!(job.status == Status::Failed && undoable);
    v["canRetry"] = json!(
        job.status == Status::Failed
            && job.meta.get("cleanedBy").is_none()
            && (can_retry || (configured(job) && created(job).len() == 2))
    );
    v["retryLabel"] = json!(if configured(job) {
        "Retry from here"
    } else {
        "Try again"
    });
    v
}

// ───────────────────────────── connect an app to a platform

/// The connect page: the app, and the platforms it can use (same org and target).
pub fn connect_page(watch: &Watch, org: &str, wl: &str) -> Result<Json> {
    let all = watch.workloads();
    let app = all
        .iter()
        .find(|w| w.org == org && w.name == wl)
        .ok_or_else(|| anyhow!("no environment `{wl}` in {org}"))?;
    let list: Vec<Json> = all
        .iter()
        .filter(|p| p.org == org && p.target == app.target && p.is_platform())
        .map(|p| {
            let users = all.iter().filter(|a| a.is_app() && crate::watch::platform_of(a, &all).is_some_and(|x| x.name == p.name)).map(|a| a.short()).collect::<Vec<_>>();
            let how = if p.gw_at.iter().any(|g| crate::watch::open_to_same_host(g)) { "gateway open on the Docker bridge" } else { "its gateway will be opened on the Docker bridge, and it's deployed again" };
            json!({ "value": p.name, "title": p.short(), "sub": if users.is_empty() { how.to_string() } else { format!("{how}; shared with {}", users.join(", ")) } })
        })
        .collect();
    Ok(
        json!({ "org": org, "wl": wl, "short": app.short(), "platforms": list, "first": list.first().map(|p| p["value"].clone()).unwrap_or(json!("")), "why": app.last_error.split(" / ").next().unwrap_or("") }),
    )
}

/// Points an app at a platform's gateway, as launching the pair does: the gateway and
/// sockudo on the Docker bridge, the app's key derived from the platform's seed, the seed
/// hook's sockudo address; then deploys.
pub async fn connect(ctx: Ctx, org: String, app: String, pf: String) -> Result<()> {
    ctx.about(&org, &app);
    let (o, a, p) = (org.as_str(), app.as_str(), pf.as_str());
    ctx.step("Open the platform's gateway");
    let wls = ctx.ikit_json(&["--org", o, "wl", "list"]).await?;
    let target = wls
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["name"] == p)
        .map(|w| st(&w["target"]))
        .with_context(|| format!("no workload `{p}` in {o}"))?;
    let at = launch::same_host(&launch::target_json(&ctx, Some(o), &target).await?, "");
    if at.host == launch::DESKTOP_HOST {
        ctx.info(format!(
            "{target} runs Docker Desktop: the gateway is published on 127.0.0.1 and the app reaches it at {}",
            launch::DESKTOP_HOST
        ));
    }
    let (gw, gw_changed) =
        launch::ensure_published(&ctx, o, p, "platform-gw", &at.bind, 8080).await?;
    let (so, so_changed) = launch::ensure_published(&ctx, o, p, "sockudo", &at.bind, 6002).await?;
    let changed = gw_changed || so_changed;
    if changed {
        ctx.ikit(&[
            "--org",
            o,
            "--wl",
            p,
            "svc",
            "set",
            "platform-gw",
            &format!("APP_ALLOWED_IPS={}", launch::DOCKER_NETS),
        ])
        .await?;
    } else {
        ctx.info("already open to apps on this machine");
    }
    let host = at.host;
    ctx.step("Make the app's key");
    let key = launch::gateway_key(&ctx, o, p).await?;
    ctx.step("Point the app at it");
    ctx.ikit(&[
        "--org",
        o,
        "--wl",
        a,
        "svc",
        "set",
        "launchpad",
        &format!("PLATFORM_GW_URL=http://{host}:{gw}"),
    ])
    .await?;
    ctx.ikit_env(
        &[
            "--org",
            o,
            "--wl",
            a,
            "svc",
            "set",
            "launchpad",
            "--secret",
            "PLATFORM_GW_API_KEY",
        ],
        &[("IKIT_SECRET_LAUNCHPAD_PLATFORM_GW_API_KEY".into(), key)],
    )
    .await?;
    let hooks = ctx
        .ikit_json(&["--org", o, "--wl", a, "hook", "list"])
        .await?;
    if let Some(h) = hooks
        .as_array()
        .into_iter()
        .flatten()
        .find(|h| h["script"] == "seed-app")
    {
        let mut params = h["params"].as_object().cloned().unwrap_or_default();
        params.insert("SOCKUDO_URL".into(), json!(format!("http://{host}:{so}")));
        params.remove("PLATFORM_GW_URL");
        let (name, phase) = (st(&h["name"]), st(&h["phase"]));
        let mut args: Vec<String> = [
            "--org", o, "--wl", a, "hook", "add", &name, "--script", "seed-app", "--phase", &phase,
        ]
        .map(String::from)
        .to_vec();
        for (k, v) in params {
            args.extend([
                "--param".into(),
                format!(
                    "{k}={}",
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string())
                ),
            ]);
        }
        ctx.ikit(&["--org", o, "--wl", a, "hook", "rm", &name, "-y"])
            .await?;
        ctx.ikit(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .await?;
    }
    if changed {
        ctx.step("Deploy the platform");
        ctx.ikit(&["--org", o, "--wl", p, "apply", "-y"]).await?;
    } else {
        ctx.skip("Deploy the platform", "nothing changed in it");
    }
    ctx.step("Deploy the app");
    ctx.ikit(&["--org", o, "--wl", a, "apply", "-y"]).await?;
    ctx.link("Open it", format!("/workloads/{app}?org={org}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_opts_keep_resources_and_skip_backup_unless_asked() {
        let o: RemoveOpts = serde_json::from_value(json!({})).unwrap();
        assert!(!o.resources);
        assert!(o.storage.is_empty());
        assert!(o.check().is_ok());
        let o: RemoveOpts =
            serde_json::from_value(json!({ "resources": true, "storage": "s3-backups" })).unwrap();
        assert!(o.resources && o.check().is_ok());
        for bad in ["--home=/tmp", "a b", "x;rm"] {
            let o = RemoveOpts {
                resources: false,
                storage: bad.into(),
            };
            assert!(o.check().is_err(), "{bad}");
        }
    }

    #[test]
    fn databases_are_what_ikit_backs_up() {
        assert!(is_database("postgres"));
        assert!(is_database("mariadb"));
        assert!(!is_database("redis"));
        assert!(!is_database("platform-gw"));
    }

    #[test]
    fn backup_says_why_not() {
        use crate::pages::backup_why;
        assert_eq!(backup_why(1, true, false), "");
        assert!(backup_why(0, true, false).contains("no databases"));
        assert!(backup_why(1, false, false).contains("isn't deployed"));
        assert!(backup_why(1, true, true).contains("storage"));
    }

    #[test]
    fn env_names_as_ikit_takes_them() {
        assert!(env_ok("demo") && env_ok("qa2"));
        for bad in ["", "Demo", "my-env", "2qa", "a b", "waytoolongname17x"] {
            assert!(!env_ok(bad), "{bad}");
        }
    }

    #[test]
    fn add_env_keeps_the_rest() {
        let t = "display_name: R\nenvs:\n- dev\n- qa\nrequire_digest_envs:\n- prod\n";
        assert_eq!(
            add_env(t, "demo").unwrap(),
            "display_name: R\nenvs:\n- dev\n- qa\n- demo\nrequire_digest_envs:\n- prod\n"
        );
        assert_eq!(
            add_env("envs:\n  - dev\n", "demo").unwrap(),
            "envs:\n  - dev\n  - demo\n"
        );
        assert!(add_env("envs: [dev]\n", "demo").is_err());
        assert!(add_env("prefix: x\n", "demo").is_err());
    }

    #[test]
    fn recipes_are_read() {
        assert!(
            recipe_has("services:\n- name: a\n- name: b\n", "b")
                && recipe_has("- name: a\n", "a")
                && recipe_has("name: x\n---\nname: y\n", "y")
        );
        assert!(!recipe_has(
            "services:\n- name: a\n  env:\n  - name: z\n",
            "z"
        ));
    }

    #[test]
    fn aws_profiles_from_config_and_credentials() {
        let text = "[default]\nregion=x\n[profile ikit-regere]\n[sso-session corp]\n[rg2k]\n[ikit-regere]\n";
        assert_eq!(parse_aws_profiles(text), ["default", "ikit-regere", "rg2k"]);
        let org =
            json!([{ "kind": "aws", "name": "storage", "config": { "aws_profile": "rg2k" } }]);
        let local: Vec<String> = parse_aws_profiles(text);
        assert_eq!(aws_pick(&org, &local), "rg2k");
        assert_eq!(aws_pick(&json!([]), &local), "default");
        let regions = parse_aws_regions(
            "[default]\nregion = eu-west-1\n[profile a]\noutput=json\nregion=ap-south-1\n[b]\n[profile odd]\nregion = xx-new-9\n",
        );
        assert_eq!(regions["default"], "eu-west-1");
        assert_eq!(regions["a"], "ap-south-1");
        assert!(!regions.contains_key("b"));
        let opts = region_options(&regions);
        assert!(
            opts.iter()
                .any(|o| o["value"] == "ap-south-1" && o["label"] == "Asia Pacific (Mumbai)")
        );
        assert_eq!(opts.last().unwrap()["value"], "xx-new-9");
    }

    #[test]
    fn ssh_hosts_skip_patterns() {
        assert_eq!(
            parse_ssh_hosts("Host a b\n  HostName x\nHost *\nHost c.example\n"),
            ["a", "b", "c.example"]
        );
    }

    #[test]
    fn errors_read_as_sentences() {
        assert_eq!(
            sentence("target `x` doesn't answer: …"),
            "The machine it should run on isn't answering."
        );
        assert_eq!(
            sentence("denied: requested access"),
            "The image registry refused: the GitHub token is missing or has no access."
        );
        assert_eq!(
            sentence(
                "apply is blocked: `x` publishes 127.0.0.1:10440:3000, but host port 10440 on `laptop` is already in use by `python3` on the host"
            ),
            "Port 10440 is taken by python3. Free it, then retry."
        );
        assert_eq!(sentence("something odd\nmore"), "something odd");
    }

    #[test]
    fn three_answers_make_a_valid_launch() {
        let n = New {
            name: "demo".into(),
            org: "o".into(),
            target: "local".into(),
            access: "me".into(),
            ..Default::default()
        };
        let l = as_launch(&n, "o", "laptop", &[10010, 10011, 10012]).unwrap();
        l.validate().unwrap();
        assert!(steps(&n).contains(&"Deploy app"));
    }

    #[test]
    fn two_servers_reach_the_gateway_privately() {
        let mut n = New {
            name: "demo".into(),
            org: "o".into(),
            target: "pf".into(),
            app_target: "app".into(),
            access: "me".into(),
            ..Default::default()
        };
        let l = as_launch(&n, "o", "pf", &[10010, 10011, 10012]).unwrap();
        assert_eq!(
            (
                l.platform_target.as_str(),
                l.app_target.as_str(),
                l.gateway.as_str()
            ),
            ("pf", "app", "private")
        );
        // Without the private IPs the launch says so (and so does the ready check).
        assert!(l.validate().unwrap_err().to_string().contains("private IP"));
        n.platform_ip = "172.31.0.226".into();
        n.app_ip = "172.31.9.210".into();
        as_launch(&n, "o", "pf", &[10010, 10011, 10012])
            .unwrap()
            .validate()
            .unwrap();
        // With domains the gateway is reached by its name: no private network needed.
        let team = New {
            access: "team".into(),
            platform_ip: String::new(),
            app_ip: String::new(),
            ui_host: "ui.example.com".into(),
            api_host: "api.example.com".into(),
            gw_host: "gw.example.com".into(),
            acme_email: "ops@example.com".into(),
            smtp_pass: "x".into(),
            ..n
        };
        let l = as_launch(&team, "o", "pf", &[]).unwrap();
        assert_eq!(l.gateway, "bridge");
        l.validate().unwrap();
    }

    #[test]
    fn push_keys_and_rerun_pass_through() {
        let n = New {
            name: "demo".into(),
            org: "o".into(),
            access: "me".into(),
            vapid_public: "pub".into(),
            vapid_private: "priv".into(),
            reuse_platform: "wl-o-demo-001".into(),
            reuse_app: "wl-o-demo-002".into(),
            ..Default::default()
        };
        let l = as_launch(&n, "o", "laptop", &[10010, 10011, 10012]).unwrap();
        assert_eq!(l.vapid_mode, "provide");
        assert_eq!(
            (l.reuse_platform.as_str(), l.reuse_app.as_str()),
            ("wl-o-demo-001", "wl-o-demo-002")
        );
        l.validate().unwrap();
        let only_one = New {
            vapid_private: String::new(),
            ..n
        };
        assert!(
            as_launch(&only_one, "o", "laptop", &[10010, 10011, 10012])
                .unwrap()
                .validate()
                .is_err()
        );
    }
}
