# ikit cheatsheet

Commands in workflow order. Full generated reference: `docs/cli.md`. Global flags work on every command: `--org`, `--wl`, `-o json`,
`--no-input`, `-v`.

## 0. One-time setup (per machine)

| Cmd | Use | When |
|---|---|---|
| `ikit init` | Creates `~/.ikit` and migrates org DBs | First install, and **after every upgrade** |
| `ikit identity create` / `show` | Machine key for encrypted org secrets | Before joining or sharing a team org |
| `ikit-console` | Web console over everything below, on this machine | Any time you prefer a UI to the CLI |

## 1. Org (the tenant boundary)

| Cmd | Use | When |
|---|---|---|
| `org create acme [--prefix gx --envs dev,uat,prod]` | New org with its own state.db and seeded registry | New client or project |
| `org set [org] --color '#22c55e' --logo URL [--display-name]` | The org's accent color and logo in the console ("" clears) | Telling orgs apart |
| `org list` / `show` / `use <org>` | Pick the active org | Switching context (or pass `--org` / `IKIT_ORG`) |
| `org add-env <name>` | Add an environment name to the org | Before `wl create` in a new env |
| `org rm [--destroy [--empty-buckets]]` | Delete the org folder and its secrets; `--destroy` takes its workloads down first (containers, volumes, buckets, queues, IAM users) | Org retired. Refused while workloads exist, unless `--destroy` |

## 2. Profiles (cloud credentials)

