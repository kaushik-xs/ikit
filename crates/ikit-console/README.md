# ikit console

A local web console for [ikit](../../README.md): orgs, targets, the registry, workloads and whole
environments, in the browser. It runs the `ikit` CLI on this machine for everything: pages
are read with `ikit … -o json`, and every change runs as a **job** with its steps and a live
log. The screens are iRender documents (`ui/`), rendered on the server with
the UI kit, as in dwigital-shell.

## Run

```sh
cargo install --path crates/ikit-console   # or the ikit-console binary of a release
ikit-console
```

It prints a sign-in link (`http://127.0.0.1:7700/?token=…`): open it once and the browser stays
signed in (an HttpOnly, SameSite=Strict cookie). The screens are built in, so it runs from any folder. It
answers on loopback only.

Stopping: the first Ctrl-C (or SIGTERM) refuses new jobs and waits for the running ones to
finish; a second Ctrl-C stops at once.

| Variable | Default | What |
|---|---|---|
| `IKIT_CONSOLE_ADDR` | `127.0.0.1:7700` | Where it listens; must be a loopback address |
| `IKIT_BIN` | `ikit` | The ikit binary |
| `IKIT_HOME` | ikit's default (`~/.ikit`) | Passed to every ikit call: point it at a throwaway home to try things |
| `IKIT_DEPLOY_DIR` | `deploy/regere` here or in a folder above | Where Launch and Import find `registry.yaml` and `scripts/` |
| `IKIT_STACKS_DIR` | the folder that holds `IKIT_DEPLOY_DIR` (`deploy/`) | Where Launch a stack finds its predefined stacks: each folder with a `recipe.yaml`. Stacks saved from a workload live in the org instead |
| `IKIT_CONSOLE_JOBS` | `~/.ikit-console/jobs.json` | Job history (the last 200; owner-only) |
| `IKIT_CONSOLE_UI` | built in | Read the screens from this folder instead (e.g. `crates/ikit-console/ui`) and see edits on reload |
| `IKIT_CONSOLE_TOKEN` | kept in `~/.ikit-console/token` | The sign-in token (16+ characters); made on first start |
| `IKIT_CONSOLE_AUTH` | on | `off` turns sign-in off |
| `IKIT_CONSOLE_SHARE_ADDR` | none | A private address of this machine (ZeroTier, Tailscale, LAN; e.g. `10.147.20.5:7700`) where teammates open read-only links. Only those work there |

`cargo run -p ikit-console -- check` renders every screen with `ui/samples/*.json` and exits non-zero on a
problem.

## Stacks

**Launch a stack** (`/stacks`) lists every folder with a `recipe.yaml` in the stacks folder
(`deploy/` in this repo: `regere`, `regere-app`). To add a stack, add a folder there with a
`recipe.yaml` (see `crates/ikit-core/src/recipe.rs` for the format, and `deploy/regere-app` for
a small one); it shows up on the next page load.

- `regere` opens its guided page (`/new`), which also attaches servers and sets up local
  buckets and tunnels.
- Any other stack gets a form built from its recipe: a server per role, then its `asks`
  (at most 12 fields). **Check** runs `ikit up --dry-run`, which lists what is still missing
  (a registry login, an AWS profile, ...) or what would change. **Launch** runs
  `ikit up --yes` as a job. Answers go in `--set`, secrets in `IKIT_SECRET_<NAME>`; empty
  fields keep what ikit already has. The env must exist (Environments, New environment).

## What's in it

The sidebar is grouped by what you do: **Home**; **Build** (Environments, Services, Targets);
**Run** (Activity, Backups, Scripts); **Settings** (Orgs, Manage). **Operate** (Operations,
Runbooks, Timeline, Alerts) is for whoever is on call. Everything that creates something is in the top bar's
**+ Create** menu and in search.

