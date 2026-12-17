//! Domain model shared by every ikit crate. No I/O lives here.

/// Defines a fieldless enum stored and parsed as a fixed lowercase string, with
/// `ALL`, `as_str`, `Display`, `FromStr` and serde support.
macro_rules! string_enum {
    ($label:literal, $(#[$meta:meta])* pub enum $name:ident { $($(#[$vmeta:meta])* $variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $($(#[$vmeta])* #[serde(rename = $s)] $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $s),+
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = $crate::UnknownVariant;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::ALL.iter().copied().find(|v| v.as_str() == s).ok_or_else(|| $crate::UnknownVariant {
                    label: $label,
                    value: s.to_owned(),
                    expected: Self::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", "),
                })
            }
        }
    };
}

pub mod config;
pub mod dotenv;
pub mod edge;
pub mod env_history;
pub mod hardening;
pub mod hook;
pub mod network;
pub mod ports;
pub mod profile;
pub mod recipe;
pub mod registry;
pub mod remote;
pub mod resource;
pub mod role;
pub mod script;
pub mod storage;
pub mod target;
pub mod template;
pub mod version;
pub mod workload;

pub use config::{AutoRouteDefaults, Config, EdgeDefaults};
pub use edge::{
    AcmeCa, AutoRoutes, EdgeConfig, EdgeKind, HostManifest, Redirect, Route, RouteBackend,
    RouteOrigin, TlsMode,
};
pub use hook::{
    Hook, HookAction, HookKind, HookPhase, HookRunRecord, HttpAction, McpAction, ScriptAction,
    ScriptState, ScriptStatus, ShellAction, SqlAction, SqlEngine, SqlFile, SqlVia,
};
pub use network::{DockerNetwork, Network, NetworkOrigin, is_docker_network_name};
pub use ports::{PortDefaults, PortRange};
pub use profile::{FieldSpec, Profile, ProfileError, ProfileKind, ProfileValues, Requirement};
pub use recipe::Recipe;
pub use registry::{
    Category, Generate, RegistryEntry, RegistryError, RegistryService, RegistryVersion, ServiceSpec,
};
pub use remote::{Head, LockInfo, RemoteSpec};
pub use resource::{
    Backend, BackendOptions, Binding, Identity, Need, NeedOptions, Resource, ResourceApi,
    ResourceKind, ResourceOrigin, ResourceProvider, ResourceStatus,
};
pub use role::{RoleAction, RoleRun, RoleSelection, RoleState};
pub use script::{
    CsvInput, Interpreter, RunsOn, Script, ScriptAttach, ScriptParam, ScriptRunRecord, ScriptSpec,
    ScriptVersion, SourcePath, is_env_name,
};
pub use storage::{Backup, Storage, StorageOptions, StorageProvider};
pub use target::{Connection, Target, TargetKind, TargetStatus, ZtRoute};
pub use version::{Dependency, VersionConstraint, VersionError};
pub use workload::{
    Exposure, PortRequest, PublishedPort, Run, RunAction, RunResult, ServiceInstance, Workload,
    WorkloadName, WorkloadStatus,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown {label} `{value}` (expected one of: {expected})")]
pub struct UnknownVariant {
    pub label: &'static str,
    pub value: String,
    pub expected: String,
}

/// Names of profiles, targets, registry services and service instances are lowercase
/// slugs so they work as CLI args, file names, keychain accounts and DNS labels.
pub fn is_slug(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub const SLUG_RULE: &str = "1-63 lowercase letters, digits or `-`, starting with a letter or digit and not ending with `-`";
