//! The service registry: deployable services, their versions and what each version needs.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::resource::{Need, ResourceApi, parse_reference};
use crate::version::{Dependency, VersionConstraint, parse_version};

string_enum! {
    "category",
    /// Which kind of service group a registry service belongs to.
    pub enum Category {
        App => "app",
        Platform => "platform",
        Data => "data",
    }
}

string_enum! {
    "registry source",
    /// Where a registry service came from.
    pub enum Source {
        Seed => "seed",
        Manual => "manual",
        Import => "import",
    }
}

/// What a registry version needs to run. Stored as one JSON document per version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<Port>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvVar>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Volume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthcheck: Option<Healthcheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<Dependency>,
    /// Buckets, queues, … the service needs; created per workload by `ikit apply`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    /// Overrides the image's command, e.g. `["python", "/app/worker.py"]` for a worker built
    /// on the same image as its API.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Containers to run for each instance (compose `deploy.replicas`); unset means one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u32>,
    /// Size of `/dev/shm` (compose `shm_size`), e.g. `2gb` for headless Chrome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shm_size: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Port {
    pub container: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "is_tcp")]
    pub protocol: Protocol,
    /// Browsers use it (a UI, its API, a realtime socket): `ikit open` publishes it, and
    /// `service:<name>.public_url` is where it is then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
}

