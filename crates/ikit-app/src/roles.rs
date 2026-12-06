//! Host roles (`ikit target roles`, `ikit target prepare`): what a VM target's host gets before
//! workloads run on it, ported from the Ansible playbooks ikit's hosts used to be set up
//! with. The roles are built into ikit (`roles/*.sh`), the same for every org; which ones an
//! org picked for a target, the values they ran with and every run live in the org's state.
//!
//! Each role is a bash script run as root (directly or with `sudo -n`) after a shared
//! prelude (`roles/prelude.sh`): apt helpers that wait for another apt, a lock so one role
//! runs at a time on the host, and the login user's home. Its `check` says whether the host
//! already has it; a role that has it is skipped unless forced. Roles run in catalog order
//! (the playbook's order, ufw last) and stop at the first failure.
//!
//! The reverse proxy is not a role: `ikit target edge install` owns it.

use std::collections::BTreeMap;
use std::time::Duration;

use ikit_core::target::Check;
use ikit_core::{AcmeCa, EdgeKind};
use ikit_core::{Connection, RoleAction, RoleRun, RoleState, RunResult, Target};
use ikit_state::NewRoleRun;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::deploy::sh;
use crate::targets::ssh_args;
use crate::{App, AppError, EdgeInstallRequest, ExecOutput, Result};

/// One role's install or remove.
const RUN: Duration = Duration::from_secs(20 * 60);
/// Checking every role at once.
const STATUS: Duration = Duration::from_secs(60);
/// Lines of output kept with a run.
const TAIL_LINES: usize = 60;

const PRELUDE: &str = include_str!("../roles/prelude.sh");

struct ParamDef {
    name: &'static str,
    default: &'static str,
    description: &'static str,
    /// The only values it takes; empty: any.
    choices: &'static [&'static str],
}

struct RoleDef {
    name: &'static str,
    description: &'static str,
    /// Shell run as root with the role's env: exit 0 means the host has it.
    check: &'static str,
    install: &'static str,
    /// Shell that takes it off the host; `None` when taking it off would hurt more than
    /// leaving it (Docker, shared tools).
    remove: Option<&'static str>,
    params: &'static [ParamDef],
    /// Its check needs root to say anything (`ufw status`).
    check_needs_root: bool,
    /// Runs `ikit target edge install` (and `edge uninstall` to remove) instead of a script:
    /// the reverse proxy has one owner.
    via_edge: bool,
}

