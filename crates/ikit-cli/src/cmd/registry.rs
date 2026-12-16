use std::fs;
use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use ikit_app::{AddVersion, RegistryFilter, ServiceChanges, VersionChanges};
use ikit_core::registry::{
    EnvVar, ImportMode, ImportReport, Port, Protocol, RegistryFile, ServiceDef, VersionDef, Volume,
    is_moving_tag,
};
use ikit_core::version::parse_version;
use ikit_core::{Category, Dependency, Need, NeedOptions, RegistryEntry, ResourceApi, ServiceSpec};
use semver::Version;

use crate::output::{Output, print_json, table};
use crate::{Ctx, warn};

// Parsed once per run, so variant size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum RegistryCmd {
    /// List registry services.
    #[command(alias = "ls")]
    List {
        #[arg(long)]
        category: Option<Category>,
        #[arg(long)]
        tag: Option<String>,
    },
    /// Show a service and all its versions.
    Show { name: String },
    /// Add a service with its first version. For full specs, use `ikit registry import`.
    Add(AddArgs),
    /// Change a service's details: description, tags, category, owner, homepage.
    Set(SetArgs),
    /// Let ikit set the values it can supply itself, so creating a workload asks only for
    /// what needs a person: a database URL gets the service its own database user (a
    /// generated password; the org gets the create-service-dbs script) and is built from the
    /// org's postgres; Redis/Valkey URLs are read from the key-value service; internal keys
    /// (`*_ENCRYPTION_KEY`, `JWT_SECRET`, ...) and data services' own passwords are
    /// generated; a frontend URL reads the public URL of the one service tagged `frontend`.
    /// Third-party passwords and keys (SMTP, API keys) stay asked. Changes every version in
    /// place.
    Wire {
        /// Services to wire.
        #[arg(required_unless_present = "all")]
        names: Vec<String>,
        /// Every service in the registry.
        #[arg(long, conflicts_with = "names")]
        all: bool,
        /// Leave this var asked: ikit doesn't generate or build it, now or when the service is
        /// wired again (kept in the registry) (repeatable).
        #[arg(long = "keep", value_name = "VAR")]
        keep: Vec<String>,
        /// Let ikit set a var `--keep` left alone again (repeatable).
        #[arg(long = "unkeep", value_name = "VAR")]
        unkeep: Vec<String>,
        /// Also wire this optional var (no default) as if it were asked, e.g. an optional
        /// DATABASE_URL, which then gets the service its own database user (repeatable).
        #[arg(long = "include", value_name = "VAR")]
        include: Vec<String>,
        /// Only say what would change.
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation.
        #[arg(long, short)]
        yes: bool,
    },
    /// Manage versions of a service.
    #[command(subcommand)]
    Version(VersionCmd),
    /// Remove a service and all its versions (refused while workloads use it).
    #[command(alias = "remove")]
    Rm {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Ready-made services with full specs (postgres, valkey). A new
    /// org's registry starts empty; add the ones you want.
    #[command(subcommand)]
    Builtin(BuiltinCmd),
    /// Import services from a registry.yaml file.
    Import {
        file: PathBuf,
        /// Also delete services and versions missing from the file (in-use entries are kept).
        #[arg(long)]
        replace: bool,
    },
    /// Write the registry as YAML (to stdout, or --file).
    Export {
        #[arg(long, short)]
        file: Option<PathBuf>,
    },
    /// What changed in a service's env: its versions' declarations (the image) and the
    /// values environments set, newest first, with who and when. Secrets by name only.
    #[command(name = "env-history")]
    EnvHistory {
        name: String,
        /// Only this var's changes.
        #[arg(long, value_name = "NAME")]
        var: Option<String>,
        /// Only the image's changes, no environment's.
        #[arg(long)]
        image_only: bool,
        /// At most this many.
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
    /// A service's env side by side in every environment running it: each var's value (set
    /// there, or the image's default) per environment, the ones that differ marked. Secrets
    /// show only whether they are set.
    #[command(name = "env-compare")]
    EnvCompare {
        name: String,
        /// Only the vars whose values differ.
        #[arg(long)]
        differences: bool,
    },
    /// Show which workload services use a registry service.
    Usage {
        /// Leave out to list what uses every service.
        name: Option<String>,
    },
    /// Workload services on older or deprecated versions (run `registry sync` first to
    /// learn about new upstream tags). Exits 2 when any are found.
    Outdated {
        /// Only the selected workload (--wl or the active one) instead of the whole org.
        #[arg(long)]
        current: bool,
    },
    /// Search the public image catalog (Docker Hub) for images to add, with their logos.
    /// Without a query, lists the official images of --category (or all of them).
    ///
    /// e.g. `ikit registry search postgres`, `ikit registry search --category data`.
    Search {
        query: Option<String>,
        /// Only images that fit this category: app, platform or data.
        #[arg(long)]
        category: Option<Category>,
        /// How many to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// List an image's version tags, newest first: from Docker Hub, GHCR or any registry
    /// (private ones with `ikit registry login`). e.g. `ikit registry tags postgres`.
    Tags {
        /// Image without a tag, e.g. postgres or ghcr.io/acme/orders-api.
        image: String,
        /// Include prerelease tags (e.g. 2.0.0-rc.1).
        #[arg(long)]
        pre: bool,
        /// Only the newest N (default: all).
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Fill in the icon of every service that has none, from the catalog logo of its image
    /// (Docker Hub images only).
    Icons,
    /// Find image tags newer than a service's newest version (and add them with --add).
    Sync {
        name: String,
        /// Add the new versions, copying the newest version's spec.
        #[arg(long)]
        add: bool,
        /// Include prerelease tags (e.g. 2.0.0-rc.1).
        #[arg(long)]
        pre: bool,
    },
    /// Store credentials for a private image registry; `ikit apply` logs the target in
    /// before pulling. The password or token is read from a prompt or IKIT_REGISTRY_PASSWORD.
    Login {
        /// Registry host, e.g. ghcr.io or 123456789012.dkr.ecr.eu-west-1.amazonaws.com.
        host: String,
        #[arg(long, short)]
        username: String,
    },
    /// List stored registry logins.
    Logins,
    /// List the container packages on GHCR that the ghcr.io login can see, private ones
    /// included: its user's, those of every owner of a GHCR image in the registry, and those
    /// of the owners added with `ghcr add-owner`. Needs a classic token with read:packages
    /// (`ikit registry login ghcr.io`).
    Ghcr {
        #[command(subcommand)]
        cmd: Option<GhcrCmd>,
    },
    /// Remove a registry login and its stored password.
    Logout { host: String },
}

#[derive(Debug, Args)]
pub struct AddArgs {
    name: String,
    #[arg(long)]
    category: Category,
    /// First version, e.g. 1.4.2 (16 and 16.4 are expanded to 16.0.0 and 16.4.0).
    #[arg(long, value_parser = parse_version_arg)]
    version: Version,
    /// Image reference, e.g. ghcr.io/acme/orders-api:1.4.2.
    #[arg(long)]
    image: String,
    #[command(flatten)]
    spec: SpecArgs,
    #[arg(long)]
    display_name: Option<String>,
    #[arg(long)]
    description: Option<String>,
    /// Tag for filtering (repeatable).
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long)]
    homepage: Option<String>,
    /// Logo shown next to the service: an image URL (see `ikit registry search`).
    #[arg(long, value_name = "URL")]
    icon: Option<String>,
    /// Don't let ikit set the values it can supply itself (see `ikit registry wire`).
    #[arg(long)]
    no_wire: bool,
    /// Don't read the ports the image declares when no --port is given.
    #[arg(long)]
    no_image_ports: bool,
    /// Don't give it the volumes the image declares (or its built-in's) when no --volume is
    /// given. Without volumes a data service loses its data when its container is recreated.
    #[arg(long)]
    no_image_volumes: bool,
    /// Leave this var asked when wiring (repeatable).
    #[arg(long = "keep", value_name = "VAR")]
    keep: Vec<String>,
}

/// Spec fields that can be given as flags. Anything richer goes through `registry import`.
#[derive(Debug, Args)]
pub struct SpecArgs {
    /// Container port: PORT[:NAME][/udp] (repeatable).
    #[arg(long = "port", value_name = "PORT[:NAME][/udp]", value_parser = parse_port)]
    ports: Vec<Port>,
    /// Container port browsers use (a UI, its API): `ikit open` publishes it and
    /// `service:<name>.public_url` points at it. PORT[:NAME] (repeatable).
    #[arg(long = "public-port", value_name = "PORT[:NAME]", value_parser = parse_public_port)]
    public_ports: Vec<Port>,
    /// Env var: NAME (required) or NAME=DEFAULT (optional) (repeatable).
    #[arg(long = "env", value_name = "NAME[=DEFAULT]")]
    env: Vec<String>,
    /// Required secret env var, stored in the keychain per workload (repeatable).
    #[arg(long = "secret-env", value_name = "NAME")]
    secret_env: Vec<String>,
    /// Volume: NAME:/container/path (repeatable).
    #[arg(long = "volume", value_name = "NAME:/PATH", value_parser = parse_volume)]
    volumes: Vec<Volume>,
    /// Dependency: SERVICE[@CONSTRAINT], e.g. postgres@^16 (repeatable).
    #[arg(long = "depends-on", value_name = "SERVICE[@CONSTRAINT]")]
    depends_on: Vec<Dependency>,
    /// Resource the service needs, created per workload: NAME:API[|API...][:OPTION,...] with
    /// APIs s3, sqs or amqp, e.g. jobs:sqs:visibility_timeout=300,dead_letter=10,
    /// jobs:sqs|amqp (the code speaks either; each workload service picks one) or
    /// assets:s3:versioning; or NAME=SERVICE.RESOURCE to share another service's (repeatable).
    #[arg(long = "need", value_name = "NAME:API[:OPTIONS]", value_parser = parse_need)]
    needs: Vec<Need>,
    /// Env var filled from a reference: NAME[@API]=resource:<name>.<field> (or service:…),
    /// e.g. SQS_QUEUE_URL=resource:jobs.url. With @API it is set only when the resource is
    /// on that API, e.g. AMQP_URL@amqp=resource:jobs.url (repeatable).
    #[arg(long = "env-from", value_name = "NAME[@API]=REFERENCE")]
    env_from: Vec<String>,
    /// Command that replaces the image's, split on whitespace, e.g. "python /app/worker.py".
    /// Arguments containing spaces need `registry import`. With `version set`, "" clears it.
    #[arg(long, value_name = "COMMAND")]
    command: Option<String>,
    /// Containers to run per instance (compose deploy.replicas), e.g. 3 workers on one queue.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    replicas: Option<u32>,
}

#[derive(Debug, Args)]
pub struct SetArgs {
    name: String,
    /// Pass "" to clear.
    #[arg(long)]
    display_name: Option<String>,
    /// Pass "" to clear.
    #[arg(long)]
    description: Option<String>,
    /// Pass "" to clear.
    #[arg(long)]
    owner: Option<String>,
    /// Pass "" to clear.
    #[arg(long)]
    homepage: Option<String>,
    /// Logo URL; pass "" to clear.
    #[arg(long, value_name = "URL")]
    icon: Option<String>,
    #[arg(long)]
    category: Option<Category>,
    /// Replace all tags (repeatable).
    #[arg(long = "tag")]
    tags: Option<Vec<String>>,
    #[arg(long = "add-tag")]
    add_tags: Vec<String>,
    #[arg(long = "remove-tag")]
    remove_tags: Vec<String>,
}

#[derive(Debug, Args)]
pub struct VersionSetArgs {
    name: String,
    #[arg(value_parser = parse_version_arg)]
    version: Version,
    #[arg(long)]
    image: Option<String>,
    /// Image digest, e.g. sha256:...; pass "" to clear.
    #[arg(long)]
    digest: Option<String>,
    /// Release notes; pass "" to clear.
    #[arg(long)]
    notes: Option<String>,
    /// Mark deprecated: hidden from `latest` and ranges, still usable when pinned.
    #[arg(long, conflicts_with = "undeprecate")]
    deprecate: bool,
    /// Clear the deprecation.
    #[arg(long)]
    undeprecate: bool,
    #[command(flatten)]
    spec: SpecArgs,
    #[arg(long = "remove-env", value_name = "NAME")]
    remove_env: Vec<String>,
    #[arg(long = "remove-port", value_name = "PORT")]
    remove_ports: Vec<u16>,
    #[arg(long = "remove-volume", value_name = "NAME")]
    remove_volumes: Vec<String>,
    #[arg(long = "remove-depends-on", value_name = "SERVICE")]
    remove_depends_on: Vec<String>,
    #[arg(long = "remove-need", value_name = "NAME")]
    remove_needs: Vec<String>,
    /// Optional env var without a default: set per workload, or left out (repeatable).
    #[arg(long = "optional-env", value_name = "NAME")]
    optional_env: Vec<String>,
    /// Optional secret env var: set per workload in the keychain, or left out (repeatable).
    #[arg(long = "optional-secret-env", value_name = "NAME")]
    optional_secret_env: Vec<String>,
    /// An env var's description, shown where its value is set; "" clears it (repeatable).
    #[arg(long = "env-description", value_name = "NAME=TEXT")]
    env_descriptions: Vec<String>,
    /// Declare the vars of a .env file: NAME=VALUE becomes optional with that default,
    /// NAME= optional without one. Names also given to --secret-env or
    /// --optional-secret-env are declared secret and their value in the file is ignored:
    /// set it per workload (`ikit svc set --env-file`).
    #[arg(long = "env-file", value_name = "FILE")]
    env_file: Option<std::path::PathBuf>,
    /// Make the env var changes to this version and every later one, so they aren't lost
    /// on the next upgrade. Only env var changes can go with it.
    #[arg(long)]
    onward: bool,
    /// Skip the confirmation when workloads use this version.
    #[arg(long, short)]
    yes: bool,
}

impl SpecArgs {
    fn is_empty(&self) -> bool {
        self.ports.is_empty()
            && self.public_ports.is_empty()
            && self.env.is_empty()
            && self.secret_env.is_empty()
            && self.volumes.is_empty()
            && self.depends_on.is_empty()
            && self.needs.is_empty()
            && self.env_from.is_empty()
            && self.command.is_none()
            && self.replicas.is_none()
    }

    /// `--command` as argv; `Some(vec![])` for "".
    fn command_argv(&self) -> Option<Vec<String>> {
        self.command
            .as_deref()
            .map(|c| c.split_whitespace().map(str::to_owned).collect())
    }

    fn into_spec(self) -> anyhow::Result<ServiceSpec> {
        let command = self.command_argv().unwrap_or_default();
        let replicas = self.replicas;
        let mut env: Vec<EnvVar> = self
            .env
            .into_iter()
            .map(|e| match e.split_once('=') {
                Some((name, default)) => EnvVar {
                    name: name.to_owned(),
                    default: Some(default.to_owned()),
                    ..Default::default()
                },
                None => EnvVar {
                    name: e,
                    required: true,
                    ..Default::default()
                },
            })
            .collect();
        env.extend(self.secret_env.into_iter().map(|name| EnvVar {
            name,
            required: true,
            secret: true,
            ..Default::default()
        }));
        for e in self.env_from {
            let Some((name, reference)) = e.split_once('=') else {
                bail!(
                    "--env-from takes NAME[@API]=REFERENCE, e.g. SQS_QUEUE_URL=resource:jobs.url"
                );
            };
            let (name, when) = match name.split_once('@') {
                Some((name, api)) => (name, Some(api.parse::<ResourceApi>()?)),
                None => (name, None),
            };
            env.push(EnvVar {
                name: name.to_owned(),
                from: Some(reference.to_owned()),
                when,
                ..Default::default()
            });
        }
        Ok(ServiceSpec {
            ports: self.ports.into_iter().chain(self.public_ports).collect(),
            env,
            volumes: self.volumes,
            depends_on: self.depends_on,
            needs: self.needs,
            command,
            replicas,
            ..Default::default()
        })
    }
}

/// The built-in services: ready-made specs to add to the registry.
#[derive(Debug, Subcommand)]
pub enum BuiltinCmd {
    /// List them, and whether each is in the registry already.
    #[command(alias = "ls")]
    List,
    /// Add them to the registry with their healthchecks, volumes and env, e.g.
    /// `ikit registry builtin add postgres valkey`. Ones already there are left as they are.
    Add {
        #[arg(required = true)]
        names: Vec<String>,
    },
}

/// The GitHub users and orgs `ikit registry ghcr` lists besides the login's own user.
#[derive(Debug, Subcommand)]
pub enum GhcrCmd {
    /// List the added owners.
    Owners,
    /// Also list a GitHub user's or org's packages, with the org's one ghcr.io login (its
    /// private ones show when the token can see them).
    AddOwner { owner: String },
    /// Stop listing an added owner's packages.
    RmOwner { owner: String },
}

// Parsed once per run, so variant size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum VersionCmd {
    /// Change an existing version in place: image, digest, notes, or spec entries.
    /// Spec flags add or replace entries by key (env name, port, volume, dependency).
    Set(VersionSetArgs),
    /// Add a version. Without spec flags, the spec is copied from --from or the newest version.
    Add {
        name: String,
        #[arg(value_parser = parse_version_arg)]
        version: Version,
        #[arg(long)]
        image: String,
        #[arg(long)]
        digest: Option<String>,
        #[arg(long)]
        notes: Option<String>,
        /// Version to copy the spec from.
        #[arg(long, value_parser = parse_version_arg)]
        from: Option<Version>,
        #[command(flatten)]
        spec: SpecArgs,
    },
    /// Pin a version to its image's current digest (docker buildx imagetools), so deploys
    /// use `image@sha256:…`. Required for envs in the org's `require_digest_envs`.
    /// A service has one pinned version: the service's other versions are unpinned.
    Pin {
        name: String,
        #[arg(value_parser = parse_version_arg)]
        version: Version,
    },
    /// Mark a version deprecated: hidden from `latest` and ranges, still usable when pinned.
    Deprecate {
        name: String,
        #[arg(value_parser = parse_version_arg)]
        version: Version,
        /// Clear the deprecation instead.
        #[arg(long)]
        undo: bool,
    },
    /// Remove a version (refused while workloads use it).
    #[command(alias = "remove")]
    Rm {
        name: String,
        #[arg(value_parser = parse_version_arg)]
        version: Version,
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove all but the newest N versions of a service, skipping versions any workload
    /// runs (so a rollback target stays as long as something uses it). For services that
    /// get a version per release from `ikit svc deploy`.
    Prune {
        name: String,
        /// How many of the newest versions to keep.
        #[arg(long, default_value_t = 10)]
        keep: usize,
        /// Only list what would be removed.
        #[arg(long)]
        dry_run: bool,
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn run(ctx: &Ctx, cmd: RegistryCmd) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    match cmd {
        RegistryCmd::List { category, tag } => {
            let entries = app.registry_list(&RegistryFilter { category, tag }).await?;
            if ctx.output == Output::Json {
                return print_json(&entries);
            }
            if entries.is_empty() {
                println!("No registry services match.");
                return Ok(());
            }
            let mut t = table(&[
                "NAME",
                "CATEGORY",
                "LATEST",
                "VERSIONS",
                "TAGS",
                "DESCRIPTION",
            ]);
            for e in &entries {
                t.add_row(vec![
                    e.service.name.clone(),
                    e.service.category.to_string(),
                    e.latest().map_or("-".to_owned(), |v| v.version.to_string()),
                    e.versions.len().to_string(),
                    e.service.tags.join(", "),
                    e.service.description.clone().unwrap_or_default(),
                ]);
            }
            println!("{t}");
        }
        RegistryCmd::Show { name } => render_entry(ctx, &app.registry_show(&name).await?)?,
        RegistryCmd::Add(args) => {
            warn_moving_tag(&args.image);
            let (name, no_wire, keep) = (args.name.clone(), args.no_wire, args.keep.clone());
            let mut spec = args.spec.into_spec()?;
            // What the image declares, unless given: its ports (without one nothing can reach
            // it) and its volumes (named, so the data outlives the container).
            let want_ports = spec.ports.is_empty() && !args.no_image_ports;
            let want_volumes = spec.volumes.is_empty() && !args.no_image_volumes;
            let inspect = if want_ports || want_volumes {
                Some(app.registry_image_inspect(&args.image).await)
            } else {
                None
            };
            if want_ports {
                match inspect.as_ref() {
                    Some(Ok(json)) => {
                        let ports = ikit_app::image_ports(json, &spec.env);
                        if !ports.is_empty() && ctx.output != Output::Json {
                            let list: Vec<String> =
                                ports.iter().map(|p| p.container.to_string()).collect();
                            eprintln!("Ports from the image: {}", list.join(", "));
                        }
                        spec.ports = ports;
                    }
                    Some(Err(e)) => warn(format!(
                        "couldn't read the image's ports ({e}); add them with `ikit registry version set {} {} --port <port>`",
                        args.name, args.version
                    )),
                    None => {}
                }
            }
            if want_volumes {
                let json = inspect.as_ref().and_then(|r| r.as_ref().ok());
                spec.volumes = ikit_app::default_volumes(&args.image, json);
                if !spec.volumes.is_empty() && ctx.output != Output::Json {
                    let list: Vec<String> = spec
                        .volumes
                        .iter()
                        .map(|v| format!("{}:{}", v.name, v.path))
                        .collect();
                    eprintln!("Volumes: {}", list.join(", "));
                }
            }
            if args.category == Category::Data && spec.volumes.is_empty() {
                warn(format!(
                    "{} is a data service without a volume: its data is lost when its container is recreated; add one with `ikit registry version set {} {} --volume NAME:/PATH`",
                    args.name, args.name, args.version
                ));
            }
            let def = ServiceDef {
                name: args.name,
                display_name: args.display_name,
                description: args.description,
                category: args.category,
                tags: args.tags,
                owner: args.owner,
                homepage: args.homepage,
                icon: args.icon.filter(|i| !i.is_empty()),
                versions: vec![VersionDef::new(args.version, args.image, spec)],
            };
            app.registry_add(def).await?;
            if !no_wire {
                let r = app.registry_wire(&name, &keep, false).await?;
                if ctx.output != Output::Json && (!r.set.is_empty() || !r.hints.is_empty()) {
                    eprintln!("{}", wire_text(&r));
                }
                // Services added before this one (their database, cache or broker) get wired too.
                for r in app.registry_wire_dependents(&name).await? {
                    if ctx.output != Output::Json {
                        eprintln!("{}", wire_text(&r));
                    }
                }
            }
            render_entry(ctx, &app.registry_show(&name).await?)?;
        }
        RegistryCmd::Wire {
            names,
            all,
            keep,
            include,
            unkeep,
            dry_run,
            yes,
        } => {
            let names = if all {
                app.registry_list(&RegistryFilter::default())
                    .await?
                    .into_iter()
                    .map(|e| e.service.name)
                    .collect()
            } else {
                names
            };
            let mut plans = Vec::new();
            for n in &names {
                plans.push(
                    app.registry_wire_including(n, &keep, &include, &unkeep, true)
                        .await?,
                );
            }
            let changing: Vec<String> = plans
                .iter()
                .filter(|r| !r.versions.is_empty())
                .map(|r| r.service.clone())
                .collect();
            if ctx.output != Output::Json {
                for r in &plans {
                    println!("{}", wire_text(r));
                }
                if changing.is_empty() {
                    println!("Nothing to change.");
                }
            }
            let apply = !dry_run
                && !changing.is_empty()
                && (ctx.output == Output::Json
                    || ctx.confirm(&format!("Change {} in place?", changing.join(", ")), yes)?);
            let mut reports = Vec::new();
            for r in plans {
                reports.push(if apply && !r.versions.is_empty() {
                    app.registry_wire_including(&r.service, &keep, &include, &unkeep, false)
                        .await?
                } else {
                    r
                });
            }
            if ctx.output == Output::Json {
                return print_json(&reports);
            }
            if apply {
                for r in &reports {
                    if !r.affected.is_empty() {
                        println!("{}: rewrote {}", r.service, r.affected.join(", "));
                    }
                    if r.script_added {
                        println!(
                            "Added the create-service-dbs script: it creates each service's database before it starts."
                        );
                    }
                }
                println!("Done: {}.", changing.join(", "));
            }
        }
        RegistryCmd::Version(VersionCmd::Add {
            name,
            version,
            image,
            digest,
            notes,
            from,
            spec,
        }) => {
            warn_moving_tag(&image);
            if from.is_some() && !spec.is_empty() {
                bail!("pass either --from or spec flags, not both");
            }
            let spec = (!spec.is_empty()).then(|| spec.into_spec()).transpose()?;
            let req = AddVersion {
                version,
                image,
                digest,
                release_notes: notes,
                spec,
                copy_from: from,
            };
            let added = app.registry_version_add(&name, req).await?;
            if ctx.output == Output::Json {
                return print_json(&added);
            }
            println!("Added {name}@{} ({}).", added.version, added.image);
        }
        RegistryCmd::Version(VersionCmd::Deprecate {
            name,
            version,
            undo,
        }) => {
            app.registry_deprecate(&name, &version, !undo).await?;
            if ctx.output == Output::Table {
                let state = if undo {
                    "no longer deprecated"
                } else {
                    "deprecated"
                };
                println!("{name}@{version} is {state}.");
            }
        }
        RegistryCmd::Version(VersionCmd::Rm { name, version, yes }) => {
            if ctx.confirm(&format!("Remove {name}@{version} from the registry?"), yes)? {
                app.registry_version_remove(&name, &version).await?;
                if ctx.output == Output::Table {
                    println!("Removed {name}@{version}.");
                }
            }
        }
        RegistryCmd::Version(VersionCmd::Prune {
            name,
            keep,
            dry_run,
            yes,
        }) => {
            let (candidates, _) = app.registry_version_prune(&name, keep, true).await?;
            if candidates.is_empty() {
                if ctx.output == Output::Json {
                    return print_json(&serde_json::json!({ "removed": [], "dry_run": dry_run }));
                }
                println!("Nothing to prune: {name} has at most {keep} unused old versions.");
                return Ok(());
            }
            let list = candidates
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            if dry_run {
                if ctx.output == Output::Json {
                    return print_json(
                        &serde_json::json!({ "removed": candidates, "dry_run": true }),
                    );
                }
                println!("Would remove {name}@{{{list}}}.");
                return Ok(());
            }
            if !ctx.confirm(&format!("Remove {name}@{{{list}}} from the registry?"), yes)? {
                return Ok(());
            }
            let (removed, in_use) = app.registry_version_prune(&name, keep, false).await?;
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({ "removed": removed, "in_use": in_use }));
            }
            println!("Removed {} version(s) of {name}.", removed.len());
            if !in_use.is_empty() {
                let kept: Vec<String> = in_use.iter().map(ToString::to_string).collect();
                println!("Kept {} (in use).", kept.join(", "));
            }
        }
        RegistryCmd::Set(args) => {
            let changes = ServiceChanges {
                display_name: clearable(args.display_name),
                description: clearable(args.description),
                owner: clearable(args.owner),
                homepage: clearable(args.homepage),
                icon: clearable(args.icon),
                category: args.category,
                tags: args.tags,
                add_tags: args.add_tags,
                remove_tags: args.remove_tags,
            };
            render_entry(ctx, &app.registry_update(&args.name, changes).await?)?;
        }
        RegistryCmd::Version(VersionCmd::Set(args)) => {
            let VersionSetArgs {
                name,
                version,
                image,
                digest,
                notes,
                deprecate,
                undeprecate,
                spec,
                remove_env,
                remove_ports,
                remove_volumes,
                remove_depends_on,
                remove_needs,
                optional_env,
                optional_secret_env,
                env_descriptions,
                env_file,
                onward,
                yes,
            } = args;
            if let Some(image) = &image {
                warn_moving_tag(image);
            }
            let users: Vec<String> = app
                .registry_usage(&name)
                .await?
                .into_iter()
                .filter(|u| u.version == version || (onward && u.version > version))
                .map(|u| format!("{}/{} ({})", u.workload, u.service, u.version))
                .collect();
            if !users.is_empty()
                && !ctx.confirm(
                    &format!(
                        "{name}@{version}{} is used by {}. Change it in place?",
                        if onward { " and later" } else { "" },
                        users.join(", ")
                    ),
                    yes,
                )?
            {
                return Ok(());
            }
            let command = spec.command_argv();
            let replicas = spec.replicas.map(Some);
            let secret_names: Vec<String> = spec
                .secret_env
                .iter()
                .chain(&optional_secret_env)
                .cloned()
                .collect();
            let mut spec = spec.into_spec()?;
            if let Some(file) = &env_file {
                let text = fs::read_to_string(file)
                    .with_context(|| format!("reading {}", file.display()))?;
                let pairs = ikit_core::dotenv::parse(&text)
                    .with_context(|| format!("reading {}", file.display()))?;
                for (n, value) in pairs {
                    if secret_names.contains(&n) || spec.env.iter().any(|e| e.name == n) {
                        continue;
                    }
                    spec.env.push(EnvVar {
                        name: n,
                        default: (!value.is_empty()).then_some(value),
                        ..Default::default()
                    });
                }
            }
            spec.env.extend(optional_env.into_iter().map(|name| EnvVar {
                name,
                ..Default::default()
            }));
            spec.env
                .extend(optional_secret_env.into_iter().map(|name| EnvVar {
                    name,
                    secret: true,
                    ..Default::default()
                }));
            let mut descriptions = std::collections::BTreeMap::new();
            for d in env_descriptions {
                let Some((n, text)) = d.split_once('=') else {
                    bail!(
                        "--env-description takes NAME=TEXT, e.g. LOG_LEVEL=\"trace, debug, info\""
                    );
                };
                descriptions.insert(n.trim().to_owned(), text.to_owned());
            }
            let changes = VersionChanges {
                command,
                replicas,
                image,
                digest: clearable(digest),
                release_notes: clearable(notes),
                deprecated: (deprecate || undeprecate).then_some(deprecate),
                ports: spec.ports,
                env: spec.env,
                volumes: spec.volumes,
                depends_on: spec.depends_on,
                needs: spec.needs,
                remove_ports,
                remove_env,
                keep: vec![],
                remove_volumes,
                remove_depends_on,
                remove_needs,
                env_descriptions: descriptions,
            };
            let updates = if onward {
                app.registry_env_update(&name, &version, changes, true)
                    .await?
            } else {
                vec![
                    app.registry_version_update(&name, &version, changes)
                        .await?,
                ]
            };
            if ctx.output == Output::Json {
                return if onward {
                    print_json(&updates)
                } else {
                    print_json(&updates[0])
                };
            }
            let affected: Vec<&str> = updates
                .iter()
                .flat_map(|u| u.affected.iter().map(String::as_str))
                .collect();
            let versions: Vec<String> = updates
                .iter()
                .map(|u| u.version.version.to_string())
                .collect();
            println!("Updated {name}@{}.", versions.join(", "));
            if !affected.is_empty() {
                println!("Specs rewritten for: {}.", affected.join(", "));
            }
            render_entry(ctx, &app.registry_show(&name).await?)?;
        }
        RegistryCmd::Rm { name, yes } => {
            if ctx.confirm(
                &format!("Remove registry service {name} and all its versions?"),
                yes,
            )? {
                app.registry_remove(&name).await?;
                if ctx.output == Output::Table {
                    println!("Removed {name}.");
                }
            }
        }
        RegistryCmd::Import { file, replace } => {
            let yaml =
                fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
            let registry: RegistryFile = serde_yaml_ng::from_str(&yaml)
                .with_context(|| format!("parsing {}", file.display()))?;
            for s in &registry.services {
                for v in &s.versions {
                    if is_moving_tag(&v.image) {
                        warn(format!(
                            "{}@{} uses a moving image tag ({})",
                            s.name, v.version, v.image
                        ));
                    }
                }
            }
            let mode = if replace {
                ImportMode::Replace
            } else {
                ImportMode::Merge
            };
            let report = app.registry_import(&registry, mode).await?;
            render_import(ctx, &report)?;
        }
        RegistryCmd::Export { file } => {
            let yaml = serde_yaml_ng::to_string(&app.registry_export().await?)?;
            match file {
                Some(path) => {
                    fs::write(&path, yaml)
                        .with_context(|| format!("writing {}", path.display()))?;
                    eprintln!("Wrote {}.", path.display());
                }
                None => print!("{yaml}"),
            }
        }
        RegistryCmd::Version(VersionCmd::Pin { name, version }) => {
            let digest = app.registry_pin(&name, &version).await?;
            // One pinned version per service: pinning this one unpins the rest.
            let unpinned = app.registry_unpin_others(&name, &version).await?;
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({
                    "service": name,
                    "version": version,
                    "digest": digest,
                    "unpinned": unpinned,
                }));
            }
            println!("Pinned {name}@{version} to {digest}.");
            if !unpinned.is_empty() {
                let list: Vec<String> = unpinned.iter().map(ToString::to_string).collect();
                println!("Unpinned {name} {}.", list.join(", "));
            }
        }
        RegistryCmd::Search {
            query,
            category,
            limit,
        } => {
            let found = app
                .catalog_search(query.as_deref().unwrap_or(""), category, limit)
                .await?;
            if ctx.output == Output::Json {
                return print_json(&found);
            }
            if found.is_empty() {
                println!("Nothing found.");
                return Ok(());
            }
            let mut t = table(&["IMAGE", "CATEGORY", "STARS", "", "DESCRIPTION"]);
            for i in &found {
                let badge = if i.official {
                    "official"
                } else if i.verified {
                    "verified"
                } else {
                    ""
                };
                t.add_row(vec![
                    i.image.clone(),
                    i.category.to_string(),
                    i.stars.to_string(),
                    badge.to_owned(),
                    i.description.clone(),
                ]);
            }
            println!("{t}");
            println!("See its versions with `ikit registry tags <image>`.");
        }
        RegistryCmd::Tags { image, pre, limit } => {
            let tags = app.image_tags(&image, pre, limit).await?;
            if ctx.output == Output::Json {
                return print_json(&tags);
            }
            if tags.is_empty() {
                println!("{image} has no version tags.");
                return Ok(());
            }
            let mut t = table(&["VERSION", "IMAGE"]);
            for tag in &tags {
                t.add_row(vec![tag.version.to_string(), tag.image.clone()]);
            }
            println!("{t}");
        }
        RegistryCmd::Icons => {
            let set = app.registry_fill_icons().await?;
            if ctx.output == Output::Json {
                return print_json(&set);
            }
            if set.is_empty() {
                println!("No new icons: services without one have no Docker Hub logo.");
            }
            for (name, icon) in &set {
                println!("{name}: {icon}");
            }
        }
        RegistryCmd::Sync { name, add, pre } => {
            let report = app.registry_sync(&name, add, pre).await?;
            if ctx.output == Output::Json {
                return print_json(&report);
            }
            println!("{}: {} tags.", report.repository, report.tags_seen);
            if report.new_versions.is_empty() {
                println!("No versions newer than the registry's.");
            }
            for (v, image) in &report.new_versions {
                let mark = if report.added { "added" } else { "new" };
                println!("  {mark:<6} {v:<12} {image}");
            }
            if !report.added && !report.new_versions.is_empty() {
                println!("Add them with `ikit registry sync {name} --add`.");
            }
        }
        RegistryCmd::Login { host, username } => {
            let password = match std::env::var("IKIT_REGISTRY_PASSWORD") {
                Ok(p) => p,
                Err(_) if ctx.interactive => {
                    inquire::Password::new(&format!("Password or token for {host}:"))
                        .with_display_mode(inquire::PasswordDisplayMode::Masked)
                        .without_confirmation()
                        .prompt()?
                }
                Err(_) => bail!("set IKIT_REGISTRY_PASSWORD or run interactively"),
            };
            let login = app.registry_login(&host, &username, &password).await?;
            if ctx.output == Output::Json {
                return print_json(&login);
            }
            println!(
                "Stored login for {host} as {username}; `ikit apply` will use it for {host} images."
            );
        }
        RegistryCmd::Logins => {
            let logins = app.registry_logins().await?;
            if ctx.output == Output::Json {
                return print_json(&logins);
            }
            if logins.is_empty() {
                println!(
                    "No registry logins. Add one with `ikit registry login <host> --username <user>`."
                );
                return Ok(());
            }
            let mut t = table(&["HOST", "USERNAME", "ADDED"]);
            for l in &logins {
                t.add_row(vec![
                    l.host.clone(),
                    l.username.clone(),
                    l.created_at.format("%Y-%m-%d %H:%M").to_string(),
                ]);
            }
            println!("{t}");
        }
        RegistryCmd::Builtin(BuiltinCmd::List) => {
            let have: Vec<String> = app
                .registry_list(&RegistryFilter::default())
                .await?
                .into_iter()
                .map(|e| e.service.name)
                .collect();
            let rows: Vec<serde_json::Value> = app
                .registry_builtins()
                .into_iter()
                .map(|s| {
                    let newest = s.versions.iter().max_by(|a, b| a.version.cmp(&b.version));
                    serde_json::json!({
                        "name": s.name,
                        "display_name": s.display_name,
                        "description": s.description,
                        "category": s.category,
                        "icon": s.icon,
                        "version": newest.map(|v| v.version.to_string()),
                        "image": newest.map(|v| v.image.clone()),
                        "in_registry": have.contains(&s.name),
                    })
                })
                .collect();
            if ctx.output == Output::Json {
                return print_json(&rows);
            }
            let mut t = table(&["NAME", "CATEGORY", "NEWEST", "IN REGISTRY", "DESCRIPTION"]);
            for r in &rows {
                t.add_row(vec![
                    r["name"].as_str().unwrap_or("").to_owned(),
                    r["category"].as_str().unwrap_or("").to_owned(),
                    r["image"].as_str().unwrap_or("").to_owned(),
                    if r["in_registry"] == true { "yes" } else { "" }.to_owned(),
                    r["description"].as_str().unwrap_or("").to_owned(),
                ]);
            }
            println!("{t}");
        }
        RegistryCmd::Builtin(BuiltinCmd::Add { names }) => {
            let report = app.registry_add_builtins(&names).await?;
            if ctx.output == Output::Json {
                return print_json(&report);
            }
            if report.versions_added.is_empty() {
                println!("Already in the registry: {}.", names.join(", "));
            } else {
                println!("Added {}.", report.versions_added.join(", "));
            }
        }
        RegistryCmd::Ghcr {
            cmd: Some(GhcrCmd::Owners),
        } => {
            let owners = app.ghcr_owners().await?;
            if ctx.output == Output::Json {
                return print_json(&owners);
            }
            if owners.is_empty() {
                println!(
                    "No added GHCR owners. Add one with `ikit registry ghcr add-owner <owner>`."
                );
            }
            for o in &owners {
                println!("{o}");
            }
        }
        RegistryCmd::Ghcr {
            cmd: Some(GhcrCmd::AddOwner { owner }),
        } => {
            let (owner, added) = app.ghcr_add_owner(&owner).await?;
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({ "owner": owner, "added": added }));
            }
            if added {
                println!("`ikit registry ghcr` now lists {owner}'s packages too.");
            } else {
                println!("{owner} is already listed.");
            }
        }
        RegistryCmd::Ghcr {
            cmd: Some(GhcrCmd::RmOwner { owner }),
        } => {
            let owner = app.ghcr_remove_owner(&owner).await?;
            if ctx.output == Output::Table {
                println!(
                    "Stopped listing {owner}'s packages (still shown if a registry image or the login is theirs)."
                );
            }
        }
        RegistryCmd::Ghcr { cmd: None } => {
            let report = app.ghcr_packages().await?;
            if ctx.output == Output::Json {
                return print_json(&report);
            }
            for p in &report.problems {
                eprintln!("warning: {p}");
            }
            if report.packages.is_empty() {
                if report.problems.is_empty() {
                    println!(
                        "No GHCR packages. Log in with `ikit registry login ghcr.io` to see yours."
                    );
                }
                return Ok(());
            }
            let mut t = table(&["IMAGE", "VISIBILITY", "UPDATED", "SERVICE"]);
            for p in &report.packages {
                t.add_row(vec![
                    p.image.clone(),
                    p.visibility.clone(),
                    p.updated_at
                        .as_deref()
                        .unwrap_or("")
                        .chars()
                        .take(10)
                        .collect(),
                    p.service.clone().unwrap_or_else(|| "-".into()),
                ]);
            }
            println!("{t}");
            println!("Add one with `ikit registry tags <image>`, then `ikit registry add`.");
        }
        RegistryCmd::Logout { host } => {
            app.registry_logout(&host).await?;
            if ctx.output == Output::Table {
                println!("Removed the login for {host}.");
            }
        }
        RegistryCmd::Outdated { current } => {
            let wl = if current {
                Some(app.resolve_workload_name(ctx.wl.as_deref())?)
            } else {
                ctx.wl.clone()
            };
            let outdated = app.registry_outdated(wl.as_deref()).await?;
            if ctx.output == Output::Json {
                print_json(&outdated)?;
            } else if outdated.is_empty() {
                println!("Every workload service is on the newest registry version.");
            } else {
                let mut t = table(&[
                    "WORKLOAD",
                    "SERVICE",
                    "CONSTRAINT",
                    "CURRENT",
                    "WANTED",
                    "LATEST",
                ]);
                let show = |v: &Option<semver::Version>| {
                    v.as_ref()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into())
                };
                for o in &outdated {
                    let mut current = o.current.to_string();
                    if o.deprecated {
                        current.push_str(" (deprecated)");
                    }
                    t.add_row(vec![
                        o.workload.clone(),
                        o.service.clone(),
                        o.constraint.to_string(),
                        current,
                        show(&o.wanted),
                        show(&o.latest),
                    ]);
                }
                println!("{t}");
                println!(
                    "`ikit svc upgrade <service>` moves to WANTED; `--to <version>` to LATEST."
                );
            }
            if !outdated.is_empty() {
                std::process::exit(2);
            }
        }
        RegistryCmd::EnvHistory {
            name,
            var,
            image_only,
            limit,
        } => {
            app.registry_show(&name).await?;
            let rows = app
                .env_history(&ikit_core::env_history::EnvHistoryQuery {
                    registry: Some(&name),
                    image_only,
                    name: var.as_deref(),
                    limit,
                    ..Default::default()
                })
                .await?;
            if ctx.output == Output::Json {
                return print_json(&rows);
            }
            if rows.is_empty() {
                println!("No env changes recorded for {name}.");
                return Ok(());
            }
            let mut t = table(&["ID", "When", "Who", "Where", "Var", "Change"]);
            for r in &rows {
                let place = match (&r.workload, &r.service) {
                    (Some(w), Some(s)) => format!("{w}/{s}"),
                    _ => format!("image {}", r.version),
                };
                t.add_row(vec![
                    r.id.to_string(),
                    r.at.format("%Y-%m-%d %H:%M").to_string(),
                    r.actor.clone(),
                    place,
                    r.name.clone(),
                    super::service::describe_change(r),
                ]);
            }
            println!("{t}");
        }
        RegistryCmd::EnvCompare { name, differences } => {
            let mut c = app.env_compare(&name).await?;
            if differences {
                c.rows.retain(|r| r.differs);
            }
            if ctx.output == Output::Json {
                return print_json(&c);
            }
            if c.columns.is_empty() {
                println!("No environment runs {name}.");
                return Ok(());
            }
            let heads: Vec<String> = std::iter::once("Var".to_owned())
                .chain(c.columns.iter().map(|col| {
                    format!(
                        "{} ({})\n{} {}",
                        col.env, col.workload, col.service, col.version
                    )
                }))
                .chain(std::iter::once(String::new()))
                .collect();
            let refs: Vec<&str> = heads.iter().map(String::as_str).collect();
            let mut t = table(&refs);
            for r in &c.rows {
                let mut row = vec![r.name.clone()];
                row.extend(r.cells.iter().map(|cell| match (cell.source, &cell.value) {
                    ("set", Some(v)) => v.clone(),
                    ("default", Some(v)) => format!("{v} (default)"),
                    ("from", Some(v)) => format!("from {v}"),
                    ("secret-set", _) => "set (secret)".to_owned(),
                    ("generated", _) => "generated at deploy".to_owned(),
                    ("undeclared", _) => "not declared".to_owned(),
                    _ => "—".to_owned(),
                }));
                row.push(if r.differs {
                    "differs".into()
                } else {
                    String::new()
                });
                t.add_row(row);
            }
            println!("{t}");
        }
        RegistryCmd::Usage { name } => {
            let usage = match &name {
                Some(name) => {
                    app.registry_show(name).await?;
                    app.registry_usage(name).await?
                }
                None => app.registry_usage_all().await?,
            };
            if ctx.output == Output::Json {
                return print_json(&usage);
            }
            if usage.is_empty() {
                match &name {
                    Some(name) => println!("No workload uses {name}."),
                    None => println!("No workload uses a registry service."),
                }
                return Ok(());
            }
            let mut t = table(&["REGISTRY", "WORKLOAD", "SERVICE", "VERSION"]);
            for u in &usage {
                t.add_row(vec![
                    u.registry.clone(),
                    u.workload.clone(),
                    u.service.clone(),
                    u.version.to_string(),
                ]);
            }
            println!("{t}");
        }
    }
    Ok(())
}

