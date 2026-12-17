//! Values ikit supplies itself, so the Create workload form asks a person only for what
//! needs them (an SMTP password, a third party's API key). A registry service added from an
//! image or a pasted `.env` declares every blank var as required; this finds the ones ikit
//! can fill and how:
//!
//! - a database URL: the service gets its own role and database (`DB_NAME`, `DB_USER`, a
//!   generated `DB_PASSWORD`, which `create-service-dbs` creates) and the URL is built from
//!   them and the org's postgres;
//! - a Redis/Valkey URL, host or port: read from the org's key-value service;
//! - an internal key (`*_ENCRYPTION_KEY`, `JWT_SECRET`, …) or a data service's own password:
//!   generated and kept in the org's secrets;
//! - a frontend URL: the public URL of the org's one service tagged `frontend`.
//!
//! Anything else stays asked: when unsure, ikit asks rather than guesses.

use std::collections::BTreeMap;

use ikit_core::registry::{EnvVar, Generate, Port};
use ikit_core::resource::NeedOptions;
use ikit_core::{
    Category, Dependency, Need, RegistryEntry, ResourceApi, ServiceSpec, VersionConstraint,
};
use serde::Serialize;

use crate::registry_edit::VersionChanges;
use crate::{App, AppError, Result, ScriptAddRequest};

/// The org's services an app's values can be built from, by registry name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Providers {
    /// The registry's postgres (any postgres image: postgis, pgvector, …), the one named
    /// `postgres` when there are several.
    pub postgres: Option<String>,
    /// The registry's other postgres services: a workload running several picks one per
    /// app with `ikit svc db`.
    pub postgres_others: Vec<String>,
    /// Redis or Valkey.
    pub kv: Option<String>,
    /// RabbitMQ, when it declares `RABBITMQ_DEFAULT_USER` and `RABBITMQ_DEFAULT_PASS` (the URL
    /// is built from them).
    pub amqp: Option<String>,
    /// The one service tagged `frontend` (or `ui`), if exactly one is and it has a port.
    pub frontend: Option<String>,
    /// Why there's no `frontend`, for the hint: the services tagged so (none, several, or
    /// one without a port).
    pub fronts: Vec<String>,
    /// Services with a port, for `<SERVICE>_URL` (another service's address).
    pub services: Vec<String>,
    /// Services without one: an address can't be built until they declare it.
    pub portless: Vec<String>,
    /// Services with a database URL: a worker named `<service>-…` shares that database.
    pub databases: Vec<String>,
    /// Services with a bucket or queue: a worker named `<service>-…` shares those.
    pub storage: Vec<String>,
}

impl Providers {
    pub fn of(registry: &[RegistryEntry]) -> Self {
        let image_has = |e: &RegistryEntry, words: &[&str]| {
            e.versions.first().is_some_and(|v| {
                let repo = v.image.split(['@', ':']).next().unwrap_or("");
                let last = repo.rsplit('/').next().unwrap_or(repo);
                words.contains(&last)
            })
        };
        let first = |words: &[&str]| {
            registry
                .iter()
                .find(|e| image_has(e, words))
                .map(|e| e.service.name.clone())
        };
        let ported =
            |e: &RegistryEntry| e.versions.first().is_some_and(|v| !v.spec.ports.is_empty());
        let pgs: Vec<String> = registry
            .iter()
            .filter(|e| {
                e.versions.first().is_some_and(|v| {
                    ikit_core::SqlEngine::detect_image(&v.image)
                        == Some(ikit_core::SqlEngine::Postgres)
                })
            })
            .map(|e| e.service.name.clone())
            .collect();
        let pg = pgs
            .iter()
            .find(|n| *n == "postgres")
            .or(pgs.first())
            .cloned();
        let fronts: Vec<_> = registry
            .iter()
            .filter(|e| e.service.tags.iter().any(|t| t == "frontend" || t == "ui"))
            .collect();
        Self {
            postgres_others: pgs
                .iter()
                .filter(|n| Some(*n) != pg.as_ref())
                .cloned()
                .collect(),
            postgres: pg,
            kv: first(&["valkey", "redis", "redis-stack-server"]),
            amqp: registry
                .iter()
                .find(|e| {
                    image_has(e, &["rabbitmq"])
                        && e.versions.first().is_some_and(|v| {
                            v.spec.env_var("RABBITMQ_DEFAULT_USER").is_some()
                                && v.spec.env_var("RABBITMQ_DEFAULT_PASS").is_some()
                        })
                })
                .map(|e| e.service.name.clone()),
            frontend: (fronts.len() == 1 && ported(fronts[0]))
                .then(|| fronts[0].service.name.clone()),
            fronts: fronts.iter().map(|e| e.service.name.clone()).collect(),
            services: registry
                .iter()
                .filter(|e| ported(e))
                .map(|e| e.service.name.clone())
                .collect(),
            portless: registry
                .iter()
                .filter(|e| !ported(e))
                .map(|e| e.service.name.clone())
                .collect(),
            storage: registry
                .iter()
                .filter(|e| {
                    e.versions.first().is_some_and(|v| {
                        !v.spec.needs.is_empty()
                            || v.spec
                                .env
                                .iter()
                                .any(|x| is_bucket(&x.name) || is_queue(&x.name))
                    })
                })
                .map(|e| e.service.name.clone())
                .collect(),
            databases: registry
                .iter()
                .filter(|e| {
                    e.versions
                        .first()
                        .is_some_and(|v| v.spec.env.iter().any(|x| is_db_var(&x.name)))
                })
                .map(|e| e.service.name.clone())
                .collect(),
        }
    }
}

/// A var ikit will set, and how, for people reading the change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Wired {
    pub name: String,
    pub how: String,
}

/// What wiring one service changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Wiring {
    /// Vars added or replaced (upserted by name).
    #[serde(skip)]
    pub env: Vec<EnvVar>,
    #[serde(skip)]
    pub depends_on: Vec<Dependency>,
    /// A well-known data image's port, when the service declares none (so
    /// `service:<name>.port` resolves).
    #[serde(skip)]
    pub ports: Vec<Port>,
    /// Buckets and queues ikit creates per workload (`assets`, `jobs`), whose fields fill
    /// the storage values.
    #[serde(skip)]
    pub needs: Vec<Need>,
    pub set: Vec<Wired>,
    /// Vars still asked: ikit can't tell where they come from.
    pub asked: Vec<String>,
    /// Whether it gives the service its own database (so `create-service-dbs` is needed).
    pub database: bool,
    /// What would let ikit set more (e.g. a service to declare its port).
    pub hints: Vec<String>,
}

impl Wiring {
    pub fn is_empty(&self) -> bool {
        self.env.is_empty()
            && self.depends_on.is_empty()
            && self.ports.is_empty()
            && self.needs.is_empty()
    }
}

/// Names of keys only this deployment uses: safe to generate.
const INTERNAL_SECRETS: &[&str] = &[
    "JWT_SECRET",
    "JWT_KEY",
    "JWT_SIGNING_KEY",
    "SESSION_SECRET",
    "SESSION_KEY",
    "COOKIE_SECRET",
    "SECRET_KEY",
    "SECRET_KEY_BASE",
    "APP_SECRET",
    "APP_KEY",
    "SIGNING_KEY",
    "SIGNING_SECRET",
    "HMAC_SECRET",
    "HMAC_KEY",
    "CSRF_SECRET",
    "NEXTAUTH_SECRET",
    "AUTH_SECRET",
];

/// A postgres connection URL (`postgresql://user:pass@host:port/db`).
fn is_db_url(n: &str) -> bool {
    !is_jdbc_url(n)
        && (matches!(
            n,
            "DATABASE_URL"
                | "DATABASE_URI"
                | "DB_URL"
                | "DB_URI"
                | "POSTGRES_URL"
                | "POSTGRES_URI"
                | "POSTGRESQL_URL"
                | "PG_URL"
                | "PG_DATABASE_URL"
        ) || ["_DATABASE_URL", "_DATABASE__URL", "_DATABASE_URI"]
            .iter()
            .any(|s| n.ends_with(s)))
}

