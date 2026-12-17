//! State access for ikit. Callers depend on [`StateStore`] only; SQLite is the one
//! backend today, a Postgres backend for teams can be added later behind the same trait.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ikit_core::env_history::{EnvChangeEntry, EnvChangeRecord, EnvHistoryQuery};
use ikit_core::registry::{
    ImportMode, ImportReport, RegistryLogin, ServiceDef, Source, Usage, VersionDef,
};
use ikit_core::target::{Check, TargetOrigin};
use ikit_core::{AutoRoutes, EdgeConfig, Redirect, Route, RouteBackend, RouteOrigin, TlsMode};
use ikit_core::{
    Backend, BackendOptions, Backup, Binding, Category, Connection, DockerNetwork, Hook,
    HookAction, HookPhase, HookRunRecord, Identity, Network, NetworkOrigin, Profile, ProfileKind,
    PublishedPort, RegistryEntry, RegistryVersion, Resource, ResourceApi, ResourceOrigin,
    ResourceProvider, ResourceStatus, RoleAction, RoleRun, RoleSelection, Run, RunAction,
    RunResult, Script, ScriptRunRecord, ScriptVersion, ServiceInstance, SqlEngine, Storage,
    StorageOptions, StorageProvider, Target, TargetStatus, VersionConstraint, Workload,
    WorkloadStatus,
};
use ikit_core::{Interpreter, RunsOn, ScriptSpec};
use semver::Version;

mod sqlite;

pub use sqlite::{OpenReport, SqliteStore, schema_version, snapshot_to};

pub type Result<T, E = StateError> = std::result::Result<T, E>;

pub trait StateStore: Send + Sync {
    fn profiles(&self) -> &dyn ProfileRepo;
    fn registry(&self) -> &dyn RegistryRepo;
    fn targets(&self) -> &dyn TargetRepo;
    fn workloads(&self) -> &dyn WorkloadRepo;
    fn hooks(&self) -> &dyn HookRepo;
    fn storage(&self) -> &dyn StorageRepo;
    fn networks(&self) -> &dyn NetworkRepo;
    fn edge(&self) -> &dyn EdgeRepo;
    fn resources(&self) -> &dyn ResourceRepo;
    fn scripts(&self) -> &dyn ScriptRepo;
    fn roles(&self) -> &dyn RoleRepo;
}