/// An empty string clears an optional field.
fn clearable(value: Option<String>) -> Option<Option<String>> {
    value.map(|v| (!v.is_empty()).then_some(v))
}

fn warn_moving_tag(image: &str) {
    if is_moving_tag(image) {
        warn(format!(
            "{image} uses a moving tag; pin a version tag or digest (prod workloads will require one)"
        ));
    }
}

/// One service's wiring, for people: what ikit sets and what is still asked.
fn wire_text(r: &ikit_app::WireReport) -> String {
    let mut out = format!("{}:", r.service);
    if r.set.is_empty() {
        out.push_str(" nothing ikit can set");
    }
    for w in &r.set {
        out.push_str(&format!("\n  ikit sets {}: {}", w.name, w.how));
    }
    if !r.asked.is_empty() {
        out.push_str(&format!("\n  still asked: {}", r.asked.join(", ")));
    }
    if !r.kept.is_empty() {
        out.push_str(&format!("\n  left alone (--keep): {}", r.kept.join(", ")));
    }
    for h in &r.hints {
        out.push_str(&format!("\n  hint: {h}"));
    }
    out
}

fn render_entry(ctx: &Ctx, e: &RegistryEntry) -> anyhow::Result<()> {
    if ctx.output == Output::Json {
        return print_json(e);
    }
    let s = &e.service;
    let mut t = table(&[]);
    t.add_row(vec!["name".to_owned(), s.name.clone()]);
    for (k, v) in [
        ("display name", &s.display_name),
        ("description", &s.description),
        ("owner", &s.owner),
        ("homepage", &s.homepage),
        ("icon", &s.icon),
    ] {
        if let Some(v) = v {
            t.add_row(vec![k.to_owned(), v.clone()]);
        }
    }
    t.add_row(vec!["category".to_owned(), s.category.to_string()]);
    if !s.tags.is_empty() {
        t.add_row(vec!["tags".to_owned(), s.tags.join(", ")]);
    }
    t.add_row(vec!["source".to_owned(), s.source.to_string()]);
    println!("{t}");

    let with_needs = e.versions.iter().any(|v| !v.spec.needs.is_empty());
    let mut headers = vec!["VERSION", "IMAGE", "PORTS", "ENV", "DEPENDS ON", "STATUS"];
    if with_needs {
        headers.insert(5, "NEEDS");
    }
    let mut t = table(&headers);
    for v in &e.versions {
        let ports: Vec<String> = v
            .spec
            .ports
            .iter()
            .map(|p| match &p.name {
                Some(n) => format!("{}:{n}", p.container),
                None => p.container.to_string(),
            })
            .collect();
        let env: Vec<String> = v
            .spec
            .env
            .iter()
            .map(|e| {
                let mut s = e.name.clone();
                if let Some(from) = &e.from {
                    s.push_str(&format!(" ← {from}"));
                } else if e.secret {
                    s.push_str(" (secret)");
                } else if let Some(d) = &e.default {
                    s.push_str(&format!("={d}"));
                } else if e.required {
                    s.push_str(" (required)");
                }
                s
            })
            .collect();
        let deps: Vec<String> = v.spec.depends_on.iter().map(ToString::to_string).collect();
        let mut image = v.image.clone();
        if !v.spec.command.is_empty() {
            image.push_str(&format!("\ncommand: {}", v.spec.command.join(" ")));
        }
        if let Some(n) = v.spec.replicas {
            image.push_str(&format!("\nreplicas: {n}"));
        }
        let mut row = vec![
            v.version.to_string(),
            image,
            ports.join("\n"),
            env.join("\n"),
            deps.join("\n"),
            if v.deprecated { "deprecated" } else { "" }.to_owned(),
        ];
        if with_needs {
            let needs: Vec<String> = v
                .spec
                .needs
                .iter()
                .map(|n| match &n.uses {
                    Some(u) => format!("{} = {u}", n.name),
                    None => format!("{} ({})", n.name, n.apis_label()),
                })
                .collect();
            row.insert(5, needs.join("\n"));
        }
        t.add_row(row);
    }
    println!("{t}");
    Ok(())
}

