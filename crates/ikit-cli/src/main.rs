use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::Duration;

use clap::{ArgAction, Parser, Subcommand};
use tracing_subscriber::EnvFilter;

/// `0.3.0 (39dd536, built 2026-12-03 14:02 UTC)`: the release and the build, so two
/// binaries from different commits are told apart.
const BUILD: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("IKIT_BUILD_COMMIT"),
    ", built ",
    env!("IKIT_BUILD_DATE"),
    ")"
);

mod access;
mod cmd;
mod output;

use access::Access;
use ikit_app::SyncOutcome;
use output::Output;

#[derive(Debug, Parser)]
#[command(
    name = "ikit",
    version = BUILD,
    about = "Create, update, destroy and manage infrastructure components"
)]
struct Cli {
    /// ikit home directory holding the orgs and context.yaml.
    #[arg(long, global = true, env = "IKIT_HOME", value_name = "DIR")]
    home: Option<PathBuf>,

    /// Org to act on (default: the one selected with `ikit org use`).
    #[arg(long, global = true, env = "IKIT_ORG", value_name = "NAME")]
    org: Option<String>,

    /// Workload to act on (default: the one selected with `ikit wl use`).
    #[arg(long, global = true, env = "IKIT_WL", value_name = "NAME")]
    wl: Option<String>,

    /// Output format.
    #[arg(long, short, global = true, value_enum, default_value_t = Output::Table)]
    output: Output,

    /// Never prompt; fail instead when input is missing.
    #[arg(long, global = true)]
    no_input: bool,

    /// Private key for orgs' encrypted secrets: an age key file, or an unencrypted SSH key
    /// with its .pub beside it (default: IKIT_AGE_IDENTITY, then ~/.config/ikit/identity.txt).
    #[arg(long, global = true, env = "IKIT_IDENTITY_FILE", value_name = "FILE")]
    identity_file: Option<PathBuf>,

    /// Seconds to wait for another writer to release an org's remote lock.
    #[arg(
        long,
        global = true,
        env = "IKIT_LOCK_TIMEOUT",
        value_name = "SECS",
        default_value_t = 60
    )]
    lock_timeout: u64,

    /// Increase log verbosity (-v info, -vv debug, -vvv trace).
    #[arg(long, short, global = true, action = ArgAction::Count)]
    verbose: u8,

    #[command(subcommand)]
    command: Command,
}

