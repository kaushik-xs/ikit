use std::collections::{BTreeMap, BTreeSet};

use ikit_core::env_history::{self, EnvChangeEntry};
use ikit_core::registry::unknown_env;
use ikit_core::{
    Category, Dependency, Exposure, Generate, PortRequest, PublishedPort, RegistryVersion,
    ServiceInstance, ServiceSpec, VersionConstraint,
};
use ikit_state::{EnvHistoryWrite, NewService, ServiceUpdate};
use semver::Version;
use serde::Serialize;

use crate::ports::{Claim, ClaimScope, HostPorts, Owner};
use crate::{App, AppError, Result};

/// A registry service to add to a workload.
#[derive(Debug, Clone)]
pub struct ServiceRequest {
    /// Instance name; defaults to the registry service name.
    pub name: Option<String>,
    pub registry: String,
    pub constraint: VersionConstraint,
    pub group: Category,
    /// Env values, secret and non-secret; split by the version's env schema.
    pub env: BTreeMap<String, String>,
    /// Backends chosen for its own resources; the env's binding serves the rest.
    pub backends: Vec<crate::resources::NeedBackend>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnmetDependency {
    pub service: String,
    pub dependency: Dependency,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddServicesReport {
    pub added: Vec<ServiceInstance>,
    /// Dependencies no service in the workload satisfies. Not an error: the dependency may
    /// live outside the workload (e.g. a managed database).
    pub unmet: Vec<UnmetDependency>,
}

/// Changes to one service of a workload, made together by [`App::service_edit`]: every part
/// is checked against the result before anything is written.
#[derive(Debug, Clone, Default)]
pub struct ServiceEdit {
    /// Move the service to this group.
    pub group: Option<Category>,
    /// Switch to the newest registry version matching this constraint.
    pub constraint: Option<VersionConstraint>,
    /// Env values to set, secret and non-secret (split by the resulting version's schema).
    pub set: BTreeMap<String, String>,
    /// Env values to unset.
    pub unset: Vec<String>,
    /// `generate:` secrets to (re)generate.
    pub generate: Vec<String>,
}

impl ServiceEdit {
    pub fn is_empty(&self) -> bool {
        self.group.is_none()
            && self.constraint.is_none()
            && self.set.is_empty()
            && self.unset.is_empty()
            && self.generate.is_empty()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ServiceEdited {
    pub service: ServiceInstance,
    pub previous_group: Category,
    pub previous_version: Version,
}

/// Validates `env` against `spec`; returns (non-secret, secret) values.
pub(crate) fn split_env(
    service: &str,
    spec: &ServiceSpec,
    env: BTreeMap<String, String>,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let env: BTreeMap<String, String> = env.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    if let Some(unknown) = unknown_env(spec, &env) {
        return Err(AppError::Invalid(format!(
            "`{service}` has no env var(s) {unknown}"
        )));
    }
    for var in &spec.env {
        match env.get(&var.name) {
            None if var.needs_value() => {
                return Err(AppError::Invalid(format!(
                    "`{service}` requires env var {}",
                    var.name
                )));
            }
            Some(v) if !var.allowed.is_empty() && !var.allowed.contains(v) => {
                return Err(AppError::Invalid(format!(
                    "`{service}` env var {} must be one of: {}",
                    var.name,
                    var.allowed.join(", ")
                )));
            }
            _ => {}
        }
    }
    Ok(env
        .into_iter()
        .partition(|(k, _)| !spec.env_var(k).is_some_and(|v| v.secret)))
}

/// A new random value for a `generate:` secret.
pub(crate) fn generate_secret(kind: Generate) -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("system randomness");
    match kind {
        Generate::Password => {
            // Letters and digits only: safe in URLs, shells and connection strings.
            const ALPHABET: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
            let mut out = String::with_capacity(32);
            let mut pool = bytes.to_vec();
            while out.len() < 32 {
                for b in &pool {
                    // Rejection sampling keeps every character equally likely.
                    if (*b as usize) < 248 && out.len() < 32 {
                        out.push(ALPHABET[*b as usize % 62] as char);
                    }
                }
                getrandom::fill(&mut pool).expect("system randomness");
            }
            out
        }
        Generate::Hex32 => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        Generate::Base64_32 => base64(&bytes),
    }
}

/// A Web Push (VAPID) P-256 key pair as (private, public), base64url without padding.
pub(crate) fn generate_vapid() -> (String, String) {
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    let key = loop {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("system randomness");
        // Out of the curve's order about once in 2^32.
        if let Ok(k) = p256::SecretKey::from_slice(&bytes) {
            break k;
        }
    };
    let url = |b: &[u8]| {
        base64(b)
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_")
    };
    let public = key.public_key().to_encoded_point(false);
    (url(&key.to_bytes()), url(public.as_bytes()))
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Adds a generated value for every `generate:` secret of `spec` that `secrets` lacks.
/// Returns the names it generated.
pub(crate) fn fill_generated(
    spec: &ServiceSpec,
    secrets: &mut BTreeMap<String, String>,
) -> Vec<String> {
    let mut made = Vec::new();
    for var in &spec.env {
        if let Some(kind) = var.generate
            && !secrets.contains_key(&var.name)
        {
            secrets.insert(var.name.clone(), generate_secret(kind));
            made.push(var.name.clone());
        }
    }
    made
}

/// Dependencies of `services` not met by any of them: their `depends_on`, and the services
/// their env vars read (`from: service:<name>.…`) unless a linked workload runs it
/// (`provided`).
fn unmet(
    services: &[(String, String, Version, ServiceSpec)],
    provided: &BTreeSet<String>,
) -> Vec<UnmetDependency> {
    let installed: Vec<(&str, &Version)> = services
        .iter()
        .map(|(_, r, v, _)| (r.as_str(), v))
        .collect();
    let has = |n: &str| services.iter().any(|(i, r, _, _)| i == n || r == n);
    services
        .iter()
        .flat_map(|(name, _, _, spec)| {
            let declared = spec
                .depends_on
                .iter()
                .filter(|d| !d.satisfied_by(installed.iter().copied()))
                .cloned();
            let read = spec
                .env
                .iter()
                .filter_map(|e| e.from.as_deref()?.strip_prefix("service:"))
                .filter_map(|rest| rest.split('.').next())
                .filter(|n| !n.contains('/') && !has(n) && !provided.contains(*n))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|n| !spec.depends_on.iter().any(|d| d.name == *n))
                .map(|n| Dependency {
                    name: n.to_owned(),
                    constraint: VersionConstraint::Latest,
                });
            declared.chain(read).map(|dependency| UnmetDependency {
                service: name.clone(),
                dependency,
            })
        })
        .collect()
}

/// The services a spec's env reads through `service:<name>.…` (references and templates),
/// by that name; ones in linked workloads (`<workload>/<name>`) left out.
pub(crate) fn service_refs(spec: &ServiceSpec) -> BTreeSet<String> {
    spec.env
        .iter()
        .filter_map(|e| e.from.as_deref())
        .flat_map(|f| f.split("service:").skip(1))
        .filter_map(|r| r.split('.').next())
        .filter(|n| !n.is_empty() && !n.contains('/'))
        .map(str::to_owned)
        .collect()
}

/// A loop through `from` in a dependency graph (instance → the ones it starts after), as
/// the path `from → … → from`.
fn depends_cycle(graph: &BTreeMap<String, BTreeSet<String>>, from: &str) -> Option<Vec<String>> {
    fn walk(
        graph: &BTreeMap<String, BTreeSet<String>>,
        from: &str,
        at: &str,
        path: &mut Vec<String>,
        seen: &mut BTreeSet<String>,
    ) -> bool {
        for next in graph.get(at).into_iter().flatten() {
            if next == from {
                path.push(next.clone());
                return true;
            }
            if seen.insert(next.clone()) {
                path.push(next.clone());
                if walk(graph, from, next, path, seen) {
                    return true;
                }
                path.pop();
            }
        }
        false
    }
    let mut path = vec![from.to_owned()];
    walk(graph, from, from, &mut path, &mut BTreeSet::new()).then_some(path)
}

impl App {
    pub async fn services_list(&self, workload: &str) -> Result<Vec<ServiceInstance>> {
        Ok(self.workload_show(workload).await?.services)
    }

    /// The stored value of one of a service's secret env vars, in clear text. Only works for
    /// whoever can already read the org's secrets (keychain, or a key the secrets file is
    /// encrypted to); callers decide whether to show it.
    pub async fn service_secret_value(
        &self,
        workload: &str,
        name: &str,
        key: &str,
    ) -> Result<String> {
        let (service, _) = self.service_show(workload, name).await?;
        if !service.secret_env.iter().any(|k| k == key) {
            return Err(AppError::NotFound(format!(
                "secret `{key}` of `{name}` in {workload} (its secrets: {})",
                if service.secret_env.is_empty() {
                    "none".to_owned()
                } else {
                    service.secret_env.join(", ")
                }
            )));
        }
        let store_key = self.service_secret_key(workload, name);
        let json = self.secrets.get(&store_key)?.ok_or_else(|| {
            AppError::NotFound(format!(
                "stored secrets of `{name}` in {workload}; set them with `ikit svc set {name} --secret {key}`"
            ))
        })?;
        let values: BTreeMap<String, String> = serde_json::from_str(&json)
            .map_err(|e| AppError::Invalid(format!("secret {store_key} is not valid JSON: {e}")))?;
        values.get(key).cloned().ok_or_else(|| {
            AppError::NotFound(format!(
                "a value for `{key}` of `{name}`; set it with `ikit svc set {name} --secret {key}`"
            ))
        })
    }

    pub async fn service_show(
        &self,
        workload: &str,
        name: &str,
    ) -> Result<(ServiceInstance, RegistryVersion)> {
        let service = self
            .services_list(workload)
            .await?
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| AppError::NotFound(format!("service `{name}` in {workload}")))?;
        let version = self
            .registry_show(&service.registry_service)
            .await?
            .versions
            .into_iter()
            .find(|v| v.id == service.version_id)
            .ok_or_else(|| {
                AppError::NotFound(format!("{}@{}", service.registry_service, service.version))
            })?;
        Ok((service, version))
    }

    /// Adds services (creating their groups) in one step. Secret env values go to the keychain.
    pub async fn services_add(
        &self,
        workload: &str,
        requests: Vec<ServiceRequest>,
    ) -> Result<AddServicesReport> {
        let wl = self.workload_get(workload).await?;
        let existing = self.store.workloads().services(wl.id).await?;
        let mut taken: BTreeSet<String> = existing.iter().map(|s| s.name.clone()).collect();

        struct Prepared {
            name: String,
            group: Category,
            registry_id: i64,
            constraint: VersionConstraint,
            version: RegistryVersion,
            env: BTreeMap<String, String>,
            secrets: BTreeMap<String, String>,
            backends: Vec<crate::resources::NeedBackend>,
        }
        let mut prepared = Vec::new();
        for req in requests {
            let (entry, version) = self
                .registry_resolve(&req.registry, &req.constraint)
                .await?;
            let name = req.name.unwrap_or_else(|| req.registry.clone());
            if !ikit_core::is_slug(&name) {
                return Err(AppError::Invalid(format!(
                    "invalid service name `{name}`: use {}",
                    ikit_core::SLUG_RULE
                )));
            }
            if !taken.insert(name.clone()) {
                return Err(AppError::AlreadyExists(format!(
                    "service `{name}` in {workload}"
                )));
            }
            let (env, mut secrets) = split_env(&name, &version.spec, req.env)?;
            fill_generated(&version.spec, &mut secrets);
            self.check_need_backends(&name, &version.spec, &req.backends)
                .await?;
            prepared.push(Prepared {
                backends: req.backends,
                name,
                group: req.group,
                registry_id: entry.service.id,
                constraint: req.constraint,
                version,
                env,
                secrets,
            });
        }

        let secret_keys: Vec<Vec<String>> = prepared
            .iter()
            .map(|p| p.secrets.keys().cloned().collect())
            .collect();
        let new: Vec<NewService> = prepared
            .iter()
            .zip(&secret_keys)
            .map(|(p, keys)| NewService {
                name: &p.name,
                group: p.group,
                registry_service_id: p.registry_id,
                version_id: p.version.id,
                constraint: &p.constraint,
                env: &p.env,
                secret_env: keys,
            })
            .collect();
        self.store.workloads().add_services(wl.id, &new).await?;

        for p in prepared.iter().filter(|p| !p.secrets.is_empty()) {
            let json = serde_json::to_string(&p.secrets).expect("string map serializes");
            if let Err(e) = self
                .secrets
                .set(&self.service_secret_key(workload, &p.name), &json)
            {
                let names: Vec<String> = prepared.iter().map(|p| p.name.clone()).collect();
                self.store
                    .workloads()
                    .remove_services(wl.id, &names)
                    .await?;
                return Err(e.into());
            }
        }
        self.write_spec(workload).await?;
        // Checked above; recorded now that the services' resources exist as pending rows.
        for p in &prepared {
            for c in &p.backends {
                self.resource_bind(workload, &format!("{}.{}", p.name, c.need), &c.backend)
                    .await?;
            }
        }

        self.after_services_changed(workload).await;

        let all = self.store.workloads().services(wl.id).await?;
        let added_names: BTreeSet<&str> = prepared.iter().map(|p| p.name.as_str()).collect();
        let specs = self.specs_for(&all).await?;
        let provided = self.linked_services(workload).await?;
        let unmet = unmet(&specs, &provided)
            .into_iter()
            .filter(|u| added_names.contains(u.service.as_str()))
            .collect();
        let added = all
            .into_iter()
            .filter(|s| added_names.contains(s.name.as_str()))
            .collect();
        Ok(AddServicesReport { added, unmet })
    }

    /// Re-resolves a service's constraint (or `to`) and switches it to the result.
    /// Returns the previous version and the updated service.
    pub async fn service_upgrade(
        &self,
        workload: &str,
        name: &str,
        to: Option<VersionConstraint>,
    ) -> Result<(Version, ServiceInstance)> {
        let (service, _) = self.service_show(workload, name).await?;
        let constraint = to.unwrap_or_else(|| service.constraint.clone());
        let (_, version) = self
            .registry_resolve(&service.registry_service, &constraint)
            .await?;

        // The stored values must still fit the new version's env schema.
        let mut env = service.env.clone();
        for key in &service.secret_env {
            env.insert(key.clone(), "<secret>".to_owned());
        }
        if let Some(unknown) = unknown_env(&version.spec, &env) {
            return Err(AppError::Invalid(format!(
                "{}@{} has no env var(s) {unknown}; unset them first with `ikit svc set {name} --unset ...`",
                service.registry_service, version.version
            )));
        }
        if let Some(missing) = version
            .spec
            .env
            .iter()
            .find(|v| v.needs_value() && !env.contains_key(&v.name))
        {
            return Err(AppError::Invalid(format!(
                "{}@{} requires env var {}; set it first with `ikit svc set {name} {}=...`",
                service.registry_service, version.version, missing.name, missing.name
            )));
        }

        // Secrets the new version generates and the service does not have yet. The keychain
        // is only opened when there is one, so upgrades of other services never need it.
        let mut secret_env = service.secret_env.clone();
        let generates_new = version
            .spec
            .env
            .iter()
            .any(|v| v.generate.is_some() && !service.secret_env.contains(&v.name));
        let key = self.service_secret_key(workload, name);
        let mut secrets: BTreeMap<String, String> = if generates_new {
            match self.secrets.get(&key)? {
                Some(json) => serde_json::from_str(&json).map_err(|e| {
                    AppError::Invalid(format!("secret {key} is not valid JSON: {e}"))
                })?,
                None => BTreeMap::new(),
            }
        } else {
            BTreeMap::new()
        };
        if generates_new && !fill_generated(&version.spec, &mut secrets).is_empty() {
            self.secrets.set(
                &key,
                &serde_json::to_string(&secrets).expect("string map serializes"),
            )?;
            secret_env = secrets.keys().cloned().collect();
        }
        let wl = self.workload_get(workload).await?;
        let update = ServiceUpdate {
            version_id: version.id,
            constraint: &constraint,
            env: &service.env,
            secret_env: &secret_env,
            publish: &service.publish,
            history: None,
        };
        self.store
            .workloads()
            .update_service(wl.id, name, update)
            .await?;
        self.write_spec(workload).await?;
        // The new version may name its ports differently.
        self.after_services_changed(workload).await;
        let (updated, _) = self.service_show(workload, name).await?;
        Ok((service.version, updated))
    }

    /// Sets and unsets env values. Secret values are written to the keychain.
    pub async fn service_set_env(
        &self,
        workload: &str,
        name: &str,
        set: BTreeMap<String, String>,
        unset: &[String],
    ) -> Result<ServiceInstance> {
        self.service_set_env_generating(workload, name, set, unset, &[])
            .await
    }

    /// Like [`App::service_set_env`], and also (re)generates the `generate:` secrets named
    /// in `generate`.
    pub async fn service_set_env_generating(
        &self,
        workload: &str,
        name: &str,
        set: BTreeMap<String, String>,
        unset: &[String],
        generate: &[String],
    ) -> Result<ServiceInstance> {
        let edit = ServiceEdit {
            set,
            unset: unset.to_vec(),
            generate: generate.to_vec(),
            ..ServiceEdit::default()
        };
        Ok(self.service_edit(workload, name, edit).await?.service)
    }

    /// Changes a service's group, version constraint and env values in one step. The result
    /// is checked as a whole (env values against the version it ends up on) before anything
    /// is written, so a failed edit changes nothing. Secret values go to the keychain, which
    /// is only opened when the edit touches a secret or the new version generates one.
    /// Takes effect on the next apply.
    pub async fn service_edit(
        &self,
        workload: &str,
        name: &str,
        edit: ServiceEdit,
    ) -> Result<ServiceEdited> {
        self.service_edit_noted(workload, name, edit, None).await
    }

    /// [`App::service_edit`], with `note` on each env change it records (e.g. that it was
    /// a restore).
    pub(crate) async fn service_edit_noted(
        &self,
        workload: &str,
        name: &str,
        edit: ServiceEdit,
        note: Option<&str>,
    ) -> Result<ServiceEdited> {
        if edit.is_empty() {
            return Err(AppError::Invalid(format!(
                "nothing to change for `{name}`: give a group, a version or env values"
            )));
        }
        let (service, current) = self.service_show(workload, name).await?;
        let (constraint, version) = match edit.constraint {
            Some(c) => {
                let (_, v) = self.registry_resolve(&service.registry_service, &c).await?;
                (c, v)
            }
            None => (service.constraint.clone(), current),
        };
        let spec = &version.spec;
        let version_changed = version.id != service.version_id;

        // The keychain is only read when needed, so other edits never prompt for it.
        // A version switch generates the `generate:` secrets the service doesn't have yet
        // (as an upgrade does); otherwise nothing is generated unasked, so unsetting a
        // generated secret leaves it unset instead of rotating it.
        let to_generate: Vec<&str> = if version_changed {
            spec.env
                .iter()
                .filter(|v| {
                    v.generate.is_some()
                        && !service.secret_env.contains(&v.name)
                        && !edit.unset.contains(&v.name)
                })
                .map(|v| v.name.as_str())
                .collect()
        } else {
            vec![]
        };
        let generates_new = !to_generate.is_empty();
        let touches_secrets = !edit.generate.is_empty()
            || edit
                .set
                .keys()
                .any(|k| spec.env_var(k).is_some_and(|e| e.secret))
            || edit.unset.iter().any(|k| service.secret_env.contains(k));
        let key = self.service_secret_key(workload, name);
        let mut secrets: Option<BTreeMap<String, String>> = if touches_secrets || generates_new {
            Some(match self.secrets.get(&key)? {
                Some(json) => serde_json::from_str(&json).map_err(|e| {
                    AppError::Invalid(format!("secret {key} is not valid JSON: {e}"))
                })?,
                None => BTreeMap::new(),
            })
        } else {
            None
        };
        // The secrets as they were, to tell which ones this edit changes.
        let old_secret_values = secrets.clone();

        let mut env = service.env.clone();
        for k in &edit.unset {
            let was_secret = secrets.as_mut().is_some_and(|s| s.remove(k).is_some());
            if env.remove(k).is_none() && !was_secret {
                return Err(AppError::Invalid(format!(
                    "`{name}` has no value set for {k}"
                )));
            }
        }
        for k in &edit.generate {
            let kind = spec.env_var(k).and_then(|e| e.generate).ok_or_else(|| {
                AppError::Invalid(format!(
                    "{}@{} does not generate {k}",
                    service.registry_service, version.version
                ))
            })?;
            secrets
                .as_mut()
                .expect("opened for generate")
                .insert(k.clone(), generate_secret(kind));
        }
        for (k, v) in edit.set {
            if spec.env_var(&k).is_some_and(|e| e.secret) {
                secrets.as_mut().expect("opened for secrets").insert(k, v);
            } else {
                env.insert(k, v);
            }
        }
        if let Some(secrets) = secrets.as_mut() {
            for name in &to_generate {
                if let Some(kind) = spec.env_var(name).and_then(|v| v.generate)
                    && !secrets.contains_key(*name)
                {
                    secrets.insert((*name).to_owned(), generate_secret(kind));
                }
            }
        }

        // Validate the combined result against the version the service ends up on. Unread
        // secrets stand in with a value their var accepts.
        let mut combined = env.clone();
        match &secrets {
            Some(s) => combined.extend(s.clone()),
            None => combined.extend(service.secret_env.iter().map(|k| {
                let stand_in = spec
                    .env_var(k)
                    .and_then(|v| v.allowed.first().cloned())
                    .unwrap_or_else(|| "<secret>".to_owned());
                (k.clone(), stand_in)
            })),
        }
        split_env(name, spec, combined).map_err(|e| match e {
            AppError::Invalid(msg) if version_changed => AppError::Invalid(format!(
                "{msg} on {}@{}; unset or set it in the same edit",
                service.registry_service, version.version
            )),
            e => e,
        })?;

        let secret_env: Vec<String> = match &secrets {
            Some(s) => s.keys().cloned().collect(),
            None => service.secret_env.clone(),
        };
        if let Some(secrets) = &secrets {
            if secrets.is_empty() {
                self.secrets.delete(&key)?;
            } else {
                self.secrets.set(
                    &key,
                    &serde_json::to_string(secrets).expect("string map serializes"),
                )?;
            }
        }
        let wl = self.workload_get(workload).await?;
        let changed_secrets: Vec<String> = match (&old_secret_values, &secrets) {
            (Some(old), Some(new)) => new
                .iter()
                .filter(|(k, v)| old.get(*k) != Some(*v))
                .map(|(k, _)| k.clone())
                .collect(),
            _ => vec![],
        };
        let mut generated: Vec<String> = edit.generate.clone();
        generated.extend(to_generate.iter().map(|n| (*n).to_owned()));
        let entries: Vec<EnvChangeEntry> = env_history::service_changes(
            &service.env,
            &env,
            &service.secret_env,
            &secret_env,
            &changed_secrets,
            &generated,
        )
        .into_iter()
        .map(|d| {
            let first = d.secret && !service.secret_env.contains(&d.name);
            EnvChangeEntry {
                workload: Some(workload.to_owned()),
                service: Some(name.to_owned()),
                registry: service.registry_service.clone(),
                version: version.version.to_string(),
                detail: match (note, first) {
                    (Some(n), true) => Some(format!("{n}; {}", crate::env_history::NOT_SET_BEFORE)),
                    (Some(n), false) => Some(n.to_owned()),
                    (None, true) => Some(crate::env_history::NOT_SET_BEFORE.to_owned()),
                    (None, false) => None,
                },
                name: d.name,
                change: d.change,
                secret: d.secret,
                old_value: d.old_value,
                new_value: d.new_value,
            }
        })
        .collect();
        let batch = crate::env_history::batch_id();
        let update = ServiceUpdate {
            version_id: version.id,
            constraint: &constraint,
            env: &env,
            secret_env: &secret_env,
            publish: &service.publish,
            history: (!entries.is_empty()).then_some(EnvHistoryWrite {
                batch: &batch,
                actor: &self.actor,
                entries: &entries,
            }),
        };
        self.store
            .workloads()
            .update_service(wl.id, name, update)
            .await?;
        let group_changed = edit.group.is_some_and(|g| g != service.group);
        if let Some(group) = edit.group.filter(|_| group_changed) {
            self.store
                .workloads()
                .move_service(wl.id, name, group)
                .await?;
        }
        self.write_spec(workload).await?;
        if version_changed || group_changed {
            // Automatic routes follow groups, and a new version may name its ports differently.
            self.after_services_changed(workload).await;
        }
        Ok(ServiceEdited {
            service: self.service_show(workload, name).await?.0,
            previous_group: service.group,
            previous_version: service.version,
        })
    }

    /// Publishes container ports on the target's host (`add`) and stops publishing host
    /// ports (`remove`). Takes effect on the next apply.
    ///
    /// A request without a host port gets one from the org's `ports.range`: the first port no
    /// workload on the target publishes or routes to and that is not reserved. A container
    /// port the service already publishes (same protocol and bind address) keeps its host
    /// port, so assigned ports do not move.
    pub async fn service_publish(
        &self,
        workload: &str,
        name: &str,
        add: Vec<PortRequest>,
        remove: &[u16],
    ) -> Result<ServiceInstance> {
        let services = self.services_list(workload).await?;
        let service = services
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| AppError::NotFound(format!("service `{name}` in {workload}")))?;
        let mut publish = service.publish.clone();
        for host in remove {
            let before = publish.len();
            publish.retain(|p| p.host != *host);
            if publish.len() == before {
                return Err(AppError::Invalid(format!(
                    "`{name}` does not publish host port {host}"
                )));
            }
        }
        let mut picker: Option<HostPorts> = None;
        let wl = self.workload_get(workload).await?;
        let refused = self.config()?.ports.refuse_all_interfaces.contains(&wl.env);
        for mut req in add {
            // Secure by default: this machine only, unless an address is asked for.
            req.bind.get_or_insert_with(|| "127.0.0.1".to_owned());
            if refused && Exposure::of(req.bind.as_deref()) == Exposure::All {
                return Err(AppError::Invalid(format!(
                    "`{}` does not publish on every interface (ports.refuse_all_interfaces); \
                     bind one address, e.g. 127.0.0.1 or a private one",
                    wl.env
                )));
            }
            let p = match req.host {
                Some(host) => req.with_host(host),
                None => {
                    if publish.iter().any(|q| {
                        q.container == req.container && q.udp == req.udp && q.bind == req.bind
                    }) {
                        continue;
                    }
                    if picker.is_none() {
                        picker = Some(self.publish_picker(workload, name, &publish).await?);
                    }
                    let ports = picker.as_mut().expect("set above");
                    let range = ports.policy.range();
                    let host = ports.first_free(range, req.udp).ok_or_else(|| {
                        AppError::Invalid(format!(
                            "no free host port in {range} on `{}`; widen `ports.range` in config.yaml",
                            ports.target
                        ))
                    })?;
                    PublishedPort {
                        auto: true,
                        ..req.with_host(host)
                    }
                }
            };
            self.check_not_reserved(name, &p)?;
            publish.retain(|q| !(q.host == p.host && q.udp == p.udp));
            if let Some(ports) = picker.as_mut() {
                ports.claims.push(Claim {
                    port: p.clone(),
                    owner: Owner::Service {
                        workload: workload.to_owned(),
                        service: name.to_owned(),
                    },
                });
            }
            publish.push(p);
        }
        // Two services cannot publish the same host port.
        for other in services.iter().filter(|s| s.name != name) {
            if let Some(p) = publish.iter().find(|p| {
                other
                    .publish
                    .iter()
                    .any(|q| q.host == p.host && q.udp == p.udp)
            }) {
                return Err(AppError::Invalid(format!(
                    "host port {} is already published by `{}`",
                    p.host, other.name
                )));
            }
        }
        let update = ServiceUpdate {
            version_id: service.version_id,
            constraint: &service.constraint,
            env: &service.env,
            secret_env: &service.secret_env,
            publish: &publish,
            history: None,
        };
        self.store
            .workloads()
            .update_service(wl.id, name, update)
            .await?;
        self.write_spec(workload).await?;
        self.share_port_claims(&wl.target).await;
        Ok(self.service_show(workload, name).await?.0)
    }

    /// Publishes every port the service's registry version declares that it does not
    /// publish yet, each at a host port ikit picks (on `bind` only, if given).
    pub async fn service_publish_auto(
        &self,
        workload: &str,
        name: &str,
        bind: Option<String>,
    ) -> Result<ServiceInstance> {
        let (_, version) = self.service_show(workload, name).await?;
        if version.spec.ports.is_empty() {
            return Err(AppError::Invalid(format!(
                "`{name}` declares no ports in the registry; pass them, e.g. `ikit svc publish {name} 80`"
            )));
        }
        let add = version
            .spec
            .ports
            .iter()
            .map(|p| PortRequest {
                bind: bind.clone(),
                host: None,
                container: p.container,
                udp: p.protocol == ikit_core::registry::Protocol::Udp,
            })
            .collect();
        self.service_publish(workload, name, add, &[]).await
    }

    /// The target's taken host ports, with this service's stored ports replaced by the ones
    /// being published (`publish`), so ports it stops publishing can be picked again.
    async fn publish_picker(
        &self,
        workload: &str,
        name: &str,
        publish: &[PublishedPort],
    ) -> Result<HostPorts> {
        let wl = self.workload_get(workload).await?;
        let scope = ClaimScope {
            probe: true,
            ..ClaimScope::default()
        };
        let mut ports = self.host_ports(&wl.target, scope).await?;
        for note in &ports.notes {
            tracing::warn!("{note}");
        }
        let owner = Owner::Service {
            workload: workload.to_owned(),
            service: name.to_owned(),
        };
        ports.claims.retain(|c| c.owner != owner);
        ports.claims.extend(publish.iter().map(|p| Claim {
            port: p.clone(),
            owner: owner.clone(),
        }));
        Ok(ports)
    }

    /// The env a service runs with: registry defaults, values set on the instance, and
    /// secret values from the keychain (`from:` references are not resolved).
    pub(crate) async fn service_env(
        &self,
        workload: &str,
        name: &str,
    ) -> Result<BTreeMap<String, String>> {
        let (service, version) = self.service_show(workload, name).await?;
        let mut env: BTreeMap<String, String> = version
            .spec
            .env
            .iter()
            .filter_map(|v| Some((v.name.clone(), v.default.clone()?)))
            .collect();
        env.extend(service.env.clone());
        if !service.secret_env.is_empty() {
            let key = self.service_secret_key(workload, name);
            if let Some(json) = self.secrets.get(&key)? {
                let secrets: BTreeMap<String, String> =
                    serde_json::from_str(&json).map_err(|e| {
                        AppError::Invalid(format!("secret {key} is not valid JSON: {e}"))
                    })?;
                env.extend(secrets);
            }
        }
        Ok(env)
    }

    /// Generates the `generate:` secrets `workload`'s services' versions declare and they
    /// don't have yet (a version edited in place, e.g. wired to its own database user).
    /// Returns `service: VAR` for each.
    pub(crate) async fn fill_missing_generated(&self, workload: &str) -> Result<Vec<String>> {
        let mut made = Vec::new();
        for s in self.services_list(workload).await? {
            let (_, version) = self.service_show(workload, &s.name).await?;
            let missing: Vec<String> = version
                .spec
                .env
                .iter()
                .filter(|v| v.generate.is_some() && !s.secret_env.contains(&v.name))
                .map(|v| v.name.clone())
                .collect();
            if missing.is_empty() {
                continue;
            }
            self.service_set_env_generating(workload, &s.name, BTreeMap::new(), &[], &missing)
                .await?;
            made.extend(missing.iter().map(|m| format!("{}: {m}", s.name)));
        }
        Ok(made)
    }

    /// Sets how many containers `name` runs in `workload`, over its registry version's
    /// `replicas`; `None` goes back to the registry's. Refused where copies would collide:
    /// a published host port, or a data service's volume. Takes effect on the next apply.
    pub async fn service_scale(
        &self,
        workload: &str,
        name: &str,
        replicas: Option<u32>,
    ) -> Result<ServiceInstance> {
        let wl = self.workload_get(workload).await?;
        let (svc, version) = self.service_show(workload, name).await?;
        if replicas == Some(0) {
            return Err(AppError::Invalid(
                "replicas must be at least 1 (stop a service with `ikit svc rm`)".to_owned(),
            ));
        }
        if let Some(n) = replicas.or(version.spec.replicas).filter(|&n| n > 1) {
            if !svc.publish.is_empty() {
                return Err(AppError::Invalid(format!(
                    "`{name}` publishes host ports; {n} replicas would fight over them (unpublish them with `ikit svc publish {name} --remove <port>`)"
                )));
            }
            if svc.group == Category::Data && !version.spec.volumes.is_empty() {
                return Err(AppError::Invalid(format!(
                    "`{name}` keeps data in a volume; {n} replicas would share it and corrupt it"
                )));
            }
        }
        self.store
            .workloads()
            .set_service_replicas(wl.id, name, replicas)
            .await?;
        self.write_spec(workload).await?;
        Ok(self.service_show(workload, name).await?.0)
    }

    /// Points `name`'s database references (`service:postgres.…` in `DATABASE_URL`,
    /// `PGHOST`, …) at the postgres `instance` of this workload, or back to the default one
    /// (`None`). Its workers (services reading its `DB_*` values) follow. Returns the
    /// services changed. Takes effect on the next apply; the database user is made in that
    /// postgres by the `service-dbs` hook.
    pub async fn service_db(
        &self,
        workload: &str,
        name: &str,
        instance: Option<&str>,
    ) -> Result<Vec<String>> {
        let wl = self.workload_get(workload).await?;
        let services = self.store.workloads().services(wl.id).await?;
        let svc = services
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| AppError::NotFound(format!("service `{name}` in {workload}")))?;
        if let Some(i) = instance {
            let target = services
                .iter()
                .find(|s| s.name == i)
                .ok_or_else(|| AppError::NotFound(format!("service `{i}` in {workload}")))?;
            if !target.is_postgres() {
                return Err(AppError::Invalid(format!(
                    "`{i}` ({}) is not a postgres service",
                    target.image
                )));
            }
        }
        let mut specs = BTreeMap::new();
        for s in &services {
            let (_, version) = self.service_show(workload, &s.name).await?;
            specs.insert(s.name.clone(), version.spec);
        }
        let is_pg = |n: &str| {
            services
                .iter()
                .any(|p| p.is_postgres() && (p.name == n || p.registry_service == n))
                || ikit_core::SqlEngine::detect(n) == Some(ikit_core::SqlEngine::Postgres)
        };
        // The names it reaches postgres by, and those it already picked an instance for.
        let pg_keys = |s: &ServiceInstance| -> BTreeSet<String> {
            service_refs(&specs[&s.name])
                .into_iter()
                .filter(|n| is_pg(n))
                .chain(
                    s.uses
                        .iter()
                        .filter(|(_, i)| is_pg(i))
                        .map(|(k, _)| k.clone()),
                )
                .collect()
        };
        if pg_keys(svc).is_empty() {
            return Err(AppError::Invalid(format!(
                "`{name}` reads no postgres (no `service:postgres…` in its env), so it has no database to pick"
            )));
        }
        // A worker shares its service's database user (`service:<name>.env.DB_PASSWORD`).
        let reads_db = format!("service:{name}.env.DB_");
        let workers = services.iter().filter(|w| {
            w.name != name
                && specs[&w.name]
                    .env
                    .iter()
                    .any(|e| e.from.as_deref().is_some_and(|f| f.contains(&reads_db)))
        });
        let mut changed = Vec::new();
        for s in std::iter::once(svc).chain(workers) {
            let mut uses = s.uses.clone();
            for k in pg_keys(s) {
                match instance {
                    Some(i) => uses.insert(k, i.to_owned()),
                    None => uses.remove(&k),
                };
            }
            if uses != s.uses {
                self.store
                    .workloads()
                    .set_service_uses(wl.id, &s.name, &uses)
                    .await?;
                changed.push(s.name.clone());
            }
        }
        self.write_spec(workload).await?;
        self.sync_auto_hooks(workload).await?;
        Ok(changed)
    }