#[async_trait]
pub trait ProfileRepo: Send + Sync {
    /// Fails with [`StateError::Conflict`] if a profile with the same kind and name exists.
    async fn insert(&self, new: NewProfile<'_>) -> Result<Profile>;
    async fn get(&self, kind: ProfileKind, name: &str) -> Result<Option<Profile>>;
    async fn list(&self, kind: Option<ProfileKind>) -> Result<Vec<Profile>>;
    /// Replaces a profile's config and secret keys. Returns `None` if it does not exist.
    async fn update(&self, new: NewProfile<'_>) -> Result<Option<Profile>>;
    /// Returns whether a profile was deleted.
    async fn delete(&self, kind: ProfileKind, name: &str) -> Result<bool>;
}

#[derive(Debug, Clone, Copy)]
pub struct NewProfile<'a> {
    pub kind: ProfileKind,
    pub name: &'a str,
    pub config: &'a BTreeMap<String, String>,
    pub secret_keys: &'a [String],
}

#[async_trait]
pub trait RegistryRepo: Send + Sync {
    /// All services with their versions (newest first), ordered by name.
    async fn list(&self) -> Result<Vec<RegistryEntry>>;
    async fn get(&self, name: &str) -> Result<Option<RegistryEntry>>;
    /// Fails with [`StateError::Conflict`] if the service exists.
    async fn add_service(&self, def: &ServiceDef, source: Source) -> Result<RegistryEntry>;
    /// Fails with `NotFound` for an unknown service and `Conflict` for an existing version.
    async fn add_version(&self, service: &str, def: &VersionDef) -> Result<RegistryVersion>;
    /// Returns whether the version exists.
    async fn set_deprecated(
        &self,
        service: &str,
        version: &Version,
        deprecated: bool,
    ) -> Result<bool>;
    /// Replaces a service's metadata (the versions in `def` are ignored).
    /// Returns whether the service exists.
    async fn update_service(&self, def: &ServiceDef) -> Result<bool>;
    /// Replaces an existing version's image, digest, spec, notes and deprecation.
    /// Returns whether the version exists.
    async fn update_version(&self, service: &str, def: &VersionDef) -> Result<bool>;
    /// Replaces several versions of a service at once, recording `history` with them: all
    /// or nothing. Fails with [`StateError::NotFound`] naming a version that doesn't exist.
    async fn update_versions(
        &self,
        service: &str,
        defs: &[VersionDef],
        history: Option<EnvHistoryWrite<'_>>,
    ) -> Result<()>;
    /// Fails with [`StateError::InUse`] while a workload uses the service.
    async fn delete_service(&self, name: &str) -> Result<bool>;
    /// Fails with [`StateError::InUse`] while a workload uses the version.
    async fn delete_version(&self, service: &str, version: &Version) -> Result<bool>;
    /// Applies `defs` in one transaction. Definitions must already be validated.
    async fn import(
        &self,
        defs: &[ServiceDef],
        mode: ImportMode,
        source: Source,
    ) -> Result<ImportReport>;
    /// Workload services using the registry service `name`.
    async fn usage(&self, name: &str) -> Result<Vec<Usage>>;
    /// Workload services using any registry service, by registry service, workload, service.
    async fn usage_all(&self) -> Result<Vec<Usage>>;
    async fn logins(&self) -> Result<Vec<RegistryLogin>>;
    /// Adds or replaces the login for `host`.
    async fn set_login(&self, host: &str, username: &str) -> Result<RegistryLogin>;
    async fn delete_login(&self, host: &str) -> Result<bool>;
    /// GitHub users and orgs whose GHCR packages are listed besides the login's own, sorted.
    async fn ghcr_owners(&self) -> Result<Vec<String>>;
    /// Returns whether `owner` was new.
    async fn add_ghcr_owner(&self, owner: &str) -> Result<bool>;
    /// Returns whether `owner` was there.
    async fn remove_ghcr_owner(&self, owner: &str) -> Result<bool>;
}

#[async_trait]
pub trait TargetRepo: Send + Sync {
    /// Fails with [`StateError::Conflict`] if the name is taken.
    async fn insert(
        &self,
        name: &str,
        origin: TargetOrigin,
        connection: &Connection,
    ) -> Result<Target>;
    async fn get(&self, name: &str) -> Result<Option<Target>>;
    async fn list(&self) -> Result<Vec<Target>>;
    /// Replaces how ikit reaches the target; the kind must stay the same.
    async fn update_connection(&self, name: &str, connection: &Connection) -> Result<()>;
    async fn record_checks(&self, name: &str, status: TargetStatus, checks: &[Check])
    -> Result<()>;
    /// Sets or clears this org's reverse proxy on the target.
    async fn set_edge(&self, name: &str, edge: Option<&EdgeConfig>) -> Result<()>;
    /// Fails with [`StateError::InUse`] while workloads run on the target.
    async fn delete(&self, name: &str) -> Result<bool>;
}

#[async_trait]
pub trait WorkloadRepo: Send + Sync {
    /// Allocates the next number for `env` and creates the workload `name(number)`,
    /// atomically: if the name is taken, the number is not used up.
    async fn create(
        &self,
        env: &str,
        target_id: i64,
        name: &(dyn Fn(u32) -> String + Send + Sync),
    ) -> Result<Workload>;
    async fn get(&self, name: &str) -> Result<Option<Workload>>;
    async fn list(&self, env: Option<&str>) -> Result<Vec<Workload>>;
    /// Deletes the workload with its groups and services.
    async fn delete(&self, name: &str) -> Result<bool>;
    /// Services ordered by group, then name.
    async fn services(&self, workload_id: i64) -> Result<Vec<ServiceInstance>>;
    /// Adds services in one transaction, creating their groups as needed.
    /// Fails with [`StateError::Conflict`] if a name is already used in the workload.
    async fn add_services(&self, workload_id: i64, new: &[NewService<'_>]) -> Result<()>;
    /// Replaces a service's own hardening settings; false when there is no such service.
    async fn set_service_hardening(
        &self,
        workload_id: i64,
        name: &str,
        hardening: &ikit_core::hardening::Hardening,
    ) -> Result<bool>;
    /// Sets how many containers a service runs here (`None`: its registry version's);
    /// false when there is no such service.
    async fn set_service_replicas(
        &self,
        workload_id: i64,
        name: &str,
        replicas: Option<u32>,
    ) -> Result<bool>;
    /// Sets which instance a service's `service:<name>` references reach, by that name
    /// (an empty map: the default ones); false when there is no such service.
    async fn set_service_uses(
        &self,
        workload_id: i64,
        name: &str,
        uses: &BTreeMap<String, String>,
    ) -> Result<bool>;
    /// Sets the other services of the workload a service starts after, over its registry
    /// version's `depends_on` (empty: none); false when there is no such service.
    async fn set_service_depends_on(
        &self,
        workload_id: i64,
        name: &str,
        depends_on: &[String],
    ) -> Result<bool>;
    async fn update_service(
        &self,
        workload_id: i64,
        name: &str,
        update: ServiceUpdate<'_>,
    ) -> Result<bool>;
    /// Records env changes that come with no other write (e.g. an export of the secrets).
    async fn record_env(&self, history: EnvHistoryWrite<'_>) -> Result<()>;
    /// Env changes, newest first.
    async fn env_history(&self, q: &EnvHistoryQuery<'_>) -> Result<Vec<EnvChangeRecord>>;
    /// Moves a service to another group (created if needed) and drops groups left empty.
    /// Returns false if the workload has no service by that name.
    async fn move_service(&self, workload_id: i64, name: &str, group: Category) -> Result<bool>;
    /// Removes services by name and drops groups left empty. Returns how many were removed.
    async fn remove_services(&self, workload_id: i64, names: &[String]) -> Result<u64>;
    async fn set_status(&self, workload_id: i64, status: WorkloadStatus) -> Result<()>;
    /// Takes the workload's lock for `holder`, or takes over a lock acquired before
    /// `stale_before`. Returns the current holder if someone else has it.
    async fn try_lock(
        &self,
        workload_id: i64,
        holder: &str,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<String>>;
    async fn unlock(&self, workload_id: i64, holder: &str) -> Result<()>;
    /// Who holds the workload's lock, if anyone.
    async fn lock_holder(&self, workload_id: i64) -> Result<Option<String>>;
    async fn start_run(&self, workload_id: i64, run: NewRun<'_>) -> Result<i64>;
    async fn finish_run(&self, run_id: i64, result: RunResult, error: Option<&str>) -> Result<()>;
    /// Most recent first.
    async fn runs(&self, workload_id: i64, limit: i64) -> Result<Vec<Run>>;
}

#[async_trait]
pub trait StorageRepo: Send + Sync {
    /// Fails with `Conflict` on a taken name.
    async fn insert(&self, new: NewStorage<'_>) -> Result<Storage>;
    async fn get(&self, name: &str) -> Result<Option<Storage>>;
    async fn list(&self) -> Result<Vec<Storage>>;
    async fn delete(&self, name: &str) -> Result<bool>;
    async fn add_backup(&self, new: NewBackup<'_>) -> Result<Backup>;
    async fn backup(&self, id: i64) -> Result<Option<Backup>>;
    /// Newest first, optionally for one workload and service.
    async fn backups(&self, workload: Option<&str>, service: Option<&str>) -> Result<Vec<Backup>>;
    async fn delete_backup(&self, id: i64) -> Result<bool>;
}

#[async_trait]
pub trait ResourceRepo: Send + Sync {
    /// Fails with `Conflict` on a taken name.
    async fn insert_backend(&self, new: NewBackend<'_>) -> Result<Backend>;
    async fn backend(&self, name: &str) -> Result<Option<Backend>>;
    async fn backends(&self) -> Result<Vec<Backend>>;
    /// Fails with `InUse` while a binding or a resource refers to it.
    async fn delete_backend(&self, name: &str) -> Result<bool>;
    async fn bindings(&self) -> Result<Vec<Binding>>;
    /// Creates or replaces the env's binding for the backend's API. Fails with `NotFound`
    /// for an unknown backend.
    async fn bind(&self, env: &str, backend: &str) -> Result<Binding>;
    async fn unbind(&self, env: &str, api: ResourceApi) -> Result<bool>;
    /// Resources of one workload, or of every workload, ordered by workload, service, name.
    async fn list(&self, workload_id: Option<i64>) -> Result<Vec<Resource>>;
    /// Fails with `Conflict` if the service already has a current (not replaced) resource
    /// with that name.
    async fn insert(&self, workload_id: i64, new: NewResource<'_>) -> Result<Resource>;
    /// Records `new` as what its `<service>.<name>` means from now on: every other row of that
    /// address is orphaned and marked replaced by it. Fails with `NotFound` for an unknown
    /// backend.
    async fn insert_replacing(&self, workload_id: i64, new: NewResource<'_>) -> Result<Resource>;
    /// Makes the existing row `id` current again (switching back to a backend it is on), and
    /// the other rows of its address replaced by it.
    async fn make_current(&self, id: i64) -> Result<()>;
    /// Fails with `NotFound` for an unknown backend.
    async fn update(&self, id: i64, update: ResourceUpdate<'_>) -> Result<()>;
    async fn delete(&self, id: i64) -> Result<bool>;
    /// Replaces a backend's options. Fails with `NotFound` for an unknown backend.
    async fn set_backend_options(&self, name: &str, options: &BackendOptions) -> Result<()>;
    /// IAM users of one workload, or of every workload, by workload, service, profile.
    async fn identities(&self, workload_id: Option<i64>) -> Result<Vec<Identity>>;
    /// Fails with `Conflict` if the service already has one for that profile.
    async fn insert_identity(&self, workload_id: i64, new: NewIdentity<'_>) -> Result<Identity>;
    async fn update_identity(&self, id: i64, update: IdentityUpdate<'_>) -> Result<()>;
    async fn delete_identity(&self, id: i64) -> Result<bool>;
}

#[derive(Debug, Clone, Copy)]
pub struct NewIdentity<'a> {
    pub service: &'a str,
    pub profile: &'a str,
    pub user_name: &'a str,
}

/// Every mutable field of an identity; callers start from the current [`Identity`].
#[derive(Debug, Clone, Copy)]
pub struct IdentityUpdate<'a> {
    pub account: Option<&'a str>,
    pub user_arn: Option<&'a str>,
    pub access_key_id: Option<&'a str>,
    pub retiring_key_id: Option<&'a str>,
    pub covers: &'a [String],
    pub status: ResourceStatus,
    pub orphaned: bool,
    pub rotated_at: Option<DateTime<Utc>>,
}

impl<'a> From<&'a Identity> for IdentityUpdate<'a> {
    fn from(i: &'a Identity) -> Self {
        Self {
            account: i.account.as_deref(),
            user_arn: i.user_arn.as_deref(),
            access_key_id: i.access_key_id.as_deref(),
            retiring_key_id: i.retiring_key_id.as_deref(),
            covers: &i.covers,
            status: i.status,
            orphaned: i.orphaned,
            rotated_at: i.rotated_at,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NewBackend<'a> {
    pub name: &'a str,
    pub api: ResourceApi,
    pub provider: ResourceProvider,
    pub profile: Option<&'a str>,
    pub options: &'a BackendOptions,
}

#[derive(Debug, Clone, Copy)]
pub struct NewResource<'a> {
    pub service: &'a str,
    pub name: &'a str,
    pub api: ResourceApi,
    pub backend: Option<&'a str>,
    pub external_id: &'a str,
    pub outputs: &'a BTreeMap<String, String>,
    pub origin: ResourceOrigin,
    pub status: ResourceStatus,
}

/// Every mutable field of a resource; callers start from the current [`Resource`].
#[derive(Debug, Clone, Copy)]
pub struct ResourceUpdate<'a> {
    /// Changes only while pending, when a need that speaks several APIs is put on a backend.
    pub api: ResourceApi,
    pub backend: Option<&'a str>,
    pub external_id: &'a str,
    pub outputs: &'a BTreeMap<String, String>,
    pub origin: ResourceOrigin,
    pub status: ResourceStatus,
    pub orphaned: bool,
    pub replaced_by: Option<i64>,
}

impl<'a> From<&'a Resource> for ResourceUpdate<'a> {
    fn from(r: &'a Resource) -> Self {
        Self {
            api: r.api,
            backend: r.backend.as_deref(),
            external_id: &r.external_id,
            outputs: &r.outputs,
            origin: r.origin,
            status: r.status,
            orphaned: r.orphaned,
            replaced_by: r.replaced_by,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NewStorage<'a> {
    pub name: &'a str,
    pub provider: StorageProvider,
    pub bucket: &'a str,
    pub prefix: &'a str,
    pub profile: Option<&'a str>,
    pub options: &'a StorageOptions,
}

#[derive(Debug, Clone, Copy)]
pub struct NewBackup<'a> {
    pub workload: &'a str,
    pub service: &'a str,
    pub database: Option<&'a str>,
    pub engine: SqlEngine,
    pub storage: &'a str,
    pub object_key: &'a str,
    pub size: i64,
    pub sha256: &'a str,
}

#[async_trait]
pub trait NetworkRepo: Send + Sync {
    /// Fails with `Conflict` on a taken name or network ID.
    async fn insert(&self, new: NewNetwork<'_>) -> Result<Network>;
    async fn get(&self, name: &str) -> Result<Option<Network>>;
    async fn list(&self) -> Result<Vec<Network>>;
    /// Fails with [`StateError::InUse`] while workloads are linked to it.
    async fn delete(&self, name: &str) -> Result<bool>;
    /// Links a workload to a network, replacing any network it was linked to.
    async fn link(&self, workload_id: i64, network_id: i64, sidecar: bool) -> Result<()>;
    /// Turns the ZeroTier sidecar on or off for a linked workload. Returns whether it was
    /// linked.
    async fn set_sidecar(&self, workload_id: i64, sidecar: bool) -> Result<bool>;
    /// Returns whether the workload was linked.
    async fn unlink(&self, workload_id: i64) -> Result<bool>;
    async fn for_workload(&self, workload_id: i64) -> Result<Option<Network>>;
    /// Has a workload's group join an external Docker network. Returns false if it
    /// already did.
    async fn attach_docker(&self, workload_id: i64, network: &str, group: Category)
    -> Result<bool>;
    /// Detaches a Docker network from one group, or from all of them with `None`.
    /// Returns how many attachments were removed.
    async fn detach_docker(
        &self,
        workload_id: i64,
        network: &str,
        group: Option<Category>,
    ) -> Result<u64>;
    /// A workload's external Docker networks, by name then group.
    async fn docker_networks(&self, workload_id: i64) -> Result<Vec<DockerNetwork>>;
    /// Links `consumer` to `provider`. Returns false if it already was.
    async fn link_workload(&self, consumer_id: i64, provider_id: i64) -> Result<bool>;
    /// Returns whether the link existed.
    async fn unlink_workload(&self, consumer_id: i64, provider_id: i64) -> Result<bool>;
    /// Names of the workloads `consumer` links to, sorted.
    async fn providers_of(&self, consumer_id: i64) -> Result<Vec<String>>;
    /// Names of the workloads that link to `provider`, sorted.
    async fn consumers_of(&self, provider_id: i64) -> Result<Vec<String>>;
}

#[async_trait]
pub trait EdgeRepo: Send + Sync {
    /// A workload's routes by host, then path.
    async fn routes(&self, workload_id: i64) -> Result<Vec<Route>>;
    /// Every route in the org with its workload's name.
    async fn all_routes(&self) -> Result<Vec<(String, Route)>>;
    /// Fails with `Conflict` if the workload already routes the host and path.
    async fn insert_route(&self, workload_id: i64, new: NewRoute<'_>) -> Result<Route>;
    /// Returns whether the route existed.
    async fn delete_route(&self, workload_id: i64, host: &str, path: Option<&str>) -> Result<bool>;
    /// Sets or clears a route's snippet; returns whether the route exists.
    async fn set_route_snippet(
        &self,
        workload_id: i64,
        host: &str,
        path: Option<&str>,
        snippet: Option<&str>,
    ) -> Result<bool>;
    /// Removes a service's routes, e.g. when the service is removed.
    async fn delete_service_routes(&self, workload_id: i64, service: &str) -> Result<u64>;
    async fn redirects(&self, workload_id: i64) -> Result<Vec<Redirect>>;
    /// Every redirect in the org with its workload's name.
    async fn all_redirects(&self) -> Result<Vec<(String, Redirect)>>;
    /// Fails with `Conflict` if the workload already redirects the host.
    async fn insert_redirect(&self, workload_id: i64, new: NewRedirect<'_>) -> Result<Redirect>;
    async fn delete_redirect(&self, workload_id: i64, host: &str) -> Result<bool>;
    async fn auto_routes(&self, workload_id: i64) -> Result<Option<AutoRoutes>>;
    /// Turns automatic routes on (or updates them) or off. Existing routes are untouched.
    async fn set_auto_routes(&self, workload_id: i64, auto: Option<&AutoRoutes>) -> Result<()>;
}

#[derive(Debug, Clone, Copy)]
pub struct NewRoute<'a> {
    pub service: &'a str,
    pub port: u16,
    pub host: &'a str,
    pub path: Option<&'a str>,
    pub tls: TlsMode,
    pub upstream_port: u16,
    pub origin: RouteOrigin,
    pub backend: &'a RouteBackend,
    pub snippet: Option<&'a str>,
    pub keep_prefix: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct NewRedirect<'a> {
    pub host: &'a str,
    pub to: &'a str,
    pub permanent: bool,
    pub tls: TlsMode,
}

#[derive(Debug, Clone, Copy)]
pub struct NewNetwork<'a> {
    pub name: &'a str,
    pub network_id: &'a str,
    pub profile: &'a str,
    pub origin: NetworkOrigin,
    pub cidr: Option<&'a str>,
}

#[async_trait]
pub trait HookRepo: Send + Sync {
    /// Adds a hook after the workload's existing ones. Fails with `Conflict` on a taken name.
    async fn insert(&self, workload_id: i64, new: NewHook<'_>) -> Result<Hook>;
    /// In run order.
    async fn list(&self, workload_id: i64) -> Result<Vec<Hook>>;
    async fn delete(&self, workload_id: i64, name: &str) -> Result<bool>;
    /// Replaces a hook's action, keeping its name, phase and place in the run order.
    async fn set_action(&self, workload_id: i64, name: &str, action: &HookAction) -> Result<bool>;
    /// Hooks someone removed after ikit attached them, which ikit leaves off.
    async fn optouts(&self, workload_id: i64) -> Result<Vec<String>>;
    /// Marks `name` as removed by someone (`out`), or clears that.
    async fn set_optout(&self, workload_id: i64, name: &str, out: bool) -> Result<()>;
    async fn record(&self, hook_id: i64, run: ScriptRun<'_>) -> Result<()>;
    /// Most recent first; `hook` limits it to one hook.
    async fn history(
        &self,
        workload_id: i64,
        hook: Option<&str>,
        limit: i64,
    ) -> Result<Vec<HookRunRecord>>;
}

#[async_trait]
pub trait ScriptRepo: Send + Sync {
    /// Adds the script, or replaces the one with the same name (keeping its id).
    async fn upsert(&self, new: NewScript<'_>) -> Result<Script>;
    async fn get(&self, name: &str) -> Result<Option<Script>>;
    /// By name.
    async fn list(&self) -> Result<Vec<Script>>;
    /// Deletes the script and its run history.
    async fn delete(&self, name: &str) -> Result<bool>;
    async fn record(&self, script_id: i64, run: ScriptExecution<'_>) -> Result<()>;
    /// The script's saved versions, newest first.
    async fn versions(&self, name: &str, limit: i64) -> Result<Vec<ScriptVersion>>;
    /// One saved version of the script.
    async fn version(&self, name: &str, id: i64) -> Result<Option<ScriptVersion>>;
    /// Most recent first, optionally for one script and/or one workload (as either side).
    async fn history(
        &self,
        script: Option<&str>,
        workload: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ScriptRunRecord>>;
}

/// Host roles an org picked for its targets, and their runs. The roles themselves are built
/// into ikit; only their names are kept here.
#[async_trait]
pub trait RoleRepo: Send + Sync {
    /// The roles picked for a target, by name.
    async fn selection(&self, target_id: i64) -> Result<Vec<RoleSelection>>;
    /// Picks a role for a target, or replaces the values it runs with.
    async fn select(
        &self,
        target_id: i64,
        role: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<()>;
    /// Returns whether it was picked.
    async fn unselect(&self, target_id: i64, role: &str) -> Result<bool>;
    /// Returns the run's id.
    async fn record(&self, target_id: i64, run: NewRoleRun<'_>) -> Result<i64>;
    /// Newest first.
    async fn history(
        &self,
        target: Option<&str>,
        role: Option<&str>,
        limit: i64,
    ) -> Result<Vec<RoleRun>>;
}

#[derive(Debug, Clone, Copy)]
pub struct NewRoleRun<'a> {
    pub role: &'a str,
    pub action: RoleAction,
    pub checksum: &'a str,
    pub params: &'a BTreeMap<String, String>,
    pub result: RunResult,
    pub exit_code: Option<i32>,
    pub error: Option<&'a str>,
    pub output_tail: Option<&'a str>,
    pub ran_by: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct NewScript<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub interpreter: Interpreter,
    pub runs_on: &'a RunsOn,
    pub body: &'a str,
    pub checksum: &'a str,
    pub spec: &'a ScriptSpec,
    pub source: Option<&'a str>,
    /// Who is adding it, kept with the version when the body changes; '' when unknown.
    pub saved_by: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct ScriptExecution<'a> {
    pub run_id: Option<i64>,
    pub workload: &'a str,
    pub from_workload: Option<&'a str>,
    pub hook: Option<&'a str>,
    pub checksum: &'a str,
    /// Resolved params with secret values masked.
    pub params: &'a BTreeMap<String, String>,
    pub result: RunResult,
    pub exit_code: Option<i32>,
    pub error: Option<&'a str>,
    pub output_tail: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub struct NewHook<'a> {
    pub name: &'a str,
    pub phase: HookPhase,
    pub fail_on_error: bool,
    pub action: &'a HookAction,
    /// The script that attaches it; `None` when a person adds it.
    pub auto: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub struct ScriptRun<'a> {
    pub run_id: Option<i64>,
    pub script: &'a str,
    pub checksum: &'a str,
    pub result: RunResult,
    pub error: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub struct NewRun<'a> {
    pub action: RunAction,
    pub actor: &'a str,
    pub plan_json: &'a str,
    pub compose_yaml: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub struct NewService<'a> {
    pub name: &'a str,
    pub group: Category,
    pub registry_service_id: i64,
    pub version_id: i64,
    pub constraint: &'a VersionConstraint,
    pub env: &'a BTreeMap<String, String>,
    pub secret_env: &'a [String],
}

#[derive(Debug, Clone, Copy)]
pub struct ServiceUpdate<'a> {
    pub version_id: i64,
    pub constraint: &'a VersionConstraint,
    pub env: &'a BTreeMap<String, String>,
    pub secret_env: &'a [String],
    pub publish: &'a [PublishedPort],
    /// Env changes this update makes, recorded in the same transaction.
    pub history: Option<EnvHistoryWrite<'a>>,
}

/// Env changes to record: one action's (`batch`), by `actor`.
#[derive(Debug, Clone, Copy)]
pub struct EnvHistoryWrite<'a> {
    pub batch: &'a str,
    pub actor: &'a str,
    pub entries: &'a [EnvChangeEntry],
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("{0} already exists")]
    Conflict(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0} is in use")]
    InUse(String),
    #[error("state database is corrupt: {0}")]
    Corrupt(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("migrating the state database failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Maps unique and foreign key violations to domain errors naming `what`.
pub(crate) fn map_constraint(what: impl Into<String>) -> impl FnOnce(sqlx::Error) -> StateError {
    move |e| match e {
        sqlx::Error::Database(db) if db.is_unique_violation() => StateError::Conflict(what.into()),
        sqlx::Error::Database(db) if is_foreign_key_violation(db.as_ref()) => {
            StateError::InUse(what.into())
        }
        e => e.into(),
    }
}

/// SQLite reports `ON DELETE RESTRICT` failures as SQLITE_CONSTRAINT_TRIGGER (1811) rather than
/// SQLITE_CONSTRAINT_FOREIGNKEY (787), which sqlx's `is_foreign_key_violation` does not cover.
pub(crate) fn is_foreign_key_violation(db: &dyn sqlx::error::DatabaseError) -> bool {
    db.is_foreign_key_violation() || db.message().contains("FOREIGN KEY constraint failed")
}
