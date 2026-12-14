//! Workloads (`{env}-{prefix}-{nnnnn}`) and the service instances inside their groups.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use semver::Version;
use serde::Serialize;

use crate::registry::Category;
use crate::target::TargetKind;
use crate::version::VersionConstraint;

string_enum! {
    "workload status",
    pub enum WorkloadStatus {
        /// Defined but not running (never applied, or destroyed).
        Draft => "draft",
        /// The last apply succeeded.
        Applied => "applied",
        /// The last apply or destroy failed; the target may be partly updated.
        Failed => "failed",
    }
}

/// A generated workload name: `{env}-{prefix}-{nnnnn}`, e.g. `dev-wl-acme-00001`. Names
/// generated before that, `{prefix}-{env}-{nnn}` (`wl-acme-dev-001`), still parse, as
/// [`legacy`](Self::legacy). The env has no `-` and the prefix may, so a name splits at its
/// first and last `-`; the number's width (5+ digits, else 3-4) tells the two forms apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkloadName {
    pub prefix: String,
    pub env: String,
    pub seq: u32,
    /// `{prefix}-{env}-{nnn}`, the form generated before `{env}-{prefix}-{nnnnn}`.
    pub legacy: bool,
}

impl WorkloadName {
    pub fn new(prefix: impl Into<String>, env: impl Into<String>, seq: u32) -> Self {
        Self {
            prefix: prefix.into(),
            env: env.into(),
            seq,
            legacy: false,
        }
    }

    fn parse_current(s: &str) -> Option<Self> {
        let (env, rest) = s.split_once('-')?;
        let (prefix, seq) = rest.rsplit_once('-')?;
        let ok = is_env(env)
            && crate::is_slug(prefix)
            && seq.len() >= 5
            && seq.chars().all(|c| c.is_ascii_digit());
        let seq: u32 = seq.parse().ok().filter(|n| ok && *n > 0)?;
        Some(Self::new(prefix, env, seq))
    }

    fn parse_legacy(s: &str) -> Option<Self> {
        let mut parts = s.rsplitn(3, '-');
        let (seq, env, prefix) = (parts.next()?, parts.next()?, parts.next()?);
        let ok = crate::is_slug(prefix)
            && is_env(env)
            && (3..5).contains(&seq.len())
            && seq.chars().all(|c| c.is_ascii_digit());
        let seq: u32 = seq.parse().ok().filter(|n| ok && *n > 0)?;
        Some(Self {
            legacy: true,
            ..Self::new(prefix, env, seq)
        })
    }
}

impl fmt::Display for WorkloadName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.legacy {
            write!(f, "{}-{}-{:03}", self.prefix, self.env, self.seq)
        } else {
            write!(f, "{}-{}-{:05}", self.env, self.prefix, self.seq)
        }
    }
}

impl FromStr for WorkloadName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_current(s)
            .or_else(|| Self::parse_legacy(s))
            .ok_or_else(|| {
                format!(
                    "invalid workload name `{s}` (expected <env>-<prefix>-<nnnnn>, e.g. dev-wl-acme-00001)"
                )
            })
    }
}

/// The name a workload gets when none is given ([`WorkloadName`]).
pub const DEFAULT_NAME_TEMPLATE: &str = "{env}-{prefix}-{nnnnn}";

/// The placeholders a workload name template may use, with what each stands for.
pub const NAME_PLACEHOLDERS: [(&str, &str); 5] = [
    ("org", "the org's name"),
    ("prefix", "the org's workload prefix"),
    ("env", "the environment"),
    ("target", "the target it runs on"),
    ("nnnnn", "the env's next number, five digits (00001)"),
];

/// What a workload name template's placeholders stand for, but the number.
#[derive(Debug, Clone, Copy)]
pub struct NameVars<'a> {
    pub org: &'a str,
    pub prefix: &'a str,
    pub env: &'a str,
    pub target: &'a str,
}