fn render_import(ctx: &Ctx, r: &ImportReport) -> anyhow::Result<()> {
    if ctx.output == Output::Json {
        return print_json(r);
    }
    let rows = [
        ("services added", &r.services_added),
        ("services updated", &r.services_updated),
        ("services removed", &r.services_removed),
        ("versions added", &r.versions_added),
        ("versions updated", &r.versions_updated),
        ("versions removed", &r.versions_removed),
        ("kept (in use)", &r.kept_in_use),
    ];
    if rows.iter().all(|(_, v)| v.is_empty()) {
        println!("Registry already up to date.");
        return Ok(());
    }
    let mut t = table(&["CHANGE", "COUNT", "ENTRIES"]);
    for (label, items) in rows.iter().filter(|(_, v)| !v.is_empty()) {
        t.add_row(vec![
            label.to_string(),
            items.len().to_string(),
            items.join(", "),
        ]);
    }
    println!("{t}");
    Ok(())
}

fn parse_version_arg(s: &str) -> Result<Version, String> {
    parse_version(s).map_err(|e| e.to_string())
}

fn parse_port(s: &str) -> Result<Port, String> {
    let (rest, protocol) = match s.rsplit_once('/') {
        Some((r, "udp")) => (r, Protocol::Udp),
        Some((r, "tcp")) => (r, Protocol::Tcp),
        Some((_, p)) => return Err(format!("unknown protocol `{p}` (tcp or udp)")),
        None => (s, Protocol::Tcp),
    };
    let (port, name) = match rest.split_once(':') {
        Some((p, n)) => (p, Some(n.to_owned())),
        None => (rest, None),
    };
    let container = port.parse().map_err(|_| format!("invalid port `{port}`"))?;
    Ok(Port {
        container,
        name,
        protocol,
        public: false,
    })
}

