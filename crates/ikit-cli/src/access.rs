//! Which commands may change an org's state. For an org with remote state, a write takes
//! the remote lock and pushes what changed; a read only brings the local copy up to date.
//! The matches are exhaustive on purpose: a new command must be classified to compile.

use crate::Command;
use crate::cmd::backup::BackupCmd;
use crate::cmd::cred::CredCmd;
use crate::cmd::edge::EdgeCmd;
use crate::cmd::group::GroupCmd;
use crate::cmd::hook::HookCmd;
use crate::cmd::mcp::{McpCmd, TokenCmd};
use crate::cmd::net::{DockerCmd, NetCmd, ZtCmd};
use crate::cmd::org::{OrgCmd, SecretsCmd};
use crate::cmd::profile::ProfileCmd;
use crate::cmd::registry::{BuiltinCmd, GhcrCmd, RegistryCmd};
use crate::cmd::resource::{BackendCmd, KeysCmd, ResourceCmd};
use crate::cmd::route::RouteCmd;
use crate::cmd::script::ScriptCmd;
use crate::cmd::service::ServiceCmd;
use crate::cmd::stack::StackCmd;
use crate::cmd::storage::StorageCmd;
use crate::cmd::target::TargetCmd;
use crate::cmd::workload::WorkloadCmd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Manages orgs or the home itself; no remote session.
    None,
    Read,
    Write,
    /// A long-running server, which syncs around each request itself.
    Server,
}

use Access::{Read, Write};

impl Command {
    /// `ikit org secrets init`, which starts the org's secrets file itself (with its
    /// --recipients) instead of before the command.
    pub fn inits_secrets(&self) -> bool {
        matches!(self, Command::Org(OrgCmd::Secrets(SecretsCmd::Init { .. })))
    }

