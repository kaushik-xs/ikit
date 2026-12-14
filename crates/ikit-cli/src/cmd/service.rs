use std::collections::BTreeMap;

use anyhow::{Context, bail};
use clap::Subcommand;
use ikit_app::ServiceEdit;
use ikit_core::{
    Category, Dependency, PortRequest, ServiceInstance, ServiceSpec, VersionConstraint,
};
use inquire::{Password, PasswordDisplayMode};

use crate::output::{Output, print_json, table};
use crate::{Ctx, warn};

#[derive(Debug, Subcommand)]
pub enum ServiceCmd {
    /// List the workload's services.
    #[command(alias = "ls")]
    List,
    /// Add registry services to the workload, one or many at once. Each goes into the group
    /// of its registry category unless --group says otherwise; without services, pick them
    /// interactively. Takes effect on the next `ikit apply`.
    ///
    /// e.g. `ikit svc add postgres@16`, `ikit svc add orders-api@^1.4 redis --group app`,
    /// `ikit svc add postgres@16 --name reports-db`.
    Add {
        /// SERVICE[@CONSTRAINT], space or comma separated, e.g. postgres@16 redis. Constraints:
        /// latest, 1.4.2, 16, ^1.4.
        #[arg(value_delimiter = ',')]
        services: Vec<Dependency>,
        /// Group for all of them: app, platform or data (default: each one's registry
        /// category).
        #[arg(long, short)]
        group: Option<Category>,
        /// Instance name, to run a registry service under another name or twice (e.g. a
        /// second postgres). Only with a single service.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Add missing dependencies without asking.
        #[arg(long)]
        with_deps: bool,
        /// Env value: SERVICE.KEY=VALUE (repeatable), SERVICE being the instance name.
        /// Secrets come from prompts or IKIT_SECRET_<SERVICE>_<KEY>.
        #[arg(long = "set", value_name = "SERVICE.KEY=VALUE")]
        set: Vec<String>,
        /// Backend for one of a service's own buckets or queues: SERVICE.NEED=BACKEND
        /// (repeatable), SERVICE being the instance name, e.g. sim.jobs=rabbitmq. It must speak
        /// one of the APIs the need lists. Others go on the env's binding; interactively, a
        /// need with several candidate backends is asked about.
        #[arg(long = "backend", value_name = "SERVICE.NEED=BACKEND")]
        backend: Vec<String>,
        /// The postgres a service uses when the workload runs several: SERVICE=INSTANCE
        /// (repeatable), e.g. reports=pg-analytics. Same as `ikit svc db` after adding.
        #[arg(long = "db", value_name = "SERVICE=INSTANCE")]
        db: Vec<String>,
    },
    /// Change a service: move it to another group, switch its version constraint, and set,
    /// unset or generate env values, all in one step. Everything is checked against the
    /// result first, so a failed edit changes nothing. Takes effect on the next
    /// `ikit apply`.
    ///
    /// e.g. `ikit svc edit postgres --group platform --to ^17 POSTGRES_DB=orders`.
    Edit {
        name: String,
        /// Move it to this group: app, platform or data. Its container joins that group's
        /// network, so the next apply recreates it.
        #[arg(long, short)]
        group: Option<Category>,
        /// New version constraint, e.g. ^17 or 17.2.0; the newest matching version is used.
        #[arg(long, value_name = "CONSTRAINT")]
        to: Option<VersionConstraint>,
        /// KEY=VALUE for non-secret vars. A value can link to another service, filled in at
        /// deploy: KEY='template:{{service:worker.internal_url}}' (or <wl>/<name> across a link).
        values: Vec<String>,
        /// Secret var to set; prompts, or reads IKIT_SECRET_<SERVICE>_<KEY> (repeatable).
        #[arg(long = "secret", value_name = "KEY")]
        secrets: Vec<String>,
        /// Var to unset (repeatable).
        #[arg(long = "unset", value_name = "KEY")]
        unset: Vec<String>,
        /// Generate (or regenerate) a secret the registry marks `generate:` (repeatable).
        #[arg(long = "generate", value_name = "KEY")]
        generate: Vec<String>,
    },
    /// Show one service with its env schema.
    Show {
        name: String,
        /// Show env values as the container gets them: references and templates resolved
        /// (e.g. `service:launchpad.internal_url` → `http://launchpad:3000`). Secrets stay
        /// masked.
        #[arg(long)]
        resolved: bool,
    },
    /// Switch a service to the newest version matching its constraint, or --to a new one.
    Upgrade {
        name: String,
        /// New constraint, e.g. ^17 or 17.2.0.
        #[arg(long)]
        to: Option<VersionConstraint>,
    },
    /// Deploy one exact version of a service: register it if the registry lacks it (spec
    /// copied from the version running now), pin its digest, switch the service to it and
    /// apply. If the apply fails, the previous version is put back and applied.
    ///
    /// For pinned releases (UAT, prod): CI passes the version and the digest it pushed. A
    /// version that is already pinned to another digest is refused (the tag was moved), so
    /// what UAT tested is what prod runs; promote with the same --version and no --digest.
    Deploy {
        name: String,
        /// The version to run, e.g. 1.4.0.
        #[arg(long)]
        version: semver::Version,
        /// Image of a version not in the registry yet (default: the service's current
        /// repository tagged with --version).
        #[arg(long)]
        image: Option<String>,
        /// The image's digest, sha256:… (default: resolved from the tag when the version is
        /// registered).
        #[arg(long)]
        digest: Option<String>,
        /// Leave the failed version in place instead of rolling back.
        #[arg(long)]
        no_rollback: bool,
        /// Skip the confirmation prompt.
        #[arg(long, short)]
        yes: bool,
    },
    /// Set or unset env values.
    Set {
        name: String,
        /// KEY=VALUE for non-secret vars. A value can link to another service, filled in at
        /// deploy: KEY='template:{{service:worker.internal_url}}' (or <wl>/<name> across a link).
        values: Vec<String>,
        /// Secret var to set; prompts, or reads IKIT_SECRET_<SERVICE>_<KEY> (repeatable).
        #[arg(long = "secret", value_name = "KEY")]
        secrets: Vec<String>,
        #[arg(long = "unset", value_name = "KEY")]
        unset: Vec<String>,
        /// Generate (or regenerate) a secret the registry marks `generate:` (repeatable).
        /// Services that read it pick the new value up on their next apply.
        #[arg(long = "generate", value_name = "KEY")]
        generate: Vec<String>,
        /// Set every value in a .env file, secrets included (vars the image marks secret go
        /// to the keychain). Empty values are skipped; KEY=VALUE arguments win over the file.
        /// A name the image doesn't declare is refused: declare it first with `ikit registry
        /// version set <service> <version> --onward --optional-env NAME`.
        #[arg(long = "env-file", value_name = "FILE")]
        env_file: Option<std::path::PathBuf>,
    },
    /// Run more (or fewer) containers of a service in this workload, e.g. 3 workers on one
    /// queue: `ikit svc scale sim-worker 3`. Overrides the registry version's `replicas`;
    /// `--reset` goes back to it. Refused for a service publishing host ports, or a data
    /// service with a volume. Takes effect on the next apply.
    Scale {
        name: String,
        /// Containers to run (at least 1).
        #[arg(required_unless_present = "reset", conflicts_with = "reset")]
        replicas: Option<u32>,
        /// Use the registry version's replicas again.
        #[arg(long)]
        reset: bool,
    },
    /// Pick the postgres a service uses when the workload runs several (`ikit svc add
    /// postgres --name pg-analytics`): its DATABASE_URL, PGHOST and the like point there, its
    /// workers follow, and ikit makes its database user there. `--reset` goes back to the
    /// default one (the instance named `postgres`). Takes effect on the next apply, e.g.
    /// `ikit svc db reports pg-analytics`.
    Db {
        name: String,
        /// The postgres instance in this workload.
        #[arg(required_unless_present = "reset", conflicts_with = "reset")]
        instance: Option<String>,
        /// Use the default postgres again.
        #[arg(long)]
        reset: bool,
    },
    /// Set the other services of this workload a service starts after, on top of its
    /// registry version's `depends_on`: `ikit svc depends orders-worker orders-api
    /// migrate`. Replaces what it had; `--reset` clears it. Takes effect on the next apply.
    Depends {
        name: String,
        /// Services of this workload to start first.
        #[arg(required_unless_present = "reset", conflicts_with = "reset")]
        after: Vec<String>,
        /// Start after only what the registry says.
        #[arg(long)]
        reset: bool,
    },
    /// Harden a service over its env's profile: run as a user, a read-only root with tmpfs
    /// paths, drop every capability (and add some back), no-new-privileges, limits and log
    /// rotation. Unset fields take the profile's value. Takes effect on the next apply, e.g.
    /// `ikit svc harden nginx --user 101 --tmpfs /var/cache/nginx --tmpfs /var/run`.
    Harden {
        name: String,
        /// uid[:gid] or a user name the image knows.
        #[arg(long)]
        user: Option<String>,
        #[arg(long, value_name = "BOOL")]
        read_only: Option<bool>,
        /// A writable in-memory path (repeatable; replaces the list).
        #[arg(long = "tmpfs", value_name = "PATH")]
        tmpfs: Vec<String>,
        #[arg(long, value_name = "BOOL")]
        cap_drop_all: Option<bool>,
        /// A capability added back, e.g. NET_BIND_SERVICE (repeatable; replaces the list).
        #[arg(long = "cap-add", value_name = "CAP")]
        cap_add: Vec<String>,
        #[arg(long, value_name = "BOOL")]
        no_new_privileges: Option<bool>,
        #[arg(long, value_name = "N")]
        pids_limit: Option<u32>,
        /// e.g. 512M.
        #[arg(long)]
        memory: Option<String>,
        /// e.g. 1.0.
        #[arg(long)]
        cpus: Option<String>,
        /// Size of each log file, e.g. 10m.
        #[arg(long)]
        log_max_size: Option<String>,
        #[arg(long, value_name = "N")]
        log_max_file: Option<u32>,
        /// Clear a field so the profile's value applies, e.g. --unset user (repeatable).
        #[arg(long, value_name = "FIELD")]
        unset: Vec<String>,
    },
    /// Each service's hardening: its score now and after the next deploy, and what it runs
    /// with, its own settings marked.
    Security {
        /// One service (default: every one).
        name: Option<String>,
    },
    /// Print the service's env as a .env file. The values set in this workload are lines;
    /// the image's defaults, vars filled at deploy (`from:`) and unset ones are comments.
    /// Secret values are left out unless --secrets, which asks first.
    ///
    /// e.g. `ikit svc env authrs > authrs.env`, then `ikit svc set authrs --env-file authrs.env`.
    Env {
        name: String,
        /// Include secret values in clear text.
        #[arg(long)]
        secrets: bool,
        /// With --secrets: skip the confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// What changed in the service's env (every service's, without a name), newest first:
    /// who, when, and the value before and after (secrets by name only).
    #[command(name = "env-history")]
    EnvHistory {
        name: Option<String>,
        /// Only this var's changes.
        #[arg(long, value_name = "NAME")]
        var: Option<String>,
        /// At most this many.
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
    /// Put the service's env back to how it was before a change (and everything after it),
    /// from `ikit svc env-history`. Plain values come back; what wasn't set then is unset.
    /// A secret that had another value before has to be entered again: its old value isn't
    /// kept. Takes effect on the next `ikit apply`.
    #[command(name = "env-restore")]
    EnvRestore {
        name: String,
        /// The change's number (ID in `ikit svc env-history`).
        #[arg(long, value_name = "ID")]
        to: i64,
        /// Only show what it would do.
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Publish container ports on the target's host, or stop publishing them. Takes effect
    /// on the next `ikit apply`.
    ///
    /// Give only the container port (`80`, or `127.0.0.1::5432` for one address) and ikit
    /// picks a free host port from `ports.range` in config.yaml, skipping ports in use on the
    /// target and reserved ones. A port it picked stays the same until you remove it.
    Publish {
        name: String,
        /// CONTAINER, BIND::CONTAINER or [BIND:]HOST:CONTAINER, each with an optional /udp,
        /// e.g. 80, 10.147.20.5::5432 or 8080:80 (repeatable). Without BIND it listens on
        /// 127.0.0.1 (this machine only); 0.0.0.0 publishes on every interface, which
        /// Docker opens past UFW and which envs in `ports.refuse_all_interfaces` refuse.
        ports: Vec<PortRequest>,
        /// Publish every port the registry declares for the service, at host ports ikit picks.
        #[arg(long)]
        auto: bool,
        /// With --auto: publish on this address only, e.g. 127.0.0.1.
        #[arg(long, requires = "auto", value_name = "ADDRESS")]
        bind: Option<String>,
        /// Host port to stop publishing (repeatable).
        #[arg(long = "remove", value_name = "HOST_PORT")]
        remove: Vec<u16>,
    },
    /// Remove one or more services and their keychain secrets, e.g. `ikit svc rm redis
    /// worker`. `ikit sg rm <group>` removes a whole group.
    #[command(alias = "remove")]
    Rm {
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long, short)]
        yes: bool,
    },
    /// Read a service's secret env values.
    #[command(subcommand)]
    Secret(SecretCmd),
}

#[derive(Debug, Subcommand)]
pub enum SecretCmd {
    /// Print a secret env value in clear text. Works only for whoever can already read the
    /// org's secrets (the keychain, or a key the secrets file is encrypted to).
    ///
    /// Only the value goes to stdout, so `$(ikit svc secret show api DB_PASS --yes)` works;
    /// mind shell history, scrollback and logs.
    Show {
        name: String,
        key: String,
        /// Skip the confirmation prompt.
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn run(ctx: &Ctx, cmd: ServiceCmd) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    let wl = app.resolve_workload_name(ctx.wl.as_deref())?;
    match cmd {
        ServiceCmd::List => {
            let services = app.services_list(&wl).await?;
            if ctx.output == Output::Json {
                return print_json(&services);
            }
            if services.is_empty() {
                println!("{wl} has no services yet. Add some with `ikit svc add <service>`.");
            } else {
                print_table(&services);
            }
        }
        ServiceCmd::Add {
            services,
            group,
            name,
            with_deps,
            set,
            backend,
            db,
        } => {
            let db = db
                .iter()
                .map(|d| {
                    d.split_once('=')
                        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
                        .map(|(a, b)| (a.to_owned(), b.to_owned()))
                        .ok_or_else(|| anyhow::anyhow!("--db takes SERVICE=INSTANCE, not `{d}`"))
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            if name.is_some() && services.len() != 1 {
                bail!("--name renames one service; add the others with their own `ikit svc add`");
            }
            let picked = if !services.is_empty() {
                services
            } else if ctx.interactive {
                super::group::pick_services(&app, group).await?
            } else {
                bail!("name the services to add, e.g. `ikit svc add postgres@16 redis`");
            };
            let wanted = picked
                .into_iter()
                .map(|dep| super::group::Wanted {
                    dep,
                    name: name.clone(),
                    group,
                })
                .collect();
            super::group::add(ctx, &app, &wl, wanted, with_deps, set, backend).await?;
            for (svc, instance) in &db {
                app.service_db(&wl, svc, Some(instance)).await?;
                if ctx.output != Output::Json {
                    println!("{svc} uses the postgres {instance}.");
                }
            }
        }
        ServiceCmd::Edit {
            name,
            group,
            to,
            values,
            secrets,
            unset,
            generate,
        } => {
            // Secrets are told apart by the schema of the version the service ends up on.
            let (service, current) = app.service_show(&wl, &name).await?;
            let spec = match &to {
                Some(c) => {
                    app.registry_resolve(&service.registry_service, c)
                        .await?
                        .1
                        .spec
                }
                None => current.spec,
            };
            let set = env_values(ctx, &name, &spec, &values, &secrets)?;
            let edit = ServiceEdit {
                group,
                constraint: to,
                set,
                unset,
                generate,
            };
            if edit.is_empty() {
                bail!(
                    "nothing to change: pass --group, --to, KEY=VALUE, --secret, --unset or --generate"
                );
            }
            let edited = app.service_edit(&wl, &name, edit).await?;
            if ctx.output == Output::Json {
                return print_json(&edited);
            }
            let svc = &edited.service;
            if svc.group != edited.previous_group {
                println!(
                    "Moved {name} from the {} group to {}; the next apply recreates its container on that group's network.",
                    edited.previous_group, svc.group
                );
            }
            if svc.version != edited.previous_version {
                println!(
                    "{name}: {} → {} ({}).",
                    edited.previous_version, svc.version, svc.image
                );
            }
            print_table(std::slice::from_ref(svc));
            if svc.deprecated {
                warn(format!(
                    "{}@{} is deprecated",
                    svc.registry_service, svc.version
                ));
            }
            println!("Run `ikit apply` to make it take effect.");
        }
        ServiceCmd::Show { name, resolved } => {
            let (service, version) = app.service_show(&wl, &name).await?;
            let resolved = if resolved {
                Some(resolved_env(&app, &wl, &name).await?)
            } else {
                None
            };
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({
                    "service": service,
                    "version": version,
                    "resolved_env": resolved,
                }));
            }
            print_table(std::slice::from_ref(&service));
            if !version.spec.env.is_empty() {
                let mut t = table(&["ENV", "VALUE", "SOURCE"]);
                for var in &version.spec.env {
                    let (value, source) = if service.secret_env.contains(&var.name) {
                        ("••••••".to_owned(), "secrets file")
                    } else if let Some(v) = service.env.get(&var.name) {
                        (v.clone(), "set")
                    } else if let Some(from) = &var.from {
                        let value = match resolved.as_ref().and_then(|r| r.get(&var.name)) {
                            Some(v) => format!("{v}\n  ← {from}"),
                            None => from.clone(),
                        };
                        (value, "reference")
                    } else if let Some(d) = &var.default {
                        (d.clone(), "registry default")
                    } else {
                        (
                            "".to_owned(),
                            if var.required { "MISSING" } else { "unset" },
                        )
                    };
                    t.add_row(vec![var.name.clone(), value, source.to_owned()]);
                }
                println!("{t}");
            }
        }
        ServiceCmd::Upgrade { name, to } => {
            let (old, svc) = app.service_upgrade(&wl, &name, to).await?;
            if ctx.output == Output::Json {
                return print_json(&svc);
            }
            if old == svc.version {
                println!(
                    "{name} is already on {} (newest matching {}).",
                    svc.version, svc.constraint
                );
            } else {
                println!("{name}: {old} → {} ({}).", svc.version, svc.image);
            }
            if svc.deprecated {
                warn(format!(
                    "{}@{} is deprecated",
                    svc.registry_service, svc.version
                ));
            }
        }
        ServiceCmd::Deploy {
            name,
            version,
            image,
            digest,
            no_rollback,
            yes,
        } => {
            let (svc, _) = app.service_show(&wl, &name).await?;
            if !ctx.confirm(
                &format!("Deploy {name} {version} to {wl} (now on {})?", svc.version),
                yes,
            )? {
                return Ok(());
            }
            let req = ikit_app::VersionDeploy {
                service: name.clone(),
                version,
                image,
                digest,
                rollback: !no_rollback,
            };
            let prepared = app.release_prepare(&wl, &req).await?;
            if ctx.output == Output::Table {
                let p = &prepared;
                let how = match (p.registered, p.pinned) {
                    (true, _) => "registered",
                    (false, true) => "pinned",
                    (false, false) => "already registered",
                };
                println!(
                    "{}@{} {how}: {}@{}",
                    p.registry_service,
                    p.version,
                    p.image,
                    p.digest.as_deref().unwrap_or("?")
                );
                println!("Applying {name} {} → {}...", p.previous, p.version);
            }
            let report = app
                .release_deploy(&wl, prepared, &super::deploy::actor(), req.rollback)
                .await?;
            if ctx.output == Output::Json {
                return print_json(&report);
            }
            match &report.apply {
                Some(r) => println!(
                    "{name} runs {} on {wl} (run {}).",
                    report.prepared.version, r.run_id
                ),
                None => println!(
                    "{wl} already runs {name} {}; nothing to apply.",
                    report.prepared.version
                ),
            }
        }
        ServiceCmd::Set {
            name,
            values,
            secrets,
            unset,
            generate,
            env_file,
        } => {
            let (_, version) = app.service_show(&wl, &name).await?;
            let mut set = match &env_file {
                Some(file) => env_file_values(&name, &version.spec, file)?,
                None => BTreeMap::new(),
            };
            set.extend(env_values(ctx, &name, &version.spec, &values, &secrets)?);
            if set.is_empty() && unset.is_empty() && generate.is_empty() {
                bail!(
                    "nothing to set: give KEY=VALUE, --secret, --unset, --generate or a non-empty --env-file"
                );
            }
            let svc = app
                .service_set_env_generating(&wl, &name, set, &unset, &generate)
                .await?;
            if ctx.output == Output::Json {
                return print_json(&svc);
            }
            print_table(std::slice::from_ref(&svc));
        }
        ServiceCmd::Publish {
            name,
            ports,
            auto,
            bind,
            remove,
        } => {
            if ports.is_empty() && remove.is_empty() && !auto {
                bail!(
                    "pass a port such as 80 or 8080:80, --auto for every declared port, or --remove <host port>"
                );
            }
            let (before, version) = app.service_show(&wl, &name).await?;
            for p in &ports {
                if !version.spec.ports.is_empty()
                    && !version
                        .spec
                        .ports
                        .iter()
                        .any(|sp| sp.container == p.container)
                {
                    warn(format!(
                        "{name} does not declare container port {} in the registry",
                        p.container
                    ));
                }
            }
            let asked: Vec<u16> = ports.iter().filter_map(|p| p.host).collect();
            let mut svc = app.service_publish(&wl, &name, ports, &remove).await?;
            if auto {
                svc = app.service_publish_auto(&wl, &name, bind).await?;
            }
            if ctx.output == Output::Json {
                return print_json(&svc);
            }
            for p in svc
                .publish
                .iter()
                .filter(|p| !before.publish.contains(p) && !asked.contains(&p.host))
            {
                println!(
                    "Picked host port {} for container port {} ({p}).",
                    p.host, p.container
                );
            }
            let ports: Vec<String> = svc.publish.iter().map(ToString::to_string).collect();
            let ports = if ports.is_empty() {
                "nothing".to_owned()
            } else {
                ports.join(", ")
            };
            println!("{name} publishes {ports}. Run `ikit apply` to make it take effect.");
        }
        ServiceCmd::Scale {
            name,
            replicas,
            reset: _,
        } => {
            let svc = app.service_scale(&wl, &name, replicas).await?;
            if ctx.output == Output::Json {
                return print_json(&svc);
            }
            let (_, version) = app.service_show(&wl, &name).await?;
            match (svc.replicas, version.spec.replicas) {
                (Some(n), _) => println!("{name} runs {n} container(s) in {wl}."),
                (None, Some(n)) => println!("{name} runs {n} container(s), as the registry says."),
                (None, None) => println!("{name} runs 1 container, as the registry says."),
            }
            println!("Run `ikit plan` to review, then `ikit apply`.");
        }
        ServiceCmd::Db {
            name,
            instance,
            reset: _,
        } => {
            let changed = app.service_db(&wl, &name, instance.as_deref()).await?;
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({ "changed": changed }));
            }
            match (&instance, changed.is_empty()) {
                (_, true) => println!("{name} already uses that postgres; nothing changed."),
                (Some(i), false) => println!("{} use(s) the postgres {i}.", changed.join(", ")),
                (None, false) => {
                    println!("{} use(s) the default postgres again.", changed.join(", "))
                }
            }
            println!("Run `ikit plan` to review, then `ikit apply`.");
        }
        ServiceCmd::Depends {
            name,
            after,
            reset: _,
        } => {
            let changed = app.service_depends(&wl, &name, &after).await?;
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({ "changed": changed, "depends_on": after }));
            }
            match (changed, after.is_empty()) {
                (false, _) => println!("{name} already starts after those; nothing changed."),
                (true, true) => println!("{name} starts after only what the registry says."),
                (true, false) => println!("{name} starts after {}.", after.join(", ")),
            }
            println!("Run `ikit plan` to review, then `ikit apply`.");
        }
        ServiceCmd::Harden {
            name,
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
            log_max_file,
            unset,
        } => {
            let set = ikit_core::hardening::Hardening {
                user,
                read_only,
                tmpfs: (!tmpfs.is_empty()).then_some(tmpfs),
                cap_drop_all,
                cap_add: (!cap_add.is_empty()).then_some(cap_add),
                no_new_privileges,
                pids_limit,
                memory,
                cpus,
                log_max_size,
                log_max_file,
            };
            if set.is_empty() && unset.is_empty() {
                bail!("nothing to change: pass a setting such as --user 101, or --unset <field>");
            }
            let h = app.service_harden(&wl, &name, set, &unset).await?;
            if ctx.output == Output::Json {
                return print_json(&h);
            }
            let own = h.set_fields();
            if own.is_empty() {
                println!("{name} takes every hardening setting from its env's profile.");
            } else {
                println!("{name} sets {} itself.", own.join(", "));
            }
            println!("Run `ikit plan` to review, then `ikit apply`.");
        }
        ServiceCmd::Security { name } => {
            let mut r = app.hardening_report(&wl).await?;
            if let Some(n) = &name {
                r.services.retain(|s| &s.service == n);
                if r.services.is_empty() {
                    bail!("no service `{n}` in {wl}");
                }
            }
            if ctx.output == Output::Json {
                return print_json(&r);
            }
            println!(
                "{wl}: `{}` uses the {} hardening profile.",
                r.env, r.profile
            );
            let mut t = table(&["SERVICE", "NOW", "NEXT DEPLOY", "MISSING", "SET ON SERVICE"]);
            for s in &r.services {
                let missing: Vec<&str> =
                    s.checks.iter().filter(|c| !c.pass).map(|c| c.id).collect();
                t.add_row(vec![
                    s.service.clone(),
                    format!("{}%", s.score_now),
                    format!("{}%", s.score_next),
                    if missing.is_empty() {
                        "—".into()
                    } else {
                        missing.join(", ")
                    },
                    if s.own.is_empty() {
                        "—".into()
                    } else {
                        s.own.join(", ")
                    },
                ]);
            }
            println!("{t}");
        }
        ServiceCmd::Env { name, secrets, yes } => {
            let (service, version) = app.service_show(&wl, &name).await?;
            if secrets
                && !service.secret_env.is_empty()
                && !ctx.confirm(
                    &format!("Print {name}'s secrets in {wl} in clear text?"),
                    yes,
                )?
            {
                return Ok(());
            }
            let mut rows = Vec::new();
            for var in &version.spec.env {
                let (value, source) = if let Some(from) = &var.from {
                    (None, format!("from {from}"))
                } else if var.secret {
                    if !service.secret_env.contains(&var.name) {
                        (None, "secret, not set".to_owned())
                    } else if secrets {
                        let v = app.service_secret_value(&wl, &name, &var.name).await?;
                        (Some(v), "secret".to_owned())
                    } else {
                        (None, "secret, set".to_owned())
                    }
                } else if let Some(v) = service.env.get(&var.name) {
                    (Some(v.clone()), "set".to_owned())
                } else if let Some(d) = &var.default {
                    (Some(d.clone()), "default".to_owned())
                } else {
                    (None, "not set".to_owned())
                };
                rows.push((var.name.clone(), value, source, var.secret));
            }
            if secrets {
                let shown: Vec<String> = rows
                    .iter()
                    .filter(|(_, v, _, secret)| *secret && v.is_some())
                    .map(|(n, ..)| n.clone())
                    .collect();
                app.env_record_export(&wl, &name, &shown).await?;
            }
            if ctx.output == Output::Json {
                let rows: Vec<_> = rows
                    .iter()
                    .map(|(n, v, s, secret)| {
                        serde_json::json!({ "name": n, "value": v, "source": s, "secret": secret })
                    })
                    .collect();
                return print_json(&rows);
            }
            println!(
                "# {name} in {wl}: {}@{}",
                service.registry_service, service.version
            );
            // Only what this workload sets is a live line, so importing the file back
            // (`svc set --env-file`) doesn't pin the image's defaults here.
            for (n, v, source, _) in rows {
                match v {
                    Some(v) if source == "set" || source == "secret" => {
                        println!("{}", ikit_core::dotenv::line(&n, &v))
                    }
                    Some(v) => println!("# {}  ({source})", ikit_core::dotenv::line(&n, &v)),
                    None => println!("# {n}=  ({source})"),
                }
            }
        }
        ServiceCmd::EnvHistory { name, var, limit } => {
            if let Some(name) = &name {
                app.service_show(&wl, name).await?;
            }
            let rows = app
                .env_history(&ikit_core::env_history::EnvHistoryQuery {
                    workload: Some(&wl),
                    service: name.as_deref(),
                    name: var.as_deref(),
                    limit,
                    ..Default::default()
                })
                .await?;
            if ctx.output == Output::Json {
                return print_json(&rows);
            }
            let what = name.as_deref().unwrap_or("any service");
            if rows.is_empty() {
                println!("No env changes recorded for {what} in {wl}.");
                return Ok(());
            }
            let mut t = table(&["ID", "When", "Who", "Service", "Var", "Change"]);
            for r in &rows {
                t.add_row(vec![
                    r.id.to_string(),
                    r.at.format("%Y-%m-%d %H:%M").to_string(),
                    r.actor.clone(),
                    r.service.clone().unwrap_or_default(),
                    r.name.clone(),
                    describe_change(r),
                ]);
            }
            println!("{t}");
            println!("Undo with `ikit svc env-restore <service> --to <ID>`.");
        }
        ServiceCmd::EnvRestore {
            name,
            to,
            dry_run,
            yes,
        } => {
            let plan = app.env_restore_plan(&wl, &name, to).await?;
            if dry_run && ctx.output == Output::Json {
                return print_json(&plan);
            }
            if ctx.output == Output::Table {
                for (k, v) in &plan.set {
                    println!("  {}", ikit_core::dotenv::line(k, v));
                }
                for k in &plan.unset {
                    println!("  unset {k}");
                }
                for k in &plan.reenter {
                    println!(
                        "  {k}: a secret with another value before; enter it again with `ikit svc set {name} --secret {k}`"
                    );
                }
            }
            if plan.is_empty() {
                if ctx.output == Output::Json {
                    return print_json(&plan);
                }
                println!("Nothing to restore: {name}'s values are as they were before #{to}.");
                return Ok(());
            }
            if dry_run {
                return Ok(());
            }
            if !ctx.confirm(
                &format!(
                    "Restore {name} in {wl} to before #{to} ({} change(s) undone)?",
                    plan.undoes
                ),
                yes,
            )? {
                return Ok(());
            }
            let plan = app.env_restore(&wl, &name, to).await?;
            if ctx.output == Output::Json {
                return print_json(&plan);
            }
            println!("Restored. Run `ikit apply` to make it take effect.");
        }
        ServiceCmd::Secret(SecretCmd::Show { name, key, yes }) => {
            // Check it exists before asking, so a typo fails without a prompt.
            let value = app.service_secret_value(&wl, &name, &key).await?;
            if !ctx.confirm(
                &format!("Print the secret {name}.{key} of {wl} in clear text?"),
                yes,
            )? {
                return Ok(());
            }
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({
                    "workload": wl,
                    "service": name,
                    "key": key,
                    "value": value,
                }));
            }
            println!("{value}");
        }
        ServiceCmd::Rm { names, yes } => {
            if ctx.confirm(&format!("Remove {} from {wl}?", names.join(", ")), yes)? {
                app.services_remove(&wl, &names).await?;
                if ctx.output == Output::Table {
                    println!("Removed {}.", names.join(", "));
                }
            }
        }
    }
    Ok(())
}