// Parsed once per run, so variant size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
enum Command {
    /// Create the ikit home and migrate every org's state database (safe to re-run).
    Init,
    /// Manage orgs: each has its own state database, registry, targets and workloads.
    #[command(subcommand)]
    Org(cmd::org::OrgCmd),
    /// This machine's key for reading orgs' encrypted secrets.
    #[command(subcommand)]
    Identity(cmd::identity::IdentityCmd),
    /// Manage provider profiles (aws, azure, gcp, zerotier, k8s).
    #[command(subcommand)]
    Profile(cmd::profile::ProfileCmd),
    /// Manage the service registry: services, versions and images.
    #[command(subcommand)]
    Registry(cmd::registry::RegistryCmd),
    /// Manage targets: the VMs and Kubernetes clusters workloads run on.
    #[command(subcommand)]
    Target(cmd::target::TargetCmd),
    /// Manage workloads (named <env>-<prefix>-<nnnnn>, e.g. dev-wl-acme-00001, unless given a name).
    #[command(subcommand, name = "wl", alias = "workload")]
    Workload(cmd::workload::WorkloadCmd),
    /// Manage a workload's service groups (app, platform, data).
    #[command(subcommand, name = "sg", alias = "group")]
    Group(cmd::group::GroupCmd),
    /// Show the compose file the selected workload deploys (secret values are not shown).
    Render,
    /// Show what `apply` would change on the workload's target.
    Plan,
    /// Deploy the selected workload to its target with Docker Compose.
    Apply {
        /// Skip the confirmation prompt.
        #[arg(long, short)]
        yes: bool,
        /// Re-run hook scripts that changed after they were applied.
        #[arg(long)]
        allow_changed: bool,
        /// Apply even when the plan has no changes (recreates drifted containers).
        #[arg(long)]
        force: bool,
        /// Pull images first, so floating tags such as `:latest` pick up new pushes; only
        /// containers whose image changed are recreated. Without services, pulls all of
        /// them. Refused in envs that require digest-pinned images (use `ikit svc deploy`).
        #[arg(long, num_args = 0.., value_delimiter = ',', value_name = "SERVICE")]
        pull: Option<Vec<String>>,
    },
    /// Show the workload's containers on its target.
    Status {
        /// Compare running containers with the applied files; exits 2 when they differ.
        #[arg(long)]
        drift: bool,
        /// With --drift: every applied workload in the org.
        #[arg(long, requires = "drift")]
        all: bool,
    },
    /// Show the logs of the workload's containers on its target (locally or over SSH).
    Logs {
        /// Services to show (default: all of them).
        services: Vec<String>,
        /// Keep streaming new lines.
        #[arg(long, short)]
        follow: bool,
        /// Lines to show from the end of each log (default: all).
        #[arg(long, short = 'n', value_name = "LINES")]
        tail: Option<u32>,
        /// Only lines newer than this, e.g. 10m, 2h or 2026-11-28T10:00:00.
        #[arg(long)]
        since: Option<String>,
        /// Prefix each line with its timestamp.
        #[arg(long, short)]
        timestamps: bool,
    },
    /// Restart the workload's containers on its target (all of them, or these services), without
    /// recreating them: the same image, env and volumes. For a stuck service; `apply --force`
    /// recreates instead.
    Restart {
        /// Services to restart (default: all of them).
        services: Vec<String>,
    },
    /// Stop and remove the workload's containers; the definition is kept.
    Destroy {
        /// Also delete its volumes (all data).
        #[arg(long)]
        volumes: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Manage blob storage (S3/MinIO, Azure, GCS, local) for backups.
    #[command(subcommand)]
    Storage(cmd::storage::StorageCmd),
    /// The stacks saved in the org: workloads written down to launch again (`ikit up <name>`).
    #[command(subcommand)]
    Stack(cmd::stack::StackCmd),
    /// Back up and restore database services.
    #[command(subcommand)]
    Backup(cmd::backup::BackupCmd),
    /// Manage hooks: SQL scripts, shell commands, HTTP calls, MCP tools and library scripts
    /// run around the workload's deploys.
    #[command(subcommand)]
    Hook(cmd::hook::HookCmd),
    /// The org's script library: scripts run against workloads with their env (credentials,
    /// hosts, containers) resolved from ikit's state.
    #[command(subcommand)]
    Script(cmd::script::ScriptCmd),
    /// Every credential the org keeps (service secrets, registry logins, provider profiles,
    /// MCP tokens): where each is used, and rotation. Values are never shown.
    #[command(subcommand)]
    Cred(cmd::cred::CredCmd),
    /// Serve ikit tools to AI agents over MCP (stdio or HTTP).
    #[command(subcommand)]
    Mcp(cmd::mcp::McpCmd),
    /// Manage networks: ZeroTier networks, members and links to workloads.
    #[command(subcommand)]
    Net(cmd::net::NetCmd),
    /// Route domains to the workload's services through the target's reverse proxy.
    #[command(subcommand)]
    Route(cmd::route::RouteCmd),
    /// Buckets and queues services need, and the backends (AWS, or S3/SQS-compatible servers)
    /// that provide them.
    #[command(subcommand, name = "res", alias = "resource")]
    Resource(cmd::resource::ResourceCmd),
    /// Manage individual services in a workload.
    #[command(subcommand, name = "svc", alias = "service")]
    Service(cmd::service::ServiceCmd),
    /// Say what needs someone: failed deploys, targets that don't answer, containers that
    /// keep restarting or aren't up, each with the command that helps. Exits 2 when there
    /// is something.
    Doctor {
        /// Every org on this machine.
        #[arg(long)]
        all_orgs: bool,
    },
    /// Open the workload to browsers: publish the browser-facing ports (`public: true` in
    /// the registry: a UI, its API, a realtime socket) of it and the workloads it links to,
    /// on this machine (127.0.0.1) or --bind ADDR, each on a free port that then stays. Env
    /// vars reading `service:<name>.public_url` follow on the next `ikit apply`.
    Open {
        /// The address to publish on: 127.0.0.1 (this machine only, the default), a private
        /// or ZeroTier address for your network.
        #[arg(long, value_name = "ADDR")]
        bind: Option<String>,
        /// Only show where each browser-facing port is reached; change nothing.
        #[arg(long)]
        status: bool,
    },
    /// Expose a service on a domain through the target's reverse proxy, in one step: checks
    /// the proxy is there (never installs it: `ikit target edge install`) and that the
    /// domain's DNS points at the target, picks the port that faces browsers (`http`, else
    /// the first), adds the route. Takes effect on the next `ikit apply`, which writes,
    /// checks and reloads the Caddyfile and gets the certificate. `--check` only checks.
    Expose {
        service: String,
        /// The domain, e.g. app.acme.com.
        #[arg(long)]
        domain: String,
        /// Container port number or registry port name (default: `http`, else the first).
        #[arg(long)]
        port: Option<String>,
        /// Path prefix, e.g. /api.
        #[arg(long)]
        path: Option<String>,
        /// With --path: pass the prefix on instead of stripping it, for apps served under a
        /// base path (e.g. /proxy on launchpad, or a Next.js basePath).
        #[arg(long, requires = "path")]
        keep_prefix: bool,
        /// Only check the proxy and DNS; change nothing.
        #[arg(long)]
        check: bool,
    },
    /// This build of ikit: its release, the git commit it was built from and when
    /// (`-o json` for tools such as ikit-console, which warns when it runs another build).
    Version,
    /// Answer a question from what ikit knows, e.g. `ikit ask what is broken`. No AI is
    /// involved and nothing leaves this machine.
    Ask {
        #[arg(required = true, num_args = 1..)]
        question: Vec<String>,
    },
    /// Whole environments: an app workload and the platform workload it uses.
    #[command(subcommand)]
    Env(cmd::env::EnvCmd),
    /// Bring a whole env up from a recipe: asks for the domains and secrets once, works out
    /// the rest, shows what it would do, then sets up and deploys it. Run it again to repair
    /// or change the env.
    Up(cmd::up::UpArgs),
}

impl Ctx {
    pub async fn app(&self) -> anyhow::Result<ikit_app::App> {
        let org = ikit_app::resolve_org(&self.paths, self.org.as_deref())?;
        Ok(ikit_app::App::open(&self.paths, &org, self.secrets(&org)?)
            .await?
            .with_actor(cmd::deploy::actor()))
    }