/// The catalog, in the order roles run.
const ROLES: &[RoleDef] = &[
    RoleDef {
        name: "network-utils",
        description: "net-tools (ifconfig, netstat), dnsutils (dig), traceroute, tcpdump",
        check: "for c in ifconfig dig traceroute tcpdump; do command -v $c || exit 1; done",
        install: include_str!("../roles/network-utils.sh"),
        remove: None,
        params: &[],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "utilities",
        description: "htop, vim, nano, git, curl, wget, unzip, tree, make",
        check: "for c in htop vim nano git curl wget unzip tree make; do command -v $c || exit 1; done",
        install: include_str!("../roles/utilities.sh"),
        remove: None,
        params: &[],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "awscli",
        description: "AWS CLI v2 in /usr/local/bin/aws",
        check: "[ -x /usr/local/bin/aws ]",
        install: include_str!("../roles/awscli.sh"),
        remove: Some("rm -rf /usr/local/aws-cli /usr/local/bin/aws /usr/local/bin/aws_completer"),
        params: &[],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "rclone",
        description: "rclone, for copying to and from buckets",
        check: "command -v rclone",
        install: include_str!("../roles/rclone.sh"),
        remove: Some("rm -f /usr/bin/rclone /usr/local/share/man/man1/rclone.1"),
        params: &[],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "ghcli",
        description: "GitHub CLI (gh) from GitHub's apt repository",
        check: "command -v gh",
        install: include_str!("../roles/ghcli.sh"),
        remove: Some(
            "apt_get purge gh; rm -f /etc/apt/sources.list.d/github-cli.list \
             /usr/share/keyrings/githubcli-archive-keyring.gpg",
        ),
        params: &[],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "fonts",
        description: "Microsoft core fonts, Noto (CJK, emoji) and DejaVu, for rendering documents",
        check: "for p in ttf-mscorefonts-installer fonts-noto fonts-dejavu; do \
                dpkg-query -W -f='${Status}' $p 2>/dev/null | grep -q 'ok installed' || exit 1; done",
        install: include_str!("../roles/fonts.sh"),
        remove: None,
        params: &[],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "docker",
        description: "Docker Engine and the compose plugin from Docker's apt repository, with \
                      capped container logs; the SSH user joins the docker group",
        check: "docker compose version && systemctl is-active --quiet docker \
                && grep -q max-size /etc/docker/daemon.json",
        install: include_str!("../roles/docker.sh"),
        remove: None,
        params: &[
            ParamDef {
                name: "LOG_MAX_SIZE",
                default: "50m",
                description: "Largest log file per container",
                choices: &[],
            },
            ParamDef {
                name: "LOG_MAX_FILE",
                default: "5",
                description: "Log files kept per container",
                choices: &[],
            },
            ParamDef {
                name: "NIGHTLY_PRUNE",
                default: "no",
                description: "yes: run `docker system prune -af` every night at 23:00 (removes \
                              stopped containers and unused images)",
                choices: &[],
            },
        ],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "overlay",
        description: "The private network the host joins, picked per target: ZeroTier One \
                      (`ikit net zt join` joins it) or Tailscale (`sudo tailscale up` on the host)",
        check: "case \"$NETWORK\" in \
                zerotier) command -v zerotier-cli && systemctl is-active --quiet zerotier-one ;; \
                tailscale) command -v tailscale && systemctl is-active --quiet tailscaled ;; \
                *) false ;; esac",
        install: include_str!("../roles/overlay.sh"),
        remove: None,
        params: &[ParamDef {
            name: "NETWORK",
            default: "",
            description: "zerotier or tailscale",
            choices: &["zerotier", "tailscale"],
        }],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "caddy",
        description: "Caddy as the reverse proxy for this org's routes, through `ikit target edge \
                      install` (the same steps as the playbook's caddy role, plus what routes need)",
        // `$IKIT_ORG` is set for this check: the proxy runs and this org uses it.
        check: "systemctl is-active --quiet caddy && grep -q \"\\\"$IKIT_ORG\\\"\" /etc/ikit/edge/host.json",
        install: "",
        // `edge uninstall`: takes this org off the proxy (the last org stops it).
        remove: Some(""),
        params: &[
            ParamDef {
                name: "EMAIL",
                default: "",
                description: "ACME account email for certificates (blank: the org's edge.acme_email)",
                choices: &[],
            },
            ParamDef {
                name: "CA",
                default: "production",
                description: "Let's Encrypt production, or staging (untrusted certificates, for trying out)",
                choices: &["production", "staging"],
            },
            ParamDef {
                name: "OPEN_FIREWALL",
                default: "yes",
                description: "Allow 80 and 443 in ufw or firewalld when one is active",
                choices: &["yes", "no"],
            },
        ],
        check_needs_root: false,
        via_edge: true,
    },
    RoleDef {
        name: "fail2ban",
        description: "fail2ban with sshd and recidive jails, plus Caddy jails when Caddy writes \
                      access logs",
        check: "systemctl is-active --quiet fail2ban && grep -q 'Written by ikit' /etc/fail2ban/jail.local",
        install: include_str!("../roles/fail2ban.sh"),
        remove: Some(
            "systemctl stop fail2ban || true; apt_get purge fail2ban; \
             rm -f /etc/fail2ban/jail.local /etc/fail2ban/filter.d/caddy-dos.conf \
             /etc/fail2ban/filter.d/caddy-404.conf /etc/fail2ban/filter.d/caddy-abuse.conf",
        ),
        params: &[
            ParamDef {
                name: "IGNORE_IP",
                default: "",
                description: "Addresses never banned, space-separated (e.g. your office or VPN)",
                choices: &[],
            },
            ParamDef {
                name: "CADDY_JAILS",
                default: "auto",
                description: "auto (on when /var/log/caddy/*.access.log exists), yes or no",
                choices: &[],
            },
        ],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "webhook",
        description: "webhook, for hosts that deploy themselves on an HTTP call",
        check: "command -v webhook",
        install: include_str!("../roles/webhook.sh"),
        remove: Some("apt-mark unhold webhook || true; apt_get purge webhook"),
        params: &[ParamDef {
            name: "WEBHOOK_VERSION",
            default: "",
            description: "apt version to install and hold (blank: the newest)",
            choices: &[],
        }],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "shell",
        description: "Shell aliases (dc, dcu, dcl, gp, ll, ...) for the SSH user",
        check: "h=$(login_home) && grep -q 'Written by ikit' \"$h/.bash_aliases\"",
        install: include_str!("../roles/shell.sh"),
        remove: Some(
            "h=$(login_home); rm -f \"$h/.bash_aliases\"; \
             sed -i '/^if \\[ -f ~\\/.bash_aliases \\]; then/d' \"$h/.bashrc\"",
        ),
        params: &[],
        check_needs_root: false,
        via_edge: false,
    },
    RoleDef {
        name: "ufw",
        description: "Firewall: deny incoming except SSH (on the port ikit uses), 80, 443, and ZeroTier's or Tailscale's port when installed",
        check: "ufw status | grep -q 'Status: active'",
        install: include_str!("../roles/ufw.sh"),
        remove: Some("ufw --force disable"),
        params: &[ParamDef {
            name: "EXTRA_PORTS",
            default: "",
            description: "More to allow, e.g. `8080/tcp 51820/udp`",
            choices: &[],
        }],
        check_needs_root: true,
        via_edge: false,
    },
];

fn role_def(name: &str) -> Result<&'static RoleDef> {
    ROLES.iter().find(|r| r.name == name).ok_or_else(|| {
        let hint = match name {
            "ferron" | "edge" => {
                " (the reverse proxy isn't a role: `ikit target edge install <target>`)".to_owned()
            }
            _ => String::new(),
        };
        AppError::Invalid(format!(
            "no host role `{name}`{hint}; there are: {}",
            ROLES.iter().map(|r| r.name).collect::<Vec<_>>().join(", ")
        ))
    })
}

/// sha256 of what a role runs.
/// sha256 of what a role runs; for the proxy, the edge install of this ikit version.
fn role_checksum(def: &RoleDef) -> String {
    if def.via_edge {
        let digest = Sha256::digest(
            format!(
                "ikit {} edge install {}",
                env!("CARGO_PKG_VERSION"),
                def.name
            )
            .as_bytes(),
        );
        return digest.iter().map(|b| format!("{b:02x}")).collect();
    }
    checksum(def.install)
}

