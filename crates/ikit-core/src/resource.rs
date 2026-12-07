//! Resources a service needs besides its container (a bucket, a queue), the backends that
//! provide them, and what ikit has created or adopted for each workload.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

string_enum! {
    "resource kind",
    pub enum ResourceKind {
        Bucket => "bucket",
        Queue => "queue",
    }
}

string_enum! {
    "resource API",
    /// The wire protocol a service's code speaks to a resource. Any backend that speaks it
    /// can provide the resource.
    pub enum ResourceApi {
        /// S3 and S3-compatible stores (MinIO, RustFS, Garage, R2).
        S3 => "s3",
        /// SQS and SQS-compatible queues (ElasticMQ).
        Sqs => "sqs",
        /// AMQP 0-9-1 queues (RabbitMQ, Amazon MQ, CloudAMQP).
        Amqp => "amqp",
    }
}

string_enum! {
    "resource provider",
    /// How a backend creates resources.
    pub enum ResourceProvider {
        /// The AWS APIs, or a compatible server at the backend's `endpoint`.
        Aws => "aws",
    }
}

string_enum! {
    "resource origin",
    pub enum ResourceOrigin {
        /// ikit created it, and may delete it.
        Created => "created",
        /// It existed before; ikit only forgets it.
        Adopted => "adopted",
    }
}

string_enum! {
    "resource status",
    pub enum ResourceStatus {
        /// Recorded; created on the next apply.
        Pending => "pending",
        /// Exists at the backend.
        Ready => "ready",
    }
}

impl ResourceApi {
    /// The kind of resource this API provides.
    pub fn kind(self) -> ResourceKind {
        match self {
            ResourceApi::S3 => ResourceKind::Bucket,
            ResourceApi::Sqs | ResourceApi::Amqp => ResourceKind::Queue,
        }
    }

    /// Fields a `resource:<name>.<field>` reference can read, and whether each is secret.
    /// Every API has `api`, `name`, `url` and `endpoint`, so a service that speaks several
    /// can read those whichever it got.
    pub fn fields(self) -> &'static [(&'static str, bool)] {
        match self {
            ResourceApi::S3 => &[
                ("api", false),
                ("name", false),
                ("arn", false),
                ("url", false),
                ("region", false),
                ("endpoint", false),
                ("access_key_id", true),
                ("secret_access_key", true),
            ],
            ResourceApi::Sqs => &[
                ("api", false),
                ("name", false),
                ("url", false),
                ("arn", false),
                ("dlq_url", false),
                ("region", false),
                ("endpoint", false),
                ("access_key_id", true),
                ("secret_access_key", true),
            ],
            // `url` carries the user and password: amqp://user:pass@host:5672/vhost.
            ResourceApi::Amqp => &[
                ("api", false),
                ("name", false),
                ("vhost", false),
                ("endpoint", false),
                ("url", true),
            ],
        }
    }

    /// Whether `field` is one of [`fields`](Self::fields), and if so whether it is secret.
    pub fn field(self, field: &str) -> Option<bool> {
        self.fields()
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, secret)| *secret)
    }
}

/// A resource a registry version needs: its own (`api`), or another service's (`use`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Need {
    /// Local to the service, e.g. `assets`; env vars refer to it as `resource:assets.<field>`.
    pub name: String,
    /// Optional, implied by `api`; checked against it when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ResourceKind>,
    /// The one API the service's code speaks; shorthand for `apis: [<api>]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<ResourceApi>,
    /// Every API the service's code speaks, in order of preference, e.g. `[sqs, amqp]`. Each
    /// workload service picks one through the backend it puts the resource on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apis: Vec<ResourceApi>,
    /// `<service>.<resource>`: share a resource another service in the workload declares.
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    pub uses: Option<String>,
    #[serde(default, skip_serializing_if = "NeedOptions::is_empty")]
    pub options: NeedOptions,
}

/// Settings ikit applies when it creates the resource.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NeedOptions {
    /// Queue: seconds a received message stays hidden from other consumers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility_timeout: Option<u32>,
    /// Queue: seconds a message is kept (SQS: 60 to 1209600).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<u32>,
    /// Queue: move messages received this many times to `<queue>-dlq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_letter: Option<DeadLetter>,
    /// Bucket: keep old versions of overwritten and deleted objects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub versioning: bool,
}

impl NeedOptions {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeadLetter {
    pub max_receive: u32,
}

impl Need {
    /// A need of the service's own, written as `api:` when it speaks one API.
    pub fn own(name: &str, apis: Vec<ResourceApi>, options: NeedOptions) -> Need {
        let (api, apis) = match apis.as_slice() {
            [one] => (Some(*one), Vec::new()),
            _ => (None, apis),
        };
        Need {
            name: name.to_owned(),
            kind: None,
            api,
            apis,
            uses: None,
            options,
        }
    }

