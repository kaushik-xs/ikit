//! What an org needs before its workloads can deploy, shared by every flow that gets it
//! there (New environment, Create a workload, New org): logins for private image
//! registries, and where buckets and queues go (resource backends bound to an env).
//!
//! [`access_needs`] says what's missing for some services in an env; [`registry_login`]
//! and [`backends`] set it up inside a job.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::jobs::Ctx;
use crate::pages::{arr, st};

/// Hosts whose images pull without a login (Docker Hub's).
pub const PUBLIC_HOSTS: [&str; 3] = ["docker.io", "index.docker.io", "registry-1.docker.io"];

/// The registry host of an image: `ghcr.io/acme/api:1` → `ghcr.io`, `postgres:16` and
/// `docker.io/x/y` → `docker.io`.
pub fn image_host(image: &str) -> String {
    match image.split_once('/') {
        Some((first, _)) if first.contains('.') || first.contains(':') || first == "localhost" => {
            first.to_string()
        }
        _ => "docker.io".to_string(),
    }
}

/// Stores a login for `host` in the org (`ikit registry login`); ikit logs the target in
/// before pulling. The token goes in the environment, never in the arguments or the log.
pub async fn registry_login(
    ctx: &Ctx,
    org: &str,
    host: &str,
    user: &str,
    token: &str,
) -> Result<()> {
    ctx.secret(token);
    let user = if user.trim().is_empty() {
        "token"
    } else {
        user.trim()
    };
    ctx.ikit_env(
        &["--org", org, "registry", "login", host, "--username", user],
        &[("IKIT_REGISTRY_PASSWORD".to_string(), token.to_string())],
    )
    .await?;
    Ok(())
}

/// Where an env's buckets and queues go, as asked by the forms.
#[derive(Debug, Clone, Default, Deserialize, Hash)]
#[serde(default, rename_all = "camelCase")]
pub struct Backends {
    /// `existing` (the backends named below), `aws` (from a ~/.aws profile) or
    /// `endpoint` (an S3/SQS-compatible server).
    pub mode: String,
    /// `existing`: the backend for each API.
    pub s3: String,
    pub sqs: String,
    /// `aws` and `endpoint`: the ikit profile to use or make (default `storage`).
    pub profile_name: String,
    /// `aws`: the ~/.aws profile.
    pub aws_profile: String,
    pub region: String,
    /// `endpoint`: the server's addresses and keys.
    pub s3_endpoint: String,
    pub sqs_endpoint: String,
    pub access_key: String,
    pub secret_key: String,
}

impl Backends {
    /// What's wrong with it for an env that needs `apis`, before anything runs.
    pub fn problem(&self, apis: &[String]) -> Option<String> {
        match self.mode.as_str() {
            "existing" => apis
                .iter()
                .find(|a| self.named(a).is_empty())
                .map(|a| format!("pick the backend for {a}")),
            // No ~/.aws profile: AWS's default credentials (environment, instance role).
            // `local`: ikit runs them on this machine.
            "aws" | "local" => None,
            "endpoint" => {
                let mut missing = vec![];
                if apis.iter().any(|a| a == "s3") && self.s3_endpoint.trim().is_empty() {
                    missing.push("the S3 address");
                }
                if apis.iter().any(|a| a == "sqs") && self.sqs_endpoint.trim().is_empty() {
                    missing.push("the SQS address");
                }
                if self.access_key.trim().is_empty() || self.secret_key.is_empty() {
                    missing.push("the access key and secret");
                }
                (!missing.is_empty()).then(|| format!("enter {}", missing.join(", ")))
            }
            _ => Some("choose where buckets and queues go".into()),
        }
    }

    fn named(&self, api: &str) -> &str {
        match api {
            "s3" => self.s3.trim(),
            "sqs" => self.sqs.trim(),
            _ => "",
        }
    }
}