impl NameVars<'_> {
    /// The name a workload gets when none is given ([`DEFAULT_NAME_TEMPLATE`]).
    pub fn generated(&self, seq: u32) -> String {
        WorkloadName::new(self.prefix, self.env, seq).to_string()
    }

    /// `template` with its placeholders filled in, `seq` as `{nnnnn}`. Text outside `{…}` is
    /// kept as is. Checks the template only; see [`NameVars::render`] for the name.
    pub fn fill(&self, template: &str, seq: u32) -> Result<String, String> {
        let mut out = String::new();
        let mut rest = template;
        while let Some(open) = rest.find(['{', '}']) {
            if rest[open..].starts_with('}') {
                return Err(format!("unmatched `}}` in workload name `{template}`"));
            }
            out.push_str(&rest[..open]);
            let Some(len) = rest[open + 1..].find('}') else {
                return Err(format!("unclosed `{{` in workload name `{template}`"));
            };
            let key = &rest[open + 1..open + 1 + len];
            match key {
                "org" => out.push_str(self.org),
                "prefix" => out.push_str(self.prefix),
                "env" => out.push_str(self.env),
                "target" => out.push_str(self.target),
                "nnnnn" => out.push_str(&format!("{seq:05}")),
                _ => {
                    let known: Vec<String> = NAME_PLACEHOLDERS
                        .iter()
                        .map(|(k, _)| format!("{{{k}}}"))
                        .collect();
                    return Err(format!(
                        "unknown placeholder `{{{key}}}` in workload name `{template}` (use {})",
                        known.join(", ")
                    ));
                }
            }
            rest = &rest[open + 1 + len + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// The workload name `template` gives for number `seq`. It must be a slug, and may only
    /// have the form of this org's generated names (either form) with this
    /// workload's env and number, so it never takes another workload's generated name.
    pub fn render(&self, template: &str, seq: u32) -> Result<String, String> {
        let name = self.fill(template, seq)?;
        if !crate::is_slug(&name) {
            return Err(format!(
                "workload name `{name}` is not valid: {}",
                crate::SLUG_RULE
            ));
        }
        if name
            .parse::<WorkloadName>()
            .is_ok_and(|n| n.prefix == self.prefix && (n.env != self.env || n.seq != seq))
        {
            return Err(format!(
                "workload name `{name}` has the form of the org's generated names (<env>-{}-<nnnnn>) but not this workload's env and number; pick another, or leave the number to {{nnnnn}}",
                self.prefix
            ));
        }
        Ok(name)
    }
}

/// Environment names are short lowercase words (no `-`, so workload names stay unambiguous).
pub fn is_env(env: &str) -> bool {
    (1..=16).contains(&env.len())
        && env.starts_with(|c: char| c.is_ascii_lowercase())
        && env
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workload {
    pub id: i64,
    pub name: String,
    pub env: String,
    pub seq: u32,
    pub target: String,
    pub target_kind: TargetKind,
    pub status: WorkloadStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A registry service added to a workload's service group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceInstance {
    pub id: i64,
    pub name: String,
    pub group: Category,
    pub registry_service: String,
    pub constraint: VersionConstraint,
    pub version_id: i64,
    pub version: Version,
    pub image: String,
    /// Pinned image digest of the resolved version (`sha256:…`), if any.
    pub digest: Option<String>,
    pub deprecated: bool,
    /// Non-secret env values set for this instance (registry defaults are not copied in).
    pub env: BTreeMap<String, String>,
    /// Env vars whose values are in the keychain.
    pub secret_env: Vec<String>,
    /// Container ports published on the target's host.
    pub publish: Vec<PublishedPort>,
    /// Hardening set on this service, over its env's profile.
    #[serde(default, skip_serializing_if = "crate::hardening::Hardening::is_empty")]
    pub hardening: crate::hardening::Hardening,
    /// Containers to run for this service in this workload, over its registry version's
    /// `replicas` (`None`: the registry's, else one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u32>,
    /// The instance its `service:<name>` references reach, by that name, when the workload
    /// runs several of a service (`postgres → pg-analytics`, set by `ikit svc db`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub uses: BTreeMap<String, String>,
    /// Other services of this workload it starts after, on top of its registry version's
    /// `depends_on` (set by `ikit svc depends`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ServiceInstance {
    /// Whether it runs postgres: by its registry name or its image (postgis, pgvector, …).
    pub fn is_postgres(&self) -> bool {
        let pg = Some(crate::SqlEngine::Postgres);
        crate::SqlEngine::detect(&self.registry_service) == pg
            || crate::SqlEngine::detect_image(&self.image) == pg
    }
}

string_enum! {
    "run action",
    pub enum RunAction {
        Apply => "apply",
        Destroy => "destroy",
        /// `ikit hook run` outside an apply.
        Hook => "hook",
        Backup => "backup",
        Restore => "restore",
        /// `ikit script run`.
        Script => "script",
    }
}

string_enum! {
    "run result",
    pub enum RunResult {
        Running => "running",
        Ok => "ok",
        Failed => "failed",
    }
}

/// One `apply` or `destroy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Run {
    pub id: i64,
    pub action: RunAction,
    /// Who ran it, e.g. `cli:kaushik@laptop`.
    pub actor: String,
    pub result: RunResult,
    pub error: Option<String>,
    /// The plan as JSON.
    pub plan: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// `[BIND:]HOST:CONTAINER[/udp]`, e.g. `8080:80` or `127.0.0.1:5432:5432`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct PublishedPort {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind: Option<String>,
    pub host: u16,
    pub container: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub udp: bool,
    /// ikit picked the host port: apply may move it when something else takes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

impl PublishedPort {
    /// Whether both cannot be bound on one host: the same port and protocol, on the same
    /// address or with either one on every address.
    pub fn clashes(&self, other: &PublishedPort) -> bool {
        let everywhere = |p: &PublishedPort| {
            p.bind
                .as_deref()
                .is_none_or(|b| matches!(b, "0.0.0.0" | "::" | "[::]"))
        };
        self.host == other.host
            && self.udp == other.udp
            && (everywhere(self) || everywhere(other) || self.bind == other.bind)
    }
}

/// Where a published port can be reached from, by its bind address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exposure {
    /// `127.0.0.0/8` or `::1`: this machine only.
    Loopback,
    /// A private address (RFC 1918, CGNAT `100.64/10` as Tailscale uses, `fc00::/7`,
    /// link-local): that network only.
    Private,
    /// One public address.
    Public,
    /// No bind address, `0.0.0.0` or `::`: every interface. Docker's own iptables rules
    /// let it past UFW and the INPUT chain.
    All,
}

impl Exposure {
    /// The exposure of a bind address (`None`: Docker's default, every interface).
    pub fn of(bind: Option<&str>) -> Self {
        use std::net::IpAddr;
        let Some(b) = bind.map(|b| b.trim_start_matches('[').trim_end_matches(']')) else {
            return Self::All;
        };
        if b == "localhost" {
            return Self::Loopback;
        }
        match b.parse::<IpAddr>() {
            Ok(ip) if ip.is_unspecified() => Self::All,
            Ok(ip) if ip.is_loopback() => Self::Loopback,
            Ok(IpAddr::V4(v4)) => {
                let [a, b, ..] = v4.octets();
                if v4.is_private() || v4.is_link_local() || (a == 100 && (64..128).contains(&b)) {
                    Self::Private
                } else {
                    Self::Public
                }
            }
            Ok(IpAddr::V6(v6)) => {
                let s = v6.segments()[0];
                if s & 0xfe00 == 0xfc00 || s & 0xffc0 == 0xfe80 {
                    Self::Private
                } else {
                    Self::Public
                }
            }
            // A host name: where it resolves decides, so treat it as public.
            Err(_) => Self::Public,
        }
    }
}

impl PublishedPort {
    pub fn exposure(&self) -> Exposure {
        Exposure::of(self.bind.as_deref())
    }
}

impl fmt::Display for PublishedPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(bind) = &self.bind {
            write!(f, "{bind}:")?;
        }
        write!(f, "{}:{}", self.host, self.container)?;
        if self.udp {
            f.write_str("/udp")?;
        }
        Ok(())
    }
}