    /// The service and resource a `use` need points at.
    pub fn used(&self) -> Option<(&str, &str)> {
        self.uses.as_deref().and_then(|u| u.split_once('.'))
    }

    /// The APIs the service's code speaks for its own resource, in order of preference;
    /// empty for a `use` need.
    pub fn apis(&self) -> Vec<ResourceApi> {
        match self.api {
            Some(api) => vec![api],
            None => self.apis.clone(),
        }
    }

    /// Whether a backend providing `api` can serve this need.
    pub fn speaks(&self, api: ResourceApi) -> bool {
        self.apis().contains(&api)
    }

    /// What the need is, as the CLI shows it: `sqs|amqp`.
    pub fn apis_label(&self) -> String {
        self.apis()
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join("|")
    }

    pub fn validate(&self) -> Result<(), String> {
        if !crate::is_slug(&self.name) {
            return Err(format!(
                "invalid resource name `{}`: use {}",
                self.name,
                crate::SLUG_RULE
            ));
        }
        if self.api.is_some() && !self.apis.is_empty() {
            return Err(format!(
                "resource `{}` has both `api` and `apis`; use `apis` for several",
                self.name
            ));
        }
        let apis = self.apis();
        match (&self.uses, apis.first()) {
            (Some(u), None) => {
                let ok = u
                    .split_once('.')
                    .is_some_and(|(s, r)| crate::is_slug(s) && crate::is_slug(r));
                if !ok {
                    return Err(format!(
                        "resource `{}`: `use` must be <service>.<resource>, not `{u}`",
                        self.name
                    ));
                }
                if self.kind.is_some() || !self.options.is_empty() {
                    return Err(format!(
                        "resource `{}` uses `{u}`; its kind and options come from there",
                        self.name
                    ));
                }
            }
            (None, Some(&first)) => {
                let kind = first.kind();
                for (i, api) in apis.iter().enumerate() {
                    if apis[..i].contains(api) {
                        return Err(format!("resource `{}` lists {api} twice", self.name));
                    }
                    if api.kind() != kind {
                        return Err(format!(
                            "resource `{}`: {first} provides a {kind} and {api} a {}; one resource is one kind",
                            self.name,
                            api.kind()
                        ));
                    }
                }
                if let Some(k) = self.kind
                    && k != kind
                {
                    return Err(format!(
                        "resource `{}`: api {first} provides a {kind}, not a {k}",
                        self.name
                    ));
                }
                let o = &self.options;
                let queue_only = o.visibility_timeout.is_some()
                    || o.retention.is_some()
                    || o.dead_letter.is_some();
                match kind {
                    ResourceKind::Bucket if queue_only => {
                        return Err(format!(
                            "resource `{}` is a bucket; visibility_timeout, retention and dead_letter are queue options",
                            self.name
                        ));
                    }
                    ResourceKind::Queue if o.versioning => {
                        return Err(format!(
                            "resource `{}` is a queue; versioning is a bucket option",
                            self.name
                        ));
                    }
                    _ => {}
                }
                if o.dead_letter.as_ref().is_some_and(|d| d.max_receive == 0) {
                    return Err(format!(
                        "resource `{}`: dead_letter.max_receive must be at least 1",
                        self.name
                    ));
                }
            }
            (Some(_), Some(_)) => {
                return Err(format!(
                    "resource `{}` has both an api and `use`; pick one",
                    self.name
                ));
            }
            (None, None) => {
                return Err(format!(
                    "resource `{}` needs `api` (s3, sqs, amqp), `apis: [..]`, or `use: <service>.<resource>`",
                    self.name
                ));
            }
        }
        Ok(())
    }
}

/// Parses `resource:<name>.<field>`; `None` for references to something else.
pub fn parse_reference(reference: &str) -> Option<Result<(&str, &str), String>> {
    let rest = reference.strip_prefix("resource:")?;
    Some(
        rest.split_once('.')
            .filter(|(n, f)| !n.is_empty() && !f.is_empty())
            .ok_or_else(|| format!("reference `{reference}` must be resource:<name>.<field>")),
    )
}

/// Settings of a backend that are not secrets. Credentials come from its profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendOptions {
    /// Default: the profile's region, else us-east-1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// A compatible server instead of AWS, e.g. `http://minio.lan:9000`. Services get it as
    /// the `endpoint` field, so it must be reachable from the target too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Give each service an IAM user and key of its own instead of the profile's keys.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub per_service_keys: bool,
    /// ARN of the permissions boundary every IAM user ikit creates carries. Required with
    /// `per_service_keys`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<String>,
}

