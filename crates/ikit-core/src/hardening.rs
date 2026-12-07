//! Container hardening: the settings ikit writes into a service's compose (user, read-only
//! root, capabilities, no-new-privileges, limits, log rotation), the profiles an environment
//! picks them from, and the CIS-style checks a service is scored on.
//!
//! A service's own settings ([`Hardening`] on the service) win over its environment's
//! profile, field by field; an unset field takes the profile's value.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Hardening settings. `None` is "not set here": the layer below decides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hardening {
    /// `uid[:gid]` or a user name the image knows, e.g. `101` or `65532:65532`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// Writable in-memory paths, for a read-only root (e.g. `/tmp`, `/var/run`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmpfs: Option<Vec<String>>,
    /// `cap_drop: [ALL]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap_drop_all: Option<bool>,
    /// Capabilities added back, e.g. `NET_BIND_SERVICE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap_add: Option<Vec<String>>,
    /// `security_opt: [no-new-privileges:true]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_new_privileges: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pids_limit: Option<u32>,
    /// e.g. `512M`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// e.g. `1.0`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<String>,
    /// json-file log rotation: size per file (e.g. `10m`) and how many files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_max_size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_max_file: Option<u32>,
}

/// The fields of [`Hardening`] by name, as the CLI's `--unset` and the console call them.
pub const FIELDS: &[&str] = &[
    "user",
    "read_only",
    "tmpfs",
    "cap_drop_all",
    "cap_add",
    "no_new_privileges",
    "pids_limit",
    "memory",
    "cpus",
    "log_max_size",
    "log_max_file",
];

impl Hardening {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `self` over `base`: each field set here wins.
    pub fn over(&self, base: &Hardening) -> Hardening {
        macro_rules! pick {
            ($($f:ident),*) => { Hardening { $($f: self.$f.clone().or_else(|| base.$f.clone())),* } };
        }
        pick!(
            user,
            read_only,
            tmpfs,
            cap_drop_all,
            cap_add,
            no_new_privileges,
            pids_limit,
            memory,
            cpus,
            log_max_size,
            log_max_file
        )
    }

    /// Which fields are set, by name.
    pub fn set_fields(&self) -> Vec<&'static str> {
        let v = serde_json::to_value(self).unwrap_or_default();
        FIELDS
            .iter()
            .copied()
            .filter(|f| v.get(f).is_some())
            .collect()
    }

    /// Clears `field` (one of [`FIELDS`]); false for an unknown name.
    pub fn unset(&mut self, field: &str) -> bool {
        match field {
            "user" => self.user = None,
            "read_only" => self.read_only = None,
            "tmpfs" => self.tmpfs = None,
            "cap_drop_all" => self.cap_drop_all = None,
            "cap_add" => self.cap_add = None,
            "no_new_privileges" => self.no_new_privileges = None,
            "pids_limit" => self.pids_limit = None,
            "memory" => self.memory = None,
            "cpus" => self.cpus = None,
            "log_max_size" => self.log_max_size = None,
            "log_max_file" => self.log_max_file = None,
            _ => return false,
        }
        true
    }

    /// Whether the user is root (unset, `root`, `0` or `0:…`).
    pub fn runs_as_root(&self) -> bool {
        self.user
            .as_deref()
            .is_none_or(|u| matches!(u.split(':').next(), Some("" | "0" | "root")))
    }
}

/// What an environment hardens its services with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Nothing: Docker's defaults (root, writable root, default capabilities, no limits).
    #[default]
    Off,
    /// Safe for nearly every image: no-new-privileges, a pids limit, log rotation.
    Baseline,
    /// Baseline, every capability dropped, a read-only root with `/tmp` in memory, memory
    /// and CPU limits. Images that write outside their volumes and `/tmp`, or need a
    /// capability, need settings of their own.
    Restricted,
    /// The org's own settings (`hardening.custom` in config.yaml).
    Custom,
}

impl std::fmt::Display for Profile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Baseline => "baseline",
            Self::Restricted => "restricted",
            Self::Custom => "custom",
        })
    }
}

impl std::str::FromStr for Profile {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "off" => Ok(Self::Off),
            "baseline" => Ok(Self::Baseline),
            "restricted" => Ok(Self::Restricted),
            "custom" => Ok(Self::Custom),
            _ => Err(format!(
                "unknown hardening profile `{s}` (off, baseline, restricted or custom)"
            )),
        }
    }
}