    pub fn access(&self) -> Access {
        match self {
            // These run other ikit commands, each with its own session, or none at all.
            Command::Init
            | Command::Identity(_)
            | Command::Env(_)
            | Command::Ask { .. }
            | Command::Version
            | Command::Doctor { all_orgs: true } => Access::None,
            Command::Doctor { all_orgs: false } => Read,
            Command::Expose { check: true, .. } => Read,
            Command::Expose { .. } => Write,
            Command::Open { status: true, .. } => Read,
            Command::Open { status: false, .. } => Write,
            Command::Org(c) => match c {
                // The secrets file travels with the org's state.
                OrgCmd::Secrets(s) => match s {
                    SecretsCmd::List
                    | SecretsCmd::ForgetKeychain { .. }
                    | SecretsCmd::Check { .. }
                    | SecretsCmd::DraftGet { .. } => Read,
                    SecretsCmd::Init { .. }
                    | SecretsCmd::Grant { .. }
                    | SecretsCmd::Revoke { .. }
                    | SecretsCmd::Split { .. }
                    | SecretsCmd::Merge { .. }
                    | SecretsCmd::DraftPut { .. }
                    | SecretsCmd::DraftRm { .. } => Write,
                },
                // Restore rewrites the local copy, which the write session then pushes.
                OrgCmd::Restore { .. }
                | OrgCmd::Push
                | OrgCmd::AddEnv { .. }
                | OrgCmd::Set { .. } => Write,
                // Copies the org as it is at HEAD; changes nothing in it.
                OrgCmd::Backup(_) => Read,
                OrgCmd::Create { .. }
                | OrgCmd::List
                | OrgCmd::Show { .. }
                | OrgCmd::Use { .. }
                | OrgCmd::Rm { .. }
                | OrgCmd::Remote(_)
                | OrgCmd::Clone { .. }
                | OrgCmd::Recover { .. }
                | OrgCmd::Pull { .. }
                | OrgCmd::Status
                | OrgCmd::History { .. }
                | OrgCmd::Unlock { .. } => Access::None,
            },
            Command::Profile(c) => match c {
                ProfileCmd::List { .. } | ProfileCmd::Show { .. } | ProfileCmd::Fields { .. } => {
                    Read
                }
                ProfileCmd::Add { .. } | ProfileCmd::Set { .. } | ProfileCmd::Rm { .. } => Write,
            },
            Command::Registry(c) => match c {
                RegistryCmd::List { .. }
                | RegistryCmd::Show { .. }
                | RegistryCmd::Export { .. }
                | RegistryCmd::Usage { .. }
                | RegistryCmd::EnvHistory { .. }
                | RegistryCmd::EnvCompare { .. }
                | RegistryCmd::Outdated { .. }
                | RegistryCmd::Search { .. }
                | RegistryCmd::Tags { .. }
                | RegistryCmd::Logins
                | RegistryCmd::Wire { dry_run: true, .. }
                | RegistryCmd::Builtin(BuiltinCmd::List)
                | RegistryCmd::Ghcr {
                    cmd: None | Some(GhcrCmd::Owners),
                } => Read,
                RegistryCmd::Add(_)
                | RegistryCmd::Wire { .. }
                | RegistryCmd::Set(_)
                | RegistryCmd::Version(_)
                | RegistryCmd::Rm { .. }
                | RegistryCmd::Import { .. }
                | RegistryCmd::Builtin(BuiltinCmd::Add { .. })
                | RegistryCmd::Sync { .. }
                | RegistryCmd::Icons
                | RegistryCmd::Login { .. }
                | RegistryCmd::Logout { .. }
                | RegistryCmd::Ghcr {
                    cmd: Some(GhcrCmd::AddOwner { .. } | GhcrCmd::RmOwner { .. }),
                } => Write,
            },
            Command::Target(c) => match c {
                // `--reserve` / `--unreserve` change the org's config.yaml.
                TargetCmd::Ports {
                    reserve: None,
                    unreserve: None,
                    ..
                } => Read,
                TargetCmd::Ports { .. } => Write,
                TargetCmd::List | TargetCmd::Show { .. } => Read,
                // Records nothing.
                TargetCmd::Test { host: true, .. } => Read,
                TargetCmd::Roles { .. } | TargetCmd::RoleHistory { .. } => Read,
                // A dry run checks the host and records nothing.
                TargetCmd::Prepare { dry_run: true, .. } => Read,
                // Runs and picks are recorded in the org's state.
                TargetCmd::Prepare { .. } => Write,
                TargetCmd::Edge(EdgeCmd::Status { .. }) => Read,
                TargetCmd::Edge(
                    EdgeCmd::Install { .. }
                    | EdgeCmd::Upgrade { .. }
                    | EdgeCmd::Reload { .. }
                    | EdgeCmd::Uninstall { .. },
                ) => Write,
                // `test` records how the target was reached.
                TargetCmd::Test { .. }
                | TargetCmd::Attach(_)
                | TargetCmd::UseZt { .. }
                | TargetCmd::Detach { .. } => Write,
            },
            Command::Workload(c) => match c {
                // `use` only changes the per-person context.yaml.
                WorkloadCmd::List { .. }
                | WorkloadCmd::Show { .. }
                | WorkloadCmd::Runs { .. }
                | WorkloadCmd::Use { .. }
                | WorkloadCmd::Links { .. } => Read,
                // Into a folder of your choosing, or only shown: the org is not changed.
                WorkloadCmd::SaveStack { dir: Some(_), .. }
                | WorkloadCmd::SaveStack { dry_run: true, .. } => Read,
                // Into the org's stacks, which travel with its state.
                WorkloadCmd::SaveStack { .. } => Write,
                WorkloadCmd::Create { .. }
                | WorkloadCmd::Promote { .. }
                | WorkloadCmd::Rm { .. }
                | WorkloadCmd::Link { .. }
                | WorkloadCmd::Unlink { .. } => Write,
            },
            Command::Group(c) => match c {
                GroupCmd::List => Read,
                GroupCmd::Add { .. } | GroupCmd::Rm { .. } => Write,
            },
            Command::Service(c) => match c {
                ServiceCmd::List
                | ServiceCmd::Show { .. }
                | ServiceCmd::Env { secrets: false, .. }
                | ServiceCmd::EnvHistory { .. }
                | ServiceCmd::Security { .. }
                | ServiceCmd::EnvRestore { dry_run: true, .. } => Read,
                // Showing a secret is recorded in the env history.
                ServiceCmd::Env { secrets: true, .. } | ServiceCmd::Secret(_) => Write,
                ServiceCmd::EnvRestore { .. }
                | ServiceCmd::Add { .. }
                | ServiceCmd::Edit { .. }
                | ServiceCmd::Upgrade { .. }
                | ServiceCmd::Deploy { .. }
                | ServiceCmd::Set { .. }
                | ServiceCmd::Publish { .. }
                | ServiceCmd::Harden { .. }
                | ServiceCmd::Scale { .. }
                | ServiceCmd::Db { .. }
                | ServiceCmd::Depends { .. }
                | ServiceCmd::Rm { .. } => Write,
            },
            Command::Hook(c) => match c {
                HookCmd::List | HookCmd::History { .. } => Read,
                HookCmd::Files { add, remove, .. } if add.is_empty() && remove.is_empty() => Read,
                HookCmd::Files { .. } => Write,
                HookCmd::Add { .. } | HookCmd::Rm { .. } | HookCmd::Run { .. } => Write,
            },
            Command::Script(c) => match c {
                ScriptCmd::List
                | ScriptCmd::Show { .. }
                | ScriptCmd::Export { .. }
                | ScriptCmd::Versions { .. }
                | ScriptCmd::History { .. }
                | ScriptCmd::Run { dry_run: true, .. } => Read,
                // A run is recorded (and locks its workload) like `hook run`.
                ScriptCmd::Add { .. } | ScriptCmd::Rm { .. } | ScriptCmd::Run { .. } => Write,
            },
            Command::Storage(c) => match c {
                StorageCmd::List
                | StorageCmd::Show { .. }
                | StorageCmd::Test { .. }
                | StorageCmd::Objects { .. } => Read,
                StorageCmd::Add { .. } | StorageCmd::Rm { .. } => Write,
            },
            // Stacks travel with the org's state.
            Command::Stack(c) => match c {
                StackCmd::List => Read,
                StackCmd::Import { .. } | StackCmd::Rm { .. } => Write,
            },
            Command::Backup(c) => match c {
                BackupCmd::List { .. } | BackupCmd::Schedule { .. } => Read,
                BackupCmd::Run { .. } | BackupCmd::Restore { .. } | BackupCmd::Prune { .. } => {
                    Write
                }
            },
            Command::Cred(c) => match c {
                CredCmd::List { .. } | CredCmd::Where { .. } => Read,
                CredCmd::Rotate { .. } => Write,
            },
            Command::Mcp(c) => match c {
                McpCmd::Serve { .. } => Access::Server,
                McpCmd::Token(TokenCmd::List) => Read,
                McpCmd::Token(TokenCmd::Create { .. } | TokenCmd::Rm { .. })
                | McpCmd::Install { .. } => Write,
            },
            Command::Net(c) => match c {
                NetCmd::Zt(
                    ZtCmd::List | ZtCmd::Show { .. } | ZtCmd::Members { .. } | ZtCmd::Status { .. },
                ) => Read,
                NetCmd::Zt(
                    ZtCmd::Create { .. }
                    | ZtCmd::Attach { .. }
                    | ZtCmd::Join { .. }
                    | ZtCmd::Leave { .. }
                    | ZtCmd::Authorize { .. }
                    | ZtCmd::Deauthorize { .. }
                    | ZtCmd::Link { .. }
                    | ZtCmd::Sidecar { .. }
                    | ZtCmd::Unlink
                    | ZtCmd::Rm { .. },
                ) => Write,
                NetCmd::Docker(DockerCmd::List) => Read,
                NetCmd::Docker(DockerCmd::Attach { .. } | DockerCmd::Detach { .. }) => Write,
            },
            Command::Route(c) => match c {
                RouteCmd::List | RouteCmd::Status | RouteCmd::Snippet { show: true, .. } => Read,
                RouteCmd::Add { .. }
                | RouteCmd::Snippet { .. }
                | RouteCmd::Rm { .. }
                | RouteCmd::Redirect { .. }
                | RouteCmd::Unredirect { .. }
                | RouteCmd::Auto(_) => Write,
            },
            Command::Resource(c) => match c {
                ResourceCmd::List { .. }
                | ResourceCmd::Show { .. }
                | ResourceCmd::Keys {
                    cmd: None | Some(KeysCmd::List { .. }),
                    ..
                }
                | ResourceCmd::Backend(
                    BackendCmd::List
                    | BackendCmd::Show { .. }
                    | BackendCmd::IamPolicy { .. }
                    | BackendCmd::Test { .. },
                ) => Read,
                // Adopting and removing reach the backend; all of these change the state.
                ResourceCmd::Bind { .. }
                | ResourceCmd::Adopt { .. }
                | ResourceCmd::Rm { .. }
                | ResourceCmd::Keys {
                    cmd: Some(KeysCmd::Rm { .. }),
                    ..
                }
                | ResourceCmd::Rotate { .. }
                | ResourceCmd::Backend(
                    BackendCmd::Add { .. }
                    | BackendCmd::Set { .. }
                    | BackendCmd::Rm { .. }
                    | BackendCmd::Bind { .. }
                    | BackendCmd::Unbind { .. },
                ) => Write,
            },
            Command::Render
            | Command::Plan
            | Command::Status { .. }
            | Command::Logs { .. }
            | Command::Restart { .. } => Read,
            Command::Apply { .. } | Command::Destroy { .. } | Command::Up(_) => Write,
        }
    }
}