    /// The secret store `org` uses: its encrypted file.
    pub fn secrets(&self, org: &str) -> anyhow::Result<std::sync::Arc<dyn ikit_app::SecretStore>> {
        Ok(ikit_app::org_secret_store(
            &self.paths,
            org,
            &self.identity,
        )?)
    }

    /// Asks for confirmation unless `yes`; fails when prompts are disabled.
    pub fn confirm(&self, question: &str, yes: bool) -> anyhow::Result<bool> {
        if yes {
            return Ok(true);
        }
        if !self.interactive {
            anyhow::bail!("{question} Pass --yes to confirm without a prompt.");
        }
        Ok(inquire::Confirm::new(question)
            .with_default(false)
            .prompt()?)
    }
}

/// Prints a warning to stderr, so JSON on stdout stays clean.
pub fn warn(message: impl std::fmt::Display) {
    eprintln!("warning: {message}");
}

/// Settings every command needs.
#[derive(Clone)]
pub struct Ctx {
    pub paths: ikit_app::Paths,
    pub org: Option<String>,
    pub wl: Option<String>,
    pub output: Output,
    pub interactive: bool,
    pub identity: ikit_app::IdentityOptions,
    /// Global flags given on the command line that must reach the ikit commands this one runs.
    pub forward: Vec<String>,
}

fn version(ctx: &Ctx) -> anyhow::Result<()> {
    if ctx.output == Output::Json {
        return output::print_json(&serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "commit": env!("IKIT_BUILD_COMMIT"),
            "built": env!("IKIT_BUILD_DATE"),
            "builtUnix": env!("IKIT_BUILD_UNIX").parse::<u64>().unwrap_or(0),
        }));
    }
    println!("ikit {BUILD}");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let result = run().await;
    // Another run holds the workload's lock: exit 3, so scripts can wait and retry.
    if let Err(e) = &result
        && matches!(
            e.downcast_ref::<ikit_app::AppError>(),
            Some(ikit_app::AppError::Locked(_))
        )
    {
        eprintln!("Error: {e}");
        std::process::exit(3);
    }
    result
}

