//! Orgs: each organization has its own folder with its own state database, config,
//! registry, targets, profiles and workloads.

use std::fs;
use std::path::PathBuf;

use ikit_core::Config;
use ikit_core::workload::WorkloadName;
use ikit_state::{SqliteStore, StateStore};
use serde::Serialize;

use crate::context::Context;
use crate::{AppError, Paths, Result, SecretStore};

#[derive(Debug, Clone, Default)]
pub struct NewOrg {
    pub name: String,
    pub display_name: Option<String>,
    /// Workload name prefix; defaults to `wl-<name>`.
    pub prefix: Option<String>,
    /// Defaults to dev, qa, stg, prod.
    pub envs: Option<Vec<String>>,
    /// `#rrggbb`: the console's accent for this org.
    pub color: Option<String>,
    /// `https://` image URL shown next to the org's name.
    pub logo: Option<String>,
}

/// Changes to an org's own details in its `config.yaml`; `Some(None)` clears one.
#[derive(Debug, Clone, Default)]
pub struct OrgChanges {
    pub display_name: Option<Option<String>>,
    pub color: Option<Option<String>>,
    pub logo: Option<Option<String>>,
    /// The storage for the org's disaster-recovery copy. Check it first with
    /// `App::org_backup_check`: it must be reachable without the org's secrets.
    pub backup_storage: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrgSummary {
    pub name: String,
    pub display_name: Option<String>,
    /// `#rrggbb`, when the org has one.
    pub color: Option<String>,
    /// Logo URL, when the org has one.
    pub logo: Option<String>,
    pub prefix: String,
    pub envs: Vec<String>,
    /// ACME account email for the org's certificates (`edge.acme_email`).
    pub acme_email: Option<String>,
    /// The storage holding the org's shared state (`ikit org remote set`), if any.
    pub state_storage: Option<String>,
    /// Where the shared state lives, e.g. `s3://bucket/ikit/state/acme`; `None` when the org
    /// is local-only.
    pub remote: Option<String>,
    /// The storage for the org's disaster-recovery copy (`ikit org backup`), if set.
    pub backup_storage: Option<String>,
    pub workloads: usize,
    pub active: bool,
    pub dir: PathBuf,
}

fn not_found(name: &str) -> AppError {
    AppError::NotFound(format!("org `{name}` (see `ikit org list`)"))
}

/// Names of orgs under the home, sorted.
pub(crate) fn org_names(paths: &Paths) -> Result<Vec<String>> {
    let dir = paths.orgs_dir();
    if !dir.exists() {
        return Ok(vec![]);
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() && paths.org(&name).state_db().exists() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// An org's `config.yaml` (defaults if the file is missing).
pub fn org_config(paths: &Paths, name: &str) -> Result<Config> {
    let path = paths.org(name).config_file();
    if !path.exists() {
        return Ok(Config::default());
    }
    let yaml = fs::read_to_string(&path)?;
    let config: Config = serde_yaml_ng::from_str(&yaml).map_err(|source| AppError::Config {
        path: path.clone(),
        source,
    })?;
    config
        .validate()
        .map_err(|e| AppError::Invalid(format!("{}: {e}", path.display())))?;
    Ok(config)
}

pub(crate) fn write_org_config(paths: &Paths, name: &str, config: &Config) -> Result<()> {
    let yaml = serde_yaml_ng::to_string(config).expect("config serializes");
    fs::write(paths.org(name).config_file(), yaml)?;
    Ok(())
}

/// Adds an environment to an org's `config.yaml`, leaving the rest of the file (comments
/// included) as it is. Returns whether it was new.
pub fn org_add_env(paths: &Paths, org: &str, env: &str) -> Result<bool> {
    if !ikit_core::workload::is_env(env) {
        return Err(AppError::Invalid(format!(
            "`{env}` is not an environment name: lowercase letters and digits, at most 16, starting with a letter"
        )));
    }
    let mut config = org_config(paths, org)?;
    if config.envs.iter().any(|e| e == env) {
        return Ok(false);
    }
    config.envs.push(env.to_owned());
    let path = paths.org(org).config_file();
    let text = fs::read_to_string(&path).unwrap_or_default();
    match insert_env(&text, env) {
        // Only when the file then says exactly that.
        Some(new)
            if serde_yaml_ng::from_str::<Config>(&new).is_ok_and(|c| c.envs == config.envs) =>
        {
            fs::write(&path, new)?
        }
        _ => write_org_config(paths, org, &config)?,
    }
    Ok(true)
}

/// Keeps ikit off host `port` (`reserve`), or lets it hand the port out again, in the org's
/// `config.yaml` (`ports.reserved`). Returns whether anything changed. A port inside a
/// reserved range can't be freed alone: change the range in config.yaml.
pub fn org_reserve_port(paths: &Paths, org: &str, port: u16, reserve: bool) -> Result<bool> {
    if port < 1024 {
        return Err(AppError::Invalid(format!(
            "{port} is below 1024: ikit never hands those out anyway"
        )));
    }
    let mut config = org_config(paths, org)?;
    let one = ikit_core::PortRange::one(port);
    let changed = if reserve {
        if config.ports.reserved.iter().any(|r| r.contains(port)) {
            false
        } else {
            config.ports.reserved.push(one);
            true
        }
    } else {
        let before = config.ports.reserved.len();
        config.ports.reserved.retain(|r| *r != one);
        if config.ports.reserved.len() == before
            && config.ports.reserved.iter().any(|r| r.contains(port))
        {
            return Err(AppError::Invalid(format!(
                "{port} is inside a reserved range; change it in {}",
                paths.org(org).config_file().display()
            )));
        }
        config.ports.reserved.len() != before
    };
    if changed {
        write_org_config(paths, org, &config)?;
    }
    Ok(changed)
}

/// Records (or clears) the storage the org's shared state lives in, keeping the rest of
/// `config.yaml` as it is.
pub(crate) fn set_state_storage(paths: &Paths, org: &str, storage: Option<&str>) -> Result<()> {
    let mut config = org_config(paths, org)?;
    if config.state_storage.as_deref() == storage {
        return Ok(());
    }
    config.state_storage = storage.map(str::to_owned);
    config.validate().map_err(AppError::Invalid)?;
    let path = paths.org(org).config_file();
    let text = set_top_level(
        &fs::read_to_string(&path).unwrap_or_default(),
        "state_storage",
        storage,
    );
    if serde_yaml_ng::from_str::<Config>(&text).is_ok_and(|c| c == config) {
        fs::write(&path, text)?;
    } else {
        write_org_config(paths, org, &config)?;
    }
    Ok(())
}

/// Changes an org's display name, color, logo and backup storage, editing only those lines of its
/// `config.yaml` (comments and the rest stay as they are).
pub async fn org_set(paths: &Paths, org: &str, changes: OrgChanges) -> Result<OrgSummary> {
    if changes.display_name.is_none()
        && changes.color.is_none()
        && changes.logo.is_none()
        && changes.backup_storage.is_none()
    {
        return Err(AppError::Invalid(
            "nothing to change: pass --display-name, --color, --logo or --backup-storage"
                .to_owned(),
        ));
    }
    let mut config = org_config(paths, org)?;
    let path = paths.org(org).config_file();
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    if let Some(v) = changes.display_name {
        config.display_name = v.filter(|v| !v.trim().is_empty());
        text = set_top_level(&text, "display_name", config.display_name.as_deref());
    }
    if let Some(v) = changes.color {
        config.color = v
            .filter(|v| !v.trim().is_empty())
            .map(|c| c.trim().to_ascii_lowercase());
        text = set_top_level(&text, "color", config.color.as_deref());
    }
    if let Some(v) = changes.logo {
        config.logo = v
            .filter(|v| !v.trim().is_empty())
            .map(|l| l.trim().to_owned());
        text = set_top_level(&text, "logo", config.logo.as_deref());
    }
    if let Some(v) = changes.backup_storage {
        config.backup_storage = v
            .filter(|v| !v.trim().is_empty())
            .map(|s| s.trim().to_owned());
        text = set_top_level(&text, "backup_storage", config.backup_storage.as_deref());
    }
    config.validate().map_err(AppError::Invalid)?;
    // Only when the edited file then says exactly that.
    if serde_yaml_ng::from_str::<Config>(&text).is_ok_and(|c| c == config) {
        fs::write(&path, text)?;
    } else {
        write_org_config(paths, org, &config)?;
    }
    let ctx = Context::load(paths)?;
    summary(paths, org, &ctx).await
}

/// `text` with the top-level `key:` line set to `value` (quoted), added at the top when
/// missing, or removed for `None`.
fn set_top_level(text: &str, key: &str, value: Option<&str>) -> String {
    let prefix = format!("{key}:");
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let at = lines.iter().position(|l| l.starts_with(&prefix));
    let line = value.map(|v| {
        format!(
            "{key}: {}",
            serde_json::to_string(v).expect("a string serializes")
        )
    });
    match (at, line) {
        (Some(i), Some(l)) => lines[i] = l,
        (Some(i), None) => {
            lines.remove(i);
        }
        (None, Some(l)) => lines.insert(0, l),
        (None, None) => {}
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// `text` with `env` at the end of its `envs:` block list, if it has one.
fn insert_env(text: &str, env: &str) -> Option<String> {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let start = lines.iter().position(|l| l.trim_end() == "envs:")? + 1;
    let n = lines[start..]
        .iter()
        .take_while(|l| l.trim_start().starts_with("- "))
        .count();
    let first = lines.get(start).filter(|_| n > 0)?;
    let indent: String = first.chars().take_while(|c| *c == ' ').collect();
    lines.insert(start + n, format!("{indent}- {env}"));
    Some(lines.join("\n") + "\n")
}

/// Opens (migrating) an org's store. Its registry starts empty: the built-in services are
/// added only when asked for (`ikit registry builtin add`).
pub(crate) async fn open_org(
    paths: &Paths,
    name: &str,
) -> Result<(SqliteStore, ikit_state::OpenReport)> {
    Ok(SqliteStore::open(&paths.org(name).state_db()).await?)
}

/// Creates an org folder with its config and a state database. The first org
/// created becomes the active one.
pub async fn org_create(paths: &Paths, req: NewOrg) -> Result<OrgSummary> {
    if !ikit_core::is_slug(&req.name) {
        return Err(AppError::Invalid(format!(
            "invalid org name `{}`: use {}",
            req.name,
            ikit_core::SLUG_RULE
        )));
    }
    if paths.legacy_state_db().exists() {
        return Err(AppError::Invalid(
            "this ikit home predates orgs; run `ikit init` first to move it into the `default` org"
                .to_owned(),
        ));
    }
    let org = paths.org(&req.name);
    if org.dir.exists() {
        return Err(AppError::AlreadyExists(format!("org `{}`", req.name)));
    }

    let mut config = Config::for_org(&req.name);
    config.display_name = req.display_name;
    config.color = req.color.map(|c| c.to_ascii_lowercase());
    config.logo = req.logo.filter(|l| !l.trim().is_empty());
    if let Some(prefix) = req.prefix {
        config.prefix = prefix;
    }
    if let Some(envs) = req.envs {
        config.envs = envs;
    }
    config.validate().map_err(AppError::Invalid)?;
    // Prefixes are unique so a workload name always identifies its org.
    for other in org_names(paths)? {
        if org_config(paths, &other)?.prefix == config.prefix {
            return Err(AppError::AlreadyExists(format!(
                "workload prefix `{}` (used by org `{other}`)",
                config.prefix
            )));
        }
    }

    fs::create_dir_all(&org.dir)?;
    let created = async {
        write_org_config(paths, &req.name, &config)?;
        open_org(paths, &req.name).await?;
        Ok::<_, AppError>(())
    }
    .await;
    if let Err(e) = created {
        let _ = fs::remove_dir_all(&org.dir);
        return Err(e);
    }

    let mut ctx = Context::load(paths)?;
    if ctx.org.is_none() {
        ctx.org = Some(req.name.clone());
        ctx.save(paths)?;
    }
    summary(paths, &req.name, &ctx).await
}

async fn summary(paths: &Paths, name: &str, ctx: &Context) -> Result<OrgSummary> {
    let config = org_config(paths, name)?;
    let (store, _) = SqliteStore::open(&paths.org(name).state_db()).await?;
    let workloads = store.workloads().list(None).await?.len();
    Ok(OrgSummary {
        name: name.to_owned(),
        display_name: config.display_name,
        color: config.color,
        logo: config.logo,
        prefix: config.prefix,
        envs: config.envs,
        acme_email: config.edge.acme_email,
        state_storage: config.state_storage,
        remote: crate::remote_spec(paths, name)?.map(|s| s.describe()),
        backup_storage: config.backup_storage,
        workloads,
        active: ctx.org.as_deref() == Some(name),
        dir: paths.org(name).dir,
    })
}

pub async fn org_list(paths: &Paths) -> Result<Vec<OrgSummary>> {
    let ctx = Context::load(paths)?;
    let mut out = Vec::new();
    for name in org_names(paths)? {
        out.push(summary(paths, &name, &ctx).await?);
    }
    Ok(out)
}

pub async fn org_show(paths: &Paths, name: &str) -> Result<OrgSummary> {
    if !paths.org(name).state_db().exists() {
        return Err(not_found(name));
    }
    summary(paths, name, &Context::load(paths)?).await
}

/// Makes `name` the active org.
pub fn org_use(paths: &Paths, name: &str) -> Result<()> {
    if !paths.org(name).state_db().exists() {
        return Err(not_found(name));
    }
    let mut ctx = Context::load(paths)?;
    ctx.org = Some(name.to_owned());
    ctx.save(paths)
}

/// Deletes an org's folder (its database, registry, targets and profiles) and its keychain
/// entries. Refused while the org has workloads.
pub async fn org_remove(paths: &Paths, name: &str, secrets: &dyn SecretStore) -> Result<()> {
    if !paths.org(name).state_db().exists() {
        return Err(not_found(name));
    }
    let (store, _) = SqliteStore::open(&paths.org(name).state_db()).await?;
    let workloads: Vec<String> = store
        .workloads()
        .list(None)
        .await?
        .into_iter()
        .map(|w| w.name)
        .collect();
    if !workloads.is_empty() {
        return Err(AppError::Invalid(format!(
            "org `{name}` still has workloads ({}); remove them first with `ikit --org {name} wl rm <name>`",
            workloads.join(", ")
        )));
    }
    for p in store.profiles().list(None).await? {
        if !p.secret_keys.is_empty() {
            secrets.delete(&format!("org/{name}/profile/{}/{}", p.kind, p.name))?;
        }
    }
    for login in store.registry().logins().await? {
        secrets.delete(&format!("org/{name}/registry/{}", login.host))?;
    }
    for key in crate::up::secret_keys(name, &org_config(paths, name)?.envs) {
        secrets.delete(&key)?;
    }
    drop(store);
    fs::remove_dir_all(paths.org(name).dir)?;

    let mut ctx = Context::load(paths)?;
    ctx.workloads.remove(name);
    if ctx.org.as_deref() == Some(name) {
        ctx.org = None;
    }
    ctx.save(paths)
}

/// The one org with a workload named `workload`, else the org whose prefix matches the
/// name's, if any.
pub fn find_org_for_workload(paths: &Paths, workload: &str) -> Result<Option<String>> {
    if ikit_core::is_slug(workload) {
        let mut having = org_names(paths)?
            .into_iter()
            .filter(|o| paths.org(o).workload_spec(workload).exists());
        if let (Some(org), None) = (having.next(), having.next()) {
            return Ok(Some(org));
        }
    }
    let Ok(parsed) = workload.parse::<WorkloadName>() else {
        return Ok(None);
    };
    for name in org_names(paths)? {
        if org_config(paths, &name)?.prefix == parsed.prefix {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ikit_core::{Connection, ProfileKind};

    use super::*;
    use crate::{AddProfile, App, MemorySecretStore};

    fn new_org(name: &str) -> NewOrg {
        NewOrg {
            name: name.to_owned(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn named_workloads_are_found_by_their_spec() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let secrets = Arc::new(MemorySecretStore::default());
        let mut apps = Vec::new();
        for org in ["acme", "globex"] {
            org_create(&paths, new_org(org)).await.unwrap();
            crate::testing::no_port_probe(&paths, org);
            let app = App::open(&paths, org, secrets.clone()).await.unwrap();
            app.target_attach("vm", Connection::Local).await.unwrap();
            apps.push(app);
        }
        apps[1]
            .workload_create("dev", "vm", Some("api-{env}"))
            .await
            .unwrap();
        assert_eq!(
            find_org_for_workload(&paths, "api-dev").unwrap().as_deref(),
            Some("globex")
        );
        // A name two orgs use is found in neither.
        for app in &apps {
            app.workload_create("dev", "vm", Some("shared"))
                .await
                .unwrap();
        }
        assert_eq!(find_org_for_workload(&paths, "shared").unwrap(), None);
    }

    #[tokio::test]
    async fn orgs_are_isolated_and_named_by_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let secrets = Arc::new(MemorySecretStore::default());

        let acme = org_create(&paths, new_org("acme")).await.unwrap();
        assert!(acme.active, "first org becomes active");
        let gx = NewOrg {
            prefix: Some("gx".into()),
            envs: Some(vec!["dev".into(), "uat".into()]),
            ..new_org("globex")
        };
        let globex = org_create(&paths, gx).await.unwrap();
        assert!(!globex.active);
        assert!(paths.org("globex").state_db().exists());
        crate::testing::no_port_probe(&paths, "acme");
        crate::testing::no_port_probe(&paths, "globex");

        for (org, target) in [("acme", "vm"), ("globex", "vm")] {
            let app = App::open(&paths, org, secrets.clone()).await.unwrap();
            app.target_attach(target, Connection::Local).await.unwrap();
            app.workload_create("dev", target, None).await.unwrap();
        }
        let acme_app = App::open(&paths, "acme", secrets.clone()).await.unwrap();
        let globex_app = App::open(&paths, "globex", secrets.clone()).await.unwrap();
        assert_eq!(
            acme_app.workload_list(None).await.unwrap()[0].name,
            "dev-wl-acme-00001"
        );
        assert_eq!(
            globex_app.workload_list(None).await.unwrap()[0].name,
            "dev-gx-00001"
        );
        assert!(
            globex_app.workload_create("qa", "vm", None).await.is_err(),
            "globex has no qa env"
        );

        assert_eq!(
            find_org_for_workload(&paths, "dev-gx-00001")
                .unwrap()
                .as_deref(),
            Some("globex")
        );
        assert_eq!(
            find_org_for_workload(&paths, "dev-wl-acme-00001")
                .unwrap()
                .as_deref(),
            Some("acme")
        );
        assert_eq!(find_org_for_workload(&paths, "dev-zz-00001").unwrap(), None);

        let listed = org_list(&paths).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|o| (o.name.as_str(), o.workloads))
                .collect::<Vec<_>>(),
            [("acme", 1), ("globex", 1)]
        );
    }

    #[tokio::test]
    async fn create_validates_and_rejects_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        org_create(&paths, new_org("acme")).await.unwrap();
        assert!(matches!(
            org_create(&paths, new_org("acme")).await,
            Err(AppError::AlreadyExists(_))
        ));
        assert!(matches!(
            org_create(&paths, new_org("Bad")).await,
            Err(AppError::Invalid(_))
        ));
        let same_prefix = NewOrg {
            prefix: Some("wl-acme".into()),
            ..new_org("acme2")
        };
        assert!(matches!(
            org_create(&paths, same_prefix).await,
            Err(AppError::AlreadyExists(_))
        ));
        assert!(!paths.org("acme2").dir.exists(), "nothing left behind");
    }

    #[tokio::test]
    async fn remove_refuses_with_workloads_and_cleans_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path());
        let secrets = Arc::new(MemorySecretStore::default());
        org_create(&paths, new_org("acme")).await.unwrap();
        crate::testing::no_port_probe(&paths, "acme");
        let app = App::open(&paths, "acme", secrets.clone()).await.unwrap();
        let profile = AddProfile {
            kind: ProfileKind::Zerotier,
            name: "zt".into(),
            values: [("api_token".to_owned(), "t".to_owned())].into(),
        };
        app.profile_add(profile).await.unwrap();
        app.target_attach("vm", Connection::Local).await.unwrap();
        app.workload_create("dev", "vm", None).await.unwrap();

        assert!(matches!(
            org_remove(&paths, "acme", secrets.as_ref()).await,
            Err(AppError::Invalid(_))
        ));
        app.workload_remove("dev-wl-acme-00001", crate::ResourcePolicy::Refuse)
            .await
            .unwrap();
        drop(app);
        org_remove(&paths, "acme", secrets.as_ref()).await.unwrap();
        assert!(!paths.org("acme").dir.exists());
        assert_eq!(secrets.get("org/acme/profile/zerotier/zt").unwrap(), None);
        assert_eq!(Context::load(&paths).unwrap().org, None);
    }

    #[tokio::test]
    async fn reserving_ports() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path());
        org_create(
            &paths,
            NewOrg {
                name: "acme".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(org_reserve_port(&paths, "acme", 9000, true).unwrap());
        assert!(
            !org_reserve_port(&paths, "acme", 9000, true).unwrap(),
            "once"
        );
        assert!(
            org_config(&paths, "acme")
                .unwrap()
                .ports
                .reserved_by_org(9000)
                .is_some()
        );
        assert!(org_reserve_port(&paths, "acme", 9000, false).unwrap());
        assert!(
            org_config(&paths, "acme")
                .unwrap()
                .ports
                .reserved_by_org(9000)
                .is_none()
        );
        assert!(
            org_reserve_port(&paths, "acme", 80, true).is_err(),
            "below 1024"
        );
    }

    #[tokio::test]
    async fn add_env_keeps_comments() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path());
        org_create(
            &paths,
            NewOrg {
                name: "acme".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let file = paths.org("acme").config_file();
        fs::write(
            &file,
            "# ours\nprefix: wl-acme\nenvs:\n- dev # first\n- qa\nrequire_digest_envs:\n- prod\n",
        )
        .unwrap();
        assert!(org_add_env(&paths, "acme", "demo").unwrap());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "# ours\nprefix: wl-acme\nenvs:\n- dev # first\n- qa\n- demo\nrequire_digest_envs:\n- prod\n"
        );
        assert!(!org_add_env(&paths, "acme", "demo").unwrap());
        assert!(org_add_env(&paths, "acme", "My-Env").is_err());
        // An inline list is rewritten.
        fs::write(&file, "prefix: wl-acme\nenvs: [dev]\n").unwrap();
        org_add_env(&paths, "acme", "demo").unwrap();
        assert_eq!(org_config(&paths, "acme").unwrap().envs, ["dev", "demo"]);
    }

    #[tokio::test]
    async fn colors_are_set_on_create_changed_in_place_and_cleared() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::new(tmp.path());
        let made = org_create(
            &paths,
            NewOrg {
                name: "acme".into(),
                color: Some("#0D8AF0".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(made.color.as_deref(), Some("#0d8af0"));
        let bad = org_create(
            &paths,
            NewOrg {
                name: "globex".into(),
                color: Some("blue".into()),
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(bad, Err(AppError::Invalid(m)) if m.contains("color")));

        // Changing it edits that line only; comments stay.
        let file = paths.org("acme").config_file();
        fs::write(
            &file,
            "# ours\ncolor: \"#0d8af0\"\nprefix: wl-acme\nenvs:\n- dev\n",
        )
        .unwrap();
        let set = |color: Option<&str>| OrgChanges {
            color: Some(color.map(String::from)),
            ..Default::default()
        };
        let s = org_set(&paths, "acme", set(Some("#22C55E"))).await.unwrap();
        assert_eq!(s.color.as_deref(), Some("#22c55e"));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "# ours\ncolor: \"#22c55e\"\nprefix: wl-acme\nenvs:\n- dev\n"
        );
        assert!(org_set(&paths, "acme", set(Some("#12345"))).await.is_err());
        assert_eq!(
            org_config(&paths, "acme").unwrap().color.as_deref(),
            Some("#22c55e")
        );

        let s = org_set(&paths, "acme", set(None)).await.unwrap();
        assert_eq!(s.color, None);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "# ours\nprefix: wl-acme\nenvs:\n- dev\n"
        );
        assert!(
            org_set(&paths, "acme", OrgChanges::default())
                .await
                .is_err()
        );

        let logo = |l: &str| OrgChanges {
            logo: Some(Some(l.to_owned())),
            ..Default::default()
        };
        let s = org_set(&paths, "acme", logo("https://acme.dev/logo.svg"))
            .await
            .unwrap();
        assert_eq!(s.logo.as_deref(), Some("https://acme.dev/logo.svg"));
        for bad in [
            "http://acme.dev/logo.png",
            "javascript:alert(1)",
            "https://x/\"onload=1",
        ] {
            assert!(org_set(&paths, "acme", logo(bad)).await.is_err(), "{bad}");
        }
    }
}