impl FromStr for PublishedPort {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            format!(
                "invalid port mapping `{s}` (expected [BIND:]HOST:CONTAINER[/udp], e.g. 8080:80)"
            )
        };
        let (rest, udp) = match s.strip_suffix("/udp") {
            Some(r) => (r, true),
            None => (s.strip_suffix("/tcp").unwrap_or(s), false),
        };
        let parts: Vec<&str> = rest.split(':').collect();
        let (bind, host, container) = match parts.as_slice() {
            [h, c] => (None, *h, *c),
            [b, h, c] if !b.is_empty() => (Some((*b).to_owned()), *h, *c),
            _ => return Err(invalid()),
        };
        let port = |p: &str| p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(invalid);
        Ok(Self {
            bind,
            host: port(host)?,
            container: port(container)?,
            udp,
            auto: false,
        })
    }
}

/// A port to publish, with or without a host port: `[BIND:]HOST:CONTAINER[/udp]` asks for that
/// host port, `CONTAINER[/udp]` or `BIND::CONTAINER[/udp]` lets ikit pick one from
/// `ports.range` (the second form binding one address, as in Docker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortRequest {
    pub bind: Option<String>,
    /// `None`: ikit picks a free host port.
    pub host: Option<u16>,
    pub container: u16,
    pub udp: bool,
}