async fn run() -> anyhow::Result<()> {
    // Exit quietly when stdout is closed early (e.g. `ikit registry export | head`)
    // instead of panicking on a broken pipe.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let cli = Cli::parse();
    init_tracing(cli.verbose);
    let forward = forwarded_flags(&cli);

    let ctx = Ctx {
        paths: ikit_app::Paths::resolve(cli.home)?,
        org: cli.org,
        wl: cli.wl,
        output: cli.output,
        interactive: !cli.no_input && std::io::stdin().is_terminal(),
        identity: ikit_app::IdentityOptions {
            file: cli.identity_file,
            default_file: ikit_app::default_identity_file(),
            legacy_keychain: true,
            ..Default::default()
        },
        forward,
    };

    let access = cli.command.access();
    let org = match access {
        Access::None => None,
        _ => ikit_app::resolve_org(&ctx.paths, ctx.org.as_deref()).ok(),
    };
    let session = match (&org, access) {
        (Some(org), Access::Read | Access::Write) => {
            let opts = ikit_app::SessionOptions {
                command: command_line(),
                lock_timeout: Duration::from_secs(cli.lock_timeout),
            };
            ikit_app::Session::begin(&ctx.paths, org, access == Access::Write, &opts).await?
        }
        _ => None,
    };
    // Secrets live only in the org's encrypted file: a command that changes an org still on
    // the keychain moves them first, holding the remote lock (taken above) so two machines
    // never each start a file. `org secrets init` does it itself, with its --recipients.
    if let Some(org) = &org
        && access == Access::Write
        && !cli.command.inits_secrets()
    {
        let moved = ikit_app::org_secrets_migrate(
            &ctx.paths,
            org,
            &ctx.identity,
            std::sync::Arc::new(ikit_app::KeyringStore),
            vec![],
        )
        .await;
        match moved {
            Ok(Some(r)) => warn(format!(
                "moved org `{org}`'s {} secret(s) from the keychain into {}",
                r.moved.len(),
                r.file.display()
            )),
            Ok(None) => {}
            Err(e) => {
                if let Some(session) = session {
                    let _ = session.finish().await;
                }
                return Err(anyhow::anyhow!(
                    "moving org `{org}`'s secrets out of the keychain: {e}"
                ));
            }
        }
    }
    let Some(session) = session else {
        let result = dispatch(&ctx, cli.command).await;
        // A local org has nothing to push: a command that may change it refreshes the
        // disaster-recovery copy itself (a shared one does after its push, below).
        if access == Access::Write
            && let Some(org) = &org
            && matches!(ikit_app::remote_spec(&ctx.paths, org), Ok(None))
        {
            dr_copy(&ctx, org).await;
        }
        return result;
    };
    for notice in session.notices() {
        warn(notice);
    }

    // Ctrl-C still pushes what the command changed so far and releases the lock.
    let result = tokio::select! {
        r = dispatch(&ctx, cli.command) => r,
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("interrupted")),
    };
    match session.finish().await {
        Ok(SyncOutcome::Pushed { generation }) => {
            eprintln!("remote: pushed generation {generation}");
            if let Some(org) = &org {
                dr_copy(&ctx, org).await;
            }
        }
        Ok(SyncOutcome::Unpushed) => warn(
            "this command changed local state but does not take the remote lock; \
             it will be pushed by the next change (see `ikit org status`)",
        ),
        Ok(SyncOutcome::Unchanged) => {}
        Err(e) if result.is_ok() => return Err(e.into()),
        Err(e) => warn(format!("remote: {e}")),
    }
    result
}