/// `KEY=VALUE` arguments and `--secret KEY`s as one map, checked against `spec`: a secret
/// must come through `--secret` (from `IKIT_SECRET_<SERVICE>_<KEY>` or a masked prompt), so
/// its value never sits on a command line.
fn env_values(
    ctx: &Ctx,
    name: &str,
    spec: &ServiceSpec,
    values: &[String],
    secrets: &[String],
) -> anyhow::Result<BTreeMap<String, String>> {
    let mut set = BTreeMap::new();
    for v in values {
        let (k, v) = parse_assignment(v)?;
        if spec.env_var(&k).is_some_and(|e| e.secret) {
            bail!("{k} is a secret; use --secret {k}");
        }
        set.insert(k, v);
    }
    for k in secrets {
        if !spec.env_var(k).is_some_and(|e| e.secret) {
            bail!("{k} is not a secret env var of {name}; pass it as {k}=VALUE");
        }
        let value = match std::env::var(secret_env_name(name, k)) {
            Ok(v) => v,
            Err(_) if ctx.interactive => Password::new(&format!("{name}.{k}:"))
                .with_display_mode(PasswordDisplayMode::Masked)
                .prompt()?,
            Err(_) => bail!("set {} or run interactively", secret_env_name(name, k)),
        };
        set.insert(k.clone(), value);
    }
    Ok(set)
}

