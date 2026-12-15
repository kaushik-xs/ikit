use serde::{Deserialize, Serialize};

use crate::edge::{TlsMode, is_email, is_hostname};
use crate::ports::{PortDefaults, PortRange};
use crate::registry::Category;
use crate::workload::is_env;

/// A `#rrggbb` hex color.
pub fn is_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit())
}

/// An `https://` URL without spaces, quotes or angle brackets, safe to put in a page.
pub fn is_logo_url(u: &str) -> bool {
    u.starts_with("https://")
        && u.len() > "https://".len()
        && u.len() <= 2048
        && !u
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "\"'<>`".contains(c))
}

/// Contents of an org's `config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The org's color, `#rrggbb`: the console's accent while it shows this org, so orgs
    /// are told apart at a glance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// The org's logo, an `https://` image URL, shown by the console next to its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    /// The storage (see `ikit storage list`) the org's shared state was pushed to by
    /// `ikit org remote set`. Recorded so every copy of the org knows where it lives, and so
    /// that storage can't be removed while the state is in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_storage: Option<String>,
    /// The storage holding the org's disaster-recovery copy (`ikit org backup`), and the
    /// default for database backups. Best kept apart from `state_storage`: another bucket,
    /// ideally another account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_storage: Option<String>,
    /// Workload names are `{env}-{prefix}-{nnnnn}` by default. Homes created before orgs existed
    /// keep `wl`.
    #[serde(default = "legacy_prefix")]
    pub prefix: String,
    /// Environments a workload can be created in.
    pub envs: Vec<String>,
    /// Envs whose deploys must use digest-pinned images (`ikit registry version pin`).
    #[serde(default = "default_digest_envs")]
    pub require_digest_envs: Vec<String>,
    /// Defaults for routes through a target's reverse proxy.
    #[serde(default, skip_serializing_if = "EdgeDefaults::is_default")]
    pub edge: EdgeDefaults,
    /// Host ports ikit hands out to services, and ports it never uses.
    #[serde(default, skip_serializing_if = "PortDefaults::is_default")]
    pub ports: PortDefaults,
    /// Each env's hardening profile (user, read-only root, capabilities, limits).
    #[serde(
        default,
        skip_serializing_if = "crate::hardening::HardeningDefaults::is_default"
    )]
    pub hardening: crate::hardening::HardeningDefaults,
}

/// The `edge:` section of `config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EdgeDefaults {
    /// Domain that routes without an explicit host go under, e.g. `acme.dev`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_domain: Option<String>,
    /// ACME account email for this org's certificates, on every target's proxy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acme_email: Option<String>,
    /// Host of a route without an explicit one: `{service}`, `{workload}`, `{env}`,
    /// `{org}` and `{base_domain}` are filled in.
    pub host_template: String,
    pub default_tls: TlsMode,
    /// Envs whose routes may not use `tls: off`.
    pub require_tls_envs: Vec<String>,
    /// Loopback host ports handed out to routed services, `[first, last]`.
    pub upstream_ports: [u16; 2],
    /// Turn on automatic routes for new workloads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_routes: Option<AutoRouteDefaults>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoRouteDefaults {
    #[serde(default = "default_auto_groups")]
    pub groups: Vec<Category>,
    #[serde(default = "default_port_name")]
    pub port_name: String,
}

fn default_auto_groups() -> Vec<Category> {
    vec![Category::App]
}

pub fn default_port_name() -> String {
    "http".to_owned()
}

impl Default for EdgeDefaults {
    fn default() -> Self {
        Self {
            base_domain: None,
            acme_email: None,
            host_template: "{service}.{workload}.{base_domain}".to_owned(),
            default_tls: TlsMode::Acme,
            require_tls_envs: default_digest_envs(),
            upstream_ports: [20000, 29999],
            auto_routes: None,
        }
    }
}

