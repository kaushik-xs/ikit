//! An org's secret store (always its encrypted file), this machine's identity (a key file),
//! and moving what older versions kept in the OS keychain into them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;

use crate::age_store::{
    AgeFileStore, LocalIdentity, ORG_SCOPE, RecipientEntry, ScopeInfo, recipients_file,
    secrets_file, uses_secrets_file, write_identity_file,
};
use crate::{App, AppError, KeyringStore, Paths, Result, SecretError, SecretStore};

pub use crate::age_store::{
    IDENTITY_ENV, RecipientEntry as SecretsRecipient, ScopeInfo as SecretsScope,
};

/// This machine's identity file: `~/.config/ikit/identity.txt`.
pub fn default_identity_file() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".config").join("ikit").join("identity.txt"))
}

/// Where this machine's private key comes from.
#[derive(Debug, Clone)]
pub struct IdentityOptions {
    /// An age key file, or an unencrypted SSH private key with its `.pub` beside it.
    pub file: Option<PathBuf>,
    /// A private key given directly (`AGE-SECRET-KEY-…`); wins over everything else.
    pub secret: Option<String>,
    /// Whether to look further (`IKIT_AGE_IDENTITY`, `default_file`) when neither is given.
    pub lookup: bool,
    /// This machine's identity file ([`default_identity_file`]), where `identity create`
    /// writes. `None` in tests, so they never touch the real one.
    pub default_file: Option<PathBuf>,
    /// Whether to move a key older versions kept in the OS keychain into `default_file`.
    pub legacy_keychain: bool,
}

impl Default for IdentityOptions {
    fn default() -> Self {
        Self {
            file: None,
            secret: None,
            lookup: true,
            default_file: None,
            legacy_keychain: false,
        }
    }
}

impl IdentityOptions {
    /// This machine's identity, if it has one.
    pub fn resolve(&self) -> Result<Option<LocalIdentity>> {
        if let Some(secret) = &self.secret {
            return Ok(Some(LocalIdentity::from_secret(secret)?));
        }
        if !self.lookup && self.file.is_none() {
            return Ok(None);
        }
        let legacy = self
            .legacy_keychain
            .then_some(&KeyringStore as &dyn SecretStore);
        Ok(LocalIdentity::resolve(
            self.file.as_deref(),
            self.default_file.as_deref(),
            legacy,
        )?)
    }

    /// Options that find no identity, for reading only who can read the secrets.
    fn without_lookup(self) -> Self {
        Self {
            secret: None,
            file: None,
            lookup: false,
            default_file: None,
            legacy_keychain: false,
        }
    }

    /// This machine's identity, created in `default_file` when it has none.
    fn require_or_create(&self) -> Result<LocalIdentity> {
        if let Some(me) = self.resolve()? {
            return Ok(me);
        }
        let Some(path) = &self.default_file else {
            return self.require();
        };
        let (secret, _) = LocalIdentity::generate();
        Ok(write_identity_file(path, &secret, false)?)
    }

    fn require(&self) -> Result<LocalIdentity> {
        self.resolve()?.ok_or_else(|| {
            AppError::Invalid(
                "this machine has no identity yet; create one with `ikit identity create`"
                    .to_owned(),
            )
        })
    }
}

/// The secret store `org` uses: its encrypted file. An org whose secrets are still in the
/// OS keychain (from an older version) gets a store that refuses every use until a command
/// that changes the org moves them ([`org_secrets_migrate`]); the keychain itself is never
/// read or written here.
pub fn org_secret_store(
    paths: &Paths,
    org: &str,
    identity: &IdentityOptions,
) -> Result<Arc<dyn SecretStore>> {
    let org = paths.org(org);
    if !uses_secrets_file(&org) {
        return Ok(Arc::new(NotMigrated(org.name)));
    }
    let identity = identity.resolve()?.map(Arc::new);
    Ok(Arc::new(AgeFileStore::new(org, identity)))
}

/// The store of an org that has no encrypted secrets file yet.
struct NotMigrated(String);

impl NotMigrated {
    fn refuse(&self) -> SecretError {
        SecretError::new(format!(
            "org `{0}` has no encrypted secrets file yet; run a command that changes it \
             (e.g. `ikit --org {0} org secrets init`) to move its secrets out of the keychain",
            self.0
        ))
    }
}

