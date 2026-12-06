# Host roles

What a VM target's host gets before workloads run on it: Docker, a firewall, fail2ban and
everyday tools. They are the Ansible playbooks from `tofu-layered-template`, rebuilt as bash
scripts built into ikit, so they need nothing on your laptop but ikit and SSH.

- **The roles are part of ikit**, the same for every org (`crates/ikit-app/roles/*.sh`). A new
  ikit release can change them; each run records the checksum of the script that ran.
- **What runs is the org's**: which roles the org picked for each target, the values each last
  ran with, and every run (who, when, result, the end of its output). It's all in the org's state
  database, so it travels with `ikit org push` / `pull` like everything else.

## Use it

```sh
ikit target roles                     # the catalog and its values
ikit target roles vm1                 # what the org picked, what the host has, last runs
ikit target prepare vm1 --roles docker,fail2ban,ufw --dry-run
ikit target prepare vm1 --roles docker,fail2ban,ufw --param docker.LOG_MAX_SIZE=100m
ikit target prepare vm1 --roles overlay --param overlay.NETWORK=tailscale
ikit target prepare vm1               # asks which roles, starting from the ones picked before
ikit target role-history vm1
```

In the console: **Targets → ⋯ → Host roles**. Tick roles in the table, set their values,
**Check** (a dry run), then **Set up…**. Each runs as a job.

How a run goes:

- Roles run **in the catalog's order**, whatever order you give them (ufw last), and stop at
  the first failure. Later roles are listed as not run.
- A role the host **already has is skipped**: its check passes. `--force` runs it again, for
  example to apply new values.
- **Values**: `--param <role>.<PARAM>=<value>`. A role given no values reuses the ones saved
  from its last run; the rest are defaults.
- Every role runs **as root** over the target's SSH connection: as root, or with
  `sudo -n` (passwordless sudo). The host must have apt (Debian, Ubuntu). It was tested on
  Ubuntu 24.04 and 26.04.
- One role at a time per host (`/etc/ikit/roles.lock`); apt waits for another apt (an edge
  install, unattended-upgrades) instead of failing.
- **A target that is this machine** is refused unless you pass `--this-machine`. Checking it
  never uses sudo.

## The roles

| Role | What | Values | Remove |
|---|---|---|---|
| `network-utils` | net-tools, dnsutils, traceroute, tcpdump | | no |
| `utilities` | htop, vim, nano, git, curl, wget, unzip, tree, make | | no |
| `awscli` | AWS CLI v2 in `/usr/local/bin/aws` (x86_64 or arm64) | | yes |
| `rclone` | rclone | | yes |
| `ghcli` | GitHub CLI from GitHub's apt repository | | yes |
| `fonts` | Microsoft core fonts (EULA accepted), Noto with CJK and emoji, DejaVu | | no |
| `docker` | Docker Engine and compose plugin from Docker's repository; container log caps; the SSH user joins the `docker` group | `LOG_MAX_SIZE` (50m), `LOG_MAX_FILE` (5), `NIGHTLY_PRUNE` (no) | no |
| `overlay` | The private network the host joins, **picked per target**: `NETWORK=zerotier` (ZeroTier One; join with `ikit net zt join <net> --target <t> --authorize`) or `NETWORK=tailscale` (Tailscale for Linux; join on the host with `sudo tailscale up`) | `NETWORK` (required: zerotier or tailscale) | no |
| `caddy` | Caddy as this org's reverse proxy, by running `ikit target edge install <target> caddy`: the playbook's caddy steps (Caddy's apt repository, the package, the service) plus what routes need | `EMAIL` (blank: the org's `edge.acme_email`), `CA` (production or staging), `OPEN_FIREWALL` (yes) | yes: `edge uninstall`, which takes this org off the proxy (the last org stops it) |
| `fail2ban` | sshd (on the port ikit uses) and recidive jails; the three Caddy jails when Caddy writes JSON access logs; `~/fail2ban/Makefile` for mass unbans | `IGNORE_IP`, `CADDY_JAILS` (auto) | yes |
| `webhook` | webhook, optionally pinned and held | `WEBHOOK_VERSION` | yes |
| `shell` | `~/.bash_aliases` for the SSH user (dc, dcu, dcd, dcl, gp, ll, ...) | | yes |
| `ufw` | Deny incoming except SSH, 80, 443 (and ZeroTier's 9993/udp or Tailscale's 41641/udp when installed) | `EXTRA_PORTS` | yes: disables ufw, keeps its rules |

`docker`, `utilities`, `network-utils`, `fonts` and `overlay` can't be removed by ikit:
workloads, other software on the host, or ikit's own way in, depend on them.

### Where they differ from the playbooks

- **caddy runs `ikit target edge install`**; it has no script of its own. Edge stays the one
  owner of the proxy (`host.json`, the include for site files, the ACME email, sharing with
  other orgs, upgrades with rollback). So installing Caddy from the role, from
  `ikit target edge install` or from the console's Install Caddy all give the same result.
  The role counts as there when Caddy runs and this org is on it. It runs before fail2ban, as
  in the playbook. Ferron is only through `ikit target edge install <target> ferron`.
- **docker** merges the log caps into an existing `/etc/docker/daemon.json` instead of
  replacing it. It adds the user ikit logs in as to the `docker` group, not a hard-coded
  `ubuntu`. The nightly `docker system prune -af` is **off by default**, because it also removes
  stopped containers ikit may still need; turn it on with `docker.NIGHTLY_PRUNE=yes`.
- **ufw** allows SSH on the port the session actually came in on (from `SSH_CONNECTION`, else
  the target's port), before enabling the firewall, so a non-22 SSH port doesn't lock ikit
  out. Ports Docker publishes bypass ufw: Docker writes its own iptables rules.
- **fail2ban** turns the Caddy jails on only when `/var/log/caddy/*.access.log` exists
  (`CADDY_JAILS=auto`): with no log files, fail2ban refuses to start. `IGNORE_IP` adds
  addresses that are never banned, such as your office or VPN, so the machine you run ikit
  from doesn't ban itself. It waits for the server to answer, and fails the run if it never
  does.
- **overlay** replaces the playbooks' `zerotier` role and adds Tailscale. You choose one per
  target (`--param overlay.NETWORK=zerotier|tailscale`, a dropdown in the console). There's no
  default: a target's first overlay run asks. The choice is saved with the target, and the
  check follows it, so a host with ZeroTier doesn't count as done when Tailscale was picked.
  It only installs and starts the daemon. Joining is a separate step: `ikit net zt join` for
  ZeroTier, `sudo tailscale up` on the host for Tailscale (an auth key given to ikit would be
  kept in the org's run history). Switching a host to the other network leaves the first one
  installed, because ikit may be reaching the host through it.
- **mongodb-tools** (commented out in the playbooks) is not ported.