| Page | Does |
|---|---|
| **Top bar** | Org switcher, search (Ctrl+K), one line saying whether anything needs you, running jobs, **+ Create** (quick actions: New environment, Create a workload, Set a secret or value, Attach a target, Import a registry, Create an org) |
| **Home** | Its panels are tiles: drag one by its title to move it, by its corner to resize it; the layout is kept in this browser (Reset layout puts it back). **Getting started** until the org has something deployed: create an org → attach a target → import the registry → create a workload → add services and their secrets → deploy, the next step highlighted with its button. Then what's wrong first, in a sentence, with a button that fixes it. A live map of how things connect, status, this machine's CPU / memory / disk (24 h trend, only while the console runs), services, events, environments, and **Ask**: answers from what ikit knows (no AI, nothing leaves the machine) |
| **New environment** (`/new`) | Three answers (name, where, who opens it) beside a ready check; the rest is worked out (below), and Advanced has the rest: two servers, ports, buckets, images, email, push keys, tenant, re-run on existing workloads. The one place to start an environment (`/launch`, the old full form, leads here) |
| **Building** | A launch, live: the map lights up as parts start. At the end: link, login, password. On failure: one sentence, **Retry from here** or **Undo** |
| **Environments** | Every org's workloads. One's page: Summary, Services (Add services; per service Edit, Change env values, Remove), Network, Secrets, Hooks, Activity, Settings (Destroy, Remove; both need the name typed) |
| **Connect** | Points an app at a platform on the same machine (gateway, key, seed) and deploys |
| **Logs** | A service's log, live (environments on this machine) |
| **Create a workload** (`/workloads/new`) | Where (env, target) and what (services, by group), then only the values those services and what they depend on need (secrets go to ikit as `IKIT_SECRET_*`), then review: create, and deploy if asked. Runs `wl create`, `sg add` per group (data, platform, app), and `plan` / `apply` |
| **Org switcher** (top bar) | The shown org's logo (or its initial on its color) and name; opens a menu of every org with its logo, display name, workloads and environments, the active one marked, plus Edit, All orgs and Create org |
| **Org color and logo** (`/orgs/new`, `/orgs/edit`) | Each org can have a color (preset swatches or any hex) and a logo URL (`ikit org set --color --logo`). Every page wears the color of the org it shows: buttons, links, focus rings, the sidebar and selections all take it, with text picked for contrast |
| **Add a service to the registry** (`/registry/new`) | A four-step wizard. **Image**: pick a card (the org's packages on ghcr.io, grouped by owner under its GitHub avatar, with a filter; more owners in Manage → GHCR owners; Docker Hub's official data images, or search) or type your own; ones already in the registry link to their page. **Version**: its real tags load by themselves, newest picked (typed when there are none). **Details**, then **What it needs** (ports, env, secrets, dependencies), then add it. Runs `registry ghcr`, `registry search`, `registry tags` and `registry add` |
| **Edit a registry service** (`/registry/edit`) | Details (display name, description, category, owner, homepage, tags, icon), versions (deprecate, delete), add a version (settings copied from another), **Env**: the vars each version reads (required or optional, secret, default, description) and which environments set them; add, change or remove one, import a `.env` after a review, export one, by default for the version and every later one (`registry version set --onward`). Change a version in place (image, notes, ports). **Env history**: every change to its env, the image's and each environment's, with who and when (`registry env-history`). **Compare environments** opens `/registry/env-compare`. Runs `registry set` and `registry version add/set`. Reached from the service's name or ⋯ menu on Services |
| **Edit a workload** (`/workloads/{wl}/edit`) | The workload page is its **Dashboard**; the switch beside its breadcrumb (and Services → Edit services and values) opens **Edit**: Create a workload's steps on what it runs now. Env, target and name are fixed; its services start picked (pick more to add them, unpick one to remove it, its volumes stay), then every value as set now (a secret set shows empty: left empty, it stays), Access for what's added, and Review lists what's added and removed. Save runs `svc add … --with-deps` for what's new, `svc set` only for the values changed, `svc rm` for what's unpicked, then `plan` / `apply` if asked |
| **Add services** (`/services/new`) | Pick a workload and one or more registry services (the ones it already runs are marked), optionally one group for all of them, then only the values they and their missing dependencies need, then review: add, and deploy if asked. Runs `svc add … --with-deps` and `plan` / `apply` |
| **Edit a service** (`/services/edit`) | Move a service to another group and/or switch its version constraint (its range, `latest`, `^N` per major, or a pinned version), and deploy if asked. Runs `svc edit` and `apply`. Reached from the ⋯ menu of a service on the workload page |
| **Set a secret or value** (`/secrets/new`) | Every setting of a workload's services with whether it's set; set, generate or unset one (`svc set`), and deploy so it takes effect |
| **A service's env** (`/services/env`) | One service in one environment: every var its image reads, the value set here over the image's default, where each comes from, and whether it's **live** (as last deployed) or **waiting for deploy** (from `ikit plan`; a banner with Deploy now). Set, unset or regenerate one; add one the image doesn't declare (declared on it, optional, from this version on); import a `.env` after a review of what changes; export one, secrets only after a warning (recorded in the env history). **History**: every change with who and when; **Restore to before this** puts plain values back (secrets are listed to enter again) and can deploy after. Runs `svc set`, `svc env`, `svc env-history`, `svc env-restore` and `registry version set --onward`. From a service's ⋯ menu in its environment |
| **Compare environments** (`/registry/env-compare`) | One registry service's env side by side in every environment running it: each var's value (set there, or the image's default, muted) per environment, the ones that differ marked, a switch for only those. Secrets show only whether they're set. Runs `registry env-compare`. From the Env card of a registry service |
| **Targets**, **Services**, **Orgs**, **Activity** | Machines, the registry (each service with its logo, or a category icon; Add service, Import), orgs, every job with its log. Empty ones say what to do first |
| **Operations** (`/ops`) | Every service of every environment in every org, worst first: state, restarts, how long it's been up, version. Per service: live log (this machine), search its log, last 300 lines (any target), restart (`ikit restart`), pull and recreate, roll back to the version it ran before, redeploy the environment; each asks first and runs as a job. The previous version comes from the workload's history (each successful apply records `image "old" → "new"`): when the registry has it, roll back pins it (`svc upgrade --to`) and applies, needing no image registry; otherwise `svc deploy` registers it and puts the current one back if it fails. Also what needs someone, with its fix, and every environment |
| **Search logs** (`/ops/logs`) | The recent log of an environment's services (on this machine or a server, through `ikit logs`), merged by time, filtered by text, errors marked; downloadable |
| **Runbooks** (`/runbooks`) | The org's scripts as forms: pick the environment, override a value (each field says where its default comes from; secrets stay in ikit), add arguments, Preview (`script run --dry-run`) or Run (the preview, then the run). History per runbook with each run's output |
| **Timeline** (`/timeline`) | What happened to an environment (or all of them), newest first: deploys with what each changed, env changes (one per action, with who made it), destroys, backups, restores, scripts and hooks (from any machine, with who ran them), and this console's jobs |
| **Alerts** (`/alerts`) | Posts to a Slack incoming webhook (or any URL taking JSON) when a problem starts and when it's fixed (failed deploys, containers restarting or down, targets not answering, a full disk), and when a database's newest backup is older than a limit (the same limit marks stale backups as problems on Home and Operations, and Operations shows each environment's stalest backup). Checked every minute (backups every 10) while the console runs; what's already wrong when it starts isn't news. Settings owner-only in `~/.ikit-console/alerts.json`; the URL is never shown back |
| **Access** (`/access`) | Read-only links for whoever is on call: make one per person or rota (shown once; only its hash is kept, in `~/.ikit-console/viewers.json`), revoke it to lock them out. A viewer sees every page with a banner, but anything that runs, changes or reveals is refused, and the log of a job that showed a secret is hidden from them |
| **Manage** (`/manage`) | Every other ikit command, by area: each section lists what's there (`ikit … -o json`) with the CLI's commands as buttons and ⋯ menu items. Run: Deploy, Services, Service groups, Hooks, Runs. Data: Backups, Storage, Scripts, Buckets and queues, Backends. Network: Routes, ZeroTier, Docker networks, Workload links. Build: Workloads, Registry, Image registry logins, Targets, Environments. Settings: Profiles, MCP, Secrets and sync, Problems, Orgs. Each command is a form (one dialog), runs as a job, and asks for the name typed back before anything it can't undo. Described in `ui/tools.yaml` |
| **Backups** (`/manage/backups`) | A workload's database backups: back up now (`backup run`, with a storage and how many to keep), restore one (name typed back), prune, and the crontab line for a schedule (`backup schedule`; your crontab isn't changed). Storage holds where they go: add, test, list objects |
| **Scripts** (`/manage/scripts`, `/scripts/edit`) | The org's script library: the whole file (its `# ikit:` header and body) edited in the browser, or a new one from an example per language; saved with `ikit script add` from `~/.ikit-console/scripts/<org>/` (owner-only), or, when you switch it on, written back to the file it was added from. Shows where it runs, the values it reads and the hooks using it, and every saved version: pick one to see what changed (compared with the editor, unsaved edits included) and load it back. Run it against a workload (a dry run first, showing what it runs with), see its history, remove it |
| **Delete** (`/delete`) | Every row's ⋯ menu has one: an org, a target (detached, the machine isn't touched), a registry service or version, a workload's service, group, route or hook. Says what goes and what stays, lists what still uses it (and then can't be confirmed), warns when other services depend on one, and asks for the name typed back |