fn checksum(body: &str) -> String {
    let digest = Sha256::digest(format!("{PRELUDE}\n{body}").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// A role's values by param name.
type Values = BTreeMap<String, String>;

/// A role's values: the ones given or saved (`own`), defaults for the rest.
fn resolved(def: &RoleDef, own: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    def.params
        .iter()
        .map(|p| {
            let v = own.get(p.name).cloned().unwrap_or_else(|| p.default.into());
            (p.name.to_owned(), v)
        })
        .collect()
}

/// The last `TAIL_LINES` non-empty lines of a run's output.
fn tail(out: &ExecOutput) -> String {
    let lines: Vec<&str> = out
        .stdout
        .lines()
        .chain(out.stderr.lines())
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
}

/// A role's param, with where its value comes from.
#[derive(Debug, Clone, Serialize)]
pub struct HostRoleParam {
    pub name: String,
    pub default: String,
    pub description: String,
    /// The value saved for the target (it last ran with), if not the default.
    pub value: Option<String>,
    /// The only values it takes; empty: any.
    pub choices: Vec<String>,
}

/// A role in the catalog, as it is on one target.
#[derive(Debug, Clone, Serialize)]
pub struct HostRole {
    pub name: String,
    pub description: String,
    pub params: Vec<HostRoleParam>,
    /// It can be taken off the host (`ikit target prepare --remove`).
    pub removable: bool,
    /// The org picked it for this target.
    pub selected: bool,
    /// What its check found; `None` when the host was not checked.
    pub state: Option<RoleState>,
    pub last_run: Option<RoleRun>,
    /// sha256 of the script this ikit runs for it.
    pub checksum: String,
}

/// The catalog on one target: what the org picked and, when checked, what the host has.
#[derive(Debug, Clone, Serialize)]
pub struct TargetRoles {
    pub target: String,
    /// What the host says about itself, when checked.
    pub host: Option<HostFacts>,
    /// Why the host could not be checked.
    pub problem: Option<String>,
    pub roles: Vec<HostRole>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct HostFacts {
    /// `PRETTY_NAME` from /etc/os-release.
    pub os: String,
    /// It has apt (Debian, Ubuntu): roles can run.
    pub apt: bool,
    /// The checks ran as root.
    pub root: bool,
    /// Who ikit logs in as.
    pub login_user: String,
    /// The host has a `sudo` program.
    pub sudo: bool,
}

/// What `ikit target prepare` should do.
#[derive(Debug, Clone, Default)]
pub struct PrepareRequest {
    /// Roles to run; they run in catalog order whatever order they are given in.
    pub roles: Vec<String>,
    /// Values by `role.PARAM`. A role given none keeps the ones saved for the target.
    pub params: BTreeMap<String, String>,
    /// Run a role even when its check says the host has it.
    pub force: bool,
    /// Take the roles off instead.
    pub remove: bool,
    /// Allow a target that is this machine (it would change this machine as root).
    pub allow_local: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StepAction {
    Install,
    Remove,
    /// Its check passed (install) or failed (remove): nothing to do.
    Skip,
}

/// One role in a prepare, before it runs.
#[derive(Debug, Clone, Serialize)]
pub struct PrepareStep {
    pub role: String,
    pub action: StepAction,
    pub state: RoleState,
    /// The values it runs with, defaults included.
    pub params: BTreeMap<String, String>,
    /// Values given or saved (what gets saved for the target).
    #[serde(skip)]
    own: BTreeMap<String, String>,
}

/// What a prepare would do: the steps in order.
#[derive(Debug, Clone, Serialize)]
pub struct PreparePlan {
    pub target: String,
    pub host: HostFacts,
    pub steps: Vec<PrepareStep>,
}

/// What ran.
#[derive(Debug, Clone, Serialize)]
pub struct PrepareReport {
    pub target: String,
    pub plan: PreparePlan,
    /// One per step that ran, in order; the last one failed if any did.
    pub runs: Vec<RoleRun>,
}

impl PrepareReport {
    pub fn ok(&self) -> bool {
        self.runs.iter().all(|r| r.result == RunResult::Ok)
    }
}

impl App {
    /// Runs `script` as root on the target's host under bash, with `env` set and
    /// `IKIT_LOGIN_USER` / `IKIT_SSH_PORT` worked out before sudo. Without root the wrapper
    /// exits 77, or with `root_optional` runs as the login user.
    async fn role_sh(
        &self,
        target: &Target,
        script: &str,
        env: &BTreeMap<String, String>,
        root_optional: bool,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let port_hint = match &target.connection {
            Connection::Ssh { port, .. } => port.unwrap_or(22),
            _ => 22,
        };
        let q = sh(script);
        let mut vars = String::from("IKIT_LOGIN_USER=\"$u\" IKIT_SSH_PORT=\"$p\" IKIT_ROOT=\"$r\"");
        for (k, v) in env {
            vars.push_str(&format!(" {k}={}", sh(v)));
        }
        let no_root = if root_optional {
            format!("r=no; env {vars} bash -c {q}")
        } else {
            "echo 'ikit needs root or passwordless sudo (sudo -n) on this host to set it up' >&2; \
             exit 77"
                .to_owned()
        };
        // Checking this machine never escalates: it only reads.
        let sudo = if root_optional && matches!(target.connection, Connection::Local) {
            "false".to_owned()
        } else {
            "command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null".to_owned()
        };
        let wrapper = format!(
            "u=$(id -un); p=$(printf '%s' \"${{SSH_CONNECTION:-}}\" | awk '{{print $4}}'); \
             [ -n \"$p\" ] || p={port_hint}; \
             if [ \"$(id -u)\" = 0 ]; then r=yes; env {vars} bash -c {q}; \
             elif {sudo}; then r=yes; sudo -n env {vars} bash -c {q}; \
             else {no_root}; fi"
        );
        let (program, args) = match &target.connection {
            Connection::Local => ("sh", vec!["-c".to_owned(), wrapper]),
            c @ Connection::Ssh { .. } => {
                let mut args = ssh_args(c);
                args.push(wrapper);
                ("ssh", args)
            }
            Connection::K8s { .. } => {
                return Err(AppError::Invalid(format!(
                    "target `{}` is a Kubernetes cluster; host roles are for VM targets",
                    target.name
                )));
            }
        };
        Ok(self.exec.run(program, &args, None, timeout).await?)
    }

    fn role_failure(what: &str, target: &Target, out: &ExecOutput) -> String {
        match out.code {
            Some(77) => format!(
                "{what} on `{}` needs root: log in as root or allow passwordless sudo for the SSH user",
                target.name
            ),
            Some(75) => format!(
                "{what} on `{}`: another ikit run is setting up this host; try again",
                target.name
            ),
            Some(78) => format!(
                "{what} on `{}`: host roles need a Debian or Ubuntu host (apt)",
                target.name
            ),
            _ if out.timed_out => format!("{what} on `{}` timed out", target.name),
            _ => {
                let t = tail(out);
                let last: Vec<&str> = t.lines().rev().take(8).collect();
                let last: Vec<&str> = last.into_iter().rev().collect();
                format!("{what} on `{}` failed: {}", target.name, last.join("\n"))
            }
        }
    }

    /// The catalog of host roles, without a target.
    pub fn role_catalog(&self) -> Vec<HostRole> {
        ROLES
            .iter()
            .map(|r| HostRole {
                name: r.name.into(),
                description: r.description.into(),
                params: r
                    .params
                    .iter()
                    .map(|p| HostRoleParam {
                        name: p.name.into(),
                        default: p.default.into(),
                        description: p.description.into(),
                        value: None,
                        choices: p.choices.iter().map(|c| (*c).to_owned()).collect(),
                    })
                    .collect(),
                removable: r.remove.is_some(),
                selected: false,
                state: None,
                last_run: None,
                checksum: role_checksum(r),
            })
            .collect()
    }

    /// A VM target that roles can run on.
    async fn role_target(&self, name: &str, allow_local: bool) -> Result<Target> {
        let target = self.target_show(name).await?;
        match &target.connection {
            Connection::K8s { .. } => Err(AppError::Invalid(format!(
                "target `{name}` is a Kubernetes cluster; host roles are for VM targets"
            ))),
            Connection::Local if !allow_local => Err(AppError::Invalid(format!(
                "target `{name}` is this machine: host roles would install packages here as \
                 root; pass --this-machine if that's what you want"
            ))),
            _ => Ok(target),
        }
    }

    /// Checks every role on the host in one go.
    /// `values` are each role's values: a check can depend on them (the overlay's network).
    async fn role_states(
        &self,
        target: &Target,
        values: &BTreeMap<String, BTreeMap<String, String>>,
    ) -> Result<(HostFacts, BTreeMap<String, RoleState>), String> {
        let mut script = String::from(
            "login_home() { getent passwd \"$IKIT_LOGIN_USER\" | cut -d: -f6; }\n\
             echo \"os=$( (. /etc/os-release && echo \"$PRETTY_NAME\") 2>/dev/null || uname -s)\"\n\
             command -v apt-get >/dev/null 2>&1 && echo apt=yes || echo apt=no\n\
             echo \"root=$IKIT_ROOT\"\necho \"user=$IKIT_LOGIN_USER\"\n\
             command -v sudo >/dev/null 2>&1 && echo sudo=yes || echo sudo=no\n",
        );
        for r in ROLES {
            let mut env = String::new();
            if r.via_edge {
                env.push_str(&format!("IKIT_ORG={}; ", sh(&self.org.name)));
            }
            for (k, v) in values.get(r.name).into_iter().flatten() {
                env.push_str(&format!("{k}={}; ", sh(v)));
            }
            script.push_str(&format!(
                "if ( {env}{} ) >/dev/null 2>&1; then echo role.{n}=installed; else echo role.{n}=missing; fi\n",
                r.check,
                n = r.name
            ));
        }
        let out = self
            .role_sh(target, &script, &BTreeMap::new(), true, STATUS)
            .await
            .map_err(|e| e.to_string())?;
        if out.code != Some(0) {
            return Err(Self::role_failure("checking the host", target, &out));
        }
        let mut facts = HostFacts::default();
        let mut states = BTreeMap::new();
        for line in out.stdout.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k {
                "os" => facts.os = v.to_owned(),
                "apt" => facts.apt = v == "yes",
                "root" => facts.root = v == "yes",
                "user" => facts.login_user = v.to_owned(),
                "sudo" => facts.sudo = v == "yes",
                _ => {
                    if let Some(role) = k.strip_prefix("role.") {
                        let state = if v == "installed" {
                            RoleState::Installed
                        } else {
                            RoleState::Missing
                        };
                        states.insert(role.to_owned(), state);
                    }
                }
            }
        }
        if !facts.root {
            for r in ROLES.iter().filter(|r| r.check_needs_root) {
                states.insert(r.name.to_owned(), RoleState::Unknown);
            }
        }
        Ok((facts, states))
    }

    /// The catalog on a target: what the org picked, the values saved, the last runs and,
    /// with `check`, what the host has now.
    pub async fn target_roles(&self, name: &str, check: bool) -> Result<TargetRoles> {
        let target = self.target_show(name).await?;
        if matches!(target.connection, Connection::K8s { .. }) {
            return Err(AppError::Invalid(format!(
                "target `{name}` is a Kubernetes cluster; host roles are for VM targets"
            )));
        }
        let selection = self.store.roles().selection(target.id).await?;
        let runs = self.store.roles().history(Some(name), None, 500).await?;
        let values = ROLES
            .iter()
            .map(|r| {
                let own = selection
                    .iter()
                    .find(|s| s.role == r.name)
                    .map(|s| s.params.clone())
                    .unwrap_or_default();
                (r.name.to_owned(), resolved(r, &own))
            })
            .collect();
        let (host, states, problem) = if check {
            match self.role_states(&target, &values).await {
                Ok((facts, states)) => {
                    let problem = (!facts.apt)
                        .then(|| "host roles need a Debian or Ubuntu host (apt)".to_owned());
                    (Some(facts), states, problem)
                }
                Err(e) => (None, BTreeMap::new(), Some(e)),
            }
        } else {
            (None, BTreeMap::new(), None)
        };
        let roles = self
            .role_catalog()
            .into_iter()
            .map(|mut r| {
                let saved = selection.iter().find(|s| s.role == r.name);
                r.selected = saved.is_some();
                if let Some(s) = saved {
                    for p in &mut r.params {
                        p.value = s.params.get(&p.name).cloned();
                    }
                }
                r.state = if check {
                    Some(states.get(&r.name).copied().unwrap_or(RoleState::Unknown))
                } else {
                    None
                };
                r.last_run = runs.iter().find(|x| x.role == r.name).cloned();
                r
            })
            .collect();
        Ok(TargetRoles {
            target: name.to_owned(),
            host,
            problem,
            roles,
        })
    }

    /// What `target_prepare` would do: checks the host and lists each role's step, in order.
    pub async fn target_prepare_plan(
        &self,
        name: &str,
        req: &PrepareRequest,
    ) -> Result<PreparePlan> {
        if req.roles.is_empty() {
            return Err(AppError::Invalid(
                "pick at least one role (see `ikit target roles <target>`)".into(),
            ));
        }
        let mut wanted = Vec::new();
        for r in &req.roles {
            let def = role_def(r)?;
            if req.remove && def.remove.is_none() {
                return Err(AppError::Invalid(format!(
                    "role `{r}` can't be taken off by ikit (others may rely on it); remove it on \
                     the host by hand"
                )));
            }
            wanted.push(def.name);
        }
        for key in req.params.keys() {
            let Some((role, param)) = key.split_once('.') else {
                return Err(AppError::Invalid(format!(
                    "param `{key}`: name it as <role>.<PARAM>, e.g. docker.LOG_MAX_SIZE"
                )));
            };
            let def = role_def(role)?;
            if !def.params.iter().any(|p| p.name == param) {
                return Err(AppError::Invalid(format!(
                    "role `{role}` has no param `{param}`{}",
                    if def.params.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (it has: {})",
                            def.params
                                .iter()
                                .map(|p| p.name)
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                )));
            }
            if !wanted.contains(&def.name) {
                return Err(AppError::Invalid(format!(
                    "param `{key}` is for role `{role}`, which isn't picked"
                )));
            }
        }
        if let Some((k, _)) = req
            .params
            .iter()
            .find(|(_, v)| v.chars().any(char::is_control))
        {
            return Err(AppError::Invalid(format!(
                "param `{k}` has a control character"
            )));
        }
        let target = self.role_target(name, req.allow_local).await?;
        let saved = self.store.roles().selection(target.id).await?;
        // Each picked role's values: given ones, else the ones saved for the target.
        let mut picked: Vec<(&RoleDef, Values, Values)> = Vec::new();
        for r in ROLES.iter().filter(|r| wanted.contains(&r.name)) {
            let given: BTreeMap<String, String> = r
                .params
                .iter()
                .filter_map(|p| {
                    req.params
                        .get(&format!("{}.{}", r.name, p.name))
                        .map(|v| (p.name.to_owned(), v.clone()))
                })
                .collect();
            let own = if given.is_empty() {
                saved
                    .iter()
                    .find(|s| s.role == r.name)
                    .map(|s| s.params.clone())
                    .unwrap_or_default()
            } else {
                given
            };
            let params = resolved(r, &own);
            if !req.remove {
                for p in r.params.iter().filter(|p| !p.choices.is_empty()) {
                    let v = &params[p.name];
                    if !p.choices.contains(&v.as_str()) {
                        let what = if v.is_empty() {
                            "needs a choice".to_owned()
                        } else {
                            format!("can't be `{v}`")
                        };
                        return Err(AppError::Invalid(format!(
                            "{}.{} {what}: pass --param {}.{}={}",
                            r.name,
                            p.name,
                            r.name,
                            p.name,
                            p.choices.join("|")
                        )));
                    }
                }
            }
            picked.push((r, own, params));
        }
        let values = picked
            .iter()
            .map(|(r, _, params)| (r.name.to_owned(), params.clone()))
            .collect();
        let (host, states) = self
            .role_states(&target, &values)
            .await
            .map_err(AppError::Invalid)?;
        if !host.apt {
            return Err(AppError::Invalid(format!(
                "`{name}` runs {}: host roles need a Debian or Ubuntu host (apt)",
                host.os
            )));
        }
        if !host.root {
            return Err(AppError::Invalid(format!(
                "setting up `{name}` needs root: log in as root or allow passwordless sudo for \
                 {}",
                host.login_user
            )));
        }
        let steps = picked
            .into_iter()
            .map(|(r, own, params)| {
                let state = states.get(r.name).copied().unwrap_or(RoleState::Unknown);
                let action = match (req.remove, state) {
                    (false, RoleState::Installed) if !req.force => StepAction::Skip,
                    (false, _) => StepAction::Install,
                    (true, RoleState::Missing) if !req.force => StepAction::Skip,
                    (true, _) => StepAction::Remove,
                };
                PrepareStep {
                    role: r.name.to_owned(),
                    action,
                    state,
                    params,
                    own,
                }
            })
            .collect();
        Ok(PreparePlan {
            target: name.to_owned(),
            host,
            steps,
        })
    }

    /// Runs one step of a plan and records it. Installing also saves the role, with the
    /// values it ran with, as picked for the target; removing unpicks it.
    pub async fn target_prepare_step(
        &self,
        name: &str,
        step: &PrepareStep,
        allow_local: bool,
    ) -> Result<Option<RoleRun>> {
        let def = role_def(&step.role)?;
        let target = self.role_target(name, allow_local).await?;
        let (action, body) = match step.action {
            // Nothing to run, but the pick follows what the host has.
            StepAction::Skip => {
                match step.state {
                    RoleState::Installed => {
                        self.store
                            .roles()
                            .select(target.id, def.name, &step.own)
                            .await?
                    }
                    RoleState::Missing => {
                        self.store.roles().unselect(target.id, def.name).await?;
                    }
                    RoleState::Unknown => {}
                }
                return Ok(None);
            }
            StepAction::Install => (RoleAction::Install, def.install),
            StepAction::Remove => (
                RoleAction::Remove,
                def.remove.expect("checked when planning"),
            ),
        };
        let sum = role_checksum(def);
        let (result, exit_code, error, output_tail) = if def.via_edge {
            match self.role_edge(name, action, &step.params).await {
                Ok(summary) => (RunResult::Ok, Some(0), None, Some(summary)),
                Err(e) => (RunResult::Failed, None, Some(e.to_string()), None),
            }
        } else {
            let script = format!("{PRELUDE}\n{body}\n");
            let out = self
                .role_sh(&target, &script, &step.params, false, RUN)
                .await;
            Self::script_result(action, def, &target, &out)
        };
        let id = self
            .store
            .roles()
            .record(
                target.id,
                NewRoleRun {
                    role: def.name,
                    action,
                    checksum: &sum,
                    params: &step.params,
                    result,
                    exit_code,
                    error: error.as_deref(),
                    output_tail: output_tail.as_deref(),
                    ran_by: self.actor(),
                },
            )
            .await?;
        match action {
            RoleAction::Install => {
                self.store
                    .roles()
                    .select(target.id, def.name, &step.own)
                    .await?
            }
            RoleAction::Remove if result == RunResult::Ok => {
                self.store.roles().unselect(target.id, def.name).await?;
            }
            RoleAction::Remove => {}
        }
        let run = self
            .store
            .roles()
            .history(Some(name), Some(def.name), 1)
            .await?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| AppError::Invalid("the run was not recorded".into()))?;
        Ok(Some(run))
    }

    /// A script run's result, error and kept output.
    fn script_result(
        action: RoleAction,
        def: &RoleDef,
        target: &Target,
        out: &Result<ExecOutput>,
    ) -> (RunResult, Option<i32>, Option<String>, Option<String>) {
        match out {
            Ok(o) if o.code == Some(0) => (RunResult::Ok, o.code, None, Some(tail(o))),
            Ok(o) => {
                let what = format!("{} {}", action.as_str(), def.name);
                (
                    RunResult::Failed,
                    o.code,
                    Some(Self::role_failure(&what, target, o)),
                    Some(tail(o)),
                )
            }
            Err(e) => (RunResult::Failed, None, Some(e.to_string()), None),
        }
    }

    /// The `caddy` role: `edge install` or `edge uninstall`, summed up for the run's output.
    async fn role_edge(
        &self,
        target: &str,
        action: RoleAction,
        params: &BTreeMap<String, String>,
    ) -> Result<String> {
        let get = |k: &str| params.get(k).map(String::as_str).unwrap_or("");
        match action {
            RoleAction::Install => {
                let email = get("EMAIL").trim();
                let req = EdgeInstallRequest {
                    kind: EdgeKind::Caddy,
                    email: (!email.is_empty()).then(|| email.to_owned()),
                    ca: get("CA")
                        .parse::<AcmeCa>()
                        .map_err(|e| AppError::Invalid(e.to_string()))?,
                    version: None,
                    exclusive: false,
                    open_firewall: get("OPEN_FIREWALL") != "no",
                };
                let r = self.edge_install(target, req).await?;
                Ok(format!(
                    "ikit target edge install {target} caddy: {:?}\nversion: {}\norgs on the proxy: {}\nfirewall: {}",
                    r.action,
                    r.version.as_deref().unwrap_or("?"),
                    r.orgs.join(", "),
                    r.firewall.as_deref().unwrap_or("not changed"),
                )
                .to_lowercase())
            }
            RoleAction::Remove => {
                let r = self.edge_uninstall(target, false).await?;
                Ok(format!(
                    "ikit target edge uninstall {target}: {:?}{}",
                    r.action,
                    if r.adopted {
                        " (adopted: Caddy keeps running)"
                    } else {
                        ""
                    }
                )
                .to_lowercase())
            }
        }
    }

    /// Plans, then runs each step in order, stopping at the first failure.
    pub async fn target_prepare(&self, name: &str, req: &PrepareRequest) -> Result<PrepareReport> {
        let plan = self.target_prepare_plan(name, req).await?;
        let mut runs = Vec::new();
        for step in &plan.steps {
            if let Some(run) = self
                .target_prepare_step(name, step, req.allow_local)
                .await?
            {
                let failed = run.result != RunResult::Ok;
                runs.push(run);
                if failed {
                    break;
                }
            }
        }
        Ok(PrepareReport {
            target: name.to_owned(),
            plan,
            runs,
        })
    }

    /// Checks a VM target that may have nothing installed: SSH, the OS, apt and root
    /// (passwordless sudo), which is all setting it up needs. Uses only what a Debian or
    /// Ubuntu base image has, and records nothing (the target's status stays as it was).
    pub async fn target_test_host(&self, name: &str) -> Result<Vec<Check>> {
        let target = self.target_show(name).await?;
        if matches!(target.connection, Connection::K8s { .. }) {
            return Err(AppError::Invalid(format!(
                "target `{name}` is a Kubernetes cluster; host roles are for VM targets"
            )));
        }
        let check = |name: &str, ok: bool, detail: String| Check {
            name: name.to_owned(),
            ok,
            detail,
        };
        let (reach, place) = match &target.connection {
            Connection::Local => ("local", "this machine".to_owned()),
            c => (
                "ssh",
                format!("ssh {}", c.ssh_destination().unwrap_or_default()),
            ),
        };
        let facts = match self.role_states(&target, &BTreeMap::new()).await {
            Ok((facts, _)) => facts,
            Err(e) => return Ok(vec![check(reach, false, e)]),
        };
        let mut checks = vec![
            check(reach, true, format!("{place} as {}", facts.login_user)),
            check("os", true, facts.os.clone()),
        ];
        checks.push(if facts.apt {
            check("apt", true, "Debian or Ubuntu: host roles can run".into())
        } else {
            check(
                "apt",
                false,
                "no apt: host roles need Debian or Ubuntu".into(),
            )
        });
        checks.push(if facts.root {
            check("root", true, "root or passwordless sudo".into())
        } else if matches!(target.connection, Connection::Local) {
            check(
                "root",
                false,
                "not checked on this machine (ikit doesn't use sudo here)".into(),
            )
        } else if !facts.sudo {
            check(
                "root",
                false,
                format!(
                    "the host has no sudo: as root on the host, run `apt-get install -y sudo && \
                     echo \"{} ALL=(ALL) NOPASSWD:ALL\" > /etc/sudoers.d/ikit`",
                    facts.login_user
                ),
            )
        } else {
            check(
                "root",
                false,
                format!(
                    "{} has no passwordless sudo: on the host, run \
                     `echo \"{} ALL=(ALL) NOPASSWD:ALL\" | sudo tee /etc/sudoers.d/ikit`",
                    facts.login_user, facts.login_user
                ),
            )
        });
        Ok(checks)
    }

    /// Runs of host roles, newest first.
    pub async fn role_history(
        &self,
        target: Option<&str>,
        role: Option<&str>,
        limit: i64,
    ) -> Result<Vec<RoleRun>> {
        if let Some(t) = target {
            self.target_show(t).await?;
        }
        if let Some(r) = role {
            role_def(r)?;
        }
        Ok(self.store.roles().history(target, role, limit).await?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::Exec;

    /// A host where the roles in `installed` pass their checks, and `fail` fails to install.
    #[derive(Default)]
    struct FakeHost {
        installed: Mutex<Vec<String>>,
        fail: Option<&'static str>,
        apt: bool,
        root: bool,
        ran: Mutex<Vec<String>>,
        /// The last host check script.
        status: Mutex<String>,
    }

    fn role_of(script: &str) -> Option<&'static RoleDef> {
        ROLES
            .iter()
            .find(|r| !r.via_edge && script.contains(r.install))
    }

    #[async_trait::async_trait]
    impl Exec for FakeHost {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _: Option<&[u8]>,
            _: Duration,
        ) -> std::io::Result<ExecOutput> {
            assert_eq!(program, "sh");
            let script = args.last().unwrap().replace(r"'\''", "'");
            let out = |code: i32, stdout: String| {
                Ok(ExecOutput {
                    code: Some(code),
                    stdout,
                    ..Default::default()
                })
            };
            if script.contains("echo apt=yes") {
                *self.status.lock().unwrap() = script.clone();
                let mut s = format!(
                    "os=Ubuntu 24.04 LTS\napt={}\nroot={}\nuser=ubuntu\n",
                    if self.apt { "yes" } else { "no" },
                    if self.root { "yes" } else { "no" },
                );
                for r in ROLES {
                    let state = if self.installed.lock().unwrap().iter().any(|i| i == r.name) {
                        "installed"
                    } else {
                        "missing"
                    };
                    s.push_str(&format!("role.{}={state}\n", r.name));
                }
                return out(0, s);
            }
            if let Some(r) = role_of(&script) {
                self.ran.lock().unwrap().push(r.name.to_owned());
                if self.fail == Some(r.name) {
                    return out(1, "E: Unable to locate package\n".into());
                }
                self.installed.lock().unwrap().push(r.name.to_owned());
                return out(0, format!("{} done\n", r.name));
            }
            if script.contains("ufw --force disable") {
                self.ran.lock().unwrap().push("remove ufw".into());
                self.installed.lock().unwrap().retain(|r| r != "ufw");
                return out(0, String::new());
            }
            out(0, String::new())
        }
    }

    async fn setup(host: FakeHost) -> (tempfile::TempDir, App, Arc<FakeHost>) {
        let (dir, app, _) = crate::testing::bare_app().await;
        let host = Arc::new(host);
        let app = app.with_exec(host.clone());
        app.target_attach("box", Connection::Local).await.unwrap();
        (dir, app, host)
    }

    fn req(roles: &[&str]) -> PrepareRequest {
        PrepareRequest {
            roles: roles.iter().map(|r| (*r).to_owned()).collect(),
            allow_local: true,
            ..Default::default()
        }
    }

    fn ok_host() -> FakeHost {
        FakeHost {
            apt: true,
            root: true,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn runs_picked_roles_in_catalog_order_and_skips_installed_ones() {
        let host = ok_host();
        host.installed.lock().unwrap().push("utilities".into());
        let (_d, app, host) = setup(host).await;
        let mut r = req(&["ufw", "docker", "utilities"]);
        r.params.insert("docker.LOG_MAX_SIZE".into(), "100m".into());
        let report = app.target_prepare("box", &r).await.unwrap();
        assert!(report.ok());
        assert_eq!(*host.ran.lock().unwrap(), ["docker", "ufw"]);
        let steps: Vec<_> = report
            .plan
            .steps
            .iter()
            .map(|s| (s.role.as_str(), s.action))
            .collect();
        assert_eq!(
            steps,
            [
                ("utilities", StepAction::Skip),
                ("docker", StepAction::Install),
                ("ufw", StepAction::Install)
            ]
        );
        let docker = &report.runs[0];
        assert_eq!(docker.params["LOG_MAX_SIZE"], "100m");
        assert_eq!(docker.params["LOG_MAX_FILE"], "5", "defaults fill the rest");

        // All three are picked for the target now, docker with the value given.
        let roles = app.target_roles("box", true).await.unwrap();
        let picked: Vec<_> = roles
            .roles
            .iter()
            .filter(|r| r.selected)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(picked, ["utilities", "docker", "ufw"]);
        let d = roles.roles.iter().find(|r| r.name == "docker").unwrap();
        assert_eq!(d.state, Some(RoleState::Installed));
        let size = d.params.iter().find(|p| p.name == "LOG_MAX_SIZE").unwrap();
        assert_eq!(size.value.as_deref(), Some("100m"));
        assert!(d.last_run.is_some());

        // A later run keeps the saved value; --force runs installed roles again.
        let mut again = req(&["docker"]);
        again.force = true;
        let report = app.target_prepare("box", &again).await.unwrap();
        assert_eq!(report.runs[0].params["LOG_MAX_SIZE"], "100m");
        assert_eq!(
            app.role_history(Some("box"), None, 10).await.unwrap().len(),
            3
        );
    }

    #[tokio::test]
    async fn stops_at_the_first_failure_and_records_it() {
        let (_d, app, host) = setup(FakeHost {
            fail: Some("docker"),
            ..ok_host()
        })
        .await;
        let report = app
            .target_prepare("box", &req(&["utilities", "docker", "ufw"]))
            .await
            .unwrap();
        assert!(!report.ok());
        assert_eq!(*host.ran.lock().unwrap(), ["utilities", "docker"]);
        let last = report.runs.last().unwrap();
        assert_eq!(last.result, RunResult::Failed);
        assert!(last.error.as_deref().unwrap().contains("Unable to locate"));
        assert_eq!(
            app.role_history(None, Some("docker"), 5)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn removes_only_what_can_come_off() {
        let host = ok_host();
        host.installed.lock().unwrap().push("ufw".into());
        let (_d, app, host) = setup(host).await;
        let mut r = req(&["docker"]);
        r.remove = true;
        let e = app.target_prepare("box", &r).await.unwrap_err();
        assert!(e.to_string().contains("can't be taken off"), "{e}");

        app.target_prepare("box", &req(&["ufw"])).await.unwrap();
        let mut r = req(&["ufw"]);
        r.remove = true;
        let report = app.target_prepare("box", &r).await.unwrap();
        assert!(report.ok());
        assert_eq!(*host.ran.lock().unwrap(), ["remove ufw"]);
        let roles = app.target_roles("box", false).await.unwrap();
        assert!(!roles.roles.iter().any(|r| r.selected), "removed: unpicked");
    }

    #[tokio::test]
    async fn refuses_what_it_should_not_touch() {
        let (_d, app, _) = setup(ok_host()).await;
        let mut r = req(&["docker"]);
        r.allow_local = false;
        let e = app.target_prepare_plan("box", &r).await.unwrap_err();
        assert!(e.to_string().contains("this machine"), "{e}");

        let e = app
            .target_prepare_plan("box", &req(&["ferron"]))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("edge install"), "{e}");

        let mut r = req(&["docker"]);
        r.params.insert("docker.NOPE".into(), "x".into());
        let e = app.target_prepare_plan("box", &r).await.unwrap_err();
        assert!(e.to_string().contains("no param `NOPE`"), "{e}");

        let mut r = req(&["docker"]);
        r.params.insert("ufw.EXTRA_PORTS".into(), "8080/tcp".into());
        let e = app.target_prepare_plan("box", &r).await.unwrap_err();
        assert!(e.to_string().contains("isn't picked"), "{e}");

        let (_d, app, _) = setup(FakeHost {
            apt: false,
            root: true,
            ..Default::default()
        })
        .await;
        let e = app
            .target_prepare_plan("box", &req(&["docker"]))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("Debian or Ubuntu"), "{e}");

        let (_d, app, _) = setup(FakeHost {
            apt: true,
            root: false,
            ..Default::default()
        })
        .await;
        let e = app
            .target_prepare_plan("box", &req(&["docker"]))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("needs root"), "{e}");
        let roles = app.target_roles("box", true).await.unwrap();
        let ufw = roles.roles.iter().find(|r| r.name == "ufw").unwrap();
        assert_eq!(ufw.state, Some(RoleState::Unknown), "ufw status needs root");
    }

    #[tokio::test]
    async fn the_overlay_network_is_chosen_per_target() {
        let (_d, app, host) = setup(ok_host()).await;
        let e = app
            .target_prepare_plan("box", &req(&["overlay"]))
            .await
            .unwrap_err();
        assert!(
            e.to_string().contains("overlay.NETWORK needs a choice"),
            "{e}"
        );
        let mut r = req(&["overlay"]);
        r.params
            .insert("overlay.NETWORK".into(), "wireguard".into());
        let e = app.target_prepare_plan("box", &r).await.unwrap_err();
        assert!(e.to_string().contains("can't be `wireguard`"), "{e}");

        let mut r = req(&["overlay"]);
        r.params
            .insert("overlay.NETWORK".into(), "tailscale".into());
        let report = app.target_prepare("box", &r).await.unwrap();
        assert_eq!(report.runs[0].params["NETWORK"], "tailscale");
        assert!(
            host.status
                .lock()
                .unwrap()
                .contains("NETWORK='tailscale'; case"),
            "the check knows which network"
        );
        // Saved for the target: later runs and checks use it without being told.
        let roles = app.target_roles("box", true).await.unwrap();
        let o = roles.roles.iter().find(|r| r.name == "overlay").unwrap();
        assert_eq!(o.params[0].value.as_deref(), Some("tailscale"));
        assert_eq!(o.params[0].choices, ["zerotier", "tailscale"]);
        assert!(
            host.status
                .lock()
                .unwrap()
                .contains("NETWORK='tailscale'; case")
        );
        let mut again = req(&["overlay"]);
        again.force = true;
        let report = app.target_prepare("box", &again).await.unwrap();
        assert_eq!(report.runs[0].params["NETWORK"], "tailscale");
    }

    #[test]
    fn every_role_script_is_bash_with_its_params_set() {
        for r in ROLES.iter().filter(|r| !r.via_edge) {
            let names: Vec<&str> = r.params.iter().map(|p| p.name).collect();
            for p in &names {
                assert!(r.install.contains(p), "{}: param {p} is never read", r.name);
            }
            assert!(
                !r.install.starts_with("#!"),
                "{}: the prelude starts it",
                r.name
            );
        }
    }
}