/// After a command that may change the org (pushed, for a shared org), refreshes its
/// disaster-recovery copy when it has a backup storage; nothing is written when the state
/// is unchanged. Best-effort: the change itself is made already, so a failure only warns.
async fn dr_copy(ctx: &Ctx, org: &str) {
    match ikit_app::org_config(&ctx.paths, org) {
        Ok(c) if c.backup_storage.is_some() => {}
        _ => return,
    }
    let copied = async {
        let app = ikit_app::App::open(&ctx.paths, org, ctx.secrets(org)?).await?;
        Ok::<_, anyhow::Error>(app.org_backup_run(None, None, &command_line()).await?)
    }
    .await;
    match copied {
        Ok(r) if r.written => eprintln!("backup: copy {} in {}", r.head.generation, r.location),
        Ok(_) => {}
        Err(e) => warn(format!(
            "backup: the disaster-recovery copy was not refreshed ({e}); run `ikit org backup run`"
        )),
    }
}

/// The command line as typed, recorded in the remote lock and HEAD.
pub fn command_line() -> String {
    let args: Vec<String> = std::env::args().skip(1).collect();
    format!("ikit {}", args.join(" "))
}

async fn dispatch(ctx: &Ctx, command: Command) -> anyhow::Result<()> {
    match command {
        Command::Init => cmd::init::run(ctx).await,
        Command::Org(c) => cmd::org::run(ctx, c).await,
        Command::Identity(c) => cmd::identity::run(ctx, c).await,
        Command::Profile(c) => cmd::profile::run(ctx, c).await,
        Command::Registry(c) => cmd::registry::run(ctx, c).await,
        Command::Target(c) => cmd::target::run(ctx, c).await,
        Command::Workload(c) => cmd::workload::run(ctx, c).await,
        Command::Group(c) => cmd::group::run(ctx, c).await,
        Command::Service(c) => cmd::service::run(ctx, c).await,
        Command::Hook(c) => cmd::hook::run(ctx, c).await,
        Command::Script(c) => cmd::script::run(ctx, c).await,
        Command::Storage(c) => cmd::storage::run(ctx, c).await,
        Command::Stack(c) => cmd::stack::run(ctx, c).await,
        Command::Backup(c) => cmd::backup::run(ctx, c).await,
        Command::Cred(c) => cmd::cred::run(ctx, c).await,
        Command::Mcp(c) => cmd::mcp::run(ctx, c).await,
        Command::Net(c) => cmd::net::run(ctx, c).await,
        Command::Route(c) => cmd::route::run(ctx, c).await,
        Command::Resource(c) => cmd::resource::run(ctx, c).await,
        Command::Up(args) => cmd::up::run(ctx, args).await,
        Command::Render => cmd::deploy::render(ctx).await,
        Command::Plan => cmd::deploy::plan(ctx).await,
        Command::Apply {
            yes,
            allow_changed,
            force,
            pull,
        } => cmd::deploy::apply(ctx, yes, allow_changed, force, pull).await,
        Command::Status { drift: false, .. } => cmd::deploy::status(ctx).await,
        Command::Status { drift: true, all } => cmd::deploy::drift(ctx, all).await,
        Command::Destroy { volumes, yes } => cmd::deploy::destroy(ctx, volumes, yes).await,
        Command::Restart { services } => cmd::deploy::restart(ctx, &services).await,
        Command::Logs {
            services,
            follow,
            tail,
            since,
            timestamps,
        } => cmd::deploy::logs(ctx, &services, follow, tail, since, timestamps).await,
        Command::Doctor { all_orgs } => cmd::doctor::run(ctx, all_orgs).await,
        Command::Version => version(ctx),
        Command::Open { bind, status } => cmd::deploy::open(ctx, bind.as_deref(), status).await,
        Command::Expose {
            service,
            domain,
            port,
            path,
            keep_prefix,
            check,
        } => cmd::route::expose(ctx, &service, &domain, port, path, keep_prefix, check).await,
        Command::Ask { question } => cmd::doctor::ask(ctx, &question.join(" ")).await,
        Command::Env(c) => cmd::env::run(ctx, c).await,
    }
}