/// Binds `env` to backends for `apis`: the ones picked, or new ones made on AWS or an
/// S3/SQS-compatible server (a profile, then one backend per API, reusing any that exist).
pub async fn backends(
    ctx: &Ctx,
    org: &str,
    env: &str,
    apis: &[String],
    b: &Backends,
) -> Result<()> {
    if let Some(p) = b.problem(apis) {
        bail!("{p}");
    }
    let names: Vec<String> = match b.mode.as_str() {
        "existing" => apis.iter().map(|a| b.named(a).to_string()).collect(),
        "local" => local_backends(ctx, org, apis).await?,
        kind => {
            if !b.secret_key.is_empty() {
                ctx.secret(&b.secret_key);
            }
            let name = match b.profile_name.trim() {
                "" => "storage",
                n => n,
            };
            let region = match b.region.trim() {
                "" => "us-east-1",
                r => r,
            };
            let profiles = ctx.ikit_json(&["--org", org, "profile", "list"]).await?;
            let have = arr(&profiles)
                .iter()
                .any(|p| p["kind"] == "aws" && p["name"] == name);
            let region_set = format!("region={region}");
            if have {
                ctx.info(format!("aws profile `{name}` exists; using it"));
            } else if kind == "aws" {
                let p = format!("aws_profile={}", b.aws_profile.trim());
                let mut a = vec![
                    "--org",
                    org,
                    "profile",
                    "add",
                    "aws",
                    name,
                    "--set",
                    &region_set,
                ];
                if !b.aws_profile.trim().is_empty() {
                    a.extend(["--set", p.as_str()]);
                }
                ctx.ikit(&a).await?;
            } else {
                let k = format!("access_key_id={}", b.access_key.trim());
                ctx.ikit_env(
                    &[
                        "--org",
                        org,
                        "profile",
                        "add",
                        "aws",
                        name,
                        "--set",
                        &region_set,
                        "--set",
                        &k,
                    ],
                    &[(
                        "IKIT_SECRET_SECRET_ACCESS_KEY".to_string(),
                        b.secret_key.clone(),
                    )],
                )
                .await?;
            }
            let existing = ctx
                .ikit_json(&["--org", org, "res", "backend", "list"])
                .await?;
            let mut names = vec![];
            for api in apis {
                let backend = format!("{name}-{api}");
                let endpoint = match api.as_str() {
                    "s3" => b.s3_endpoint.trim(),
                    _ => b.sqs_endpoint.trim(),
                };
                if arr(&existing["backends"])
                    .iter()
                    .any(|x| x["name"] == backend.as_str())
                {
                    ctx.info(format!("backend `{backend}` exists"));
                } else {
                    let mut a = vec![
                        "--org",
                        org,
                        "res",
                        "backend",
                        "add",
                        &backend,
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
                names.push(backend);
            }
            names
        }
    };
    let mut a = vec!["--org", org, "res", "backend", "bind", env];
    a.extend(names.iter().map(String::as_str));
    ctx.ikit(&a).await?;
    Ok(())
}

/// The containers, ports and ikit names of the local S3 (RustFS) and SQS (ElasticMQ).
const LOCAL_S3: (&str, &str, u16) = ("ikit-local-s3", "rustfs/rustfs:1.0.0-beta.8", 19100);
const LOCAL_SQS: (&str, &str, u16) = (
    "ikit-local-sqs",
    "softwaremill/elasticmq-native:1.6.11",
    19424,
);
const LOCAL_PROFILE: &str = "local-storage";
const LOCAL_KEY: &str = "ikit-local";

async fn docker(args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new("docker")
        .args(args)
        .output()
        .await?;
    if !out.status.success() {
        bail!(
            "docker {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Buckets and queues on this machine: ikit runs a local S3 (RustFS) and SQS (ElasticMQ)
/// on the Docker bridge address, which ikit and every container reach, once per machine
/// and shared by every env that uses them. Its backends are `local-s3` and `local-sqs`.
/// shortcut: one machine's own S3/SQS for laptops and demos; a server should use AWS or its own.
async fn local_backends(ctx: &Ctx, org: &str, apis: &[String]) -> Result<Vec<String>> {
    let bridge = docker(&[
        "network",
        "inspect",
        "bridge",
        "-f",
        "{{(index .IPAM.Config 0).Gateway}}",
    ])
    .await?;
    let running = |name: &'static str| async move {
        docker(&["inspect", "-f", "{{.State.Running}}", name])
            .await
            .is_ok_and(|r| r == "true")
    };
    let profiles = ctx.ikit_json(&["--org", org, "profile", "list"]).await?;
    let have_profile = arr(&profiles).iter().any(|p| p["name"] == LOCAL_PROFILE);
    // The S3 secret lives in the profile; a server without one gets a new key.
    if apis.iter().any(|a| a == "s3") && !(have_profile && running(LOCAL_S3.0).await) {
        let secret = format!("{:032x}", rand_u128());
        ctx.secret(&secret);
        let _ = docker(&["rm", "-f", LOCAL_S3.0]).await;
        let port = format!("{bridge}:{}:9000", LOCAL_S3.2);
        let (k, s) = (
            format!("RUSTFS_ACCESS_KEY={LOCAL_KEY}"),
            format!("RUSTFS_SECRET_KEY={secret}"),
        );
        ctx.info(format!(
            "starting a local S3 ({}) on {bridge}:{}",
            LOCAL_S3.1, LOCAL_S3.2
        ));
        docker(&[
            "run",
            "-d",
            "--name",
            LOCAL_S3.0,
            "--restart",
            "unless-stopped",
            "-p",
            &port,
            "-e",
            &k,
            "-e",
            &s,
            LOCAL_S3.1,
        ])
        .await?;
        if have_profile {
            ctx.ikit(&["--org", org, "profile", "rm", LOCAL_PROFILE, "-y"])
                .await?;
        }
        let key = format!("access_key_id={LOCAL_KEY}");
        ctx.ikit_env(
            &[
                "--org",
                org,
                "profile",
                "add",
                "aws",
                LOCAL_PROFILE,
                "--set",
                "region=us-east-1",
                "--set",
                &key,
            ],
            &[("IKIT_SECRET_SECRET_ACCESS_KEY".to_string(), secret)],
        )
        .await?;
    } else if !have_profile {
        let key = format!("access_key_id={LOCAL_KEY}");
        ctx.ikit_env(
            &[
                "--org",
                org,
                "profile",
                "add",
                "aws",
                LOCAL_PROFILE,
                "--set",
                "region=us-east-1",
                "--set",
                &key,
            ],
            &[(
                "IKIT_SECRET_SECRET_ACCESS_KEY".to_string(),
                "unused".to_string(),
            )],
        )
        .await?;
    }
    if apis.iter().any(|a| a == "sqs") && !running(LOCAL_SQS.0).await {
        let _ = docker(&["rm", "-f", LOCAL_SQS.0]).await;
        let port = format!("{bridge}:{}:9324", LOCAL_SQS.2);
        ctx.info(format!(
            "starting a local SQS ({}) on {bridge}:{}",
            LOCAL_SQS.1, LOCAL_SQS.2
        ));
        docker(&[
            "run",
            "-d",
            "--name",
            LOCAL_SQS.0,
            "--restart",
            "unless-stopped",
            "-p",
            &port,
            LOCAL_SQS.1,
        ])
        .await?;
    }
    let existing = ctx
        .ikit_json(&["--org", org, "res", "backend", "list"])
        .await?;
    let mut names = Vec::new();
    for api in apis {
        let (backend, port) = match api.as_str() {
            "s3" => ("local-s3", LOCAL_S3.2),
            "sqs" => ("local-sqs", LOCAL_SQS.2),
            other => bail!("ikit can't run a local {other}: pick AWS or your own server"),
        };
        if !arr(&existing["backends"])
            .iter()
            .any(|x| x["name"] == backend)
        {
            let endpoint = format!("http://{bridge}:{port}");
            ctx.ikit(&[
                "--org",
                org,
                "res",
                "backend",
                "add",
                backend,
                "--api",
                api,
                "--profile",
                LOCAL_PROFILE,
                "--endpoint",
                &endpoint,
            ])
            .await?;
        }
        names.push(backend.to_string());
    }
    Ok(names)
}

/// 128 random bits from the OS.
fn rand_u128() -> u128 {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("reading /dev/urandom");
    u128::from_le_bytes(b)
}

/// What `services` (registry entries, `ikit registry list`) still need before they can
/// deploy in `env` on `target`: logins for the private registries their images come
/// from, and backends for the APIs their resources use. `logins` is `registry logins`,
/// `backends` is `res backend list`; `local` says the target is this machine, whose own
/// `docker login`s count.
pub fn access_needs(
    services: &[Json],
    env: &str,
    logins: &Json,
    backends: &Json,
    local: bool,
    docker_login: impl Fn(&str) -> bool,
) -> Json {
    let newest = |s: &Json| {
        arr(&s["versions"])
            .into_iter()
            .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
            .unwrap_or(Json::Null)
    };
    // Registries: host → the services whose images come from it.
    let mut hosts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut apis: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for s in services {
        let v = newest(s);
        let host = image_host(&st(&v["image"]));
        if !PUBLIC_HOSTS.contains(&host.as_str()) {
            hosts.entry(host).or_default().push(st(&s["name"]));
        }
        for need in arr(&v["spec"]["needs"]) {
            // `use:` borrows another service's resource: that one needs the backend.
            if !need["use"].is_null() {
                continue;
            }
            let mut want: Vec<String> = arr(&need["apis"]).iter().map(st).collect();
            if let Some(a) = need["api"].as_str() {
                want.push(a.to_string());
            }
            // A need speaking several APIs is met by whichever the env binds; ask for the
            // first.
            if let Some(a) = want.first() {
                apis.entry(a.clone()).or_default().insert(format!(
                    "{}.{}",
                    st(&s["name"]),
                    st(&need["name"])
                ));
            }
        }
    }
    let logged_in: BTreeSet<String> = arr(logins).iter().map(|l| st(&l["host"])).collect();
    let registries: Vec<Json> = hosts
        .into_iter()
        .filter(|(h, _)| !(logged_in.contains(h) || (local && docker_login(h))))
        .map(|(host, services)| {
            json!({
                "host": host,
                "ghcr": host == "ghcr.io",
                "services": services.join(", "),
            })
        })
        .collect();
    let bound: BTreeSet<String> = arr(&backends["bindings"])
        .iter()
        .filter(|b| b["env"] == env)
        .map(|b| st(&b["api"]))
        .collect();
    let missing: Vec<(String, Vec<String>)> = apis
        .into_iter()
        .filter(|(a, _)| !bound.contains(a))
        .map(|(a, users)| (a, users.into_iter().collect()))
        .collect();
    let options = |api: &str| -> Vec<Json> {
        arr(&backends["backends"])
            .iter()
            .filter(|b| b["api"] == api)
            .map(|b| json!({ "value": b["name"], "label": format!("{} ({})", st(&b["name"]), st(&b["provider"])) }))
            .collect()
    };
    let has_existing = !missing.is_empty() && missing.iter().all(|(a, _)| !options(a).is_empty());
    json!({
        "needed": !registries.is_empty() || !missing.is_empty(),
        "registries": registries,
        "apis": missing.iter().map(|(a, _)| a).collect::<Vec<_>>(),
        "apiUsers": missing.iter().map(|(a, u)| json!({ "api": a, "users": u.join(", ") })).collect::<Vec<_>>(),
        "s3Options": options("s3"),
        "sqsOptions": options("sqs"),
        "firstS3": options("s3").first().map(|o| o["value"].clone()).unwrap_or(json!("")),
        "firstSqs": options("sqs").first().map(|o| o["value"].clone()).unwrap_or(json!("")),
        // On this machine, with nothing to reuse: ikit runs them here.
        "mode": if has_existing { "existing" } else if local { "local" } else { "aws" },
        "hasExisting": has_existing,
        "local": local,
    })
}

/// The hooks ikit will attach for `services` (registry entries): scripts whose header says
/// `attach:`, whose `runs_on` service is among them and, for a CSV script, with a service
/// declaring every column. `[{ hook, script, phase }]`.
pub fn attached_hooks(services: &[Json], scripts: &Json) -> Vec<Json> {
    let newest = |s: &Json| {
        arr(&s["versions"])
            .into_iter()
            .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
            .unwrap_or(Json::Null)
    };
    let declared: Vec<(String, BTreeSet<String>)> = services
        .iter()
        .map(|s| {
            let names = arr(&newest(s)["spec"]["env"])
                .iter()
                .map(|e| st(&e["name"]))
                .collect();
            (st(&s["name"]), names)
        })
        .collect();
    arr(scripts)
        .iter()
        .filter(|sc| sc["spec"]["attach"].is_object())
        .filter(|sc| {
            arr(&sc["spec"]["attach"]["services"])
                .iter()
                .all(|want| declared.iter().any(|(n, _)| n == &st(want)))
        })
        .filter(|sc| match st(&sc["runs_on"]).strip_prefix("service:") {
            Some(svc) => declared.iter().any(|(n, _)| n == svc),
            None => true,
        })
        .filter(|sc| {
            let cols: Vec<String> = arr(&sc["spec"]["csv"]["columns"]).iter().map(st).collect();
            cols.is_empty()
                || declared
                    .iter()
                    .any(|(_, d)| cols.iter().all(|c| d.contains(c)))
        })
        .map(|sc| {
            json!({
                "hook": sc["spec"]["attach"]["hook"],
                "phase": sc["spec"]["attach"]["phase"],
                "script": sc["name"],
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(name: &str, image: &str, needs: Json) -> Json {
        json!({ "name": name, "versions": [ { "id": 1, "image": image, "spec": { "needs": needs } } ] })
    }

    #[test]
    fn hosts_of_images() {
        assert_eq!(image_host("ghcr.io/acme/api:1"), "ghcr.io");
        assert_eq!(image_host("postgres:16"), "docker.io");
        assert_eq!(image_host("kaushik91/core:latest"), "docker.io");
        assert_eq!(image_host("docker.io/x/y"), "docker.io");
        assert_eq!(image_host("localhost:5000/x"), "localhost:5000");
    }

    #[test]
    fn says_what_is_missing() {
        let services = vec![
            svc(
                "core",
                "docker.io/k/core:latest",
                json!([{ "name": "assets", "api": "s3" }]),
            ),
            svc(
                "sim",
                "ghcr.io/r/sim:latest",
                json!([
                    { "name": "assets", "kind": "bucket", "api": "s3" },
                    { "name": "jobs", "kind": "queue", "api": "sqs" },
                ]),
            ),
            svc(
                "worker",
                "ghcr.io/r/w:latest",
                json!([{ "name": "jobs", "use": "sim.jobs" }]),
            ),
            svc("pg", "postgres:16", json!(null)),
        ];
        let none = json!({ "backends": [], "bindings": [] });
        let a = access_needs(&services, "dev", &json!([]), &none, true, |_| false);
        assert_eq!(a["needed"], true);
        assert_eq!(a["registries"][0]["host"], "ghcr.io");
        assert_eq!(a["registries"][0]["services"], "sim, worker");
        assert_eq!(a["apis"], json!(["s3", "sqs"]));
        assert_eq!(a["apiUsers"][0]["users"], "core.assets, sim.assets");
        assert_eq!(
            a["mode"], "local",
            "this machine, nothing to pick from: run them here"
        );
        let remote = access_needs(&services, "dev", &json!([]), &none, false, |_| false);
        assert_eq!(
            remote["mode"], "aws",
            "another machine, nothing to pick from: make them"
        );

        // Logged in (or docker-logged-in on this machine), and bound: nothing to ask.
        let logins = json!([{ "host": "ghcr.io", "username": "me" }]);
        let bound = json!({
            "backends": [ { "name": "aws-s3", "api": "s3", "provider": "aws" }, { "name": "aws-sqs", "api": "sqs", "provider": "aws" } ],
            "bindings": [ { "env": "dev", "api": "s3", "backend": "aws-s3" }, { "env": "dev", "api": "sqs", "backend": "aws-sqs" } ],
        });
        assert_eq!(
            access_needs(&services, "dev", &logins, &bound, false, |_| false)["needed"],
            false
        );
        assert_eq!(
            access_needs(&services, "dev", &json!([]), &bound, true, |h| h
                == "ghcr.io")["needed"],
            false
        );
        assert_eq!(
            access_needs(&services, "dev", &json!([]), &bound, false, |h| h
                == "ghcr.io")["registries"][0]["host"],
            "ghcr.io",
            "a docker login on this machine doesn't help a remote target"
        );

        // Backends exist but aren't bound to qa: pick them.
        let qa = access_needs(&services, "qa", &logins, &bound, false, |_| false);
        assert_eq!(
            (qa["mode"].as_str(), qa["firstS3"].as_str()),
            (Some("existing"), Some("aws-s3"))
        );
    }

    #[test]
    fn backend_choices_are_checked() {
        let apis = vec!["s3".to_string(), "sqs".to_string()];
        let mut b = Backends {
            mode: "existing".into(),
            s3: "a".into(),
            ..Default::default()
        };
        assert_eq!(
            b.problem(&apis).as_deref(),
            Some("pick the backend for sqs")
        );
        b.sqs = "b".into();
        assert!(b.problem(&apis).is_none());
        let aws = Backends {
            mode: "aws".into(),
            ..Default::default()
        };
        assert!(
            aws.problem(&apis).is_none(),
            "AWS's default credentials will do"
        );
        let ep = Backends {
            mode: "endpoint".into(),
            s3_endpoint: "http://x".into(),
            ..Default::default()
        };
        assert!(ep.problem(&apis).unwrap().contains("SQS address"));
        assert!(ep.problem(&["s3".into()]).unwrap().contains("access key"));
    }
}