/// The non-empty values of a `.env` file, checked against `spec` like `KEY=VALUE`s, except
/// that secrets may come from it (the file is already on disk, not on a command line).
fn env_file_values(
    name: &str,
    spec: &ServiceSpec,
    file: &std::path::Path,
) -> anyhow::Result<BTreeMap<String, String>> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let pairs =
        ikit_core::dotenv::parse(&text).with_context(|| format!("reading {}", file.display()))?;
    let unknown: Vec<&str> = pairs
        .iter()
        .filter(|(k, _)| spec.env_var(k).is_none())
        .map(|(k, _)| k.as_str())
        .collect();
    if !unknown.is_empty() {
        bail!(
            "{name} doesn't declare {}; declare them first, e.g. `ikit registry version set {name} <version> --onward --optional-env {}`",
            unknown.join(", "),
            unknown[0]
        );
    }
    Ok(pairs.into_iter().filter(|(_, v)| !v.is_empty()).collect())
}

/// The service's environment as rendered into the compose file (references resolved).
/// Secret values live in a separate file and are not included.
async fn resolved_env(
    app: &ikit_app::App,
    wl: &str,
    name: &str,
) -> anyhow::Result<BTreeMap<String, String>> {
    let rendered = app.render_workload(wl).await?;
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&rendered.compose)?;
    let env = &doc["services"][name]["environment"];
    let mut out = BTreeMap::new();
    if let Some(map) = env.as_mapping() {
        for (k, v) in map {
            let (Some(k), Some(v)) = (k.as_str(), yaml_scalar(v)) else {
                continue;
            };
            out.insert(k.to_owned(), v);
        }
    }
    Ok(out)
}