| Cmd | Use | When |
|---|---|---|
| `profile fields <kind>` | Shows the fields aws, azure, gcp, zerotier or k8s accept | Before `add` |
| `profile add <kind> <name> --set k=v` | Stores creds (secrets go to the org's encrypted `secrets/org.age`) | Before storage, ZeroTier or resources |
| `profile set` / `list` / `show` / `rm` | Edit or inspect | Rotating keys |

## 3. Registry (the service catalog)

| Cmd | Use | When |
|---|---|---|
| `registry list` / `show <svc>` | Browse services | Before adding services to a workload |
| `registry search [query] [--category data]` / `tags <image>` | Find images on Docker Hub (with logos) and list their version tags | Picking what to add instead of typing it |
| `registry add <svc> --image --port --env --depends-on [--icon]` | New service plus its first version | Onboarding your own app |
| `registry import file.yaml [--replace]` / `export -f` | Full specs in bulk | Complex specs, backup, copying to another org |
| `registry set` | Edit metadata (desc, tags, owner, icon) | Housekeeping |
| `registry icons` | Fill in Docker Hub logos for services without an icon | After importing or seeding |
| `registry version add` / `set` / `pin` | New version; needs/env-from; pin to a digest | New release. **`pin` is required for prod** |
| `registry sync <svc> [--add]` | Finds newer image tags | Before upgrades |
| `registry outdated` | Lists services behind the registry (exits 2) | CI or cron upgrade alerts |
| `registry usage <svc>` | Shows which workloads use a service | Before `rm` or a breaking change |
| `registry login <host>` / `logins` / `logout` | Private image registry creds | Before deploying private images |
| `registry version prune <svc> --keep 10 [--dry-run]` | Drop old versions no workload runs | Housekeeping after many `svc deploy` releases |
| `registry rm` | Delete a service | Refused while in use |

## 4. Targets (where things run)

| Cmd | Use | When |
|---|---|---|
| `target attach vm <name> --local\|--ssh u@h\|--zt` | Registers a VM | New server |
| `target attach k8s <name> --context` | Registers a cluster | K8s (Phase 5 still open) |
| `target test` / `show` / `list` | Reachability and readiness | After attach, or when debugging |
| `target ports <t>` | Host ports used and free | Before `svc publish` |
| `target edge install\|status\|reload\|upgrade\|uninstall` | Caddy/Ferron reverse proxy | Before any `route` |
| `target roles [t]` / `target prepare <t> --roles docker,ufw` | Host roles (Docker, ufw, fail2ban, tools): pick, check, set up | New server, before the first apply |
| `target role-history [t]` | Runs of host roles | After a prepare |
| `target use-zt <t> <net>` | Move SSH onto the ZeroTier address | Locking a box down to the private network |
| `target detach` | Forget a target (host untouched) | Decommissioning |

## 5. Workload (one env deploy unit)

| Cmd | Use | When |
|---|---|---|
| `wl create --env dev --target t` | Creates and selects `wl-acme-dev-001` | New environment |
| `wl list [--all-orgs]` / `use` / `show` | Select or inspect | Switching (`use` also switches org) |
| `wl link <provider>` / `unlink` / `links` | App workload reaches a platform workload | Split app/platform on one target |
| `wl runs` | Apply/destroy history | Audit or debugging |
| `wl rm [--delete-resources [--empty-buckets]\|--keep-resources]` | Remove the definition | Teardown, **after `destroy`** |

## 6. Services into the workload

| Cmd | Use | When |
|---|---|---|
| `svc add <svc[@c]>... [--group --name --with-deps --set]` | Adds one or many services, each in its registry category's group unless `--group`; `--name` runs a second copy | Building the workload |
| `sg add <group> [--services 'x@^1' --with-deps --set]` | Adds services to the app, platform or data group | Building one group, or picking interactively |
| `sg list` / `rm` | Inspect or drop a group | |
| `svc list` / `show [--resolved]` | Services and env schema; `--resolved` shows final values of references | Checking what a container actually gets |
| `svc edit <svc> [--group --to K=V --secret --unset --generate]` | Moves group, switches version and changes env in one checked step | Any change to a service |
| `svc set <svc> K=V [--generate VAR]` | Env values; generate or rotate a secret | Config change |
| `svc upgrade <svc> [--to '^17']` | Bump the version | After `registry sync` |
| `svc deploy <svc> --version 1.4.0 [--image --digest]` | Register, pin, apply one exact version; rolls back on failure | UAT and prod releases (see `docs/deploy-triggers.md`) |
| `svc publish <svc> 8080:8080 \| --auto` | Expose ports on the host (127.0.0.1 unless a bind address is given) | Direct access without the proxy |
| `svc secret show <svc> <KEY>` | Print one secret value in clear text | Debugging creds |
| `svc rm <svc>...` | Remove one or several services | Then run `res rm` for any orphaned resources |

## 7. Resources (buckets and queues), optional

| Cmd | Use | When |
|---|---|---|
| `res backend add <name> --api s3\|sqs` / `bind <env> ...` | Where buckets and queues get created | Before services that declare `needs` |
| `res backend iam-policy` / `set --per-service-keys --boundary` | Least-privilege IAM per service | Prod on AWS |
| `res list` / `show` | Pending or created resources | Before and after apply |
| `res bind` / `adopt` | Override the backend; reuse an existing bucket or queue | Before the resource exists |
| `res keys` / `rotate <svc>` | Per-service IAM keys | Key rotation |
| `res rm [--keep]` | Delete or forget a resource | After `svc rm` |

## 8. Hooks and scripts (around deploys)

| Cmd | Use | When |
|---|---|---|
| `hook add <name> --source db/ \| --shell \| --http \| --mcp \| --script [--phase]` | SQL migrations, smoke tests, notifications | Set up once, then they run on every apply or destroy |
| Phases | `pre-apply` → `post-data` (create DBs and roles) → `post-apply` → `pre-destroy` | |
| `hook list` / `run [name]` / `history` / `rm` | Run on demand without redeploying | Re-running a migration |
| `script add` / `list` / `show` / `export` / `run` / `history` / `rm` | Org script library, with env resolved from state | Ops tasks against a workload |

## 9. Networking and routes, optional

| Cmd | Use | When |
|---|---|---|
| `net zt create\|attach\|join\|authorize\|members\|link\|sidecar\|rm` | ZeroTier private network | Multi-host or private access |
| `net docker attach <net> --group app` / `list` / `detach` | Join an external Docker network | Talking to another Compose project |
| `route add <svc> --host x.com [--path --port --tls internal]` | HTTPS domain to a service | Public exposure (needs `edge install`) |
| `route add --static ./dist --spa` / `--to 3000` | Static files, or a process on the host | SPA or non-container app |
| `route snippet` / `redirect` / `unredirect` | Extra directives; www → apex | |
| `route auto on --groups app` / `list` / `rm` | One route per app service | Many services |

## 10. Deploy loop (the daily core)

| Cmd | Use | When |
|---|---|---|
| `render` | Shows the compose file (secrets hidden) | Sanity check |
| `plan` | Shows what apply would change | **Before every apply** |
| `apply [--force]` | Runs `docker compose up --wait` and creates resources and hooks | Deploy. `--force` repairs drift |
| `apply --pull [svc,...]` | Pulls floating tags (`:latest`) first and recreates what changed | Dev auto-deploys. Refused in digest-pinned envs |
| `logs [svc] [-f] [-n N] [--since 10m]` | Container logs, locally or over SSH | Debugging |
| `status [--drift --all]` | Containers vs applied config (exits 2 on drift) | After deploy, from cron or CI |
| `destroy [--volumes]` | Stops containers. **`--volumes` deletes data** | Teardown |

## 10b. Whole environments and health

| Cmd | Use | When |
|---|---|---|
| `doctor [--all-orgs]` | What needs you, each with its fix (exits 2 if any) | Daily, cron |
| `ask <question>` | Plain answers from ikit's data, no AI | "what is broken", "how do I open them", "dev-007" |
| `env list` | App + platform pairs, state, address | Overview |
| `env check <name>` / `env new [name] [--target t]` | Check, then create both workloads end to end | New local environment |
| `env connect <app> [--platform p]` | Point an app at a platform and deploy | App without a platform |
| `env retry <name>` / `env undo <name>` | Try again / remove everything it made, **with data** | After a failed or interrupted `env new` |

## 11. Storage and backups

| Cmd | Use | When |
|---|---|---|
| `storage add <n> --provider s3\|azure\|gcs\|local` / `test` / `objects` / `rm` | Backup target | Before the first backup |
| `backup run <svc> [--keep 7]` | pg_dump or mysqldump to storage with zstd | Before risky changes |
| `backup list` / `restore <id>` / `prune --keep` | Restore replaces the DB | Recovery |
| `backup schedule <svc> --cron` | Prints a crontab line (does not install it) | Recurring backups |
| `org set --backup-storage <n>` | Links the org's disaster-recovery storage (also the default for `backup run`) | Once per org |
| `org backup run [--keep N]` / `status` / `list` / `schedule` | Copies the org's state to `<prefix>/dr/<org>` | Automatic after every change; by hand or cron to prune |
| `org recover s3://.../dr/acme [--list \| --copy N]` | Rebuilds a lost org, local-only | Disaster |

## 12. Team sharing (remote state)

| Cmd | Use | When |
|---|---|---|
| `org remote set --storage s3` / `show` / `rm` | Moves state to object storage | Sharing an org |
| `org clone s3://.../state/acme` | Teammate joins | Onboarding |
| `org status` / `pull [--discard]` / `push` | Sync state; `push` retries after a failure | Conflicts or a failed command |
| `org history` / `restore <gen>` | Roll state back | Bad change |
| `org unlock --force` | Clears a stale lock | Writer crashed |
| `org secrets init\|grant\|revoke\|split\|merge\|check\|forget-keychain` | Encrypted secrets via `org.age` | Granting a teammate or a prod split |

## 13. MCP (AI agents)

| Cmd | Use | When |
|---|---|---|
| `mcp install claude [--workload]` | Registers with Claude Code | Agent access |
| `mcp serve [--http zt:7420] [--workload]` | stdio or HTTP server | Remote agents (refused on remote orgs) |
| `mcp token create\|list\|rm [--workload]` | HTTP bearer tokens | Scoped CI or agent access |

## Shortest path, first deploy

`init` → `org create` → `target attach` → `target test` → `wl create` → `sg add` → `plan` → `apply` → `status`