### New environment

`src/environment.rs` fills in what the three answers leave open, then runs the launch below:

- **Name**: an environment of the org. A new one is added to `envs:` in the org's `config.yaml`
  (ikit has no command for it); for an org with remote state it stops and says what to add.
  Digest-pinned environments (`require_digest_envs`) are refused.
- **Where**: this machine (attached if needed), a target, or a new server: tested before it's
  kept. Hosts in `~/.ssh/config` are offered.
- **Just me**: the next free loopback ports. **My team**: domains, through `ikit up` (needs an
  ikit that has it).
- **Buckets**: what's bound for the environment, else the org's backends are bound, else asked.
- **Email password**: can wait; a placeholder is stored, so mail fails until it's set.
- What the org's registry and scripts have is left as it is; only missing parts are imported.

Under **Advanced**, for what the three answers don't cover:

- **Two servers**: the platform on the server picked above, the app on a second one. With
  Just me, the app reaches platform-gw over the private network: the platform host's private
  IP, the app host's IP (the only one allowed to use the gateway key) and the two ports to
  allow between them. With My team, through the gateway's domain.
- **Web push keys**: empty makes a new pair; a pair given is reused, so existing push
  subscriptions keep working.
- **Re-run on existing workloads**: a platform and an app workload of the org (after a failed
  launch, say) get set up again instead of new ones: their hooks and service groups are
  removed first, as `env-up.sh --reset` does. They are never on Undo's list.