impl EdgeDefaults {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn default_digest_envs() -> Vec<String> {
    vec!["prod".to_owned()]
}

fn legacy_prefix() -> String {
    "wl".to_owned()
}

pub const DEFAULT_ENVS: [&str; 4] = ["dev", "qa", "stg", "prod"];

impl Default for Config {
    fn default() -> Self {
        Self {
            display_name: None,
            color: None,
            logo: None,
            state_storage: None,
            backup_storage: None,
            prefix: legacy_prefix(),
            envs: DEFAULT_ENVS.map(String::from).to_vec(),
            require_digest_envs: default_digest_envs(),
            edge: EdgeDefaults::default(),
            ports: PortDefaults::default(),
            hardening: Default::default(),
        }
    }
}

impl Config {
    /// Config for a new org: prefix `wl-<org>` so the org shows in every workload name.
    pub fn for_org(org: &str) -> Self {
        Self {
            prefix: format!("wl-{org}"),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(c) = &self.color
            && !is_color(c)
        {
            return Err(format!(
                "invalid color `{c}`: use a hex color such as #0d8af0"
            ));
        }
        if let Some(l) = &self.logo
            && !is_logo_url(l)
        {
            return Err(format!("invalid logo `{l}`: use an https:// image address"));
        }
        for (key, name) in [
            ("state_storage", &self.state_storage),
            ("backup_storage", &self.backup_storage),
        ] {
            if let Some(n) = name
                && !crate::is_slug(n)
            {
                return Err(format!("invalid {key} `{n}`: use {}", crate::SLUG_RULE));
            }
        }
        if !crate::is_slug(&self.prefix) || self.prefix.len() > 32 {
            return Err(format!(
                "invalid prefix `{}`: use up to 32 characters of {}",
                self.prefix,
                crate::SLUG_RULE
            ));
        }
        if self.envs.is_empty() {
            return Err("at least one env is required".to_owned());
        }
        for (i, env) in self.envs.iter().enumerate() {
            if !is_env(env) {
                return Err(format!(
                    "invalid env `{env}`: use 1-16 lowercase letters or digits, starting with a letter"
                ));
            }
            if self.envs[..i].contains(env) {
                return Err(format!("env `{env}` is listed twice"));
            }
        }
        if let Some(d) = &self.edge.base_domain
            && !is_hostname(d)
        {
            return Err(format!(
                "invalid edge.base_domain `{d}`: use a domain such as acme.dev"
            ));
        }
        if let Some(e) = &self.edge.acme_email
            && !is_email(e)
        {
            return Err(format!(
                "invalid edge.acme_email `{e}`: use an address such as ops@acme.com"
            ));
        }
        let [first, last] = self.edge.upstream_ports;
        if first < 1024 || first > last {
            return Err(format!(
                "invalid edge.upstream_ports [{first}, {last}]: use a range above 1023, first <= last"
            ));
        }
        let [pfirst, plast] = self.ports.range;
        if pfirst < 1024 || pfirst > plast {
            return Err(format!(
                "invalid ports.range [{pfirst}, {plast}]: use a range above 1023, first <= last"
            ));
        }
        let upstream = PortRange::new(first, last);
        if self.ports.range().overlaps(&upstream) {
            return Err(format!(
                "ports.range [{pfirst}, {plast}] overlaps edge.upstream_ports [{first}, {last}]; \
                 services and routes need separate ranges"
            ));
        }
        if self
            .edge
            .auto_routes
            .as_ref()
            .is_some_and(|a| a.groups.is_empty())
        {
            return Err("edge.auto_routes.groups needs at least one group".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_config_uses_org_in_prefix() {
        let c = Config::for_org("acme");
        assert_eq!(c.prefix, "wl-acme");
        assert!(c.validate().is_ok());
    }

    #[test]
    fn old_config_files_get_the_legacy_prefix() {
        let c: Config = serde_yaml_ng::from_str("envs: [dev, prod]").unwrap();
        assert_eq!(c.prefix, "wl");
    }

    #[test]
    fn validates_prefix_and_envs() {
        let bad = |f: fn(&mut Config)| {
            let mut c = Config::default();
            f(&mut c);
            c.validate().is_err()
        };
        assert!(bad(|c| c.prefix = "Acme".into()));
        assert!(bad(|c| c.prefix = "a".repeat(33)));
        assert!(bad(|c| c.envs.clear()));
        assert!(bad(|c| c.envs.push("dev".into())));
        assert!(bad(|c| c.envs.push("u-a-t".into())));
        assert!(bad(|c| c.edge.base_domain = Some("dev".into())));
        assert!(bad(|c| c.edge.upstream_ports = [80, 90]));
        assert!(bad(|c| c.edge.acme_email = Some("ops".into())));
        assert!(bad(|c| c.ports.range = [80, 90]));
        assert!(bad(|c| c.ports.range = [40000, 39999]));
        assert!(bad(|c| c.ports.range = [25000, 35000]));
    }

    #[test]
    fn storage_links_are_optional_slugs() {
        let c: Config = serde_yaml_ng::from_str("envs: [dev]\nbackup_storage: dr\n").unwrap();
        assert_eq!(c.backup_storage.as_deref(), Some("dr"));
        assert_eq!(c.state_storage, None);
        assert!(c.validate().is_ok());
        let yaml = serde_yaml_ng::to_string(&Config::default()).unwrap();
        assert!(!yaml.contains("storage"));
        let bad = Config {
            backup_storage: Some("Not A Slug".into()),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn edge_section_is_optional() {
        let c: Config = serde_yaml_ng::from_str(
            "envs: [dev]\nedge:\n  base_domain: acme.dev\n  auto_routes: {}\n",
        )
        .unwrap();
        assert_eq!(c.edge.base_domain.as_deref(), Some("acme.dev"));
        assert_eq!(c.edge.host_template, "{service}.{workload}.{base_domain}");
        assert_eq!(c.edge.auto_routes.unwrap().groups, vec![Category::App]);
        assert!(
            !serde_yaml_ng::to_string(&Config::default())
                .unwrap()
                .contains("edge")
        );
    }

    #[test]
    fn ports_section_is_optional() {
        let c: Config =
            serde_yaml_ng::from_str("envs: [dev]\nports:\n  reserved: [5432]\n").unwrap();
        assert_eq!(c.ports.range, [10000, 19999]);
        assert!(c.validate().is_ok());
        assert!(
            !serde_yaml_ng::to_string(&Config::default())
                .unwrap()
                .contains("ports")
        );
    }
}