fn parse_public_port(s: &str) -> Result<Port, String> {
    Ok(Port {
        public: true,
        ..parse_port(s)?
    })
}

/// `NAME:API[:OPTION,...]` or `NAME=SERVICE.RESOURCE`.
fn parse_need(s: &str) -> Result<Need, String> {
    // Options contain `=` too, so the `:` after the name decides the form.
    let shared = s.split_once('=').filter(|(name, _)| !name.contains(':'));
    if let Some((name, uses)) = shared {
        let need = Need {
            name: name.to_owned(),
            kind: None,
            api: None,
            apis: Vec::new(),
            uses: Some(uses.to_owned()),
            options: NeedOptions::default(),
        };
        need.validate()?;
        return Ok(need);
    }
    let mut parts = s.splitn(3, ':');
    let name = parts.next().unwrap_or_default();
    let apis = parts
        .next()
        .ok_or("expected NAME:API[|API...][:OPTIONS] or NAME=SERVICE.RESOURCE")?
        .split('|')
        .map(|a| a.parse::<ResourceApi>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut options = NeedOptions::default();
    for opt in parts
        .next()
        .unwrap_or_default()
        .split(',')
        .filter(|o| !o.is_empty())
    {
        let (key, value) = opt.split_once('=').unwrap_or((opt, ""));
        let number = || {
            value
                .parse::<u32>()
                .map_err(|_| format!("option {key} takes a number, e.g. {key}=300"))
        };
        match key {
            "visibility_timeout" => options.visibility_timeout = Some(number()?),
            "retention" => options.retention = Some(number()?),
            "dead_letter" => {
                options.dead_letter = Some(ikit_core::resource::DeadLetter {
                    max_receive: number()?,
                })
            }
            "versioning" => options.versioning = true,
            _ => {
                return Err(format!(
                    "unknown option `{key}` (visibility_timeout, retention, dead_letter, versioning)"
                ));
            }
        }
    }
    let need = Need::own(name, apis, options);
    need.validate()?;
    Ok(need)
}

fn parse_volume(s: &str) -> Result<Volume, String> {
    let (name, path) = s.split_once(':').ok_or("expected NAME:/PATH")?;
    Ok(Volume {
        name: name.to_owned(),
        path: path.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_needs() {
        let n = parse_need("jobs:sqs:visibility_timeout=300,dead_letter=10").unwrap();
        assert_eq!(n.api, Some(ResourceApi::Sqs));
        assert_eq!(n.options.visibility_timeout, Some(300));
        assert_eq!(n.options.dead_letter.unwrap().max_receive, 10);
        let n = parse_need("assets:s3:versioning").unwrap();
        assert!(n.options.versioning);
        let n = parse_need("jobs:sqs|amqp:dead_letter=3").unwrap();
        assert_eq!(n.apis, [ResourceApi::Sqs, ResourceApi::Amqp]);
        assert_eq!(n.api, None);
        let n = parse_need("jobs=simulation-service.jobs").unwrap();
        assert_eq!(n.uses.as_deref(), Some("simulation-service.jobs"));
        for bad in [
            "jobs",
            "jobs:kafka",
            "jobs:sqs|s3",
            "jobs:sqs|kafka",
            "assets:s3:dead_letter=3",
            "jobs:sqs:retention=x",
            "jobs=nodot",
        ] {
            assert!(parse_need(bad).is_err(), "{bad}");
        }
    }
}