    /// Sets the other services of this workload `name` starts after, on top of its registry
    /// version's `depends_on` (empty: none). Refuses unknown names, itself, and a cycle with
    /// the registry's dependencies. Returns whether it changed. Takes effect on the next
    /// apply.
    pub async fn service_depends(
        &self,
        workload: &str,
        name: &str,
        deps: &[String],
    ) -> Result<bool> {
        let wl = self.workload_get(workload).await?;
        let services = self.store.workloads().services(wl.id).await?;
        let svc = services
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| AppError::NotFound(format!("service `{name}` in {workload}")))?;
        let mut wanted: Vec<String> = Vec::new();
        for d in deps {
            if d == name {
                return Err(AppError::Invalid(format!(
                    "`{name}` can't depend on itself"
                )));
            }
            if !services.iter().any(|s| &s.name == d) {
                return Err(AppError::NotFound(format!("service `{d}` in {workload}")));
            }
            if !wanted.contains(d) {
                wanted.push(d.clone());
            }
        }
        if wanted == svc.depends_on {
            return Ok(false);
        }
        // Every service's dependencies, by instance name: its registry version's (resolved
        // as compose does) and the ones it adds, with `name`'s new ones.
        let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for s in &services {
            let (_, version) = self.service_show(workload, &s.name).await?;
            let mut out: BTreeSet<String> = version
                .spec
                .depends_on
                .iter()
                .filter_map(|dep| match s.uses.get(&dep.name) {
                    Some(p) => Some(p.clone()),
                    None => services
                        .iter()
                        .find(|o| {
                            o.registry_service == dep.name && dep.constraint.matches(&o.version)
                        })
                        .map(|o| o.name.clone()),
                })
                .collect();
            let extra = if s.name == name {
                &wanted
            } else {
                &s.depends_on
            };
            out.extend(extra.iter().cloned());
            graph.insert(s.name.clone(), out);
        }
        if let Some(path) = depends_cycle(&graph, name) {
            return Err(AppError::Invalid(format!(
                "that makes a loop: {}",
                path.join(" → ")
            )));
        }
        self.store
            .workloads()
            .set_service_depends_on(wl.id, name, &wanted)
            .await?;
        self.write_spec(workload).await?;
        Ok(true)
    }

    /// Removes services and their keychain secrets. Unknown names are an error.
    pub async fn services_remove(&self, workload: &str, names: &[String]) -> Result<()> {
        let wl = self.workload_get(workload).await?;
        let hooks = self.store.hooks().list(wl.id).await?;
        if let Some(h) = hooks.iter().find(|h| {
            h.action
                .service()
                .is_some_and(|s| names.iter().any(|n| n == s))
        }) {
            return Err(AppError::InUse {
                what: format!("service `{}`", h.action.service().unwrap_or_default()),
                by: vec![format!(
                    "hook `{}` (remove it with `ikit hook rm {}`)",
                    h.name, h.name
                )],
            });
        }
        let services = self.store.workloads().services(wl.id).await?;
        for n in names {
            if !services.iter().any(|s| &s.name == n) {
                return Err(AppError::NotFound(format!("service `{n}` in {workload}")));
            }
        }
        // A service another one picked as its database stays until that one picks another.
        let users: Vec<String> = services
            .iter()
            .filter(|s| !names.contains(&s.name))
            .flat_map(|s| {
                s.uses
                    .values()
                    .filter(|i| names.contains(i))
                    .map(move |i| format!("{} uses {i} (`ikit svc db {} --reset`)", s.name, s.name))
            })
            .collect();
        if !users.is_empty() {
            return Err(AppError::InUse {
                what: names.join(", "),
                by: users,
            });
        }
        self.store.workloads().remove_services(wl.id, names).await?;
        // The ones left stop waiting for them.
        for s in services.iter().filter(|s| !names.contains(&s.name)) {
            if s.depends_on.iter().any(|d| names.contains(d)) {
                let kept: Vec<String> = s
                    .depends_on
                    .iter()
                    .filter(|d| !names.contains(d))
                    .cloned()
                    .collect();
                self.store
                    .workloads()
                    .set_service_depends_on(wl.id, &s.name, &kept)
                    .await?;
            }
        }
        self.remove_service_routes(&wl, names).await?;
        for s in services
            .iter()
            .filter(|s| names.contains(&s.name) && !s.secret_env.is_empty())
        {
            self.secrets
                .delete(&self.service_secret_key(workload, &s.name))?;
        }
        self.write_spec(workload).await?;
        // A hook ikit attached for them may not be needed any more.
        if let Err(e) = self.sync_auto_hooks(workload).await {
            tracing::warn!("attaching hooks to {workload}: {e}");
        }
        // Their published ports and route upstreams are free now.
        self.share_port_claims(&wl.target).await;
        Ok(())
    }

    /// Removes a whole service group. Returns the removed service names.
    pub async fn group_remove(&self, workload: &str, group: Category) -> Result<Vec<String>> {
        let names: Vec<String> = self
            .services_list(workload)
            .await?
            .into_iter()
            .filter(|s| s.group == group)
            .map(|s| s.name)
            .collect();
        if names.is_empty() {
            return Err(AppError::NotFound(format!("{group} group in {workload}")));
        }
        self.services_remove(workload, &names).await?;
        Ok(names)
    }

    /// Unmet dependencies across the whole workload.
    pub async fn workload_unmet_dependencies(
        &self,
        workload: &str,
    ) -> Result<Vec<UnmetDependency>> {
        let services = self.services_list(workload).await?;
        let provided = self.linked_services(workload).await?;
        Ok(unmet(&self.specs_for(&services).await?, &provided))
    }

    /// The registry services the workloads `workload` links to run.
    async fn linked_services(&self, workload: &str) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        for l in self.workload_links(workload).await?.links_to {
            out.extend(
                self.services_list(&l)
                    .await?
                    .into_iter()
                    .map(|s| s.registry_service),
            );
        }
        Ok(out)
    }

    /// `(instance, registry service, version, spec)` for each service.
    pub(crate) async fn specs_for(
        &self,
        services: &[ServiceInstance],
    ) -> Result<Vec<(String, String, Version, ServiceSpec)>> {
        let mut specs: BTreeMap<i64, ServiceSpec> = BTreeMap::new();
        for entry in self.store.registry().list().await? {
            specs.extend(entry.versions.into_iter().map(|v| (v.id, v.spec)));
        }
        Ok(services
            .iter()
            .map(|s| {
                // Two instances of one version share its spec.
                let spec = specs.get(&s.version_id).cloned().unwrap_or_default();
                (
                    s.name.clone(),
                    s.registry_service.clone(),
                    s.version.clone(),
                    spec,
                )
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use ikit_core::Connection;
    use ikit_core::registry::{ServiceDef, VersionDef};

    use super::*;
    use crate::SecretStore;
    use crate::testing::app;

    fn req(
        registry: &str,
        constraint: &str,
        group: Category,
        env: &[(&str, &str)],
    ) -> ServiceRequest {
        ServiceRequest {
            name: None,
            registry: registry.to_owned(),
            constraint: constraint.parse().unwrap(),
            group,
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            backends: Vec::new(),
        }
    }

    async fn setup() -> (
        tempfile::TempDir,
        App,
        std::sync::Arc<crate::MemorySecretStore>,
    ) {
        let (dir, app, secrets) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let mut api = VersionDef::new(
            Version::new(1, 4, 2),
            "ghcr.io/acme/orders-api:1.4.2".into(),
            ServiceSpec::default(),
        );
        api.depends_on = vec!["postgres@^16".parse().unwrap()];
        app.registry_add(ServiceDef {
            name: "orders-api".into(),
            display_name: None,
            description: None,
            category: Category::App,
            tags: vec![],
            owner: None,
            homepage: None,
            icon: None,
            versions: vec![api],
        })
        .await
        .unwrap();
        (dir, app, secrets)
    }

    #[tokio::test]
    async fn scale_overrides_the_registry_and_refuses_copies_that_collide() {
        let (_dir, app, _) = setup().await;
        let wl = "dev-wl-acme-00001";
        app.services_add(
            wl,
            vec![
                req(
                    "postgres",
                    "^16",
                    Category::Data,
                    &[("POSTGRES_PASSWORD", "pw")],
                ),
                req("orders-api", "*", Category::App, &[]),
            ],
        )
        .await
        .unwrap();
        let svc = app.service_scale(wl, "orders-api", Some(3)).await.unwrap();
        assert_eq!(svc.replicas, Some(3));
        let spec =
            std::fs::read_to_string(app.org().dir.join("workloads").join(format!("{wl}.yaml")))
                .unwrap();
        assert!(spec.contains("replicas: 3"), "{spec}");
        assert_eq!(
            app.service_scale(wl, "orders-api", None)
                .await
                .unwrap()
                .replicas,
            None
        );
        assert!(app.service_scale(wl, "orders-api", Some(0)).await.is_err());
        // A database's copies would share its volume.
        let e = app
            .service_scale(wl, "postgres", Some(2))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("corrupt"), "{e}");
        // Copies would fight over a published host port.
        app.service_publish(
            wl,
            "orders-api",
            vec!["127.0.0.1:18080:8080".parse().unwrap()],
            &[],
        )
        .await
        .unwrap();
        let e = app
            .service_scale(wl, "orders-api", Some(2))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("publishes host ports"), "{e}");
        assert!(
            app.service_scale(wl, "orders-api", Some(1)).await.is_ok(),
            "one is always fine"
        );
    }

    #[tokio::test]
    async fn depends_adds_start_order_and_refuses_loops() {
        let (_dir, app, _) = setup().await;
        let wl = "dev-wl-acme-00001";
        app.services_add(
            wl,
            vec![
                req(
                    "postgres",
                    "^16",
                    Category::Data,
                    &[("POSTGRES_PASSWORD", "pw")],
                ),
                req("orders-api", "*", Category::App, &[]),
            ],
        )
        .await
        .unwrap();
        let mut worker = req("orders-api", "*", Category::App, &[]);
        worker.name = Some("orders-worker".into());
        app.services_add(wl, vec![worker]).await.unwrap();
        let deps = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        assert!(
            app.service_depends(wl, "orders-worker", &deps(&["orders-api", "orders-api"]))
                .await
                .unwrap()
        );
        let svc = app.service_show(wl, "orders-worker").await.unwrap().0;
        assert_eq!(svc.depends_on, ["orders-api"]);
        let spec =
            std::fs::read_to_string(app.org().dir.join("workloads").join(format!("{wl}.yaml")))
                .unwrap();
        assert!(spec.contains("depends_on"), "{spec}");
        // Unchanged: nothing to do.
        assert!(
            !app.service_depends(wl, "orders-worker", &deps(&["orders-api"]))
                .await
                .unwrap()
        );

        let e = app
            .service_depends(wl, "orders-api", &deps(&["orders-api"]))
            .await;
        assert!(e.unwrap_err().to_string().contains("itself"));
        let e = app
            .service_depends(wl, "orders-api", &deps(&["nope"]))
            .await;
        assert!(e.is_err());
        let e = app
            .service_depends(wl, "orders-api", &deps(&["orders-worker"]))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("loop"), "{e}");
        // With the registry's: orders-api waits for postgres already.
        let e = app
            .service_depends(wl, "postgres", &deps(&["orders-api"]))
            .await
            .unwrap_err();
        assert!(
            e.to_string().contains("postgres → orders-api → postgres"),
            "{e}"
        );

        // Removing what it waits for drops it from the list.
        app.services_remove(wl, &deps(&["orders-api"]))
            .await
            .unwrap();
        let svc = app.service_show(wl, "orders-worker").await.unwrap().0;
        assert!(svc.depends_on.is_empty());
    }

    #[tokio::test]
    async fn add_splits_secrets_and_reports_unmet_dependencies() {
        let (_dir, app, secrets) = setup().await;

        let report = app
            .services_add(
                "dev-wl-acme-00001",
                vec![req("orders-api", "^1", Category::App, &[])],
            )
            .await
            .unwrap();
        assert_eq!(report.added.len(), 1);
        assert_eq!(report.unmet.len(), 1);
        assert_eq!(report.unmet[0].dependency.to_string(), "postgres@^16");

        let pg = req(
            "postgres",
            "16",
            Category::Data,
            &[("POSTGRES_PASSWORD", "pw"), ("POSTGRES_DB", "orders")],
        );
        let report = app
            .services_add("dev-wl-acme-00001", vec![pg])
            .await
            .unwrap();
        let svc = &report.added[0];
        assert_eq!(svc.version, Version::new(16, 6, 0));
        assert_eq!(
            svc.env,
            BTreeMap::from([("POSTGRES_DB".to_owned(), "orders".to_owned())])
        );
        assert_eq!(svc.secret_env, ["POSTGRES_PASSWORD"]);
        assert_eq!(
            secrets
                .get("org/acme/workload/dev-wl-acme-00001/postgres")
                .unwrap()
                .as_deref(),
            Some(r#"{"POSTGRES_PASSWORD":"pw"}"#)
        );
        assert!(
            app.workload_unmet_dependencies("dev-wl-acme-00001")
                .await
                .unwrap()
                .is_empty()
        );

        let spec = std::fs::read_to_string(app.org().workload_spec("dev-wl-acme-00001")).unwrap();
        assert!(
            spec.contains("resolved: 16.6.0") && !spec.contains("pw"),
            "{spec}"
        );
    }

    #[tokio::test]
    async fn add_validates_env_and_names() {
        let (_dir, app, _) = setup().await;
        let missing = app
            .services_add(
                "dev-wl-acme-00001",
                vec![req("postgres", "16", Category::Data, &[])],
            )
            .await;
        assert!(matches!(missing, Err(AppError::Invalid(m)) if m.contains("POSTGRES_PASSWORD")));
        let unknown = app
            .services_add(
                "dev-wl-acme-00001",
                vec![req(
                    "postgres",
                    "16",
                    Category::Data,
                    &[("POSTGRES_PASSWORD", "x"), ("NOPE", "1")],
                )],
            )
            .await;
        assert!(matches!(unknown, Err(AppError::Invalid(m)) if m.contains("NOPE")));

        let pg = req(
            "postgres",
            "16",
            Category::Data,
            &[("POSTGRES_PASSWORD", "x")],
        );
        let dup = app
            .services_add("dev-wl-acme-00001", vec![pg.clone(), pg])
            .await;
        assert!(matches!(dup, Err(AppError::AlreadyExists(_))));
        assert!(
            app.services_list("dev-wl-acme-00001")
                .await
                .unwrap()
                .is_empty(),
            "nothing written on failure"
        );
    }

    #[tokio::test]
    async fn secret_value_reads_only_declared_secrets() {
        let (_dir, app, _secrets) = setup().await;
        let pg = req(
            "postgres",
            "16",
            Category::Data,
            &[("POSTGRES_PASSWORD", "pw"), ("POSTGRES_DB", "orders")],
        );
        app.services_add("dev-wl-acme-00001", vec![pg])
            .await
            .unwrap();

        let wl = "dev-wl-acme-00001";
        assert_eq!(
            app.service_secret_value(wl, "postgres", "POSTGRES_PASSWORD")
                .await
                .unwrap(),
            "pw"
        );
        // Plain env vars and unknown names are not secrets.
        for key in ["POSTGRES_DB", "NOPE"] {
            assert!(matches!(
                app.service_secret_value(wl, "postgres", key).await,
                Err(AppError::NotFound(_))
            ));
        }
        assert!(matches!(
            app.service_secret_value(wl, "nope", "POSTGRES_PASSWORD")
                .await,
            Err(AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn upgrade_set_and_remove() {
        let (_dir, app, secrets) = setup().await;
        let pg = req(
            "postgres",
            "16",
            Category::Data,
            &[("POSTGRES_PASSWORD", "pw")],
        );
        app.services_add("dev-wl-acme-00001", vec![pg])
            .await
            .unwrap();

        let (old, new) = app
            .service_upgrade(
                "dev-wl-acme-00001",
                "postgres",
                Some("^17".parse().unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(old, Version::new(16, 6, 0));
        assert_eq!(new.version, Version::new(17, 2, 0));
        assert_eq!(new.constraint.to_string(), "^17");

        let set = BTreeMap::from([
            ("POSTGRES_DB".to_owned(), "x".to_owned()),
            ("POSTGRES_PASSWORD".to_owned(), "new".to_owned()),
        ]);
        let svc = app
            .service_set_env("dev-wl-acme-00001", "postgres", set, &[])
            .await
            .unwrap();
        assert_eq!(svc.env["POSTGRES_DB"], "x");
        assert_eq!(
            secrets
                .get("org/acme/workload/dev-wl-acme-00001/postgres")
                .unwrap()
                .as_deref(),
            Some(r#"{"POSTGRES_PASSWORD":"new"}"#)
        );
        // The password is required, so it cannot be unset.
        assert!(
            app.service_set_env(
                "dev-wl-acme-00001",
                "postgres",
                BTreeMap::new(),
                &["POSTGRES_PASSWORD".into()]
            )
            .await
            .is_err()
        );

        assert_eq!(
            app.group_remove("dev-wl-acme-00001", Category::Data)
                .await
                .unwrap(),
            ["postgres"]
        );
        assert_eq!(
            secrets
                .get("org/acme/workload/dev-wl-acme-00001/postgres")
                .unwrap(),
            None
        );
        assert!(
            app.registry_remove("postgres").await.is_ok(),
            "no longer in use"
        );
    }

    #[tokio::test]
    async fn edit_moves_groups_and_changes_version_and_env_together() {
        let (_dir, app, secrets) = setup().await;
        let wl = "dev-wl-acme-00001";
        let pg = req(
            "postgres",
            "16",
            Category::Data,
            &[("POSTGRES_PASSWORD", "pw")],
        );
        app.services_add(wl, vec![pg]).await.unwrap();

        // Group, version and env in one edit; the keychain value is left alone.
        let edited = app
            .service_edit(
                wl,
                "postgres",
                ServiceEdit {
                    group: Some(Category::Platform),
                    constraint: Some("^17".parse().unwrap()),
                    set: BTreeMap::from([("POSTGRES_DB".to_owned(), "orders".to_owned())]),
                    ..ServiceEdit::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(edited.previous_group, Category::Data);
        assert_eq!(edited.previous_version, Version::new(16, 6, 0));
        let svc = &edited.service;
        assert_eq!(svc.group, Category::Platform);
        assert_eq!(svc.version, Version::new(17, 2, 0));
        assert_eq!(svc.constraint.to_string(), "^17");
        assert_eq!(svc.env["POSTGRES_DB"], "orders");
        assert_eq!(svc.secret_env, ["POSTGRES_PASSWORD"]);
        assert_eq!(
            secrets
                .get("org/acme/workload/dev-wl-acme-00001/postgres")
                .unwrap()
                .as_deref(),
            Some(r#"{"POSTGRES_PASSWORD":"pw"}"#)
        );
        let spec = std::fs::read_to_string(app.org().workload_spec(wl)).unwrap();
        assert!(spec.contains("platform"), "{spec}");

        // A bad part fails the whole edit: the group does not move either.
        let bad = app
            .service_edit(
                wl,
                "postgres",
                ServiceEdit {
                    group: Some(Category::App),
                    set: BTreeMap::from([("NOPE".to_owned(), "1".to_owned())]),
                    ..ServiceEdit::default()
                },
            )
            .await;
        assert!(matches!(bad, Err(AppError::Invalid(m)) if m.contains("NOPE")));
        let (svc, _) = app.service_show(wl, "postgres").await.unwrap();
        assert_eq!(svc.group, Category::Platform);
        assert!(!svc.env.contains_key("NOPE"));

        // An empty edit and an unknown service are errors.
        assert!(matches!(
            app.service_edit(wl, "postgres", ServiceEdit::default())
                .await,
            Err(AppError::Invalid(_))
        ));
        assert!(matches!(
            app.service_edit(
                wl,
                "nope",
                ServiceEdit {
                    group: Some(Category::App),
                    ..ServiceEdit::default()
                }
            )
            .await,
            Err(AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn generated_secrets_come_only_with_adds_and_version_switches() {
        use ikit_core::registry::EnvVar;
        let (_dir, app, secrets) = setup().await;
        let wl = "dev-wl-acme-00001";
        let key = "org/acme/workload/dev-wl-acme-00001/worker";
        let generated = |name: &str| EnvVar {
            name: name.into(),
            secret: true,
            generate: Some(Generate::Password),
            ask: None,
            ask_key: None,
            ask_scope: None,
            ..EnvVar::default()
        };
        let spec = |env: Vec<EnvVar>| ServiceSpec {
            env,
            ..ServiceSpec::default()
        };
        let one = VersionDef::new(
            Version::new(1, 0, 0),
            "worker:1".into(),
            spec(vec![generated("TOKEN")]),
        );
        let two = VersionDef::new(
            Version::new(2, 0, 0),
            "worker:2".into(),
            spec(vec![generated("TOKEN"), generated("PEPPER")]),
        );
        app.registry_add(ServiceDef {
            name: "worker".into(),
            display_name: None,
            description: None,
            category: Category::App,
            tags: vec![],
            owner: None,
            homepage: None,
            icon: None,
            versions: vec![one, two],
        })
        .await
        .unwrap();
        app.services_add(wl, vec![req("worker", "1", Category::App, &[])])
            .await
            .unwrap();
        let stored = |s: &crate::MemorySecretStore| -> BTreeMap<String, String> {
            serde_json::from_str(&s.get(key).unwrap().unwrap_or_else(|| "{}".into())).unwrap()
        };
        assert!(stored(&secrets).contains_key("TOKEN"));

        // Unsetting a generated secret leaves it unset: it is not rotated behind your back.
        let svc = app
            .service_set_env(wl, "worker", BTreeMap::new(), &["TOKEN".into()])
            .await
            .unwrap();
        assert!(svc.secret_env.is_empty());
        assert!(!stored(&secrets).contains_key("TOKEN"));

        // A group move alone generates nothing either.
        let edited = app
            .service_edit(
                wl,
                "worker",
                ServiceEdit {
                    group: Some(Category::Platform),
                    ..ServiceEdit::default()
                },
            )
            .await
            .unwrap();
        assert!(edited.service.secret_env.is_empty());

        // Switching to a version generates what the service lacks, except what is unset.
        let edited = app
            .service_edit(
                wl,
                "worker",
                ServiceEdit {
                    constraint: Some("2".parse().unwrap()),
                    ..ServiceEdit::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(edited.service.version, Version::new(2, 0, 0));
        assert_eq!(edited.service.secret_env, ["PEPPER", "TOKEN"]);
        let s = stored(&secrets);
        assert!(s.contains_key("PEPPER") && s.contains_key("TOKEN"));
    }

    #[tokio::test]
    async fn registry_entries_in_use_cannot_be_removed() {
        let (_dir, app, _) = setup().await;
        app.services_add(
            "dev-wl-acme-00001",
            vec![req("redis", "latest", Category::Data, &[])],
        )
        .await
        .unwrap();
        match app.registry_remove("redis").await {
            Err(AppError::InUse { by, .. }) => assert_eq!(by, ["dev-wl-acme-00001/redis"]),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            app.registry_version_remove("redis", &Version::new(7, 4, 1))
                .await,
            Err(AppError::InUse { .. })
        ));
    }

    #[test]
    fn generated_secrets_have_their_shape() {
        let p = super::generate_secret(ikit_core::Generate::Password);
        assert_eq!(p.len(), 32);
        assert!(p.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(p, super::generate_secret(ikit_core::Generate::Password));
        let h = super::generate_secret(ikit_core::Generate::Hex32);
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            super::generate_secret(ikit_core::Generate::Base64_32).len(),
            44
        );
        assert_eq!(super::base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(super::base64(b"fo"), "Zm8=");
    }
}