/// An org-level place that provides one API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Backend {
    pub id: i64,
    pub name: String,
    pub api: ResourceApi,
    pub provider: ResourceProvider,
    /// An `aws` profile with credentials; `None` uses the environment.
    pub profile: Option<String>,
    pub options: BackendOptions,
    pub created_at: DateTime<Utc>,
}

/// Which backend provides an API for workloads in an env.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Binding {
    pub env: String,
    pub api: ResourceApi,
    pub backend: String,
}

/// A resource of one service in a workload, as recorded in the state database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resource {
    pub id: i64,
    pub workload: String,
    pub service: String,
    pub name: String,
    pub api: ResourceApi,
    /// Set by `ikit res bind`, or by the first apply from the env's binding.
    pub backend: Option<String>,
    /// Bucket or queue name at the backend.
    pub external_id: String,
    /// Non-secret fields known once it exists (url, arn, dlq_url, …).
    pub outputs: BTreeMap<String, String>,
    pub origin: ResourceOrigin,
    pub status: ResourceStatus,
    /// Its service was removed, or it was replaced; kept until `ikit res rm`.
    pub orphaned: bool,
    /// The resource that took its place when its service's need was put on another backend.
    /// A replaced resource is orphaned too, and no longer what `<service>.<name>` means.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Resource {
    /// Whether it is what `<service>.<name>` means now, rather than one it replaced.
    pub fn is_current(&self) -> bool {
        self.replaced_by.is_none()
    }

    pub fn kind(&self) -> ResourceKind {
        self.api.kind()
    }

    /// `<service>.<name>`, as the CLI names it.
    pub fn address(&self) -> String {
        format!("{}.{}", self.service, self.name)
    }
}

/// An IAM user ikit created for one workload service, and its current access key. The
/// secret half lives in the org's secret store, never here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub id: i64,
    pub workload: String,
    pub service: String,
    /// The provisioning profile it was created with (`""`: the environment's credentials).
    pub profile: String,
    /// AWS account ID, once created.
    pub account: Option<String>,
    pub user_name: String,
    pub user_arn: Option<String>,
    pub access_key_id: Option<String>,
    /// A key being rotated out; deleted after the next successful apply.
    pub retiring_key_id: Option<String>,
    /// Resources (`<service>.<resource>`) the user's policy covers, as last applied.
    pub covers: Vec<String>,
    pub status: ResourceStatus,
    pub orphaned: bool,
    pub created_at: DateTime<Utc>,
    pub rotated_at: Option<DateTime<Utc>>,
}

/// IAM user names: `<workload>-<service>`, at most 64 characters; a longer one is cut and
/// ends in a short hash of the full name so it stays unique.
pub fn identity_user_name(workload: &str, service: &str, hash: impl Fn(&str) -> String) -> String {
    let full = format!("{workload}-{service}");
    if full.len() <= 64 {
        return full;
    }
    let tail = format!("-{}", hash(&full));
    let mut cut: String = full.chars().take(64 - tail.len()).collect();
    while cut.ends_with('-') {
        cut.pop();
    }
    format!("{cut}{tail}")
}

/// What a workload's resources are named from, starting with the org's `prefix` as the IAM
/// boundary and provisioning policies require (`<prefix>-*`): the workload's name when it
/// starts with it (names generated before `{env}-{prefix}-{nnnnn}`), `<prefix>-<env>-<nnnnn>`
/// for a generated name, else `<prefix>-<name>`.
pub fn resource_root(workload: &str, prefix: &str) -> String {
    if workload.starts_with(&format!("{prefix}-")) {
        return workload.to_owned();
    }
    match workload.parse::<crate::WorkloadName>() {
        Ok(n) if !n.legacy && n.prefix == prefix => format!("{prefix}-{}-{:05}", n.env, n.seq),
        _ => format!("{prefix}-{workload}"),
    }
}