- **Buckets on AWS** start from the org's own aws profile, so a second one isn't added.

The ready check runs the launch's own rules too, so what would stop it is said before it starts.

**Stop and undo** waits for the current ikit call, then removes what the launch made (the
name stays in `envs:`). **Retry from here** deploys again when both parts are set up; earlier
failures remove what was made and start over with the same answers, which are kept in memory
only (they hold secrets), so not across a restart.

### The launch

One job doing what `deploy/regere/env-up.sh` does, for one target or two (`src/launch.rs`):

1. **Pre-flight**: the targets answer, the org and env exist. Nothing changes if this fails.
2. **Org**: an existing one, or a new one (the chosen targets are copied into it).
3. **Registry and scripts**: optional import; then checks every needed service and script is there.
4. **Backends**: AWS (a profile from `~/.aws`), an S3/SQS-compatible server, or what's bound.
5. **Web push keys**: generated (`gen-vapid`) or given.
6. **Workloads**: platform and app, named by the org's prefix.
7. **Platform services**: data + platform groups, `service-dbs` (post-data) and `gw-seed` (post-apply) hooks, `APP_ALLOWED_IPS`.
8. **Gateway**: on the Docker bridge (one target) or the platform host's private IP (two); the app's key derived from `APP_KEY_SEED` (`pgw_<1-8>_<9-48>`) and stored as launchpad's secret.
9. **App services**: data + app groups, `service-dbs` and `seed` hooks.
10. **Browser access**: loopback ports (SSH tunnels) or domains. With domains, `ikit up` does steps 5-11 from the recipe (needs an ikit that has it).
11. **URLs**, then optionally **deploy** platform → app, and a drift check.