impl SecretStore for NotMigrated {
    fn get(&self, _: &str) -> std::result::Result<Option<String>, SecretError> {
        Err(self.refuse())
    }
    fn set(&self, _: &str, _: &str) -> std::result::Result<(), SecretError> {
        Err(self.refuse())
    }
    fn delete(&self, _: &str) -> std::result::Result<(), SecretError> {
        Err(self.refuse())
    }
}

/// Holds `orgs/<org>/.secrets.lock` (never synced) while one process moves the org's
/// secrets, so parallel commands don't each start a file.
struct MigrationLock(#[allow(dead_code)] std::fs::File);

impl MigrationLock {
    fn take(org: &crate::paths::OrgPaths) -> Result<Self> {
        let path = org.dir.join(".secrets.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| AppError::Invalid(format!("opening {}: {e}", path.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // Blocks until the other process is done; the lock goes when the file closes.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(AppError::Invalid(format!(
                    "locking {}: {}",
                    path.display(),
                    std::io::Error::last_os_error()
                )));
            }
        }
        Ok(Self(file))
    }
}

/// Starts `org`'s encrypted secrets file if it has none, moving in what `legacy` (the OS
/// keychain older versions used) holds for it, readable by this machine's key (created if
/// needed) and `extra`. Every moved secret is read back from the new file before its
/// keychain copy is deleted. `None` when the org already had its file.
///
/// Run it only while holding the org's remote lock (a write command): two machines starting
/// the file at once would each push one only they can read.
pub async fn org_secrets_migrate(
    paths: &Paths,
    org: &str,
    identity: &IdentityOptions,
    legacy: Arc<dyn SecretStore>,
    extra: Vec<RecipientEntry>,
) -> Result<Option<SecretsInitReport>> {
    let org_paths = paths.org(org);
    if uses_secrets_file(&org_paths) || !org_paths.state_db().exists() {
        return Ok(None);
    }
    let _lock = MigrationLock::take(&org_paths)?;
    if uses_secrets_file(&org_paths) {
        return Ok(None);
    }
    identity.require_or_create()?;
    let app = App::open(paths, org, legacy.clone()).await?;
    let report = app.secrets_init(identity, extra).await?;
    // Read every secret back with the key as stored before deleting the keychain's copy.
    let me = identity.require()?;
    let check = AgeFileStore::new(org_paths, Some(Arc::new(me)));
    for key in &report.moved {
        let want = legacy.get(key)?;
        if check.get(key)? != want {
            return Err(AppError::Invalid(format!(
                "{} doesn't hold `{key}` as the keychain does; the keychain copies were kept",
                secrets_file(&app.org).display()
            )));
        }
    }
    for key in &report.moved {
        legacy.delete(key)?;
    }
    Ok(Some(report))
}

/// Creates this machine's identity in its identity file and returns its public key.
pub fn identity_create(identity: &IdentityOptions, replace: bool) -> Result<String> {
    let Some(path) = &identity.default_file else {
        return Err(AppError::Invalid(
            "no home directory for the identity file".to_owned(),
        ));
    };
    if !replace && identity.resolve()?.is_some() {
        return Err(AppError::AlreadyExists(
            "an identity on this machine (see `ikit identity show`; --replace makes a new one)"
                .to_owned(),
        ));
    }
    let (secret, _) = LocalIdentity::generate();
    Ok(write_identity_file(path, &secret, replace)?.public)
}

/// A new key pair that is not stored anywhere: (private key, public key). For a recovery
/// key kept offline, or a CI identity.
pub fn identity_generate() -> (String, String) {
    let (secret, identity) = LocalIdentity::generate();
    (secret.as_str().to_owned(), identity.public)
}

/// This machine's public key, if it has an identity.
pub fn identity_public(identity: &IdentityOptions) -> Result<Option<String>> {
    Ok(identity.resolve()?.map(|i| i.public))
}

/// Who can read an org's encrypted secrets.
#[derive(Debug, Clone, Serialize)]
pub struct SecretsInfo {
    pub org: String,
    /// `keychain` or `file`.
    pub store: &'static str,
    /// The org file first, then one per environment that has its own.
    pub scopes: Vec<ScopeInfo>,
    /// This machine's public key, when it has one.
    pub me: Option<String>,
}

