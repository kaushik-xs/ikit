//! Host roles: what a VM target's host gets before workloads run on it (Docker, a firewall,
//! fail2ban, everyday tools). The roles themselves are built into ikit, the same for every
//! org; which ones an org picked for a target, and every run of one, live in the org's state.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::workload::RunResult;

string_enum! {
    "role action",
    /// What a run did with a role.
    pub enum RoleAction {
        /// Installed or set it up (again).
        Install => "install",
        /// Took it off the host.
        Remove => "remove",
    }
}

string_enum! {
    "role state",
    /// A role on a host, as its check finds it.
    pub enum RoleState {
        /// Its check passed.
        Installed => "installed",
        /// Its check failed.
        Missing => "missing",
        /// The check could not run (the host did not answer, or not as root).
        Unknown => "unknown",
    }
}

/// A role an org picked for a target, with the values it last ran with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoleSelection {
    pub target: String,
    pub role: String,
    pub params: BTreeMap<String, String>,
    pub updated_at: DateTime<Utc>,
}

/// One run of a role on a target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoleRun {
    pub id: i64,
    pub target: String,
    pub role: String,
    pub action: RoleAction,
    /// sha256 of the role's script as this ikit built it, so a run says which version ran.
    pub checksum: String,
    pub params: BTreeMap<String, String>,
    pub result: RunResult,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    /// The end of its output.
    pub output_tail: Option<String>,
    /// Who ran it, e.g. `cli:alice@laptop`.
    pub ran_by: String,
    pub ran_at: DateTime<Utc>,
}
