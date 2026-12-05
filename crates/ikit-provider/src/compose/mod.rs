mod diff;
mod render;

pub use diff::{Change, EnvChange, EnvChangeKind, FieldChange, FieldKind, Plan, diff};
pub use render::{
    LinkedWorkload, RenderError, Rendered, ResourceValues, ServiceInput, WorkloadInput, ZT_SIDECAR,
    ZT_SIDECAR_IMAGE, ZtSidecar, browser_url, image_registry, link_network_name, render,
    resolve_env,
};

/// Main compose file; holds no secret values.
pub const COMPOSE_FILE: &str = "compose.yaml";
/// Override file with secret env values; written with mode 0600.
pub const SECRETS_FILE: &str = "secrets.compose.yaml";