/// A JDBC URL (`jdbc:postgresql://host:port/db`): Spring, Quarkus, Heroku's JDBC_DATABASE_URL.
/// The user and password go in their own vars.
fn is_jdbc_url(n: &str) -> bool {
    matches!(n, "JDBC_URL" | "JDBC_DATABASE_URL")
        || ["_JDBC_URL", "_DATASOURCE_URL", "_DATASOURCE__URL"]
            .iter()
            .any(|s| n.ends_with(s))
}

/// Other names apps give one part of their database connection, and that part. `DB_NAME`,
/// `DB_USER` and `DB_PASSWORD` are not here: they are the service's own values, which the
/// rest are read from. `POSTGRES_*` is left asked: it is also the image's superuser.
fn db_part(n: &str) -> Option<&'static str> {
    Some(match n {
        "DB_HOST" | "PGHOST" | "DATABASE_HOST" => "host",
        "DB_PORT" | "PGPORT" | "DATABASE_PORT" => "port",
        "PGUSER" | "DB_USERNAME" | "DATABASE_USER" | "DATABASE_USERNAME" => "user",
        "PGPASSWORD" | "DB_PASS" | "DATABASE_PASSWORD" => "password",
        "PGDATABASE" | "DB_DATABASE" | "DATABASE_NAME" => "name",
        _ if n.ends_with("_DATASOURCE_USERNAME") => "user",
        _ if n.ends_with("_DATASOURCE_PASSWORD") => "password",
        _ => return None,
    })
}

/// A var ikit wires to the org's postgres.
fn is_db_var(n: &str) -> bool {
    is_db_url(n) || is_jdbc_url(n) || db_part(n).is_some()
}

/// A name that looks like a database setting, for the hint when ikit doesn't recognise it.
fn looks_like_db(n: &str) -> bool {
    ["DATABASE", "DATASOURCE", "POSTGRES", "JDBC"]
        .iter()
        .any(|w| n.contains(w))
        || n.starts_with("PG")
        || n.starts_with("DB_")
        || n.contains("_DB_")
        || n.ends_with("_DB")
}

fn is_bucket(n: &str) -> bool {
    matches!(n, "BUCKET" | "BUCKET_NAME" | "S3_BUCKET" | "AWS_S3_BUCKET")
        || ["_BUCKET", "_BUCKET_NAME", "__BUCKET"]
            .iter()
            .any(|s| n.ends_with(s))
}