/// The global flags passed on to ikit commands this one runs (e.g. `ikit env`); --org and --wl
/// are given per command instead. Values that came from the environment reach them anyway.
fn forwarded_flags(cli: &Cli) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(home) = &cli.home {
        args.push("--home".to_string());
        args.push(home.display().to_string());
    }
    if let Some(file) = &cli.identity_file {
        args.push("--identity-file".to_string());
        args.push(file.display().to_string());
    }
    args.push("--lock-timeout".to_string());
    args.push(cli.lock_timeout.to_string());
    if cli.verbose > 0 {
        args.push(format!("-{}", "v".repeat(cli.verbose as usize)));
    }
    args
}

fn init_tracing(verbose: u8) {
    let default = match verbose {
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    };
    let filter = EnvFilter::try_from_env("IKIT_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .without_time()
        .init();
}

/// `docs/cli.md`: every command with its description and options, from the clap
/// definitions, so the reference never drifts from the binary.
#[cfg(test)]
mod reference {
    use clap::CommandFactory;

    fn render(cmd: &clap::Command, path: &str, out: &mut String) {
        if cmd.is_hide_set() || cmd.get_name() == "help" {
            return;
        }
        let depth = path.matches(' ').count();
        if depth > 0 {
            let hashes = "#".repeat((depth + 1).min(4));
            out.push_str(&format!("{hashes} `{path}`\n\n"));
            if let Some(about) = cmd.get_long_about().or(cmd.get_about()) {
                out.push_str(&format!("{}\n\n", about.to_string().trim()));
            }
            let args: Vec<_> = cmd
                .get_arguments()
                .filter(|a| !a.is_global_set() && !a.is_hide_set())
                .filter(|a| !matches!(a.get_id().as_str(), "help" | "version"))
                .collect();
            if !args.is_empty() {
                for a in args {
                    let name = match (a.get_long(), a.get_short()) {
                        (Some(l), Some(s)) => format!("`-{s}`, `--{l}`"),
                        (Some(l), None) => format!("`--{l}`"),
                        (None, Some(s)) => format!("`-{s}`"),
                        (None, None) => format!("`<{}>`", a.get_id().as_str().to_uppercase()),
                    };
                    let help = a
                        .get_help()
                        .map(|h| h.to_string().replace('\n', " "))
                        .unwrap_or_default();
                    out.push_str(format!("- {name} {help}").trim_end());
                    out.push('\n');
                }
                out.push('\n');
            }
        }
        for sub in cmd.get_subcommands() {
            render(sub, &format!("{path} {}", sub.get_name()), out);
        }
    }

    pub fn markdown() -> String {
        let cmd = super::Cli::command();
        let mut out = String::from(
            "# ikit command reference\n\n\
             Generated from the CLI definitions by `cargo test -p ikit-cli reference`; do not \
             edit by hand. Regenerate with `UPDATE_CLI_REFERENCE=1 cargo test -p ikit-cli reference`.\n\n\
             Global options (any command): `--home`, `--org`, `--wl`, `-o/--output table|json`, \
             `--no-input`, `--identity-file`, `--lock-timeout`, `-v`.\n\n",
        );
        render(&cmd, "ikit", &mut out);
        out.trim_end().to_owned() + "\n"
    }

    #[test]
    fn reference_is_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/cli.md");
        let want = markdown();
        if std::env::var_os("UPDATE_CLI_REFERENCE").is_some() {
            std::fs::write(path, &want).unwrap();
            return;
        }
        let have = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            have == want,
            "docs/cli.md is out of date; run `UPDATE_CLI_REFERENCE=1 cargo test -p ikit-cli reference`"
        );
    }
}