impl PortRequest {
    /// The published port, once the host port is known.
    pub fn with_host(&self, host: u16) -> PublishedPort {
        PublishedPort {
            bind: self.bind.clone(),
            host,
            container: self.container,
            udp: self.udp,
            auto: false,
        }
    }
}

impl From<PublishedPort> for PortRequest {
    fn from(p: PublishedPort) -> Self {
        Self {
            bind: p.bind,
            host: Some(p.host),
            container: p.container,
            udp: p.udp,
        }
    }
}

impl fmt::Display for PortRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.host, &self.bind) {
            (Some(h), _) => self.with_host(h).fmt(f),
            (None, bind) => {
                if let Some(b) = bind {
                    write!(f, "{b}::")?;
                }
                write!(f, "{}", self.container)?;
                if self.udp {
                    f.write_str("/udp")?;
                }
                Ok(())
            }
        }
    }
}

impl FromStr for PortRequest {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || {
            format!(
                "invalid port `{s}` (expected CONTAINER, BIND::CONTAINER or [BIND:]HOST:CONTAINER, \
                 each with an optional /udp, e.g. 80, 127.0.0.1::5432 or 8080:80)"
            )
        };
        let (rest, udp) = match s.strip_suffix("/udp") {
            Some(r) => (r, true),
            None => (s.strip_suffix("/tcp").unwrap_or(s), false),
        };
        let port = |p: &str| p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(invalid);
        let parts: Vec<&str> = rest.split(':').collect();
        match parts.as_slice() {
            [c] => Ok(Self {
                bind: None,
                host: None,
                container: port(c)?,
                udp,
            }),
            [b, "", c] if !b.is_empty() => Ok(Self {
                bind: Some((*b).to_owned()),
                host: None,
                container: port(c)?,
                udp,
            }),
            _ => s
                .parse::<PublishedPort>()
                .map(Self::from)
                .map_err(|_| invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_ports_clash_on_shared_addresses() {
        let p = |s: &str| s.parse::<PublishedPort>().unwrap();
        assert!(p("8080:80").clashes(&p("8080:3000")));
        assert!(p("8080:80").clashes(&p("127.0.0.1:8080:80")));
        assert!(p("0.0.0.0:8080:80").clashes(&p("10.0.0.5:8080:80")));
        assert!(p("127.0.0.1:8080:80").clashes(&p("127.0.0.1:8080:81")));
        assert!(!p("127.0.0.1:8080:80").clashes(&p("10.0.0.5:8080:80")));
        assert!(!p("8080:80").clashes(&p("8081:80")));
        assert!(!p("53:53/udp").clashes(&p("53:53")));
    }

    #[test]
    fn published_ports_round_trip() {
        for s in ["8080:80", "127.0.0.1:5432:5432", "5353:53/udp"] {
            assert_eq!(s.parse::<PublishedPort>().unwrap().to_string(), s);
        }
        for bad in ["8080", "a:b", "0:80", ":80:80", "1:2:3:4"] {
            assert!(bad.parse::<PublishedPort>().is_err(), "{bad}");
        }
    }

    #[test]
    fn port_requests_round_trip() {
        for s in [
            "80",
            "53/udp",
            "127.0.0.1::5432",
            "8080:80",
            "127.0.0.1:5432:5432",
        ] {
            assert_eq!(s.parse::<PortRequest>().unwrap().to_string(), s);
        }
        let r: PortRequest = "127.0.0.1::5432".parse().unwrap();
        assert_eq!(
            (r.bind.as_deref(), r.host, r.container),
            (Some("127.0.0.1"), None, 5432)
        );
        assert_eq!(r.with_host(30000).to_string(), "127.0.0.1:30000:5432");
        for bad in ["0", "a", "::80", ":80", "8080:", "1:2:3:4"] {
            assert!(bad.parse::<PortRequest>().is_err(), "{bad}");
        }
    }

    #[test]
    fn name_templates_fill_in_placeholders() {
        let v = NameVars {
            org: "acme",
            prefix: "wl-acme",
            env: "dev",
            target: "laptop",
        };
        assert_eq!(v.generated(7), "dev-wl-acme-00007");
        assert_eq!(
            v.render(DEFAULT_NAME_TEMPLATE, 7).unwrap(),
            "dev-wl-acme-00007"
        );
        assert_eq!(v.render("api-{env}", 7).unwrap(), "api-dev");
        assert_eq!(
            v.render("{org}-{target}-{nnnnn}", 12).unwrap(),
            "acme-laptop-00012"
        );
        assert_eq!(v.render("billing", 1).unwrap(), "billing");
        assert_eq!(v.render("api-{env}-{nnnnn}", 4).unwrap(), "api-dev-00004");
        // The old generated form, with this workload's env and number.
        assert_eq!(
            v.render("{prefix}-{env}-{nnnnn}", 3).unwrap(),
            "wl-acme-dev-00003"
        );
        for bad in [
            "{nope}",
            "{nnn}",
            "api-{env",
            "api}",
            "API",
            "",
            "{env}-",
            // Another workload's generated name, in either form.
            "dev-wl-acme-00009",
            "prod-{prefix}-{nnnnn}",
            "wl-acme-dev-009",
            "wl-acme-prod-003",
        ] {
            assert!(v.render(bad, 3).is_err(), "{bad}");
        }
    }

    #[test]
    fn workload_names_round_trip() {
        let n = WorkloadName::new("wl-acme", "dev", 1);
        assert_eq!(n.to_string(), "dev-wl-acme-00001");
        assert_eq!("dev-wl-acme-00001".parse::<WorkloadName>(), Ok(n));
        assert_eq!("dev-wl-00001".parse::<WorkloadName>().unwrap().prefix, "wl");
        assert_eq!(
            "prod-gx-123456".parse::<WorkloadName>().unwrap().seq,
            123456
        );
        // Names generated before keep parsing, and printing, as they were.
        let old: WorkloadName = "wl-acme-dev-001".parse().unwrap();
        assert_eq!(
            (old.prefix.as_str(), old.env.as_str(), old.seq, old.legacy),
            ("wl-acme", "dev", 1, true)
        );
        assert_eq!(old.to_string(), "wl-acme-dev-001");
        assert_eq!("gx-prod-1234".parse::<WorkloadName>().unwrap().seq, 1234);
        for bad in [
            "dev-00001",
            "dev-wl-0001a",
            "dev-wl-00000",
            "Dev-wl-00001",
            "dev--00001",
            "dev-001",
            "wl-dev-1",
            "wl-dev-000",
            "wl-Dev-001",
            "wl--001",
            "wl-dev-01a",
            "-x-dev-001",
        ] {
            assert!(bad.parse::<WorkloadName>().is_err(), "{bad}");
        }
    }

    #[test]
    fn exposure_follows_the_bind_address() {
        use Exposure::*;
        for (bind, want) in [
            (None, All),
            (Some("0.0.0.0"), All),
            (Some("::"), All),
            (Some("[::]"), All),
            (Some("127.0.0.1"), Loopback),
            (Some("127.0.0.53"), Loopback),
            (Some("::1"), Loopback),
            (Some("localhost"), Loopback),
            (Some("10.147.20.5"), Private),
            (Some("192.168.1.4"), Private),
            (Some("172.20.0.1"), Private),
            (Some("100.101.2.3"), Private),
            (Some("fd7a:115c:a1e0::1"), Private),
            (Some("100.128.0.1"), Public),
            (Some("203.0.113.9"), Public),
            (Some("example.com"), Public),
        ] {
            assert_eq!(Exposure::of(bind), want, "{bind:?}");
        }
    }
}