fn yaml_scalar(v: &serde_yaml_ng::Value) -> Option<String> {
    match v {
        serde_yaml_ng::Value::String(s) => Some(s.clone()),
        serde_yaml_ng::Value::Number(n) => Some(n.to_string()),
        serde_yaml_ng::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub fn print_table(services: &[ServiceInstance]) {
    let mut t = table(&[
        "NAME", "GROUP", "SERVICE", "VERSION", "IMAGE", "PUBLISH", "ENV", "SECRETS",
    ]);
    for s in services {
        let env: Vec<String> = s.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut version = format!("{} → {}", s.constraint, s.version);
        if s.deprecated {
            version.push_str(" (deprecated)");
        }
        t.add_row(vec![
            s.name.clone(),
            s.group.to_string(),
            s.registry_service.clone(),
            version,
            s.image.clone(),
            s.publish
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
            env.join("\n"),
            s.secret_env.join("\n"),
        ]);
    }
    println!("{t}");
}

/// `IKIT_SECRET_<SERVICE>_<KEY>`, with `-` turned into `_`.
pub fn secret_env_name(service: &str, key: &str) -> String {
    format!("IKIT_SECRET_{}_{}", service.replace('-', "_"), key).to_ascii_uppercase()
}

pub fn parse_assignment(s: &str) -> anyhow::Result<(String, String)> {
    let (k, v) = s
        .split_once('=')
        .with_context(|| format!("expected KEY=VALUE, got `{s}`"))?;
    Ok((k.trim().to_owned(), v.to_owned()))
}

/// A change in a few words: `debug → warn`, `set (secret)`, `optional → required`.
pub fn describe_change(r: &ikit_core::env_history::EnvChangeRecord) -> String {
    use ikit_core::env_history::EnvChangeKind as K;
    let v = |v: &Option<String>| v.clone().unwrap_or_else(|| "(none)".into());
    let mut out = match (r.change, r.secret) {
        (K::Set, false) => format!("{} → {}", v(&r.old_value), v(&r.new_value)),
        (K::Unset, false) => format!("unset (was {})", v(&r.old_value)),
        (K::Set, true) => "secret set".into(),
        (K::Unset, true) => "secret unset".into(),
        (K::Generated, _) => "secret generated".into(),
        (K::Exported, _) => "secret exported in clear text".into(),
        (K::Declared, _) => "declared".into(),
        (K::Removed, _) => "no longer declared".into(),
        (K::Changed, _) => "declaration changed".into(),
    };
    if let Some(d) = &r.detail {
        out.push_str(&format!(" ({d})"));
    }
    out
}
