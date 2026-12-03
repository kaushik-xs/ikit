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
const PUBLIC_HOSTS: [&str; 3] = ["docker.io", "index.docker.io", "registry-1.docker.io"];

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
            "aws" => None,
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
        "mode": if has_existing { "existing" } else { "aws" },
        "hasExisting": has_existing,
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
        assert_eq!(a["mode"], "aws", "nothing to pick from: make them");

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