/// A queue another kind of broker serves (RabbitMQ, Redis, Kafka, …), not an SQS queue.
fn other_broker(n: &str) -> bool {
    [
        "AMQP", "RABBIT", "REDIS", "VALKEY", "KAFKA", "NATS", "CELERY", "BROKER", "BULL",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// An SQS queue's URL: `SQS_QUEUE_URL`, `*_SQS_URL`, and `QUEUE_URL`/`*_QUEUE_URL` unless the
/// name says another broker serves it.
fn is_queue_url(n: &str) -> bool {
    (n.contains("SQS") && n.ends_with("_URL"))
        || ((n == "QUEUE_URL" || n.ends_with("_QUEUE_URL")) && !other_broker(n))
}

/// An SQS queue's name: `QUEUE_NAME`, `*_QUEUE_NAME`, `SQS_QUEUE`.
fn is_queue_name(n: &str) -> bool {
    (n == "QUEUE_NAME"
        || n.ends_with("_QUEUE_NAME")
        || n == "SQS_QUEUE"
        || n.ends_with("_SQS_QUEUE"))
        && !other_broker(n)
}

fn is_queue(n: &str) -> bool {
    is_queue_url(n) || is_queue_name(n)
}

/// A name that looks like a queue setting, for the hint when ikit doesn't recognise it.
fn looks_like_queue(n: &str) -> bool {
    (n.contains("QUEUE") || n.contains("SQS")) && !other_broker(n)
}

/// The resource field a storage value reads: `(field, from the queue)`.
fn storage_field(n: &str) -> Option<(&'static str, bool)> {
    if is_bucket(n) {
        Some(("name", false))
    } else if is_queue_url(n) {
        Some(("url", true))
    } else if is_queue_name(n) {
        Some(("name", true))
    } else if n.ends_with("ACCESS_KEY_ID") {
        Some(("access_key_id", false))
    } else if n.ends_with("SECRET_ACCESS_KEY") {
        Some(("secret_access_key", false))
    } else if matches!(n, "AWS_REGION" | "AWS_DEFAULT_REGION" | "S3_REGION")
        || n.ends_with("_STORAGE__REGION")
    {
        Some(("region", false))
    } else if n.starts_with("AWS_ENDPOINT_URL")
        || n == "S3_ENDPOINT"
        || n.ends_with("_STORAGE__ENDPOINT")
    {
        Some(("endpoint", false))
    } else {
        None
    }
}

fn is_amqp_url(n: &str) -> bool {
    matches!(n, "AMQP_URL" | "RABBITMQ_URL")
        || ["_AMQP_URL", "_RABBITMQ_URL", "_RABBITMQ__URL", "_AMQP__URL"]
            .iter()
            .any(|s| n.ends_with(s))
}

fn is_kv_url(n: &str) -> bool {
    matches!(n, "REDIS_URL" | "VALKEY_URL" | "REDIS_URI") || n.ends_with("_REDIS_URL")
}

fn is_frontend_url(n: &str) -> bool {
    matches!(
        n,
        "FRONTEND_URL" | "UI_URL" | "WEB_URL" | "APP_URL" | "PUBLIC_URL" | "CLIENT_URL"
    )
}

/// A generated secret for an internal key, or `None` when the name may be a third party's.
fn internal_key(n: &str) -> Option<Generate> {
    // A pepper is an HMAC key: platform-gw refuses anything but 32 bytes of base64.
    if n.ends_with("ENCRYPTION_KEY") || n.ends_with("PEPPER") {
        return Some(Generate::Base64_32);
    }
    let external = [
        "SMTP", "MAIL", "API_KEY", "TOKEN", "AWS", "STRIPE", "GITHUB", "OPENAI",
    ];
    if external.iter().any(|w| n.contains(w)) {
        return None;
    }
    INTERNAL_SECRETS
        .iter()
        .any(|s| n == *s || n.ends_with(&format!("_{s}")))
        .then_some(Generate::Password)
}

/// The data images whose own passwords ikit generates (the superuser's, the broker's).
fn is_data(category: Category, image: &str) -> bool {
    category == Category::Data
        || [
            "postgres", "mysql", "mariadb", "mongo", "rabbitmq", "redis", "valkey", "minio",
        ]
        .iter()
        .any(|w| image.contains(w))
}

fn no_port(var: &str, service: &str) -> String {
    format!(
        "{var}: {service} declares no port; add one (`ikit registry version set {service} <version> --port <port>`) and wire again"
    )
}

/// Why a database setting stays as it is, so a service never silently goes without its own
/// database user.
fn db_hints(
    w: &mut Wiring,
    service: &str,
    spec: &ServiceSpec,
    providers: &Providers,
    keep: &[String],
) {
    let has_pg = providers.postgres.as_deref().is_some_and(|p| p != service);
    let own = |n: &str| matches!(n, "DB_NAME" | "DB_USER" | "DB_PASSWORD");
    for n in &w.asked {
        let hint = if keep.contains(n) {
            is_db_var(n).then(|| format!("{n}: kept, so ikit makes {service} no database user"))
        } else if (is_db_var(n) || own(n)) && !has_pg {
            Some(format!(
                "{n}: no postgres in the registry yet; adding one wires it and gives {service} its own database user"
            ))
        } else if own(n) {
            Some(format!(
                "{n}: ikit fills it once {service} also reads a database URL or host"
            ))
        } else if looks_like_db(n) && !is_db_var(n) {
            Some(format!(
                "{n}: looks like a database setting ikit doesn't recognise; set it, or read the service's own user (`from: template:{{{{env.DB_USER}}}}`, `{{{{env.DB_PASSWORD}}}}`, `{{{{env.DB_NAME}}}}`)"
            ))
        } else {
            None
        };
        w.hints.extend(hint);
    }
    if !has_pg {
        return;
    }
    for e in spec.env.iter().filter(|e| {
        is_db_var(&e.name)
            && db_part(&e.name) != Some("port")
            && e.default.is_some()
            && e.from.is_none()
            && e.generate.is_none()
    }) {
        w.hints.push(format!(
            "{}: has a fixed default, so ikit leaves it and makes {service} no database user; make it asked (`ikit registry version set {service} <version> --env {}`) and wire again",
            e.name, e.name
        ));
    }
}

/// What ikit can set among `spec`'s values a person would be asked for. `keep` names vars to
/// leave asked. A var that already has a default, a source or a generator is left alone.
#[cfg(test)]
pub fn plan(
    service: &str,
    category: Category,
    image: &str,
    spec: &ServiceSpec,
    providers: &Providers,
    keep: &[String],
) -> Wiring {
    plan_including(service, category, image, spec, providers, keep, &[])
}

/// [`plan`], also wiring the optional vars `include` names (no default, source or
/// generator) as if they were asked: an optional DATABASE_URL then gets the service its
/// own database user, which create-service-dbs makes.
pub fn plan_including(
    service: &str,
    category: Category,
    image: &str,
    spec: &ServiceSpec,
    providers: &Providers,
    keep: &[String],
    include: &[String],
) -> Wiring {
    let mut w = Wiring::default();
    let mut env: BTreeMap<String, EnvVar> = BTreeMap::new();
    let asked = |e: &&EnvVar| {
        e.needs_value()
            || (include.contains(&e.name)
                && e.default.is_none()
                && e.from.is_none()
                && e.generate.is_none())
    };
    let kept = |n: &str| keep.iter().any(|k| k == n);
    let declared = |n: &str| spec.env_var(n);
    let ident_of = |s: &str| s.replace(['-', '.'], "_").to_lowercase();
    // A worker (`sim-worker-1` of `sim`) shares its service's database rather than making one.
    let parent = providers
        .databases
        .iter()
        .filter(|p| service.starts_with(&format!("{p}-")))
        .max_by_key(|p| p.len())
        .cloned();
    let ident = ident_of(parent.as_deref().unwrap_or(service));
    let set = |w: &mut Wiring, env: &mut BTreeMap<String, EnvVar>, var: EnvVar, how: String| {
        w.set.push(Wired {
            name: var.name.clone(),
            how,
        });
        env.insert(var.name.clone(), var);
    };
    let base = |e: &EnvVar| EnvVar {
        name: e.name.clone(),
        secret: e.secret,
        allowed: e.allowed.clone(),
        description: e.description.clone(),
        ..Default::default()
    };
    let mut deps: Vec<&str> = Vec::new();

    // Storage: a bucket or queue value means the service wants one; ikit creates it per
    // workload and fills the bucket name, queue URL, keys, region and endpoint from it.
    let asked_names: Vec<&str> = spec
        .env
        .iter()
        .filter(asked)
        .map(|e| e.name.as_str())
        .filter(|n| !kept(n))
        .collect();
    let bucket =
        asked_names.iter().any(|n| is_bucket(n)) || spec.needs.iter().any(|n| n.name == "assets");
    let queue =
        asked_names.iter().any(|n| is_queue(n)) || spec.needs.iter().any(|n| n.name == "jobs");
    let storage_ref = |n: &str| -> Option<(String, bool)> {
        let (field, from_queue) = storage_field(n)?;
        let need = match (from_queue, bucket, queue) {
            (true, _, true) => "jobs",
            (false, true, _) => "assets",
            (false, false, true) => "jobs",
            _ => return None,
        };
        let api = if need == "assets" {
            ResourceApi::S3
        } else {
            ResourceApi::Sqs
        };
        Some((
            format!("resource:{need}.{field}"),
            api.field(field).unwrap_or(false),
        ))
    };
    for (name, api, wanted) in [
        ("assets", ResourceApi::S3, bucket),
        ("jobs", ResourceApi::Sqs, queue),
    ] {
        if wanted && !spec.needs.iter().any(|n| n.name == name) {
            // A worker (`sim-worker-1` of `sim`) uses its service's bucket and queue.
            let owner = providers
                .storage
                .iter()
                .filter(|p| service.starts_with(&format!("{p}-")))
                .max_by_key(|p| p.len());
            w.needs.push(match owner {
                Some(p) => Need {
                    uses: Some(format!("{p}.{name}")),
                    ..Need::own(name, vec![], NeedOptions::default())
                },
                None => Need::own(name, vec![api], NeedOptions::default()),
            });
        }
    }
    let wants_db = spec
        .env
        .iter()
        .filter(asked)
        .filter(|e| !kept(&e.name))
        .any(|e| is_db_var(&e.name) || e.name == "DB_PASSWORD");
    let pg = providers
        .postgres
        .as_deref()
        .filter(|p| *p != service && wants_db);
    if let Some(pg) = pg
        && !providers.postgres_others.is_empty()
    {
        w.hints.push(format!(
            "database: built from {pg}; the registry also has {}. In a workload running several, pick the one {service} uses with `ikit svc db {service} <instance>`",
            providers.postgres_others.join(", ")
        ));
    }

    for e in spec.env.iter().filter(asked) {
        let n = e.name.as_str();
        if kept(n) {
            w.asked.push(n.to_owned());
            continue;
        }
        let from = |f: String| EnvVar {
            from: Some(f),
            ..base(e)
        };
        if let Some(pg) = pg.filter(|_| is_db_url(n)) {
            let var = EnvVar {
                secret: true,
                ..from(format!(
                    "template:postgresql://{{{{env.DB_USER}}}}:{{{{env.DB_PASSWORD}}}}@{{{{service:{pg}.host}}}}:{{{{service:{pg}.port}}}}/{{{{env.DB_NAME}}}}"
                ))
            };
            set(
                &mut w,
                &mut env,
                var,
                format!("built from {pg} and the service's own database user"),
            );
            deps.push(pg);
        } else if let Some(pg) = pg.filter(|_| is_jdbc_url(n)) {
            set(
                &mut w,
                &mut env,
                from(format!(
                    "template:jdbc:postgresql://{{{{service:{pg}.host}}}}:{{{{service:{pg}.port}}}}/{{{{env.DB_NAME}}}}"
                )),
                format!("JDBC URL of {pg} and the service's own database"),
            );
            deps.push(pg);
        } else if let Some((pg, part)) = pg.zip(db_part(n)) {
            let (source, how) = match part {
                "host" | "port" => (format!("service:{pg}.{part}"), format!("{pg}'s {part}")),
                "user" => (
                    "template:{{env.DB_USER}}".to_owned(),
                    "the service's own database user".to_owned(),
                ),
                "password" => (
                    "template:{{env.DB_PASSWORD}}".to_owned(),
                    "the service's own database user's password".to_owned(),
                ),
                _ => (
                    "template:{{env.DB_NAME}}".to_owned(),
                    "the service's own database".to_owned(),
                ),
            };
            let var = EnvVar {
                secret: part == "password",
                ..from(source)
            };
            set(&mut w, &mut env, var, how);
            deps.push(pg);
        } else if let Some((reference, secret)) = storage_ref(n) {
            let what = if reference.starts_with("resource:jobs") {
                "queue"
            } else {
                "bucket"
            };
            let var = EnvVar {
                secret: secret || e.secret,
                ..from(reference)
            };
            set(
                &mut w,
                &mut env,
                var,
                format!("from the {what} ikit makes for the workload"),
            );
        } else if let Some(mq) = providers
            .amqp
            .as_deref()
            .filter(|m| *m != service && is_amqp_url(n))
        {
            // 5672 is where RabbitMQ speaks AMQP; the image declares several ports.
            let var = EnvVar {
                secret: true,
                ..from(format!(
                    "template:amqp://{{{{service:{mq}.env.RABBITMQ_DEFAULT_USER}}}}:{{{{service:{mq}.env.RABBITMQ_DEFAULT_PASS}}}}@{{{{service:{mq}.host}}}}:5672/%2F"
                ))
            };
            set(&mut w, &mut env, var, format!("built from {mq}"));
            deps.push(mq);
        } else if let Some(kv) = providers.kv.as_deref().filter(|k| *k != service) {
            let built = if is_kv_url(n) {
                Some(format!(
                    "template:redis://{{{{service:{kv}.host}}}}:{{{{service:{kv}.port}}}}"
                ))
            } else {
                match n {
                    "REDIS_HOST" | "VALKEY_HOST" => Some(format!("service:{kv}.host")),
                    "REDIS_PORT" | "VALKEY_PORT" => Some(format!("service:{kv}.port")),
                    _ => None,
                }
            };
            match built {
                Some(f) => {
                    set(&mut w, &mut env, from(f), format!("read from {kv}"));
                    deps.push(kv);
                }
                None => w.asked.push(n.to_owned()),
            }
        } else {
            w.asked.push(n.to_owned());
        }
    }
    // Second pass over what's still asked: keys, data passwords, the frontend's URL.
    let still: Vec<String> = std::mem::take(&mut w.asked);
    for n in still {
        let e = declared(&n).expect("listed from spec");
        let generated = |g: Generate| EnvVar {
            secret: true,
            generate: Some(g),
            ..base(e)
        };
        if kept(&n) {
            w.asked.push(n);
        } else if let Some(g) = internal_key(&n) {
            set(&mut w, &mut env, generated(g), "generated".to_owned());
        } else if is_data(category, image) && (n.contains("PASSWORD") || n.ends_with("_PASS")) {
            set(
                &mut w,
                &mut env,
                generated(Generate::Password),
                "generated".to_owned(),
            );
        } else if let Some(other) = n.strip_suffix("_URL").and_then(|stem| {
            let want = stem.to_lowercase().replace('_', "-");
            providers
                .services
                .iter()
                .find(|s| **s == want && *s != service)
        }) {
            let var = EnvVar {
                from: Some(format!("service:{other}.internal_url")),
                ..base(e)
            };
            set(
                &mut w,
                &mut env,
                var,
                format!("{other}'s address in the workload"),
            );
        } else if let Some(ui) = providers
            .frontend
            .as_deref()
            .filter(|f| *f != service && is_frontend_url(&n))
        {
            let var = EnvVar {
                from: Some(format!("service:{ui}.public_url")),
                ..base(e)
            };
            set(&mut w, &mut env, var, format!("{ui}'s public URL"));
        } else {
            let stem = n
                .strip_suffix("_URL")
                .map(|s| s.to_lowercase().replace('_', "-"));
            if let Some(p) = stem.and_then(|s| providers.portless.iter().find(|p| **p == s)) {
                w.hints.push(no_port(&n, p));
            } else if is_frontend_url(&n) && providers.frontend.is_none() {
                w.hints.push(match providers.fronts.as_slice() {
                    [] => format!(
                        "{n}: no service is tagged frontend; tag the one browsers open (`ikit registry set <service> --tag frontend`) and wire again"
                    ),
                    [p] => no_port(&n, p),
                    many => format!(
                        "{n}: {} are all tagged frontend; keep the tag on one (`ikit registry set <service> --remove-tag frontend`) and wire again",
                        many.join(", ")
                    ),
                });
            }
            w.asked.push(n);
        }
    }

    // The service's own database user, which create-service-dbs makes.
    if pg.is_some()
        && w.set
            .iter()
            .any(|s| is_db_var(&s.name) && db_part(&s.name) != Some("port"))
    {
        w.database = parent.is_none();
        let fill = [
            ("DB_NAME", ident.clone(), None),
            ("DB_USER", format!("{ident}_app"), None),
            ("DB_PASSWORD", String::new(), Some(Generate::Password)),
        ];
        for (name, default, generate) in fill {
            if let (Some(p), true) = (&parent, generate.is_some()) {
                if kept(name) || declared(name).is_some_and(|e| !e.needs_value()) {
                    continue;
                }
                let var = EnvVar {
                    name: name.to_owned(),
                    secret: true,
                    from: Some(format!("service:{p}.env.DB_PASSWORD")),
                    ..Default::default()
                };
                set(&mut w, &mut env, var, format!("shared with {p}"));
                continue;
            }
            let existing = declared(name);
            if kept(name) || existing.is_some_and(|e| !e.needs_value()) {
                continue;
            }
            let how = match generate {
                Some(_) => "generated".to_owned(),
                None => format!("defaults to {default}"),
            };
            let var = EnvVar {
                name: name.to_owned(),
                secret: generate.is_some(),
                default: generate.is_none().then_some(default),
                generate,
                description: existing.and_then(|e| e.description.clone()),
                ..Default::default()
            };
            if !env.contains_key(name) {
                set(&mut w, &mut env, var, how);
            }
        }
    }
    // The built-in seed-app hook makes authrs's first admin from these; declaring them with
    // `ask:` puts them on the workload's First login card.
    if service == "authrs" {
        let first_login = [
            ("SEED_ADMIN_EMAIL", "First login: the admin's email", None),
            (
                "SEED_ADMIN_PASSWORD",
                "First login: the admin's password",
                Some(Generate::Password),
            ),
        ];
        for (name, ask, generate) in first_login {
            if kept(name) || declared(name).is_some() || env.contains_key(name) {
                continue;
            }
            let var = EnvVar {
                name: name.to_owned(),
                secret: generate.is_some(),
                generate,
                ask: Some(ask.to_owned()),
                description: Some("Read by the seed-app hook; authrs itself ignores it".to_owned()),
                ..Default::default()
            };
            set(
                &mut w,
                &mut env,
                var,
                "asked on the First login card".to_owned(),
            );
        }
    }
    // The built-in seed-platform-gw hook makes the apps' API key from these.
    if service == "platform-gw" {
        let gateway = [
            (
                "APP_KEY_SEED",
                None,
                Some(Generate::Hex32),
                None,
                "The apps' API key is derived from it",
            ),
            (
                "APP_TENANT",
                Some("Gateway: the apps' tenant ID"),
                None,
                None,
                "Tenant of the apps' API key; no key is issued while empty",
            ),
            (
                "APP_ALLOWED_IPS",
                Some("Gateway: IPs the apps call from"),
                None,
                None,
                "IPs/CIDRs the apps' API key works from, comma separated; no key while empty",
            ),
            (
                "GW_PROXY__TRUSTED_PROXIES",
                None,
                None,
                Some("172.16.0.0/12,192.168.0.0/16"),
                "Reverse proxies in front of the gateway (a route's, seen from Docker's networks): their X-Forwarded-For is the client address",
            ),
        ];
        for (name, ask, generate, default, description) in gateway {
            if kept(name) || declared(name).is_some() || env.contains_key(name) {
                continue;
            }
            let var = EnvVar {
                name: name.to_owned(),
                secret: generate.is_some(),
                generate,
                default: default.map(str::to_owned),
                ask: ask.map(str::to_owned),
                description: Some(description.to_owned()),
                ..Default::default()
            };
            set(&mut w, &mut env, var, "read by the gw-seed hook".to_owned());
        }
    }
    w.asked.retain(|n| !env.contains_key(n));
    db_hints(&mut w, service, spec, providers, keep);
    for n in w
        .asked
        .iter()
        .filter(|n| looks_like_queue(n) && !is_queue(n))
    {
        w.hints.push(format!(
            "{n}: looks like a queue setting ikit doesn't recognise, so {service} gets no queue; name it `<NAME>_QUEUE_URL` or `<NAME>_QUEUE_NAME`, or set it"
        ));
    }
    if spec.ports.is_empty() {
        let repo = image.split(['@', ':']).next().unwrap_or("");
        let last = repo.rsplit('/').next().unwrap_or(repo);
        let known = match last {
            _ if ikit_core::SqlEngine::detect(last) == Some(ikit_core::SqlEngine::Postgres) => {
                Some((5432, "postgres"))
            }
            "valkey" | "redis" | "redis-stack-server" => Some((6379, last)),
            "mysql" | "mariadb" => Some((3306, last)),
            "mongo" => Some((27017, "mongo")),
            "rabbitmq" => Some((5672, "amqp")),
            _ => None,
        };
        if let Some((container, name)) = known {
            w.ports.push(Port {
                container,
                name: Some(name.to_owned()),
                protocol: Default::default(),
                public: false,
            });
            w.set.push(Wired {
                name: format!("port {container}"),
                how: format!("{last}'s standard port"),
            });
        }
    }
    deps.sort_unstable();
    deps.dedup();
    w.depends_on = deps
        .into_iter()
        .filter(|d| !spec.depends_on.iter().any(|x| x.name == *d))
        .map(|d| Dependency {
            name: d.to_owned(),
            constraint: VersionConstraint::Latest,
        })
        .collect();
    w.env = env.into_values().collect();
    w
}

/// The `create-service-dbs` script ikit adds to an org the first time a service gets its own
/// database, so the role and database exist before the service starts.
const CREATE_SERVICE_DBS: &str = include_str!("../seeds/create-service-dbs.sh");

/// Checksums of earlier `create-service-dbs` seeds. An org still holding one unchanged gets
/// the current one; a copy someone edited is left alone.
const OLD_CREATE_SERVICE_DBS: &[&str] = &[
    "7653d25c5b4b52fb04f1c723db233157f560d2f169155d78b33d6eecf52d4621",
    "82a802b30e37241f83ce18736953d67f6ff51968341a81c20f4115a691631962",
];

/// What `ikit registry wire` did (or would do) to one service.
#[derive(Debug, Clone, Serialize)]
pub struct WireReport {
    pub service: String,
    /// Versions changed, newest first.
    pub versions: Vec<String>,
    pub set: Vec<Wired>,
    pub asked: Vec<String>,
    pub hints: Vec<String>,
    /// Vars ikit leaves as they are (`--keep`, kept in the registry), newest version.
    pub kept: Vec<String>,
    /// Workload services running a changed version.
    pub affected: Vec<String>,
    /// Set when the org got the `create-service-dbs` script.
    pub script_added: bool,
    pub dry_run: bool,
}

impl App {
    /// Has ikit set the values of `service` (every version) it can supply itself. `keep`
    /// leaves vars asked. With `dry_run`, only says what would change.
    pub async fn registry_wire(
        &self,
        service: &str,
        keep: &[String],
        dry_run: bool,
    ) -> Result<WireReport> {
        self.registry_wire_including(service, keep, &[], &[], dry_run)
            .await
    }

    /// [`Self::registry_wire`], also wiring the optional vars `include` names (see
    /// [`plan_including`]). `keep` is kept in the registry (each var's `keep`), so a later
    /// wiring leaves them too; `unkeep` lets ikit set them again.
    pub async fn registry_wire_including(
        &self,
        service: &str,
        keep: &[String],
        include: &[String],
        unkeep: &[String],
        dry_run: bool,
    ) -> Result<WireReport> {
        let registry = self.store.registry().list().await?;
        let entry = registry
            .iter()
            .find(|e| e.service.name == service)
            .ok_or_else(|| AppError::NotFound(format!("registry service `{service}`")))?;
        let providers = Providers::of(&registry);
        let mut report = WireReport {
            service: service.to_owned(),
            versions: vec![],
            set: vec![],
            asked: vec![],
            hints: vec![],
            kept: vec![],
            affected: vec![],
            script_added: false,
            dry_run,
        };
        let mut planned = Vec::new();
        for (i, v) in entry.versions.iter().enumerate() {
            // Left alone: named now, or kept from an earlier wiring, unless let go.
            let declared = |n: &str| v.spec.env_var(n).is_some();
            let effective: Vec<String> = keep
                .iter()
                .filter(|n| declared(n))
                .cloned()
                .chain(v.spec.env.iter().filter(|e| e.keep).map(|e| e.name.clone()))
                .filter(|n| !unkeep.contains(n))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let marks: Vec<(String, bool)> = v
                .spec
                .env
                .iter()
                .filter_map(|e| {
                    let on = effective.contains(&e.name);
                    (on != e.keep).then(|| (e.name.clone(), on))
                })
                .collect();
            let w = plan_including(
                service,
                entry.service.category,
                &v.image,
                &v.spec,
                &providers,
                &effective,
                include,
            );
            if i == 0 {
                // Report the newest version's view.
                report.set = w.set.clone();
                report.asked = w.asked.clone();
                report.hints = w.hints.clone();
                report.kept = effective.clone();
            }
            if !w.is_empty() || !marks.is_empty() {
                report.versions.push(v.version.to_string());
                planned.push((v.version.clone(), w, marks));
            }
        }
        let database = planned.iter().any(|(_, w, _)| w.database);
        if dry_run {
            return Ok(report);
        }
        for (version, w, marks) in planned {
            let changes = VersionChanges {
                env: w.env,
                depends_on: w.depends_on,
                ports: w.ports,
                needs: w.needs,
                keep: marks,
                ..Default::default()
            };
            let done = self
                .registry_version_update(service, &version, changes)
                .await?;
            report.affected.extend(done.affected);
        }
        report.script_added = self.ensure_service_dbs_script(database).await?;
        Ok(report)
    }

    /// Adds `create-service-dbs` when `add` and the org lacks it, and replaces an unchanged
    /// earlier version. Whether it wrote the script.
    pub(crate) async fn ensure_service_dbs_script(&self, add: bool) -> Result<bool> {
        let write = match self.script_show("create-service-dbs").await {
            Ok(s) => OLD_CREATE_SERVICE_DBS.contains(&s.checksum.as_str()),
            Err(AppError::NotFound(_)) => add,
            Err(e) => return Err(e),
        };
        if !write {
            return Ok(false);
        }
        let dir = tempfile::tempdir().map_err(|e| AppError::Invalid(e.to_string()))?;
        let file = dir.path().join("create-service-dbs.sh");
        std::fs::write(&file, CREATE_SERVICE_DBS)
            .map_err(|e| AppError::Invalid(format!("writing {}: {e}", file.display())))?;
        self.script_add(ScriptAddRequest {
            file,
            name: None,
            runs_on: None,
            interpreter: None,
            description: None,
            params: Default::default(),
        })
        .await?;
        Ok(true)
    }

    /// When `added` is a service others' values are built from (the org's postgres, Redis or
    /// RabbitMQ), wires every other service it lets ikit set more of: a service added
    /// before its database still gets its own database user. Only values still asked change.
    pub async fn registry_wire_dependents(&self, added: &str) -> Result<Vec<WireReport>> {
        let registry = self.store.registry().list().await?;
        let p = Providers::of(&registry);
        if ![&p.postgres, &p.kv, &p.amqp]
            .iter()
            .any(|x| x.as_deref() == Some(added))
        {
            return Ok(vec![]);
        }
        let mut reports = Vec::new();
        for e in registry.iter().filter(|e| e.service.name != added) {
            let name = &e.service.name;
            if !self
                .registry_wire(name, &[], true)
                .await?
                .versions
                .is_empty()
            {
                reports.push(self.registry_wire(name, &[], false).await?);
            }
        }
        Ok(reports)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(yaml: &str) -> ServiceSpec {
        serde_yaml_ng::from_str(yaml).unwrap()
    }

    #[test]
    fn an_optional_database_url_named_in_include_gets_its_own_database_user() {
        let s = ServiceSpec {
            env: vec![EnvVar {
                name: "HAWK_DATABASE_URL".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        // Optional: left alone unless named.
        let w = plan(
            "freightflow-hawkd",
            Category::App,
            "h:1",
            &s,
            &providers(),
            &[],
        );
        assert!(w.set.is_empty());
        let w = plan_including(
            "freightflow-hawkd",
            Category::App,
            "h:1",
            &s,
            &providers(),
            &[],
            &["HAWK_DATABASE_URL".into()],
        );
        let set: Vec<&str> = w.set.iter().map(|x| x.name.as_str()).collect();
        assert!(set.contains(&"HAWK_DATABASE_URL"), "{set:?}");
        assert!(w.database, "create-service-dbs makes its database");
        let env = |n: &str| w.env.iter().find(|e| e.name == n).cloned().unwrap();
        assert_eq!(env("DB_NAME").default.as_deref(), Some("freightflow_hawkd"));
        assert_eq!(
            env("DB_USER").default.as_deref(),
            Some("freightflow_hawkd_app")
        );
        assert!(env("DB_PASSWORD").generate.is_some());
        assert!(
            env("HAWK_DATABASE_URL")
                .from
                .unwrap()
                .contains("{{env.DB_USER}}:{{env.DB_PASSWORD}}")
        );
    }

    #[test]
    fn several_postgres_in_the_registry_say_how_to_pick() {
        let s = spec("env:\n  - {name: DATABASE_URL, required: true}\n");
        let p = Providers {
            postgres_others: vec!["maps-db".into()],
            ..providers()
        };
        let w = plan("authrs", Category::App, "a:1", &s, &p, &[]);
        assert!(
            w.hints
                .iter()
                .any(|h| h.contains("maps-db") && h.contains("ikit svc db authrs")),
            "{:?}",
            w.hints
        );
        let w = plan("authrs", Category::App, "a:1", &s, &providers(), &[]);
        assert!(w.hints.iter().all(|h| !h.contains("ikit svc db")));
    }

    fn providers() -> Providers {
        Providers {
            postgres: Some("postgres".into()),
            postgres_others: vec![],
            kv: Some("valkey".into()),
            amqp: Some("rabbitmq".into()),
            frontend: Some("dwigital-shell".into()),
            fronts: vec!["dwigital-shell".into()],
            services: ["authrs", "sim", "sim-worker-1", "decision-hub"]
                .map(String::from)
                .to_vec(),
            databases: ["authrs", "sim", "sim-worker-1"].map(String::from).to_vec(),
            storage: ["sim", "sim-worker-1"].map(String::from).to_vec(),
            portless: vec!["launchpad".into()],
        }
    }

    #[test]
    fn a_worker_shares_its_services_database_and_siblings_are_addressed() {
        let s = spec(
            "env:\n  - {name: DATABASE_URL, required: true}\n  - {name: AUTHRS_URL, required: true}\n  - {name: DECISION_HUB_URL, required: true}\n",
        );
        let w = plan("sim-worker-1", Category::App, "w:1", &s, &providers(), &[]);
        let by = |n: &str| w.env.iter().find(|e| e.name == n).unwrap();
        assert_eq!(by("DB_NAME").default.as_deref(), Some("sim"));
        assert_eq!(by("DB_USER").default.as_deref(), Some("sim_app"));
        assert_eq!(
            by("DB_PASSWORD").from.as_deref(),
            Some("service:sim.env.DB_PASSWORD")
        );
        assert!(!w.database);
        assert_eq!(
            by("AUTHRS_URL").from.as_deref(),
            Some("service:authrs.internal_url")
        );
        assert_eq!(
            by("DECISION_HUB_URL").from.as_deref(),
            Some("service:decision-hub.internal_url")
        );
        assert!(w.asked.is_empty(), "{:?}", w.asked);
        let s = spec("env:\n  - {name: LAUNCHPAD_URL, required: true}\n");
        let w = plan("x", Category::App, "x:1", &s, &providers(), &[]);
        assert_eq!(w.asked, ["LAUNCHPAD_URL"]);
        assert!(
            w.hints[0].contains("launchpad declares no port"),
            "{:?}",
            w.hints
        );
        // config-style names (`DH_DATABASE__URL`) are database URLs too.
        let s = spec(
            "env:\n  - {name: DH_DATABASE__URL, required: true}\n  - {name: GW_SECURITY__KEY_PEPPER, required: true, secret: true}\n",
        );
        let w = plan("decision-hub", Category::App, "d:1", &s, &providers(), &[]);
        let set: Vec<_> = w.set.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            set,
            [
                "DH_DATABASE__URL",
                "GW_SECURITY__KEY_PEPPER",
                "DB_NAME",
                "DB_USER",
                "DB_PASSWORD"
            ]
        );
        let pepper = w
            .env
            .iter()
            .find(|e| e.name == "GW_SECURITY__KEY_PEPPER")
            .unwrap();
        assert_eq!(pepper.generate, Some(Generate::Base64_32));
    }

    /// authrs as a pasted `.env` declares it: every blank value required.
    const AUTHRS: &str = "env:
  - {name: DATABASE_URL, required: true}
  - {name: REDIS_URL, required: true}
  - {name: FRONTEND_URL, required: true}
  - {name: KV_STORE_ENCRYPTION_KEY, required: true, secret: true}
  - {name: SMTP_PASS, required: true, secret: true}
  - {name: RUST_LOG, default: info}
";

    #[test]
    fn an_app_gets_its_database_cache_keys_and_frontend_from_ikit() {
        let w = plan(
            "authrs",
            Category::App,
            "ghcr.io/x/authrs:1",
            &spec(AUTHRS),
            &providers(),
            &[],
        );
        let by = |n: &str| w.env.iter().find(|e| e.name == n).unwrap();
        assert_eq!(
            by("DATABASE_URL").from.as_deref(),
            Some(
                "template:postgresql://{{env.DB_USER}}:{{env.DB_PASSWORD}}@{{service:postgres.host}}:{{service:postgres.port}}/{{env.DB_NAME}}"
            )
        );
        assert!(by("DATABASE_URL").secret && !by("DATABASE_URL").required);
        assert_eq!(by("DB_NAME").default.as_deref(), Some("authrs"));
        assert_eq!(by("DB_USER").default.as_deref(), Some("authrs_app"));
        assert_eq!(by("DB_PASSWORD").generate, Some(Generate::Password));
        assert_eq!(
            by("REDIS_URL").from.as_deref(),
            Some("template:redis://{{service:valkey.host}}:{{service:valkey.port}}")
        );
        assert_eq!(
            by("KV_STORE_ENCRYPTION_KEY").generate,
            Some(Generate::Base64_32)
        );
        assert_eq!(
            by("FRONTEND_URL").from.as_deref(),
            Some("service:dwigital-shell.public_url")
        );
        assert_eq!(w.asked, ["SMTP_PASS"]);
        // The First login card's two values, for the seed-app hook.
        assert!(by("SEED_ADMIN_EMAIL").ask.is_some() && !by("SEED_ADMIN_EMAIL").needs_value());
        assert_eq!(by("SEED_ADMIN_PASSWORD").generate, Some(Generate::Password));
        assert!(by("SEED_ADMIN_PASSWORD").secret);
        assert!(w.database);
        let deps: Vec<_> = w.depends_on.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(deps, ["postgres", "valkey"]);
        // Every var it sets is one the form no longer asks for.
        let mut after = spec(AUTHRS);
        for e in &w.env {
            match after.env.iter_mut().find(|x| x.name == e.name) {
                Some(x) => *x = e.clone(),
                None => after.env.push(e.clone()),
            }
        }
        let asked: Vec<_> = after
            .env
            .iter()
            .filter(|e| e.needs_value())
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(asked, ["SMTP_PASS"]);
    }

    #[test]
    fn storage_values_come_from_a_bucket_and_queue_ikit_makes() {
        let s = spec(
            "env:\n  - {name: STORAGE_BUCKET, required: true}\n  - {name: AWS_ACCESS_KEY_ID, required: true}\n  - {name: AWS_SECRET_ACCESS_KEY, required: true, secret: true}\n  - {name: SQS_QUEUE_URL, required: true}\n  - {name: AWS_REGION, default: ap-south-1}\n",
        );
        let w = plan("sim", Category::App, "s:1", &s, &providers(), &[]);
        let names: Vec<_> = w.needs.iter().map(|n| (n.name.as_str(), n.api)).collect();
        assert_eq!(
            names,
            [
                ("assets", Some(ResourceApi::S3)),
                ("jobs", Some(ResourceApi::Sqs))
            ]
        );
        let by = |n: &str| w.env.iter().find(|e| e.name == n).unwrap();
        assert_eq!(
            by("STORAGE_BUCKET").from.as_deref(),
            Some("resource:assets.name")
        );
        assert_eq!(
            by("AWS_ACCESS_KEY_ID").from.as_deref(),
            Some("resource:assets.access_key_id")
        );
        assert!(by("AWS_ACCESS_KEY_ID").secret);
        assert_eq!(
            by("AWS_SECRET_ACCESS_KEY").from.as_deref(),
            Some("resource:assets.secret_access_key")
        );
        assert_eq!(
            by("SQS_QUEUE_URL").from.as_deref(),
            Some("resource:jobs.url")
        );
        // Its worker uses the same bucket and queue.
        let wk = plan("sim-worker-1", Category::App, "s:1", &s, &providers(), &[]);
        let uses: Vec<_> = wk.needs.iter().map(|n| n.uses.as_deref()).collect();
        assert_eq!(uses, [Some("sim.assets"), Some("sim.jobs")]);
        // A value with a default is left alone.
        assert!(w.env.iter().all(|e| e.name != "AWS_REGION"));
        assert!(w.asked.is_empty(), "{:?}", w.asked);
        // Config-style names, and keys without a bucket stay asked.
        let s = spec(
            "env:\n  - {name: MF_STORAGE__BUCKET, required: true}\n  - {name: MF_STORAGE__ACCESS_KEY_ID, required: true}\n",
        );
        let w = plan("mf", Category::App, "m:1", &s, &providers(), &[]);
        assert_eq!(w.set.len(), 2);
        let s = spec("env:\n  - {name: AWS_ACCESS_KEY_ID, required: true}\n");
        let w = plan("x", Category::App, "x:1", &s, &providers(), &[]);
        assert_eq!(w.asked, ["AWS_ACCESS_KEY_ID"]);
        assert!(w.needs.is_empty());
    }

    #[test]
    fn a_data_service_generates_its_own_password() {
        let s = spec(
            "env:\n  - {name: POSTGRES_USER, default: postgres}\n  - {name: POSTGRES_PASSWORD, required: true, secret: true}\n",
        );
        let w = plan(
            "postgres",
            Category::Data,
            "postgres:18.4",
            &s,
            &providers(),
            &[],
        );
        assert_eq!(w.env.len(), 1);
        assert_eq!(w.env[0].generate, Some(Generate::Password));
        assert_eq!(w.ports.len(), 1);
        assert_eq!(w.ports[0].container, 5432);
        assert!(w.depends_on.is_empty() && !w.database && w.asked.is_empty());
    }

    #[test]
    fn unsure_or_kept_values_stay_asked() {
        let s = spec(
            "env:\n  - {name: STRIPE_SECRET_KEY, required: true, secret: true}\n  - {name: PLATFORM_GW_KEY, required: true, secret: true}\n  - {name: SESSION_SECRET, required: true, secret: true}\n  - {name: REDIS_URL, required: true}\n",
        );
        let w = plan(
            "app",
            Category::App,
            "app:1",
            &s,
            &providers(),
            &["REDIS_URL".into()],
        );
        let set: Vec<_> = w.set.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(set, ["SESSION_SECRET"]);
        assert_eq!(
            w.asked,
            ["STRIPE_SECRET_KEY", "PLATFORM_GW_KEY", "REDIS_URL"]
        );
        // Without the org services, nothing is built from them.
        let w = plan(
            "authrs",
            Category::App,
            "a:1",
            &spec(AUTHRS),
            &Providers::default(),
            &[],
        );
        assert_eq!(
            w.asked,
            ["DATABASE_URL", "REDIS_URL", "FRONTEND_URL", "SMTP_PASS"]
        );
        assert!(!w.database);
    }

    #[test]
    fn jdbc_libpq_and_spring_names_get_the_services_own_user() {
        let s = spec(
            "env:\n  - {name: SPRING_DATASOURCE_URL, required: true}\n  - {name: SPRING_DATASOURCE_USERNAME, required: true}\n  - {name: SPRING_DATASOURCE_PASSWORD, required: true, secret: true}\n",
        );
        let w = plan("orders", Category::App, "o:1", &s, &providers(), &[]);
        let by = |n: &str| w.env.iter().find(|e| e.name == n).unwrap().clone();
        assert_eq!(
            by("SPRING_DATASOURCE_URL").from.as_deref(),
            Some(
                "template:jdbc:postgresql://{{service:postgres.host}}:{{service:postgres.port}}/{{env.DB_NAME}}"
            )
        );
        assert_eq!(
            by("SPRING_DATASOURCE_USERNAME").from.as_deref(),
            Some("template:{{env.DB_USER}}")
        );
        let pw = by("SPRING_DATASOURCE_PASSWORD");
        assert_eq!(pw.from.as_deref(), Some("template:{{env.DB_PASSWORD}}"));
        assert!(pw.secret);
        assert_eq!(by("DB_USER").default.as_deref(), Some("orders_app"));
        assert_eq!(by("DB_PASSWORD").generate, Some(Generate::Password));
        assert!(w.database);
        assert!(w.asked.is_empty(), "{:?}", w.asked);

        let s = spec(
            "env:\n  - {name: PGHOST, required: true}\n  - {name: PGPORT, required: true}\n  - {name: PGUSER, required: true}\n  - {name: PGPASSWORD, required: true, secret: true}\n  - {name: PGDATABASE, required: true}\n",
        );
        let w = plan("billing", Category::App, "b:1", &s, &providers(), &[]);
        let by = |n: &str| w.env.iter().find(|e| e.name == n).unwrap().clone();
        assert_eq!(by("PGHOST").from.as_deref(), Some("service:postgres.host"));
        assert_eq!(by("PGPORT").from.as_deref(), Some("service:postgres.port"));
        assert_eq!(
            by("PGDATABASE").from.as_deref(),
            Some("template:{{env.DB_NAME}}")
        );
        assert_eq!(by("DB_NAME").default.as_deref(), Some("billing"));
        assert!(w.database);
        // JDBC_DATABASE_URL ends like a postgres URL but is JDBC.
        let s = spec("env:\n  - {name: JDBC_DATABASE_URL, required: true}\n");
        let w = plan("x", Category::App, "x:1", &s, &providers(), &[]);
        let jdbc = w
            .env
            .iter()
            .find(|e| e.name == "JDBC_DATABASE_URL")
            .unwrap();
        assert!(
            jdbc.from.as_deref().unwrap().starts_with("template:jdbc:"),
            "{jdbc:?}"
        );
    }

    #[test]
    fn a_database_setting_left_alone_says_why() {
        let s = spec(
            "env:\n  - {name: DATABASE_URL, default: 'postgres://u:p@localhost/x'}\n  - {name: DB_PORT, default: '5432'}\n  - {name: POSTGRES_CONN, required: true}\n",
        );
        let w = plan("app", Category::App, "a:1", &s, &providers(), &[]);
        assert!(!w.database);
        assert_eq!(w.hints.len(), 2, "{:?}", w.hints);
        assert!(
            w.hints
                .iter()
                .any(|h| h.starts_with("POSTGRES_CONN: looks like a database setting"))
        );
        assert!(
            w.hints
                .iter()
                .any(|h| h.starts_with("DATABASE_URL: has a fixed default"))
        );
        assert!(
            !w.hints.iter().any(|h| h.contains("p@localhost")),
            "a default may hold a password"
        );

        let s = spec("env:\n  - {name: DATABASE_URL, required: true}\n");
        let w = plan(
            "app",
            Category::App,
            "a:1",
            &s,
            &providers(),
            &["DATABASE_URL".into()],
        );
        assert_eq!(
            w.hints,
            ["DATABASE_URL: kept, so ikit makes app no database user"]
        );
        let w = plan("app", Category::App, "a:1", &s, &Providers::default(), &[]);
        assert!(
            w.hints[0].starts_with("DATABASE_URL: no postgres in the registry yet"),
            "{:?}",
            w.hints
        );
    }

    #[test]
    fn queue_names_beyond_sqs_get_a_queue_and_other_brokers_dont() {
        let s = spec(
            "env:\n  - {name: JOBS_QUEUE_URL, required: true}\n  - {name: EVENTS_QUEUE_NAME, required: true}\n  - {name: CELERY_QUEUE_URL, required: true}\n  - {name: QUEUE_TIMEOUT_QUEUES, required: true}\n",
        );
        let w = plan("orders", Category::App, "o:1", &s, &providers(), &[]);
        let by = |n: &str| w.env.iter().find(|e| e.name == n).map(|e| e.from.clone());
        assert_eq!(by("JOBS_QUEUE_URL"), Some(Some("resource:jobs.url".into())));
        assert_eq!(
            by("EVENTS_QUEUE_NAME"),
            Some(Some("resource:jobs.name".into()))
        );
        assert!(w.needs.iter().any(|n| n.name == "jobs"), "{:?}", w.needs);
        assert!(!w.needs.iter().any(|n| n.name == "assets"));
        // Celery's broker queue isn't SQS: asked, and no hint (it names another broker).
        assert!(w.asked.contains(&"CELERY_QUEUE_URL".to_owned()));
        assert!(
            !w.hints.iter().any(|h| h.starts_with("CELERY_QUEUE_URL")),
            "{:?}",
            w.hints
        );
        assert!(
            w.hints
                .iter()
                .any(|h| h.starts_with("QUEUE_TIMEOUT_QUEUES: looks like a queue setting")),
            "{:?}",
            w.hints
        );
    }

    #[test]
    fn no_database_user_without_a_postgres() {
        // A data image's password matches a database part; with no postgres, no user is made.
        let s = spec(
            "env:\n  - {name: SPRING_DATASOURCE_PASSWORD, required: true, secret: true}\n  - {name: ORDERS_DB_CONN, required: true}\n",
        );
        let w = plan(
            "cache",
            Category::Data,
            "postgres:16",
            &s,
            &Providers::default(),
            &[],
        );
        assert!(!w.database);
        assert!(!w.env.iter().any(|e| e.name == "DB_USER"), "{:?}", w.env);
        assert!(
            w.hints
                .iter()
                .any(|h| h.starts_with("ORDERS_DB_CONN: looks like")),
            "{:?}",
            w.hints
        );
    }

    fn app_def(name: &str) -> ikit_core::registry::ServiceDef {
        ikit_core::registry::ServiceDef {
            name: name.into(),
            display_name: None,
            description: None,
            category: Category::App,
            tags: vec![],
            owner: None,
            homepage: None,
            icon: None,
            versions: vec![ikit_core::registry::VersionDef::new(
                semver::Version::new(1, 0, 0),
                format!("ghcr.io/x/{name}:1"),
                spec("env:\n  - {name: DATABASE_URL, required: true}\n"),
            )],
        }
    }

    #[tokio::test]
    async fn a_ruled_out_var_stays_asked_when_wired_again_until_let_go() {
        let (_dir, app, _) = crate::testing::app().await;
        let have_pg = app
            .registry_list(&Default::default())
            .await
            .unwrap()
            .iter()
            .any(|e| e.service.name == "postgres");
        if !have_pg {
            let mut pg = app_def("postgres");
            pg.category = Category::Data;
            pg.versions = vec![ikit_core::registry::VersionDef::new(
                semver::Version::new(17, 0, 0),
                "postgres:17".into(),
                spec("ports:\n  - {container: 5432}\n"),
            )];
            app.registry_add(pg).await.unwrap();
        }
        app.registry_add(app_def("orders")).await.unwrap();
        let wired = |r: &WireReport| r.set.iter().any(|w| w.name == "DATABASE_URL");
        // Ruled out: nothing set, and the registry remembers it.
        let r = app
            .registry_wire("orders", &["DATABASE_URL".into()], false)
            .await
            .unwrap();
        assert!(!wired(&r) && r.kept == ["DATABASE_URL"], "{r:?}");
        async fn var(app: &App) -> EnvVar {
            let e = app.registry_show("orders").await.unwrap();
            e.versions[0].spec.env_var("DATABASE_URL").cloned().unwrap()
        }
        let v = var(&app).await;
        assert!(v.keep && v.from.is_none());
        // Wired again (by hand, or when a provider is added): still left alone.
        let r = app.registry_wire("orders", &[], true).await.unwrap();
        assert!(!wired(&r) && r.kept == ["DATABASE_URL"]);
        // Let go: ikit builds it.
        let r = app
            .registry_wire_including("orders", &[], &[], &["DATABASE_URL".into()], false)
            .await
            .unwrap();
        assert!(wired(&r) && r.kept.is_empty(), "{r:?}");
        let v = var(&app).await;
        assert!(!v.keep && v.from.is_some());
    }

    #[tokio::test]
    async fn a_service_running_before_its_database_is_wired_gets_a_password() {
        use ikit_core::Connection;
        let (_dir, app, _) = crate::testing::app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.registry_add(app_def("orders")).await.unwrap();
        // In a workload before it is wired: it gives DATABASE_URL by hand.
        app.services_add(
            wl,
            vec![crate::ServiceRequest {
                name: None,
                registry: "orders".into(),
                constraint: "*".parse().unwrap(),
                group: Category::App,
                env: [("DATABASE_URL".to_owned(), "postgres://x".to_owned())].into(),
                backends: vec![],
            }],
        )
        .await
        .unwrap();
        // Not a provider: nothing else is wired.
        assert!(
            app.registry_wire_dependents("orders")
                .await
                .unwrap()
                .is_empty()
        );
        let reports = app.registry_wire_dependents("postgres").await.unwrap();
        let orders = reports
            .iter()
            .find(|r| r.service == "orders")
            .expect("wired");
        assert!(orders.set.iter().any(|w| w.name == "DB_PASSWORD"));
        assert!(orders.script_added || app.script_show("create-service-dbs").await.is_ok());
        // The running service got its generated password when the version changed in place.
        let (svc, _) = app.service_show(wl, "orders").await.unwrap();
        assert!(
            svc.secret_env.contains(&"DB_PASSWORD".to_owned()),
            "{:?}",
            svc.secret_env
        );
        assert!(app.fill_missing_generated(wl).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unchanged_old_script_is_replaced_an_edited_one_kept() {
        let (dir, app, _) = crate::testing::app().await;
        let add = |body: &str| {
            let file = dir.path().join("create-service-dbs.sh");
            std::fs::write(&file, body).unwrap();
            ScriptAddRequest {
                file,
                name: None,
                runs_on: None,
                interpreter: None,
                description: None,
                params: Default::default(),
            }
        };
        assert!(
            !app.ensure_service_dbs_script(false).await.unwrap(),
            "not added unasked"
        );
        // Each earlier seed, at the commit before it changed.
        for (i, rev) in ["9923cc8", "a7a827f"].into_iter().enumerate() {
            let old = std::process::Command::new("git")
                .args([
                    "show",
                    &format!("{rev}:crates/ikit-app/seeds/create-service-dbs.sh"),
                ])
                .output()
                .ok()
                .filter(|o| o.status.success());
            let Some(old) = old else { continue };
            app.script_add(add(&String::from_utf8(old.stdout).unwrap()))
                .await
                .unwrap();
            let s = app.script_show("create-service-dbs").await.unwrap();
            assert_eq!(s.checksum, OLD_CREATE_SERVICE_DBS[i]);
            assert!(app.ensure_service_dbs_script(false).await.unwrap());
            let s = app.script_show("create-service-dbs").await.unwrap();
            assert_eq!(s.body, CREATE_SERVICE_DBS);
        }
        app.script_add(add(
            &CREATE_SERVICE_DBS.replace("timeout: 300", "timeout: 600")
        ))
        .await
        .unwrap();
        assert!(
            !app.ensure_service_dbs_script(true).await.unwrap(),
            "edited: kept"
        );
    }
}