/// The default name of a resource at its backend: `<root>-<service>-<resource>`, cut to
/// the API's length limit (S3 63, SQS 80) and, for buckets, made unique with `suffix`,
/// because bucket names are global. `root` is [`resource_root`].
pub fn default_external_id(
    api: ResourceApi,
    root: &str,
    service: &str,
    resource: &str,
    suffix: &str,
) -> String {
    let base = format!("{root}-{service}-{resource}");
    let (max, tail) = match api {
        // A queue's dead-letter queue is `<name>-dlq`.
        ResourceApi::Sqs => (80 - "-dlq".len(), String::new()),
        ResourceApi::S3 => (63, format!("-{suffix}")),
        // RabbitMQ allows 255 bytes; keep it as short as an SQS name, with room for `-dlq`.
        ResourceApi::Amqp => (80 - "-dlq".len(), String::new()),
    };
    let room = max - tail.len();
    let mut cut: String = base.chars().take(room).collect();
    while cut.ends_with('-') {
        cut.pop();
    }
    format!("{cut}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn need(yaml: &str) -> Need {
        serde_yaml_ng::from_str(yaml).unwrap()
    }

    #[test]
    fn resource_names_start_with_the_prefix() {
        assert_eq!(
            resource_root("wl-acme-dev-001", "wl-acme"),
            "wl-acme-dev-001"
        );
        assert_eq!(
            resource_root("dev-wl-acme-00007", "wl-acme"),
            "wl-acme-dev-00007"
        );
        assert_eq!(resource_root("api-dev", "wl-acme"), "wl-acme-api-dev");
        assert_eq!(resource_root("wl-acme-api", "wl-acme"), "wl-acme-api");
    }

    #[test]
    fn needs_validate() {
        assert!(need("{name: jobs, api: sqs}").validate().is_ok());
        assert!(
            need("{name: jobs, kind: queue, api: sqs, options: {dead_letter: {max_receive: 5}}}")
                .validate()
                .is_ok()
        );
        assert!(
            need("{name: jobs, use: simulation-service.jobs}")
                .validate()
                .is_ok()
        );
        let both = need("{name: jobs, kind: queue, apis: [sqs, amqp]}");
        assert!(both.validate().is_ok());
        assert_eq!(both.apis(), [ResourceApi::Sqs, ResourceApi::Amqp]);
        assert!(both.speaks(ResourceApi::Amqp) && !both.speaks(ResourceApi::S3));
        assert_eq!(both.apis_label(), "sqs|amqp");
        // One API is written back as `api:`, which older ikit builds read.
        let one = Need::own("jobs", vec![ResourceApi::Sqs], NeedOptions::default());
        assert_eq!(one.api, Some(ResourceApi::Sqs));
        assert!(one.apis.is_empty());
        for bad in [
            "{name: jobs}",
            "{name: Jobs, api: sqs}",
            "{name: jobs, kind: bucket, api: sqs}",
            "{name: jobs, api: sqs, use: a.b}",
            "{name: jobs, use: nodot}",
            "{name: jobs, use: a.b, kind: queue}",
            "{name: assets, api: s3, options: {visibility_timeout: 30}}",
            "{name: jobs, api: sqs, options: {versioning: true}}",
            "{name: jobs, api: sqs, options: {dead_letter: {max_receive: 0}}}",
            "{name: jobs, api: sqs, apis: [amqp]}",
            "{name: jobs, apis: [sqs, sqs]}",
            "{name: jobs, apis: [sqs, s3]}",
            "{name: jobs, apis: []}",
            "{name: jobs, apis: [sqs], use: a.b}",
            "{name: jobs, kind: bucket, apis: [sqs, amqp]}",
        ] {
            assert!(need(bad).validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn references_parse() {
        assert_eq!(
            parse_reference("resource:jobs.url"),
            Some(Ok(("jobs", "url")))
        );
        assert!(parse_reference("resource:jobs").unwrap().is_err());
        assert!(parse_reference("service:postgres.host").is_none());
        assert_eq!(ResourceApi::Sqs.field("dlq_url"), Some(false));
        assert_eq!(ResourceApi::S3.field("secret_access_key"), Some(true));
        assert_eq!(ResourceApi::S3.field("dlq_url"), None);
        assert_eq!(ResourceApi::Amqp.field("url"), Some(true));
        for api in [ResourceApi::S3, ResourceApi::Sqs, ResourceApi::Amqp] {
            for f in ["api", "name", "url", "endpoint"] {
                assert!(api.field(f).is_some(), "{api} {f}");
            }
        }
    }

    #[test]
    fn external_ids_fit_the_api() {
        assert_eq!(
            default_external_id(
                ResourceApi::Sqs,
                "wl-acme-dev-002",
                "simulation-service",
                "jobs",
                "x"
            ),
            "wl-acme-dev-002-simulation-service-jobs"
        );
        assert_eq!(
            default_external_id(
                ResourceApi::S3,
                "wl-acme-dev-002",
                "simulation-service",
                "assets",
                "7f3k2a"
            ),
            "wl-acme-dev-002-simulation-service-assets-7f3k2a"
        );
        let long = "a".repeat(70);
        let id = default_external_id(
            ResourceApi::S3,
            "wl-acme-dev-002",
            &long,
            "assets",
            "7f3k2a",
        );
        assert_eq!(id.len(), 63);
        assert!(id.ends_with("-7f3k2a"));
        let id = default_external_id(ResourceApi::Sqs, "wl-acme-dev-002", &long, "jobs", "");
        assert!(id.len() <= 76 && !id.ends_with('-'));
    }
}