/// One problem `ikit org secrets check` found.
#[derive(Debug, Clone, Serialize)]
pub struct SecretsCheck {
    pub scope: String,
    pub problem: String,
}

/// What `ikit org secrets init` moved.
#[derive(Debug, Clone, Serialize)]
pub struct SecretsInitReport {
    pub org: String,
    pub file: PathBuf,
    pub recipients: Vec<RecipientEntry>,
    /// Keys copied from the keychain.
    pub moved: Vec<String>,
    /// Keys the org's state names but the keychain did not have.
    pub missing: Vec<String>,
}

fn file_store(paths: &Paths, org: &str, identity: &IdentityOptions) -> Result<AgeFileStore> {
    let org_paths = paths.org(org);
    if !uses_secrets_file(&org_paths) {
        return Err(AppError::Invalid(format!(
            "org `{org}` keeps its secrets in the keychain; move them to an encrypted file with \
             `ikit org secrets init`"
        )));
    }
    Ok(AgeFileStore::new(
        org_paths,
        identity.resolve()?.map(Arc::new),
    ))
}

pub fn secrets_info(paths: &Paths, org: &str, identity: &IdentityOptions) -> Result<SecretsInfo> {
    let org_paths = paths.org(org);
    let me = identity_public(identity)?;
    if !uses_secrets_file(&org_paths) {
        return Ok(SecretsInfo {
            org: org.to_owned(),
            store: "keychain",
            scopes: vec![],
            me,
        });
    }
    Ok(SecretsInfo {
        org: org.to_owned(),
        store: "file",
        scopes: file_store(paths, org, identity)?.scopes()?,
        me,
    })
}

/// A recipient whose label starts with `recovery` is the offline break-glass key.
fn is_recovery(r: &RecipientEntry) -> bool {
    r.label
        .as_deref()
        .is_some_and(|l| l.starts_with("recovery"))
}

/// A recipient whose label starts with `ci` is an automation key, not a person.
fn is_automation(r: &RecipientEntry) -> bool {
    r.label.as_deref().is_some_and(|l| l.starts_with("ci"))
}

/// Problems that could lock the team out of a secrets file: no recovery key (labelled
/// `recovery…`), or fewer than `min_people` people (labels not `recovery…` or `ci…`).
pub fn secrets_check(paths: &Paths, org: &str, min_people: usize) -> Result<Vec<SecretsCheck>> {
    let store = file_store(paths, org, &IdentityOptions::default().without_lookup())?;
    let mut problems = Vec::new();
    for scope in store.scopes()? {
        let people = scope
            .recipients
            .iter()
            .filter(|r| !is_recovery(r) && !is_automation(r))
            .count();
        if !scope.recipients.iter().any(is_recovery) {
            problems.push(SecretsCheck {
                scope: scope.scope.clone(),
                problem: "no recovery key (grant one with --as recovery)".to_owned(),
            });
        }
        if people < min_people {
            problems.push(SecretsCheck {
                scope: scope.scope.clone(),
                problem: format!(
                    "{people} person can read it; at least {min_people} should, so one lost \
                     laptop does not lock the team out"
                ),
            });
        }
    }
    Ok(problems)
}

/// Gives environment `env` its own secrets file, readable by this machine's key and
/// `extra`. Returns the keys moved out of the org file.
pub fn secrets_split(
    paths: &Paths,
    org: &str,
    identity: &IdentityOptions,
    env: &str,
    extra: Vec<RecipientEntry>,
) -> Result<Vec<String>> {
    let envs = crate::org_config(paths, org)?.envs;
    if !envs.iter().any(|e| e == env) {
        return Err(AppError::Invalid(format!(
            "org `{org}` has no env `{env}` (its envs: {})",
            envs.join(", ")
        )));
    }
    let me = identity.require()?;
    let mut recipients = vec![RecipientEntry {
        key: me.public.clone(),
        label: Some(crate::remote::whoami().0),
    }];
    for e in extra {
        if !recipients.iter().any(|r| r.key == e.key) {
            recipients.push(e);
        }
    }
    Ok(file_store(paths, org, identity)?.split(env, &recipients)?)
}

/// Moves environment `env`'s secrets back into the org file. Returns the keys moved.
pub fn secrets_merge(
    paths: &Paths,
    org: &str,
    identity: &IdentityOptions,
    env: &str,
) -> Result<Vec<String>> {
    Ok(file_store(paths, org, identity)?.merge(env)?)
}

