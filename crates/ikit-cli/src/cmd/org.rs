use std::path::PathBuf;

use clap::Subcommand;
use ikit_app::{KeyringStore, NewOrg, OrgSummary, RemoteOverrides, RemoteStatus};
use ikit_core::RemoteSpec;

use crate::Ctx;
use crate::output::{Output, print_json, table};

#[derive(Debug, Subcommand)]
pub enum OrgCmd {
    /// Create an org with its own state database, an empty registry and config.
    Create {
        name: String,
        #[arg(long)]
        display_name: Option<String>,
        /// Workload name prefix (default: wl-<name>, giving <env>-wl-<name>-<nnnnn>).
        #[arg(long)]
        prefix: Option<String>,
        /// Environments, comma-separated (default: dev,qa,stg,prod).
        #[arg(long, value_delimiter = ',')]
        envs: Option<Vec<String>>,
        /// The org's color, #rrggbb: the console's accent while it shows this org.
        #[arg(long, value_name = "#RRGGBB")]
        color: Option<String>,
        /// The org's logo, an https:// image URL, shown by the console.
        #[arg(long, value_name = "URL")]
        logo: Option<String>,
    },
    /// Change an org's display name, color, logo or backup storage (default: the active org).
    ///
    /// e.g. `ikit org set --color '#22c55e'`, `ikit org set globex --color ""` (clears it),
    /// `ikit org set --backup-storage dr`.
    Set {
        name: Option<String>,
        /// Pass "" to clear.
        #[arg(long)]
        display_name: Option<String>,
        /// #rrggbb, the console's accent for this org; pass "" to clear.
        #[arg(long, value_name = "#RRGGBB")]
        color: Option<String>,
        /// https:// image URL shown by the console; pass "" to clear.
        #[arg(long, value_name = "URL")]
        logo: Option<String>,
        /// Storage for the org's disaster-recovery copy (`ikit org backup`), also the default
        /// for database backups. Best another bucket or account than the shared state. It must
        /// work without the org's secrets (as for `org remote set`). Pass "" to clear.
        #[arg(long, value_name = "STORAGE")]
        backup_storage: Option<String>,
    },
    /// List orgs; * marks the active one.
    #[command(alias = "ls")]
    List,
    /// Show an org (default: the active one).
    Show { name: Option<String> },
    /// Make an org active for later commands.
    Use { name: String },
    /// Add an environment to the active org, so workloads can be created in it.
    AddEnv { name: String },
    /// Delete an org's folder (database, registry, targets, profiles) and its keychain
    /// entries. Refused while it has workloads, unless --destroy takes them down first.
    #[command(alias = "remove")]
    Rm {
        name: String,
        #[arg(long, short)]
        yes: bool,
        /// First take every workload down: destroy its containers and volumes (all data),
        /// then remove it with the buckets, queues and IAM users ikit created for it.
        #[arg(long)]
        destroy: bool,
        /// With --destroy: delete the files in those buckets first (permanently), so
        /// buckets that still hold files don't stop it.
        #[arg(long, requires = "destroy")]
        empty_buckets: bool,
    },
    /// Keep the org's state in object storage, so a team shares one copy.
    #[command(subcommand)]
    Remote(RemoteCmd),
    /// Disaster-recovery copies of the org's state in its backup storage
    /// (`ikit org set --backup-storage <name>`), apart from the shared state.
    #[command(subcommand)]
    Backup(OrgBackupCmd),
    /// Create a local-only org from a disaster-recovery copy, e.g.
    /// s3://dr-bucket/ikit/dr/<org> (see `ikit org backup status`).
    Recover {
        /// s3://bucket/prefix, az://container/prefix, gs://bucket/prefix or local:/folder/prefix.
        url: String,
        /// S3: named profile in ~/.aws/credentials (default: the environment).
        #[arg(long)]
        aws_profile: Option<String>,
        /// S3: region (default: the AWS profile's, else us-east-1).
        #[arg(long)]
        region: Option<String>,
        /// S3-compatible endpoint, e.g. http://localhost:9000 for MinIO.
        #[arg(long)]
        endpoint: Option<String>,
        /// Azure: storage account.
        #[arg(long)]
        account: Option<String>,
        /// GCS: service account key file.
        #[arg(long)]
        credentials_file: Option<PathBuf>,
        /// Recover this copy instead of the newest, e.g. the last one before a bad change
        /// (see --list).
        #[arg(long, value_name = "N")]
        copy: Option<u64>,
        /// With --copy: also bring back that copy's secrets and who could read them. Off by
        /// default: an old copy may still let revoked keys in.
        #[arg(long, requires = "copy")]
        with_secrets: bool,
        /// List the copies, newest first, and recover nothing.
        #[arg(long, conflicts_with_all = ["copy", "with_secrets"])]
        list: bool,
    },
    /// Keep the org's secrets in an encrypted file that travels with its state, readable by
    /// the keys you grant.
    #[command(subcommand)]
    Secrets(SecretsCmd),
    /// Create a local org from remote state, e.g. s3://bucket/ikit/state/<org>.
    Clone {
        /// s3://bucket/prefix, az://container/prefix, gs://bucket/prefix or local:/folder/prefix.
        url: String,
        /// S3: named profile in ~/.aws/credentials (default: the environment).
        #[arg(long)]
        aws_profile: Option<String>,
        /// S3: region (default: the AWS profile's, else us-east-1).
        #[arg(long)]
        region: Option<String>,
        /// S3-compatible endpoint, e.g. http://localhost:9000 for MinIO.
        #[arg(long)]
        endpoint: Option<String>,
        /// Azure: storage account.
        #[arg(long)]
        account: Option<String>,
        /// GCS: service account key file.
        #[arg(long)]
        credentials_file: Option<PathBuf>,
    },
    /// Bring the local copy up to the remote's latest generation. Other commands do this
    /// themselves; use it to refresh or to drop local changes.
    Pull {
        /// Replace local changes that were never pushed.
        #[arg(long)]
        discard: bool,
    },
    /// Compare the local copy with the remote and show who holds the lock.
    Status,
    /// List the remote's generations, newest first.
    History {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Make an old generation current again, as a new generation; history is kept.
    Restore {
        generation: u64,
        /// Also bring back that generation's secrets and who could read them. Off by
        /// default: an old snapshot may still let revoked keys in.
        #[arg(long)]
        with_secrets: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Push local changes that a failed command left unpushed (see `ikit org status`).
    Push,
    /// Remove the remote lock left by a crashed or offline writer.
    Unlock {
        /// Required: removes the lock whoever holds it.
        #[arg(long)]
        force: bool,
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SecretsCmd {
    /// Start the org's encrypted secrets file, secrets/org.age, readable by this machine's key
    /// (created if needed) and any --recipient, moving in what older versions kept in the
    /// keychain (deleted from it once read back). Any command that changes an org does this
    /// too; run it first to add --recipients such as a recovery key.
    Init {
        /// Another public key that can read the secrets, e.g. a recovery key (repeatable).
        #[arg(long = "recipient", value_name = "KEY")]
        recipients: Vec<String>,
    },
    /// Show who can read the org's secrets.
    #[command(alias = "ls")]
    List,
    /// Let a public key (age1… or ssh-ed25519 …) read the org's secrets.
    Grant {
        key: String,
        /// Whose key it is, e.g. alice@rg2k. Label a recovery key `recovery` and automation
        /// keys `ci-…` so `check` can tell them from people.
        #[arg(long = "as", value_name = "LABEL")]
        label: Option<String>,
        /// Grant only an environment's own secrets file (see `split`).
        #[arg(long)]
        env: Option<String>,
    },
    /// Stop a key (or label) from reading the secrets. Rotate what it could read: it may
    /// have kept a copy.
    Revoke {
        key_or_label: String,
        /// Revoke from an environment's own secrets file instead of the org's.
        #[arg(long)]
        env: Option<String>,
        #[arg(long, short)]
        yes: bool,
    },
    /// Give an environment its own secrets file for a smaller group: its workloads' and hooks'
    /// secrets move there, readable by your key and each --recipient.
    Split {
        env: String,
        #[arg(long = "recipient", value_name = "KEY")]
        recipients: Vec<String>,
    },
    /// Move an environment's secrets back into the org file; everyone who reads the org
    /// file can then read them.
    Merge {
        env: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Fail if a secrets file has no recovery key or too few people to read it.
    Check {
        /// People (keys not labelled recovery… or ci…) each file needs.
        #[arg(long, default_value_t = 2)]
        min_people: usize,
    },
    /// Delete keychain copies, left by older versions, of secrets the encrypted file holds.
    ForgetKeychain {
        #[arg(long, short)]
        yes: bool,
    },
    /// Keep the secrets of an ikit-console draft (Create a workload, saved partway) in the
    /// env's secrets file, as `org/<org>/draft/<env>/<id>`. They come as a JSON object in
    /// IKIT_DRAFT_SECRETS, never as arguments; an empty one forgets them.
    #[command(hide = true)]
    DraftPut {
        #[arg(long)]
        env: String,
        #[arg(long)]
        id: String,
    },
    /// Print a console draft's secrets as a JSON object (`{}` when there are none).
    #[command(hide = true)]
    DraftGet {
        #[arg(long)]
        env: String,
        #[arg(long)]
        id: String,
    },
    /// Forget a console draft's secrets.
    #[command(hide = true)]
    DraftRm {
        #[arg(long)]
        env: String,
        #[arg(long)]
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum OrgBackupCmd {
    /// Copy the org's state to its backup storage, as a new copy if it changed since the
    /// newest one. Every command that changes the org also does this.
    Run {
        /// Storage to copy to (default: the org's backup storage).
        #[arg(long)]
        storage: Option<String>,
        /// Afterwards keep only the newest N copies (default: keep all).
        #[arg(long)]
        keep: Option<u64>,
    },
    /// Show the backup storage and the newest copy.
    Status,
    /// List the copies, newest first.
    #[command(alias = "ls")]
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Print a crontab line that makes a copy on a schedule.
    Schedule {
        /// 5-field cron expression.
        #[arg(long, default_value = "0 3 * * *")]
        cron: String,
        #[arg(long)]
        keep: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum RemoteCmd {
    /// Push the org to <storage prefix>/state/<org> in a storage, as generation 1. The
    /// storage's profile must not keep keys in the keychain (use `aws_profile`).
    Set {
        /// Storage to keep the state in (see `ikit storage list`).
        #[arg(long)]
        storage: String,
        /// S3: named profile in ~/.aws/credentials, instead of the storage profile's.
        #[arg(long)]
        aws_profile: Option<String>,
        #[arg(long)]
        region: Option<String>,
    },
    /// Show where the org's remote state lives.
    Show,
    /// Make the org local-only again; the remote state is left as it is.
    #[command(alias = "remove")]
    Rm {
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn run(ctx: &Ctx, cmd: OrgCmd) -> anyhow::Result<()> {
    match cmd {
        OrgCmd::AddEnv { name } => {
            let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
            let added = ikit_app::org_add_env(&ctx.paths, &org, &name)?;
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({ "org": org, "env": name, "added": added }));
            }
            println!(
                "{}",
                if added {
                    format!("Added environment {name} to {org}.")
                } else {
                    format!("{org} already has environment {name}.")
                }
            );
        }
        OrgCmd::Create {
            name,
            display_name,
            prefix,
            envs,
            color,
            logo,
        } => {
            let org = ikit_app::org_create(
                &ctx.paths,
                NewOrg {
                    name,
                    display_name,
                    prefix,
                    envs,
                    color,
                    logo,
                },
            )
            .await?;
            // A new org keeps its secrets in its encrypted file from the start. It has nothing
            // in the keychain, so the file starts empty without looking there.
            ikit_app::org_secrets_migrate(
                &ctx.paths,
                &org.name,
                &ctx.identity,
                std::sync::Arc::new(ikit_app::MemorySecretStore::default()),
                vec![],
            )
            .await?;
            if ctx.output == Output::Json {
                return print_json(&org);
            }
            render(&org);
            let next = if org.active {
                format!("`{}` is now the active org.", org.name)
            } else {
                format!("Switch to it with `ikit org use {}`.", org.name)
            };
            println!(
                "{next} Workloads will be named <env>-{}-<nnnnn>.",
                org.prefix
            );
        }
        OrgCmd::List => {
            let orgs = ikit_app::org_list(&ctx.paths).await?;
            if ctx.output == Output::Json {
                return print_json(&orgs);
            }
            if orgs.is_empty() {
                println!("No orgs yet. Create one with `ikit org create <name>`.");
                return Ok(());
            }
            let mut t = table(&["", "ORG", "NAME", "COLOR", "PREFIX", "ENVS", "WORKLOADS"]);
            for o in &orgs {
                t.add_row(vec![
                    if o.active { "*" } else { "" }.to_owned(),
                    o.name.clone(),
                    o.display_name.clone().unwrap_or_default(),
                    o.color.clone().unwrap_or_default(),
                    o.prefix.clone(),
                    o.envs.join(", "),
                    o.workloads.to_string(),
                ]);
            }
            println!("{t}");
        }
        OrgCmd::Set {
            name,
            display_name,
            color,
            logo,
            backup_storage,
        } => {
            let name = match name {
                Some(n) => n,
                None => ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?,
            };
            let backup_storage = backup_storage.map(|b| Some(b).filter(|b| !b.is_empty()));
            let backup_before = ikit_app::org_config(&ctx.paths, &name)?.backup_storage;
            if let Some(Some(storage)) = &backup_storage {
                // Recovering must not need what is lost: refuse credentials kept in the
                // org's secrets file before recording it.
                let app = ikit_app::App::open(&ctx.paths, &name, ctx.secrets(&name)?).await?;
                let spec = app.org_backup_check(storage).await?;
                if ikit_app::org_config(&ctx.paths, &name)?
                    .state_storage
                    .as_deref()
                    == Some(storage.as_str())
                {
                    crate::warn(format!(
                        "`{storage}` also holds the org's shared state: a copy there is lost \
                         with it if that bucket or account is; prefer another"
                    ));
                }
                if ctx.output == Output::Table {
                    println!("Disaster-recovery copies go to {}.", spec.describe());
                }
            }
            let changes = ikit_app::OrgChanges {
                display_name: display_name.map(|d| Some(d).filter(|d| !d.is_empty())),
                color: color.map(|c| Some(c).filter(|c| !c.is_empty())),
                logo: logo.map(|l| Some(l).filter(|l| !l.is_empty())),
                backup_storage: backup_storage.clone(),
            };
            let mut org = ikit_app::org_set(&ctx.paths, &name, changes).await?;
            // A backup storage with no copy in it protects nothing: make the first one now,
            // which also proves the storage is reachable, and put the old setting back if not.
            if let Some(Some(storage)) = &backup_storage
                && backup_before.as_ref() != Some(storage)
            {
                let app = ikit_app::App::open(&ctx.paths, &name, ctx.secrets(&name)?).await?;
                match app.org_backup_run(None, None, &crate::command_line()).await {
                    Ok(r) => {
                        if ctx.output == Output::Table {
                            println!("Made copy {} in {}.", r.head.generation, r.location);
                        }
                    }
                    Err(e) => {
                        let revert = ikit_app::OrgChanges {
                            backup_storage: Some(backup_before),
                            ..Default::default()
                        };
                        ikit_app::org_set(&ctx.paths, &name, revert).await?;
                        anyhow::bail!(
                            "the first disaster-recovery copy in `{storage}` failed, so the \
                             backup storage was not changed: {e}"
                        );
                    }
                }
                org = ikit_app::org_show(&ctx.paths, &name).await?;
            }
            if ctx.output == Output::Json {
                return print_json(&org);
            }
            render(&org);
        }
        OrgCmd::Show { name } => {
            let name = match name {
                Some(n) => n,
                None => ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?,
            };
            let org = ikit_app::org_show(&ctx.paths, &name).await?;
            if ctx.output == Output::Json {
                return print_json(&org);
            }
            render(&org);
        }
        OrgCmd::Use { name } => {
            ikit_app::org_use(&ctx.paths, &name)?;
            if ctx.output == Output::Table {
                println!("Now using org `{name}`.");
            }
        }
        OrgCmd::Rm {
            name,
            yes,
            destroy,
            empty_buckets,
        } => {
            let mut question = format!(
                "Delete org `{name}`: its state database, registry, targets, profiles and secrets?"
            );
            let app = if destroy {
                // Taking workloads down changes state other machines share; that needs the
                // remote lock and a push, which deleting the org's folder would then lose.
                if let Some(spec) = ikit_app::remote_spec(&ctx.paths, &name)? {
                    anyhow::bail!(
                        "org `{name}` keeps its state at {}: take its workloads down with \
                         `ikit --org {name} destroy` and `ikit --org {name} wl rm`, then make it \
                         local-only with `ikit --org {name} org remote rm` and delete it",
                        spec.describe()
                    );
                }
                let app = ikit_app::App::open(&ctx.paths, &name, ctx.secrets(&name)?)
                    .await?
                    .with_actor(super::deploy::actor());
                let wls: Vec<String> = app
                    .workload_list(None)
                    .await?
                    .into_iter()
                    .map(|w| w.name)
                    .collect();
                if !wls.is_empty() {
                    let files = if empty_buckets {
                        " (with every file in them)"
                    } else {
                        ""
                    };
                    question = format!(
                        "Take down {}: destroy their containers and volumes (all data) and delete the buckets{files}, queues and IAM users ikit created for them; then delete org `{name}`: its state database, registry, targets, profiles and secrets?",
                        wls.join(", ")
                    );
                }
                Some(app)
            } else {
                None
            };
            if ctx.confirm(&question, yes)? {
                if let Some(app) = app {
                    let policy = if empty_buckets {
                        ikit_app::ResourcePolicy::DeleteEmptyingBuckets
                    } else {
                        ikit_app::ResourcePolicy::Delete
                    };
                    for wl in app.workloads_take_down(policy).await? {
                        if ctx.output == Output::Table {
                            println!("Took down {wl}.");
                        }
                    }
                    // Else the hosts keep listing the org, and an org made again under its
                    // name finds a proxy it has no record of.
                    for (target, why) in app.edges_leave().await? {
                        crate::warn(format!(
                            "could not take org `{name}` off the reverse proxy on `{target}`: {why} \
                             (`ikit target edge uninstall {target}` from another org, or edit host.json)"
                        ));
                    }
                }
                ikit_app::org_remove(&ctx.paths, &name, &KeyringStore).await?;
                if ctx.output == Output::Table {
                    println!("Deleted org `{name}`.");
                }
            }
        }
        OrgCmd::Remote(cmd) => remote(ctx, cmd).await?,
        OrgCmd::Backup(cmd) => backup(ctx, cmd).await?,
        OrgCmd::Recover {
            url,
            aws_profile,
            region,
            endpoint,
            account,
            credentials_file,
            copy,
            with_secrets,
            list,
        } => {
            let mut spec = RemoteSpec::parse_url(&url).map_err(anyhow::Error::msg)?;
            spec.aws_profile = aws_profile;
            spec.region = region;
            spec.endpoint = endpoint;
            spec.account = account;
            spec.credentials_file = credentials_file;
            if list {
                let copies = ikit_app::org_backup_copies(&spec, 50).await?;
                if ctx.output == Output::Json {
                    return print_json(&copies);
                }
                print_copies(&copies);
                return Ok(());
            }
            let r = ikit_app::org_recover(&ctx.paths, spec, copy, with_secrets).await?;
            if ctx.output == Output::Json {
                return print_json(&r);
            }
            let name = &r.org;
            println!(
                "Recovered org `{name}` from copy {} of {}, as a local-only org.",
                r.copy, r.newest.generation
            );
            if !r.secrets_from_copy {
                println!(
                    "Its secrets and who can read them are the newest copy's (pass --with-secrets for copy {}'s).",
                    r.copy
                );
            }
            println!("Share it again with `ikit --org {name} org remote set --storage <name>`.");
        }
        OrgCmd::Secrets(cmd) => secrets(ctx, cmd).await?,
        OrgCmd::Clone {
            url,
            aws_profile,
            region,
            endpoint,
            account,
            credentials_file,
        } => {
            let mut spec = RemoteSpec::parse_url(&url).map_err(anyhow::Error::msg)?;
            spec.aws_profile = aws_profile;
            spec.region = region;
            spec.endpoint = endpoint;
            spec.account = account;
            spec.credentials_file = credentials_file;
            let (name, head) = ikit_app::org_clone(&ctx.paths, spec).await?;
            if ctx.output == Output::Json {
                return print_json(&head);
            }
            println!(
                "Cloned org `{name}` at generation {} (last written by {} at {}).",
                head.generation,
                head.written_by,
                head.written_at.format("%Y-%m-%d %H:%M UTC")
            );
            let active = ikit_app::resolve_org(&ctx.paths, None).ok();
            if active.as_deref() != Some(name.as_str()) {
                println!("Switch to it with `ikit org use {name}`.");
            }
        }
        OrgCmd::Pull { discard } => {
            let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
            let report = ikit_app::org_pull(&ctx.paths, &org, discard).await?;
            for n in &report.notices {
                crate::warn(n);
            }
            if ctx.output == Output::Json {
                return print_json(&report);
            }
            match report.from {
                Some(from) if from == report.to && !report.discarded_local_changes => {
                    println!("Org `{org}` is up to date at generation {}.", report.to)
                }
                _ => println!(
                    "Pulled org `{org}` to generation {}{}.",
                    report.to,
                    if report.discarded_local_changes {
                        ", discarding local changes"
                    } else {
                        ""
                    }
                ),
            }
        }
        OrgCmd::Status => {
            let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
            let status = ikit_app::org_status(&ctx.paths, &org).await?;
            if ctx.output == Output::Json {
                return print_json(&status);
            }
            render_status(&status, ikit_app::org_uses_secrets_file(&ctx.paths, &org));
        }
        OrgCmd::History { limit } => {
            let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
            let history = ikit_app::org_history(&ctx.paths, &org, limit).await?;
            if ctx.output == Output::Json {
                return print_json(&history);
            }
            let mut t = table(&["GEN", "WHEN", "BY", "COMMAND"]);
            for h in &history {
                t.add_row(vec![
                    format!("{}{}", h.generation, if h.current { " *" } else { "" }),
                    h.written_at.format("%Y-%m-%d %H:%M").to_string(),
                    h.written_by.clone().unwrap_or_default(),
                    h.command
                        .clone()
                        .unwrap_or_else(|| "(no record)".to_owned()),
                ]);
            }
            println!("{t}");
        }
        OrgCmd::Restore {
            generation,
            with_secrets,
            yes,
        } => {
            let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
            let what = if with_secrets {
                "its state, secrets and who can read them"
            } else {
                "its state (the current secrets and readers are kept)"
            };
            let question =
                format!("Make generation {generation} of org `{org}` current again: {what}?");
            if ctx.confirm(&question, yes)? {
                let report =
                    ikit_app::org_restore(&ctx.paths, &org, generation, with_secrets).await?;
                if ctx.output == Output::Json {
                    return print_json(&report);
                }
                println!("Restored generation {generation} of org `{org}`.");
            }
        }
        OrgCmd::Push => {
            // The command's write session pushes whatever is unpushed.
            let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
            if ikit_app::remote_spec(&ctx.paths, &org)?.is_none() {
                anyhow::bail!("org `{org}` has no remote");
            }
        }
        OrgCmd::Unlock { force, yes } => {
            if !force {
                anyhow::bail!(
                    "`ikit org unlock` removes the lock whoever holds it; pass --force to confirm"
                );
            }
            let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
            let Some(held) = ikit_app::org_lock_info(&ctx.paths, &org).await? else {
                println!("Org `{org}` is not locked.");
                return Ok(());
            };
            let question = format!(
                "Remove the lock {} took at {} for `{}`? Only do this if that command is no longer running.",
                held.holder, held.acquired_at, held.command
            );
            if ctx.confirm(&question, yes)? {
                ikit_app::org_unlock(&ctx.paths, &org).await?;
                if ctx.output == Output::Table {
                    println!("Removed the lock on org `{org}`.");
                }
            }
        }
    }
    Ok(())
}

async fn backup(ctx: &Ctx, cmd: OrgBackupCmd) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    match cmd {
        OrgBackupCmd::Run { storage, keep } => {
            let report = app
                .org_backup_run(storage.as_deref(), keep, &crate::command_line())
                .await?;
            if ctx.output == Output::Json {
                return print_json(&report);
            }
            if report.written {
                println!(
                    "Copied org `{}` to {} (copy {}).",
                    report.org, report.location, report.head.generation
                );
            } else {
                println!(
                    "Org `{}` is unchanged since copy {} in {} ({}).",
                    report.org,
                    report.head.generation,
                    report.location,
                    report.head.written_at.format("%Y-%m-%d %H:%M UTC")
                );
            }
            if report.pruned > 0 {
                println!("Deleted {} older copies.", report.pruned);
            }
        }
        OrgBackupCmd::Status => {
            let status = app.org_backup_status(None).await?;
            if ctx.output == Output::Json {
                return print_json(&status);
            }
            let (Some(storage), Some(location)) = (&status.storage, &status.location) else {
                crate::warn(format!(
                    "org `{}` has no backup storage, so no disaster-recovery copy; set one \
                     with `ikit org set --backup-storage <name>`",
                    status.org
                ));
                return Ok(());
            };
            let mut t = table(&[]);
            t.add_row(vec!["storage".to_owned(), storage.clone()]);
            t.add_row(vec!["location".to_owned(), location.clone()]);
            t.add_row(vec![
                "newest copy".to_owned(),
                match &status.head {
                    Some(h) => format!(
                        "{} by {} at {}",
                        h.generation,
                        h.written_by,
                        h.written_at.format("%Y-%m-%d %H:%M UTC")
                    ),
                    None => "none yet (`ikit org backup run`)".to_owned(),
                },
            ]);
            t.add_row(vec![
                "recover with".to_owned(),
                format!("ikit org recover {location}"),
            ]);
            println!("{t}");
        }
        OrgBackupCmd::List { limit } => {
            let (location, copies) = app.org_backup_history(None, limit).await?;
            if ctx.output == Output::Json {
                return print_json(&copies);
            }
            if copies.is_empty() {
                println!("No copies in {location} yet. Make one with `ikit org backup run`.");
                return Ok(());
            }
            print_copies(&copies);
        }
        OrgBackupCmd::Schedule { cron, keep } => {
            // Fails early when there is nowhere to copy to.
            app.org_backup_status(None).await?.storage.ok_or_else(|| {
                anyhow::anyhow!(
                    "set a backup storage first: `ikit org set --backup-storage <name>`"
                )
            })?;
            println!("{}", app.org_backup_cron_line(&cron, keep)?);
            eprintln!("Add this line with `crontab -e` (ikit does not change your crontab).");
        }
    }
    Ok(())
}

/// DR copies, newest first; * marks the newest.
fn print_copies(copies: &[ikit_app::HistoryEntry]) {
    let mut t = table(&["COPY", "WHEN", "BY", "COMMAND"]);
    for h in copies {
        t.add_row(vec![
            format!("{}{}", h.generation, if h.current { " *" } else { "" }),
            h.written_at.format("%Y-%m-%d %H:%M").to_string(),
            h.written_by.clone().unwrap_or_default(),
            h.command.clone().unwrap_or_default(),
        ]);
    }
    println!("{t}");
}

async fn remote(ctx: &Ctx, cmd: RemoteCmd) -> anyhow::Result<()> {
    let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
    match cmd {
        RemoteCmd::Set {
            storage,
            aws_profile,
            region,
        } => {
            // Start the secrets file before the first push, so it goes up with the state.
            // There's no remote yet, so no other machine can be doing the same.
            let migrated = ikit_app::org_secrets_migrate(
                &ctx.paths,
                &org,
                &ctx.identity,
                std::sync::Arc::new(KeyringStore),
                vec![],
            )
            .await?;
            let app = ctx.app().await?;
            let overrides = RemoteOverrides {
                aws_profile,
                region,
            };
            let (spec, head, moved) = app
                .remote_set(&storage, overrides, &ctx.identity, &crate::command_line())
                .await?;
            if ctx.output == Output::Json {
                return print_json(&head);
            }
            if let Some(report) = migrated.or(moved) {
                println!(
                    "Moved {} secret(s) from the keychain into {}, readable by your key.",
                    report.moved.len(),
                    report.file.display()
                );
            }
            println!(
                "Org `{org}` now keeps its state in {} (generation {}).",
                spec.describe(),
                head.generation
            );
            let flags = match (&spec.region, spec.provider) {
                (Some(r), ikit_core::StorageProvider::S3) => {
                    format!(" --region {r} --aws-profile <theirs>")
                }
                _ => String::new(),
            };
            println!(
                "Teammates join with `ikit org clone {}{flags}`.",
                spec.describe()
            );
        }
        RemoteCmd::Show => {
            let spec = ikit_app::remote_spec(&ctx.paths, &org)?;
            if ctx.output == Output::Json {
                return print_json(&spec);
            }
            let Some(spec) = spec else {
                println!(
                    "Org `{org}` is local-only. Share it with `ikit org remote set --storage <name>`."
                );
                return Ok(());
            };
            let mut t = table(&[]);
            t.add_row(vec!["remote".to_owned(), spec.describe()]);
            for (k, v) in [
                ("region", spec.region.clone()),
                ("endpoint", spec.endpoint.clone()),
                ("account", spec.account.clone()),
                ("aws profile", spec.aws_profile.clone()),
                (
                    "credentials file",
                    spec.credentials_file.map(|p| p.display().to_string()),
                ),
            ] {
                if let Some(v) = v {
                    t.add_row(vec![k.to_owned(), v]);
                }
            }
            println!("{t}");
        }
        RemoteCmd::Rm { yes } => {
            let question = format!(
                "Make org `{org}` local-only? Your copy stops syncing; the remote state is kept."
            );
            if ctx.confirm(&question, yes)? {
                let spec = ikit_app::remote_rm(&ctx.paths, &org)?;
                if ctx.output == Output::Table {
                    println!(
                        "Org `{org}` is local-only now; {} was left as it is.",
                        spec.describe()
                    );
                }
            }
        }
    }
    Ok(())
}

async fn secrets(ctx: &Ctx, cmd: SecretsCmd) -> anyhow::Result<()> {
    let org = ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref())?;
    match cmd {
        SecretsCmd::Init { recipients } => {
            let extra = recipients
                .iter()
                .map(|k| ikit_app::SecretsRecipient::parse(k))
                .collect::<Result<Vec<_>, _>>()?;
            let Some(report) = ikit_app::org_secrets_migrate(
                &ctx.paths,
                &org,
                &ctx.identity,
                std::sync::Arc::new(KeyringStore),
                extra,
            )
            .await?
            else {
                anyhow::bail!(
                    "org `{org}` already keeps its secrets in an encrypted file; add readers with \
                     `ikit org secrets grant`"
                );
            };
            if ctx.output == Output::Json {
                return print_json(&report);
            }
            println!(
                "Moved {} secret(s) for org `{org}` into {}, readable by {} key(s).",
                report.moved.len(),
                report.file.display(),
                report.recipients.len()
            );
            if !report.missing.is_empty() {
                crate::warn(format!(
                    "not in this machine's keychain, so not moved (set them again): {}",
                    report.missing.join(", ")
                ));
            }
        }
        SecretsCmd::List => {
            let info = ikit_app::secrets_info(&ctx.paths, &org, &ctx.identity)?;
            if ctx.output == Output::Json {
                return print_json(&info);
            }
            if info.store == "keychain" {
                println!(
                    "Org `{org}` still has its secrets in this machine's keychain, from an older \
                     ikit. Move them into its encrypted file with `ikit org secrets init` (any \
                     command that changes the org does it too)."
                );
                return Ok(());
            }
            let mut t = table(&["FILE", "RECIPIENT", "KEY", "SECRETS"]);
            for scope in &info.scopes {
                for (i, r) in scope.recipients.iter().enumerate() {
                    let you = info.me.as_deref() == Some(r.key.as_str());
                    t.add_row(vec![
                        if i == 0 {
                            format!("{}.age", scope.scope)
                        } else {
                            String::new()
                        },
                        format!(
                            "{}{}",
                            r.label.clone().unwrap_or_default(),
                            if you { " (you)" } else { "" }
                        ),
                        r.key.clone(),
                        match (i, scope.secrets) {
                            (0, Some(n)) => n.to_string(),
                            (0, None) => "you cannot read it".to_owned(),
                            _ => String::new(),
                        },
                    ]);
                }
            }
            println!("{t}");
        }
        SecretsCmd::Grant { key, label, env } => {
            let which = scope_words(&org, env.as_deref());
            if ikit_app::secrets_grant(
                &ctx.paths,
                &org,
                &ctx.identity,
                &key,
                label,
                env.as_deref(),
            )? {
                println!("Granted that key {which}.");
            } else {
                println!("That key can already read {which}.");
            }
        }
        SecretsCmd::Revoke {
            key_or_label,
            env,
            yes,
        } => {
            let question = format!(
                "Revoke `{key_or_label}` from {}? It may have kept a copy, so rotate what it \
                 could read.",
                scope_words(&org, env.as_deref())
            );
            if ctx.confirm(&question, yes)? {
                let removed = ikit_app::secrets_revoke(
                    &ctx.paths,
                    &org,
                    &ctx.identity,
                    &key_or_label,
                    env.as_deref(),
                )?;
                println!(
                    "Revoked {}{}.",
                    removed.key,
                    removed.label.map(|l| format!(" ({l})")).unwrap_or_default()
                );
            }
        }
        SecretsCmd::Split { env, recipients } => {
            let extra = recipients
                .iter()
                .map(|k| ikit_app::SecretsRecipient::parse(k))
                .collect::<Result<Vec<_>, _>>()?;
            let moved = ikit_app::secrets_split(&ctx.paths, &org, &ctx.identity, &env, extra)?;
            println!(
                "Org `{org}`'s {env} secrets now have their own file; moved {} secret(s). Grant \
                 more readers with `ikit org secrets grant <key> --env {env}`.",
                moved.len()
            );
        }
        SecretsCmd::Merge { env, yes } => {
            let question = format!(
                "Move org `{org}`'s {env} secrets into the org file, readable by everyone who \
                 reads that?"
            );
            if ctx.confirm(&question, yes)? {
                let moved = ikit_app::secrets_merge(&ctx.paths, &org, &ctx.identity, &env)?;
                println!("Moved {} {env} secret(s) into the org file.", moved.len());
            }
        }
        SecretsCmd::Check { min_people } => {
            let problems = ikit_app::secrets_check(&ctx.paths, &org, min_people)?;
            if ctx.output == Output::Json {
                print_json(&problems)?;
            } else if problems.is_empty() {
                println!(
                    "Org `{org}`'s secrets files each have a recovery key and {min_people}+ people."
                );
            } else {
                for p in &problems {
                    println!("{}.age: {}", p.scope, p.problem);
                }
            }
            if !problems.is_empty() {
                std::process::exit(1);
            }
        }
        SecretsCmd::DraftPut { env, id } => {
            let key = draft_key(&org, &env, &id)?;
            let text = std::env::var("IKIT_DRAFT_SECRETS").unwrap_or_default();
            let values: std::collections::BTreeMap<String, String> = if text.trim().is_empty() {
                Default::default()
            } else {
                serde_json::from_str(&text).map_err(|e| {
                    anyhow::anyhow!("IKIT_DRAFT_SECRETS is not a JSON object of strings: {e}")
                })?
            };
            let store = ctx.secrets(&org)?;
            if values.is_empty() {
                store.delete(&key)?;
            } else {
                store.set(&key, &serde_json::to_string(&values)?)?;
            }
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({ "saved": values.len() }));
            }
            println!("Kept {} draft secret(s) for {env}.", values.len());
        }
        SecretsCmd::DraftGet { env, id } => {
            let key = draft_key(&org, &env, &id)?;
            let values: serde_json::Value = match ctx.secrets(&org)?.get(&key)? {
                Some(text) => serde_json::from_str(&text)?,
                None => serde_json::json!({}),
            };
            print_json(&values)?;
        }
        SecretsCmd::DraftRm { env, id } => {
            let key = draft_key(&org, &env, &id)?;
            ctx.secrets(&org)?.delete(&key)?;
        }
        SecretsCmd::ForgetKeychain { yes } => {
            let question = format!(
                "Delete this machine's keychain copies of org `{org}`'s secrets? The encrypted file keeps them."
            );
            if ctx.confirm(&question, yes)? {
                let deleted = ctx
                    .app()
                    .await?
                    .secrets_forget_keychain(&KeyringStore)
                    .await?;
                println!(
                    "Deleted {} keychain entr{}.",
                    deleted.len(),
                    if deleted.len() == 1 { "y" } else { "ies" }
                );
            }
        }
    }
    Ok(())
}

/// Where a console draft's secrets are kept (see [`SecretsCmd::DraftPut`]).
fn draft_key(org: &str, env: &str, id: &str) -> anyhow::Result<String> {
    if !ikit_core::is_slug(env) {
        anyhow::bail!("`{env}` is not an environment name");
    }
    if !(8..=64).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("a draft id is 8 to 64 hex digits");
    }
    Ok(format!("org/{org}/draft/{env}/{id}"))
}

/// "org `x`'s secrets" or "org `x`'s prod secrets".
fn scope_words(org: &str, env: Option<&str>) -> String {
    match env {
        Some(env) => format!("org `{org}`'s {env} secrets"),
        None => format!("org `{org}`'s secrets"),
    }
}

fn render_status(s: &RemoteStatus, secrets_file: bool) {
    let mut t = table(&[]);
    t.add_row(vec!["org".to_owned(), s.org.clone()]);
    t.add_row(vec!["remote".to_owned(), s.remote.clone()]);
    let local = match (s.local_generation, s.synced_at) {
        (Some(g), Some(at)) => format!("generation {g}, synced {}", at.format("%Y-%m-%d %H:%M")),
        _ => "never synced".to_owned(),
    };
    t.add_row(vec!["local".to_owned(), local]);
    t.add_row(vec![
        "local changes".to_owned(),
        if s.local_changes {
            "yes, not pushed".to_owned()
        } else {
            "none".to_owned()
        },
    ]);
    let remote = match &s.head {
        Some(h) => format!(
            "generation {} by {} at {}\n{}",
            h.generation,
            h.written_by,
            h.written_at.format("%Y-%m-%d %H:%M"),
            h.command
        ),
        None => "no HEAD.json".to_owned(),
    };
    t.add_row(vec!["remote head".to_owned(), remote]);
    let lock = match &s.lock {
        Some(l) => format!(
            "{} since {} (expires {})\n{}",
            l.holder,
            l.acquired_at.format("%Y-%m-%d %H:%M"),
            l.expires_at.format("%H:%M"),
            l.command
        ),
        None => "free".to_owned(),
    };
    t.add_row(vec!["lock".to_owned(), lock]);
    t.add_row(vec![
        "secrets".to_owned(),
        if secrets_file {
            "encrypted file, shared (see `ikit org secrets list`)".to_owned()
        } else {
            "still in this machine's keychain, from an older ikit (`ikit org secrets init` moves them)".to_owned()
        },
    ]);
    println!("{t}");
}

fn render(o: &OrgSummary) {
    let mut t = table(&[]);
    t.add_row(vec![
        "org".to_owned(),
        format!("{}{}", o.name, if o.active { " (active)" } else { "" }),
    ]);
    if let Some(d) = &o.display_name {
        t.add_row(vec!["name".to_owned(), d.clone()]);
    }
    if let Some(c) = &o.color {
        t.add_row(vec!["color".to_owned(), c.clone()]);
    }
    if let Some(l) = &o.logo {
        t.add_row(vec!["logo".to_owned(), l.clone()]);
    }
    t.add_row(vec!["prefix".to_owned(), o.prefix.clone()]);
    t.add_row(vec!["envs".to_owned(), o.envs.join(", ")]);
    if let Some(e) = &o.acme_email {
        t.add_row(vec!["acme email".to_owned(), e.clone()]);
    }
    let state = match (&o.remote, &o.state_storage) {
        (Some(r), Some(s)) => format!("{r} (storage {s})"),
        (Some(r), None) => r.clone(),
        (None, _) => "local only".to_owned(),
    };
    t.add_row(vec!["state".to_owned(), state]);
    t.add_row(vec![
        "backup storage".to_owned(),
        o.backup_storage.clone().unwrap_or_else(|| {
            "not set: no disaster-recovery copy (`ikit org set --backup-storage <name>`)".to_owned()
        }),
    ]);
    t.add_row(vec!["workloads".to_owned(), o.workloads.to_string()]);
    t.add_row(vec!["folder".to_owned(), o.dir.display().to_string()]);
    println!("{t}");
}