/// The console's Manage catalog (`crates/ikit-console/ui/tools.yaml`) runs these commands:
/// every subcommand and flag it names must exist, so a rename here can't quietly break a
/// button there.
#[cfg(test)]
mod console_catalog {
    use clap::CommandFactory;

    fn has_flag(cmd: &clap::Command, root: &clap::Command, flag: &str) -> bool {
        let matches = |a: &clap::Arg| match flag.strip_prefix("--") {
            Some(long) => {
                a.get_long() == Some(long)
                    || a.get_all_aliases().is_some_and(|al| al.contains(&long))
            }
            None => flag.len() == 2 && a.get_short() == flag.chars().nth(1),
        };
        cmd.get_arguments().any(matches)
            || root
                .get_arguments()
                .any(|a| a.is_global_set() && matches(a))
    }

    /// Checks one argument template; the problems found.
    fn check(root: &clap::Command, args: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let mut cmd = root.clone();
        let mut path = String::from("ikit");
        let mut i = 0;
        while i < args.len() {
            let t = args[i].as_str();
            i += 1;
            // The rest is the script's (`--`), or a command ikit itself suggested (doctor's fix).
            if t.contains("fix_args") {
                return out;
            }
            if t == "--" {
                break;
            }
            if t.starts_with('-') {
                let flag = t.split(['?', '*', '=']).next().unwrap_or(t);
                if !has_flag(&cmd, root, flag) {
                    out.push(format!("`{path}` has no {flag}"));
                }
                continue;
            }
            if t.starts_with('{') {
                continue;
            }
            if let Some(sub) = cmd.find_subcommand(t).cloned() {
                path.push(' ');
                path.push_str(t);
                cmd = sub;
            } else if cmd.has_subcommands() {
                out.push(format!("`{path}` has no subcommand {t}"));
                break;
            }
        }
        if cmd.has_subcommands() && out.is_empty() {
            out.push(format!("`{path}` needs a subcommand"));
        }
        out
    }

    #[test]
    fn every_command_the_console_runs_exists() {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../ikit-console/ui/tools.yaml");
        let text = std::fs::read_to_string(file).unwrap();
        let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).unwrap();
        let root = crate::Cli::command();
        let strings = |v: &serde_yaml_ng::Value| -> Vec<String> {
            v.as_sequence()
                .map(|s| {
                    s.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut problems = Vec::new();
        for s in doc["sections"].as_sequence().unwrap() {
            let id = s["id"].as_str().unwrap_or("?");
            for p in check(&root, &strings(&s["list"])) {
                problems.push(format!("{id} (list): {p}"));
            }
            for a in s["actions"].as_sequence().into_iter().flatten() {
                let aid = a["id"].as_str().unwrap_or("?");
                let mut lists = vec![strings(&a["args"])];
                for st in a["steps"].as_sequence().into_iter().flatten() {
                    lists.push(strings(&st["args"]));
                }
                for l in lists.iter().filter(|l| !l.is_empty()) {
                    for p in check(&root, l) {
                        problems.push(format!("{id}.{aid}: {p}"));
                    }
                }
            }
        }
        assert!(
            problems.is_empty(),
            "ui/tools.yaml and the CLI disagree:\n{}",
            problems.join("\n")
        );
    }
}