fn is_tcp(p: &Protocol) -> bool {
    *p == Protocol::Tcp
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Tcp,
    Udp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvVar {
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Allowed values, if restricted.
    #[serde(default, rename = "enum", skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
    /// Filled from another service's output at deploy time, e.g. `service:postgres.url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Set only when the resource `from` reads is on this API, for a need that speaks several
    /// (`apis: [sqs, amqp]`): `SQS_QUEUE_URL` with `when: sqs`, `AMQP_URL` with `when: amqp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<ResourceApi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A secret ikit generates when the service is added (or upgraded to a version that
    /// declares it) and keeps in the org's secret store, so nobody pastes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate: Option<Generate>,
    /// Ask a person for it before the first deploy, with this question (e.g. "Admin
    /// password"): the console's First login form. A default or generated value still
    /// applies until someone answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    /// In a saved stack: the question's name, shared by every var that takes the same answer
    /// (e.g. `smtp_pass` on each service's SMTP password), so it's asked once. Default:
    /// `<service>_<var>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_key: Option<String>,
    /// In a saved stack: asked once per org, or per env (the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_scope: Option<crate::recipe::AskScope>,
    /// `ikit registry wire` leaves it as it is (`--keep`): ikit doesn't generate or build
    /// it, so it stays asked, also when the service is wired again later.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
}

string_enum! {
    "generated secret kind",
    /// How a generated secret looks.
    pub enum Generate {
        /// 32 letters and digits: safe in URLs, shells and connection strings.
        Password => "password",
        /// 32 random bytes as 64 hex digits.
        Hex32 => "hex32",
        /// 32 random bytes in standard base64.
        Base64_32 => "base64-32",
    }
}

impl EnvVar {
    /// Whether a value has to be supplied when the service is added to a workload.
    pub fn needs_value(&self) -> bool {
        self.required && self.default.is_none() && self.from.is_none() && self.generate.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Healthcheck {
    /// Command run inside the container, e.g. `["pg_isready", "-U", "postgres"]`.
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

impl ServiceSpec {
    pub fn env_var(&self, name: &str) -> Option<&EnvVar> {
        self.env.iter().find(|e| e.name == name)
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut names = BTreeSet::new();
        for e in &self.env {
            if e.name.is_empty()
                || !e
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(format!("invalid env var name `{}`", e.name));
            }
            if !names.insert(&e.name) {
                return Err(format!("env var `{}` is declared twice", e.name));
            }
            if let Some(g) = e.generate {
                if !e.secret {
                    return Err(format!(
                        "env var `{}` generates a {g}, so it must be secret",
                        e.name
                    ));
                }
                if e.from.is_some() {
                    return Err(format!(
                        "env var `{}` cannot both generate and use `from`",
                        e.name
                    ));
                }
            }
            if let Some(body) = e.from.as_deref().and_then(crate::template::template_body) {
                for r in crate::template::template_refs(body)
                    .map_err(|m| format!("env var `{}`: {m}", e.name))?
                {
                    if let Some(var) = crate::template::own_env_ref(r) {
                        if var == e.name {
                            return Err(format!("env var `{}` reads itself", e.name));
                        }
                        if self.env_var(var).is_none() {
                            return Err(format!(
                                "env var `{}` reads env.{var}, which the spec does not declare",
                                e.name
                            ));
                        }
                    } else if !crate::template::CONTEXT_REFS.contains(&r)
                        && !r.starts_with("service:")
                        && !r.starts_with("resource:")
                    {
                        return Err(format!(
                            "env var `{}`: unknown placeholder `{{{{{r}}}}}` (use service:…, resource:…, env.<VAR>, org, workload, env or service)",
                            e.name
                        ));
                    }
                }
            }
            if e.secret && e.default.is_some() {
                return Err(format!("secret env var `{}` cannot have a default", e.name));
            }
            if let Some(d) = &e.default
                && !e.allowed.is_empty()
                && !e.allowed.contains(d)
            {
                return Err(format!(
                    "default of `{}` is not one of its allowed values",
                    e.name
                ));
            }
        }
        if self.replicas == Some(0) {
            return Err("replicas must be at least 1".to_owned());
        }
        if self.command.first().is_some_and(|c| c.trim().is_empty()) {
            return Err("command must start with a program".to_owned());
        }
        let mut needs = BTreeSet::new();
        for n in &self.needs {
            n.validate()?;
            if !needs.insert(&n.name) {
                return Err(format!("resource `{}` is declared twice", n.name));
            }
        }
        for e in &self.env {
            let refs: Vec<&str> = match e.from.as_deref() {
                Some(f) => match crate::template::template_body(f) {
                    Some(body) => crate::template::template_refs(body).unwrap_or_default(),
                    None => vec![f],
                },
                None => vec![],
            };
            let mut read = BTreeSet::new();
            for reference in refs {
                let Some(reference) = parse_reference(reference) else {
                    continue;
                };
                let (name, field) = reference.map_err(|m| format!("env var `{}`: {m}", e.name))?;
                let need = self.needs.iter().find(|n| n.name == name).ok_or_else(|| {
                    format!(
                        "env var `{}` reads resource `{name}`, which is not in `needs`",
                        e.name
                    )
                })?;
                read.insert(name);
                // With `when`, the field must exist on that API; without, on every API the
                // need speaks, since any of them may be picked. A `use` need's API is only
                // known in a workload; checked when rendering.
                let apis = match e.when {
                    Some(api) => vec![api],
                    None => need.apis(),
                };
                for api in apis {
                    if api.field(field).is_none() {
                        let hint = if e.when.is_none() && need.apis().len() > 1 {
                            format!("; add `when: <api>` to read a field only {api} lacks")
                        } else {
                            String::new()
                        };
                        return Err(format!(
                            "env var `{}`: {api} resource `{name}` has no field `{field}` (fields: {}){hint}",
                            e.name,
                            api.fields()
                                .iter()
                                .map(|(f, _)| *f)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                }
            }
            if let Some(api) = e.when {
                let mut read = read.into_iter();
                let (Some(name), None) = (read.next(), read.next()) else {
                    return Err(format!(
                        "env var `{}` has `when: {api}` but doesn't read exactly one resource with `from: resource:<name>.<field>`",
                        e.name
                    ));
                };
                let need = self
                    .needs
                    .iter()
                    .find(|n| n.name == name)
                    .expect("checked above");
                if need.uses.is_none() && !need.speaks(api) {
                    return Err(format!(
                        "env var `{}` has `when: {api}`, but resource `{name}` speaks {}",
                        e.name,
                        need.apis_label()
                    ));
                }
            }
        }
        let mut volumes = BTreeSet::new();
        for v in &self.volumes {
            if !crate::is_slug(&v.name) || !volumes.insert(&v.name) {
                return Err(format!("invalid or duplicate volume name `{}`", v.name));
            }
            if !v.path.starts_with('/') {
                return Err(format!("volume `{}` path must be absolute", v.name));
            }
        }
        Ok(())
    }
}

/// A registry service as stored, without its versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryService {
    pub id: i64,
    pub name: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub category: Category,
    pub tags: Vec<String>,
    pub owner: Option<String>,
    pub homepage: Option<String>,
    /// Logo shown next to the service: an image URL (e.g. Docker Hub's, set when the service
    /// is picked from the catalog) or a `data:` URL.
    pub icon: Option<String>,
    pub source: Source,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryVersion {
    pub id: i64,
    pub version: Version,
    pub image: String,
    pub digest: Option<String>,
    pub spec: ServiceSpec,
    pub release_notes: Option<String>,
    pub deprecated: bool,
    pub created_at: DateTime<Utc>,
}

/// A service with all its versions, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryEntry {
    #[serde(flatten)]
    pub service: RegistryService,
    pub versions: Vec<RegistryVersion>,
}

impl RegistryEntry {
    pub fn resolve(&self, constraint: &VersionConstraint) -> Option<&RegistryVersion> {
        let best = constraint.resolve(self.versions.iter().map(|v| (&v.version, v.deprecated)))?;
        self.versions.iter().find(|v| &v.version == best)
    }

    pub fn version(&self, version: &Version) -> Option<&RegistryVersion> {
        self.versions.iter().find(|v| &v.version == version)
    }

    pub fn latest(&self) -> Option<&RegistryVersion> {
        self.resolve(&VersionConstraint::Latest)
    }
}

/// `registry.yaml`: the import/export format.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryFile {
    pub services: Vec<ServiceDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub category: Category,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// Logo URL shown next to the service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub versions: Vec<VersionDef>,
}

/// One version in `registry.yaml`. The spec fields sit inline next to `version` and
/// `image` (not flattened, so unknown keys are still rejected).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionDef {
    #[serde(with = "version_str")]
    pub version: Version,
    pub image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deprecated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<Port>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvVar>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Volume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthcheck: Option<Healthcheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<Dependency>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shm_size: Option<String>,
}

impl VersionDef {
    pub fn new(version: Version, image: String, spec: ServiceSpec) -> Self {
        let ServiceSpec {
            ports,
            env,
            volumes,
            healthcheck,
            resources,
            depends_on,
            needs,
            command,
            replicas,
            shm_size,
        } = spec;
        Self {
            version,
            image,
            digest: None,
            deprecated: false,
            release_notes: None,
            ports,
            env,
            volumes,
            healthcheck,
            resources,
            depends_on,
            needs,
            command,
            replicas,
            shm_size,
        }
    }

    pub fn spec(&self) -> ServiceSpec {
        ServiceSpec {
            ports: self.ports.clone(),
            env: self.env.clone(),
            volumes: self.volumes.clone(),
            healthcheck: self.healthcheck.clone(),
            resources: self.resources.clone(),
            depends_on: self.depends_on.clone(),
            needs: self.needs.clone(),
            command: self.command.clone(),
            replicas: self.replicas,
            shm_size: self.shm_size.clone(),
        }
    }
}

/// Versions in `registry.yaml` accept short forms (`16`, `"16.4"`) and are written out
/// normalized (`16.4.0`).
mod version_str {
    use semver::Version;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Version, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Version, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Scalar {
            S(String),
            I(u64),
            F(f64),
        }
        let raw = match Scalar::deserialize(d)? {
            Scalar::S(s) => s,
            Scalar::I(i) => i.to_string(),
            // YAML reads `16.10` as the float 16.1, so a float can't be trusted.
            Scalar::F(f) => {
                return Err(serde::de::Error::custom(format!(
                    "version {f} must be quoted, e.g. version: \"{f}\""
                )));
            }
        };
        super::parse_version(&raw).map_err(serde::de::Error::custom)
    }
}

impl ServiceDef {
    /// Checks names, versions and specs; `context` prefixes error messages.
    pub fn validate(&self) -> Result<(), RegistryError> {
        let err = |msg: String| RegistryError::Invalid {
            service: self.name.clone(),
            message: msg,
        };
        if !crate::is_slug(&self.name) {
            return Err(err(format!("invalid name: use {}", crate::SLUG_RULE)));
        }
        if self.versions.is_empty() {
            return Err(err("at least one version is required".into()));
        }
        let mut seen = BTreeSet::new();
        for v in &self.versions {
            if !seen.insert(&v.version) {
                return Err(err(format!("version {} is listed twice", v.version)));
            }
            if v.image.trim().is_empty() || v.image.contains(char::is_whitespace) {
                return Err(err(format!(
                    "version {}: invalid image `{}`",
                    v.version, v.image
                )));
            }
            v.spec()
                .validate()
                .map_err(|m| err(format!("version {}: {m}", v.version)))?;
            if v.depends_on.iter().any(|d| d.name == self.name) {
                return Err(err(format!("version {} depends on itself", v.version)));
            }
        }
        Ok(())
    }
}

impl From<&RegistryEntry> for ServiceDef {
    fn from(e: &RegistryEntry) -> Self {
        let s = &e.service;
        Self {
            name: s.name.clone(),
            display_name: s.display_name.clone(),
            description: s.description.clone(),
            category: s.category,
            tags: s.tags.clone(),
            owner: s.owner.clone(),
            homepage: s.homepage.clone(),
            icon: s.icon.clone(),
            versions: e
                .versions
                .iter()
                .map(|v| VersionDef {
                    digest: v.digest.clone(),
                    deprecated: v.deprecated,
                    release_notes: v.release_notes.clone(),
                    ..VersionDef::new(v.version.clone(), v.image.clone(), v.spec.clone())
                })
                .collect(),
        }
    }
}

/// Whether an image reference uses a moving tag (`:latest` or no tag at all, and no digest).
pub fn is_moving_tag(image: &str) -> bool {
    if image.contains('@') {
        return false;
    }
    let last = image.rsplit('/').next().unwrap_or(image);
    match last.split_once(':') {
        None => true,
        Some((_, tag)) => tag == "latest",
    }
}

string_enum! {
    "import mode",
    pub enum ImportMode {
        /// Add new services and versions, update existing ones.
        Merge => "merge",
        /// Like merge, then delete services and versions missing from the file (unless in use).
        Replace => "replace",
        /// Only add what is missing; never touch existing entries. Used for built-in seeds.
        InsertMissing => "insert-missing",
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    pub services_added: Vec<String>,
    pub services_updated: Vec<String>,
    pub services_removed: Vec<String>,
    /// `name@version` entries.
    pub versions_added: Vec<String>,
    pub versions_updated: Vec<String>,
    pub versions_removed: Vec<String>,
    /// Entries `--replace` would have removed but which workloads still use.
    pub kept_in_use: Vec<String>,
}

/// Credentials for pulling from an image registry. The password is in the keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryLogin {
    pub host: String,
    pub username: String,
    pub created_at: DateTime<Utc>,
}

/// A workload service using a registry service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Usage {
    /// The registry service used.
    pub registry: String,
    pub workload: String,
    pub service: String,
    pub version: Version,
}

/// Keys of `env` that are unknown to `spec`, as an error message.
pub fn unknown_env(spec: &ServiceSpec, env: &BTreeMap<String, String>) -> Option<String> {
    let unknown: Vec<&str> = env
        .keys()
        .filter(|k| spec.env_var(k).is_none())
        .map(String::as_str)
        .collect();
    (!unknown.is_empty()).then(|| unknown.join(", "))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    #[error("registry service `{service}`: {message}")]
    Invalid { service: String, message: String },
}

#[cfg(test)]
mod tests {
    #[test]
    fn generated_secrets_and_templates_validate() {
        let ok: ServiceSpec = serde_yaml_ng::from_str(
            "env:\n- {name: DB_PASSWORD, secret: true, generate: password}\n- {name: DB_USER, default: app}\n- {name: URL, secret: true, from: 'template:pg://{{env.DB_USER}}:{{env.DB_PASSWORD}}@{{service:postgres.host}}/{{workload}}'}\nshm_size: 2gb\n",
        )
        .unwrap();
        ok.validate().unwrap();
        assert!(!ok.env[0].needs_value());

        let bad = |yaml: &str| {
            serde_yaml_ng::from_str::<ServiceSpec>(yaml)
                .unwrap()
                .validate()
                .unwrap_err()
        };
        assert!(bad("env:\n- {name: K, generate: hex32}\n").contains("must be secret"));
        assert!(
            bad("env:\n- {name: U, from: 'template:{{env.NOPE}}'}\n").contains("does not declare")
        );
        assert!(
            bad("env:\n- {name: U, from: 'template:{{nope}}'}\n").contains("unknown placeholder")
        );
        assert!(
            bad("env:\n- {name: U, from: 'template:{{resource:jobs.url}}'}\n")
                .contains("not in `needs`")
        );
    }

    #[test]
    fn command_and_replicas_round_trip_and_validate() {
        let spec: ServiceSpec =
            serde_yaml_ng::from_str("command: [python, /app/worker.py]\nreplicas: 3\n").unwrap();
        assert_eq!(spec.command, ["python", "/app/worker.py"]);
        assert_eq!(spec.replicas, Some(3));
        assert!(spec.validate().is_ok());
        let def = VersionDef::new(Version::new(0, 0, 0), "img".into(), spec.clone());
        assert_eq!(def.spec(), spec);

        let zero = ServiceSpec {
            replicas: Some(0),
            ..Default::default()
        };
        assert!(zero.validate().is_err());
        let blank = ServiceSpec {
            command: vec![" ".into()],
            ..Default::default()
        };
        assert!(blank.validate().is_err());
    }

    use super::*;

    const YAML: &str = r#"
services:
  - name: postgres
    category: data
    tags: [sql]
    versions:
      - version: "16.4"
        image: postgres:16.4
        ports: [{container: 5432, name: postgres}]
        env:
          - {name: POSTGRES_PASSWORD, required: true, secret: true}
          - {name: POSTGRES_DB, default: app}
        volumes: [{name: data, path: /var/lib/postgresql/data}]
      - version: 17
        image: postgres:17
  - name: orders-api
    category: app
    versions:
      - version: 1.4.2
        image: ghcr.io/acme/orders-api:1.4.2
        depends_on: ["postgres@^16"]
"#;

    #[test]
    fn parses_and_round_trips_registry_yaml() {
        let file: RegistryFile = serde_yaml_ng::from_str(YAML).unwrap();
        assert_eq!(file.services.len(), 2);
        let pg = &file.services[0];
        assert_eq!(pg.versions[0].version, Version::new(16, 4, 0));
        assert_eq!(pg.versions[1].version, Version::new(17, 0, 0));
        assert!(
            pg.versions[0]
                .spec()
                .env_var("POSTGRES_PASSWORD")
                .unwrap()
                .needs_value()
        );
        for s in &file.services {
            s.validate().unwrap();
        }

        let out = serde_yaml_ng::to_string(&file).unwrap();
        let again: RegistryFile = serde_yaml_ng::from_str(&out).unwrap();
        assert_eq!(again, file);
    }

    #[test]
    fn rejects_unknown_fields_and_bad_specs() {
        let bad = YAML.replace("tags: [sql]", "tagz: [sql]");
        assert!(serde_yaml_ng::from_str::<RegistryFile>(&bad).is_err());

        let mut file: RegistryFile = serde_yaml_ng::from_str(YAML).unwrap();
        file.services[0].versions[0].env[0].default = Some("x".into());
        assert!(file.services[0].validate().is_err(), "secret with default");

        let float = YAML.replace(r#"version: "16.4""#, "version: 16.10");
        let err = serde_yaml_ng::from_str::<RegistryFile>(&float)
            .unwrap_err()
            .to_string();
        assert!(err.contains("must be quoted"), "{err}");
    }

    #[test]
    fn detects_moving_tags() {
        assert!(is_moving_tag("nginx"));
        assert!(is_moving_tag("nginx:latest"));
        assert!(is_moving_tag("localhost:5000/nginx"));
        assert!(!is_moving_tag("localhost:5000/nginx:1.27"));
        assert!(!is_moving_tag("nginx@sha256:abc"));
    }

    #[test]
    fn resource_references_must_match_needs() {
        let spec = |yaml: &str| {
            serde_yaml_ng::from_str::<ServiceSpec>(yaml)
                .unwrap()
                .validate()
        };
        assert!(
            spec("{needs: [{name: jobs, api: sqs}], env: [{name: Q, from: 'resource:jobs.url'}]}")
                .is_ok()
        );
        // A shared resource's API is only known in a workload.
        assert!(
            spec("{needs: [{name: jobs, use: sim.jobs}], env: [{name: Q, from: 'resource:jobs.whatever'}]}")
                .is_ok()
        );
        for bad in [
            "{env: [{name: Q, from: 'resource:jobs.url'}]}",
            "{needs: [{name: jobs, api: sqs}], env: [{name: Q, from: 'resource:jobs.bucket'}]}",
            "{needs: [{name: jobs, api: sqs}], env: [{name: Q, from: 'resource:jobs'}]}",
            "{needs: [{name: jobs, api: sqs}, {name: jobs, api: s3}]}",
            // dlq_url is SQS only: reading it from a need that may be on amqp needs `when`.
            "{needs: [{name: jobs, apis: [sqs, amqp]}], env: [{name: D, from: 'resource:jobs.dlq_url'}]}",
            // `when` names an API the need doesn't speak, or reads no resource.
            "{needs: [{name: jobs, api: sqs}], env: [{name: A, from: 'resource:jobs.url', when: amqp}]}",
            "{needs: [{name: jobs, api: sqs}], env: [{name: A, default: x, when: sqs}]}",
            "{needs: [{name: jobs, apis: [sqs, amqp]}], env: [{name: V, from: 'resource:jobs.vhost', when: sqs}]}",
        ] {
            assert!(spec(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn needs_with_several_apis_read_fields_by_api() {
        let spec = |yaml: &str| {
            serde_yaml_ng::from_str::<ServiceSpec>(yaml)
                .unwrap()
                .validate()
        };
        let ok = "{needs: [{name: jobs, apis: [sqs, amqp]}], env: [
            {name: QUEUE_API, from: 'resource:jobs.api'},
            {name: QUEUE_URL, from: 'resource:jobs.url'},
            {name: SQS_DLQ_URL, from: 'resource:jobs.dlq_url', when: sqs},
            {name: AMQP_VHOST, from: 'resource:jobs.vhost', when: amqp}]}";
        assert_eq!(spec(ok), Ok(()));
    }
}