/// Lets `key` read the org's secrets, or only environment `env`'s file. Returns false when it
/// already could.
pub fn secrets_grant(
    paths: &Paths,
    org: &str,
    identity: &IdentityOptions,
    key: &str,
    label: Option<String>,
    env: Option<&str>,
) -> Result<bool> {
    let mut entry = RecipientEntry::parse(key)?;
    entry.label = label.or(entry.label);
    Ok(file_store(paths, org, identity)?.grant(env.unwrap_or(ORG_SCOPE), entry)?)
}

/// Stops the recipient with this key or label from reading future versions of the secrets.
pub fn secrets_revoke(
    paths: &Paths,
    org: &str,
    identity: &IdentityOptions,
    who: &str,
    env: Option<&str>,
) -> Result<RecipientEntry> {
    Ok(file_store(paths, org, identity)?.revoke(env.unwrap_or(ORG_SCOPE), who)?)
}

impl App {
    /// Every secret key the org's state refers to: profile secrets, registry logins,
    /// service secret env vars and hook secrets.
    pub async fn secret_keys(&self) -> Result<Vec<String>> {
        let mut keys = Vec::new();
        for p in self.store.profiles().list(None).await? {
            if !p.secret_keys.is_empty() {
                keys.push(self.profile_secret_key(p.kind, &p.name));
            }
        }
        for login in self.store.registry().logins().await? {
            keys.push(self.registry_secret_key(&login.host));
        }
        for w in self.workload_list(None).await? {
            let detail = self.workload_show(&w.name).await?;
            for s in detail.services.iter().filter(|s| !s.secret_env.is_empty()) {
                keys.push(self.service_secret_key(&w.name, &s.name));
            }
            keys.extend(self.hook_secret_keys(&w.name).await?);
        }
        keys.extend(self.up_secret_keys()?);
        Ok(keys)
    }

    /// Moves the org's secrets from the keychain into `secrets/org.age`, readable by this
    /// machine's key and `extra` recipients. The keychain entries are left in place until
    /// [`secrets_forget_keychain`](Self::secrets_forget_keychain).
    pub async fn secrets_init(
        &self,
        identity: &IdentityOptions,
        extra: Vec<RecipientEntry>,
    ) -> Result<SecretsInitReport> {
        if uses_secrets_file(&self.org) {
            return Err(AppError::AlreadyExists(format!(
                "an encrypted secrets file for org `{}`",
                self.org.name
            )));
        }
        let me = identity.require()?;
        let mut recipients = vec![RecipientEntry {
            key: me.public.clone(),
            label: Some(crate::remote::whoami().0),
        }];
        for e in extra {
            if !recipients.iter().any(|r| r.key == e.key) {
                recipients.push(e);
            }
        }
        let (mut moved, mut missing, mut secrets) = (vec![], vec![], BTreeMap::new());
        for key in self.secret_keys().await? {
            match self.secrets.get(&key)? {
                Some(value) => {
                    secrets.insert(key.clone(), value);
                    moved.push(key);
                }
                None => missing.push(key),
            }
        }
        let store = AgeFileStore::new(self.org.clone(), Some(Arc::new(me)));
        store.init(&recipients, secrets)?;
        Ok(SecretsInitReport {
            org: self.org.name.clone(),
            file: secrets_file(&self.org),
            recipients,
            moved,
            missing,
        })
    }

    /// Deletes the keychain copies of secrets that the encrypted file now holds. Returns the
    /// keys deleted.
    pub async fn secrets_forget_keychain(&self, keychain: &dyn SecretStore) -> Result<Vec<String>> {
        if !uses_secrets_file(&self.org) {
            return Err(AppError::Invalid(format!(
                "org `{}` still keeps its secrets in the keychain",
                self.org.name
            )));
        }
        let mut deleted = Vec::new();
        for key in self.secret_keys().await? {
            if self.secrets.get(&key)?.is_some() && keychain.get(&key)?.is_some() {
                keychain.delete(&key)?;
                deleted.push(key);
            }
        }
        Ok(deleted)
    }
}

/// Whether the org has started its encrypted secrets file.
pub fn org_uses_secrets_file(paths: &Paths, org: &str) -> bool {
    recipients_file(&paths.org(org)).exists()
}