impl Profile {
    /// The settings this profile gives every service (`custom`: the org's own).
    pub fn settings(&self, custom: &Hardening) -> Hardening {
        let baseline = Hardening {
            no_new_privileges: Some(true),
            pids_limit: Some(512),
            log_max_size: Some("10m".into()),
            log_max_file: Some(3),
            ..Hardening::default()
        };
        match self {
            Self::Off => Hardening::default(),
            Self::Baseline => baseline,
            Self::Restricted => Hardening {
                cap_drop_all: Some(true),
                read_only: Some(true),
                tmpfs: Some(vec!["/tmp".into()]),
                memory: Some("512M".into()),
                cpus: Some("1.0".into()),
                ..baseline
            },
            Self::Custom => custom.clone(),
        }
    }
}

/// The `hardening:` section of `config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HardeningDefaults {
    /// The profile of an env not listed in `envs`.
    pub default: Profile,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub envs: BTreeMap<String, Profile>,
    /// The settings of the `custom` profile.
    #[serde(skip_serializing_if = "Hardening::is_empty")]
    pub custom: Hardening,
    /// Envs whose profile, once set, can only be `restricted`.
    pub locked: Vec<String>,
}

impl Default for HardeningDefaults {
    fn default() -> Self {
        Self {
            default: Profile::Off,
            envs: BTreeMap::new(),
            custom: Hardening::default(),
            locked: vec!["prod".into()],
        }
    }
}

impl HardeningDefaults {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn profile(&self, env: &str) -> Profile {
        self.envs.get(env).copied().unwrap_or(self.default)
    }

    /// The settings `env`'s services start from.
    pub fn for_env(&self, env: &str) -> Hardening {
        self.profile(env).settings(&self.custom)
    }
}

/// One check a service is scored on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub label: &'static str,
    pub pass: bool,
}

/// The nine checks (after the CIS Docker Benchmark's container runtime section) for a
/// service with `h` in effect, `exposed` when it publishes a port on every interface.
pub fn checks(h: &Hardening, exposed: bool) -> Vec<Check> {
    let c = |id, label, pass| Check { id, label, pass };
    vec![
        c("user", "Runs as a non-root user", !h.runs_as_root()),
        c(
            "read_only",
            "Read-only root filesystem",
            h.read_only == Some(true),
        ),
        c(
            "cap_drop_all",
            "Drops all capabilities",
            h.cap_drop_all == Some(true),
        ),
        c(
            "no_new_privileges",
            "Can't gain privileges (no-new-privileges)",
            h.no_new_privileges == Some(true),
        ),
        c("pids_limit", "Process limit", h.pids_limit.is_some()),
        c("memory", "Memory limit", h.memory.is_some()),
        c("cpus", "CPU limit", h.cpus.is_some()),
        c(
            "logs",
            "Log rotation",
            h.log_max_size.is_some() && h.log_max_file.is_some(),
        ),
        c("ports", "No port on every interface", !exposed),
    ]
}

/// The share of [`checks`] passed, 0–100.
pub fn score(h: &Hardening, exposed: bool) -> u8 {
    let all = checks(h, exposed);
    let pass = all.iter().filter(|c| c.pass).count();
    (pass * 100 / all.len()) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_settings_win_over_the_profile() {
        let mine = Hardening {
            user: Some("101".into()),
            tmpfs: Some(vec!["/var/cache/nginx".into(), "/var/run".into()]),
            ..Hardening::default()
        };
        let h = mine.over(&Profile::Restricted.settings(&Hardening::default()));
        assert_eq!(h.user.as_deref(), Some("101"));
        assert_eq!(h.tmpfs.as_ref().unwrap().len(), 2);
        assert_eq!(h.read_only, Some(true));
        assert_eq!(mine.set_fields(), ["user", "tmpfs"]);
    }

    #[test]
    fn scores_follow_the_checks() {
        let none = Hardening::default();
        assert_eq!(score(&none, false), 11, "only the ports check passes");
        assert_eq!(score(&none, true), 0);
        let baseline = Profile::Baseline.settings(&none);
        assert_eq!(score(&baseline, false), 44);
        let restricted = Profile::Restricted.settings(&none);
        assert_eq!(score(&restricted, false), 88, "all but the user");
        let full = Hardening {
            user: Some("65532".into()),
            ..restricted
        };
        assert_eq!(score(&full, false), 100);
        assert!(
            Hardening {
                user: Some("0:0".into()),
                ..none
            }
            .runs_as_root()
        );
    }

    #[test]
    fn config_section_round_trips() {
        let d: HardeningDefaults =
            serde_yaml_ng::from_str("default: baseline\nenvs:\n  uat: restricted\n").unwrap();
        assert_eq!(d.profile("uat"), Profile::Restricted);
        assert_eq!(d.profile("dev"), Profile::Baseline);
        assert_eq!(d.locked, ["prod"]);
        assert!(serde_yaml_ng::from_str::<HardeningDefaults>("defualt: off").is_err());
    }
}