Secrets you type (SMTP password, S3 secret, ghcr token) go to ikit as `IKIT_SECRET_*` /
`IKIT_REGISTRY_PASSWORD` environment variables, never as arguments, and are masked in the
log, as are the gateway key and the VAPID private key.

## Speed

- iRender's runtime, the kits' scripts and CSS and the theme are linked files under `/irender/`
  (named by their content, cached for good), so a page is its markup and state: 3–5× smaller.
- Reads from ikit are kept for 8 seconds (an org with remote state can take most of a second
  per read). Anything the console runs clears them, so a change shows at once.
- A bar runs across the top while the next page is built.

## Safety

- The watcher only reads. SSH targets with deployed workloads are asked (`ikit status`) at most
  once a minute, and only while a console page is open.
- Sign-in with a token (printed at start, kept owner-only); pages and the API answer 401 without it.
- Listens on loopback only, and refuses requests whose `Host` isn't this console (DNS
  rebinding), POSTs from other origins, and POSTs that aren't JSON (cross-site forms).
- ikit runs with `--no-input`, with arguments as a list (no shell). Names are checked before
  they reach ikit.
- Destroy asks for the workload's name. Deleting volumes is a separate switch.
- Manage's commands come only from `ui/tools.yaml`; a request names a section and an action, not
  a command. What you type is one argument each (`--flag=value`), a value on its own may not
  start with `-`, and passwords and secret fields go in `IKIT_SECRET_*` variables. Text that
  becomes a file (SQL, proxy directives, a registry) is written owner-only and removed after.
- Whoever is signed in with the console's own link can act as you with ikit and reveal
  secrets: don't share it or forward the port. Share a read-only link (Access) instead.
- The share listener (`IKIT_CONSOLE_SHARE_ADDR`) takes private addresses only, accepts only
  read-only links, and checks the Host header like the main one. It's plain HTTP: use it on
  an encrypted network (ZeroTier, Tailscale, WireGuard).

## Layout

```
src/main.rs     routes, the request guard, actions (each starts a job)
src/launch.rs   Launch environment: validation and the job
src/stacks.rs   Launch a stack: the stacks folder, a form from each recipe, ikit up as a job
src/jobs.rs     jobs: steps, log, masking, history file
src/ikit.rs     running ikit
src/watch.rs    the background snapshot: containers, problems, map, trend, Ask
src/ops.rs      Operations and Search logs: every service, and restart / roll back / pull / redeploy
src/runbooks.rs Runbooks: scripts as forms, preview and run, history
src/timeline.rs Timeline: runs, script history, env changes and console jobs, merged
src/alerts.rs   Alerts: the webhook, and the loop that posts what started and what got fixed
src/access.rs   Access: read-only links, roles, the share listener
src/manage.rs   Manage: ui/tools.yaml's sections, their pages, and each action as a job
src/scripts.rs  the script editor
src/env.rs      env: the image's and an environment's, live state, history, restore, compare
src/version.rs  which build the console and its ikit are (top bar, /api/version)
src/environment.rs  New environment, ready check, stop / undo / retry, connect
src/pages.rs    each page's data from ikit
src/render.rs   layout + screen → HTML (iRender)
ui/layout.yaml  the frame: sidebar, header
ui/console.css  the look (dark only); ui/icons.json the icons
ui/tools.yaml   the Manage sections: list command, columns, actions with their inputs
ui/screens/     one document per page (lists, details, create forms)
ui/samples/     sample data for `check`
```
