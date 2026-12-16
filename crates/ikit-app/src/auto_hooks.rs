//! Hooks ikit attaches itself. A script whose header says `attach: { hook, phase }` is
//! added as that hook to every workload that needs it:
//!
//! - the workload has the service the script runs on (`runs_on: service:postgres`), and
//!   a CSV script runs once in each instance of it some row uses (`ikit svc db`), and
//! - for a CSV script, a service gives it a row: its image declares every column
//!   (`create-service-dbs`: DB_NAME, DB_USER and DB_PASSWORD).
//!
//! It is kept in step whenever a workload's services change, when such a script is added,
//! and before each apply; a workload that stops needing it loses it. Someone removing it
//! is remembered (`hook_optouts`): ikit doesn't add it back to that workload.

use std::collections::BTreeSet;

use ikit_core::{HookAction, RunsOn, Script, ScriptAction, ServiceInstance, SqlEngine};
use ikit_state::NewHook;

use crate::{App, Result};

/// What syncing a workload's attached hooks changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoHookChanges {
    /// `(hook, script)` attached.
    pub added: Vec<(String, String)>,
    /// Hooks taken off: the workload no longer needs them.
    pub removed: Vec<String>,
}

impl AutoHookChanges {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    /// One line per change, for logs and plans.
    pub fn lines(&self) -> Vec<String> {
        self.added
            .iter()
            .map(|(h, s)| format!("+ hook {h} (runs {s}; attached by ikit)"))
            .chain(
                self.removed
                    .iter()
                    .map(|h| format!("- hook {h} (no longer needed)")),
            )
            .collect()
    }
}

/// The instances a script with `runs_on: service:<name>` can run in: the one of that name,
/// the instances of that registry service and, for postgres, every postgres (postgis, …).
pub(crate) fn run_targets<'a>(
    name: &str,
    services: impl IntoIterator<Item = &'a ServiceInstance>,
) -> Vec<&'a ServiceInstance> {
    let pg = SqlEngine::detect(name) == Some(SqlEngine::Postgres);
    services
        .into_iter()
        .filter(|s| s.name == name || s.registry_service == name || (pg && s.is_postgres()))
        .collect()
}

/// Which of `targets` (from [`run_targets`] for `name`) the service `s` uses: the one it
/// picked (`ikit svc db`), else the one named `name`, else the only one.
pub(crate) fn target_of<'a>(
    s: &ServiceInstance,
    name: &str,
    targets: &[&'a ServiceInstance],
) -> Option<&'a ServiceInstance> {
    let picked = s
        .uses
        .values()
        .find_map(|i| targets.iter().find(|t| &t.name == i));
    picked
        .or_else(|| targets.iter().find(|t| t.name == name))
        .or(match targets {
            [one] => Some(one),
            _ => None,
        })
        .copied()
}

/// The hooks `script` should be attached as in a workload with `services` (each with the
/// env var names its image declares), as `(hook, on)`: none when it isn't needed. A CSV
/// script running in a service runs once per instance some row uses, the default one as
/// `attach.hook` and each other as `<hook>-<instance>` with `on` set.
pub(crate) fn wanted(
    script: &Script,
    services: &[(&ServiceInstance, BTreeSet<String>)],
) -> Vec<(String, Option<String>)> {
    let Some(attach) = &script.spec.attach else {
        return vec![];
    };
    if !attach.services.iter().all(|want| {
        services
            .iter()
            .any(|(s, _)| &s.name == want || &s.registry_service == want)
    }) {
        return vec![];
    }
    let rows = |s: &ServiceInstance, declared: &BTreeSet<String>| match &script.spec.csv {
        None => true,
        Some(csv) => {
            csv.services.is_none_or(|g| s.group == g)
                && csv.columns.iter().all(|c| declared.contains(c))
        }
    };
    let RunsOn::Service(name) = &script.runs_on else {
        let any = script.spec.csv.is_none() || services.iter().any(|(s, d)| rows(s, d));
        return if any {
            vec![(attach.hook.clone(), None)]
        } else {
            vec![]
        };
    };
    let targets = run_targets(name, services.iter().map(|(s, _)| *s));
    let default = targets
        .iter()
        .find(|t| &t.name == name)
        .or(match targets.as_slice() {
            [one] => Some(one),
            _ => None,
        })
        .copied();
    let used: BTreeSet<&str> = if script.spec.csv.is_none() {
        default.map(|d| d.name.as_str()).into_iter().collect()
    } else {
        services
            .iter()
            .filter(|(s, d)| rows(s, d))
            .filter_map(|(s, _)| target_of(s, name, &targets))
            .map(|t| t.name.as_str())
            .collect()
    };
    used.into_iter()
        .map(|t| {
            if default.is_some_and(|d| d.name == t) {
                let on = (t != name).then(|| t.to_owned());
                (attach.hook.clone(), on)
            } else {
                (format!("{}-{t}", attach.hook), Some(t.to_owned()))
            }
        })
        .collect()
}

impl App {
    /// The changes [`App::sync_auto_hooks`] would make, without making them.
    pub async fn auto_hooks_pending(&self, workload: &str) -> Result<AutoHookChanges> {
        self.auto_hooks(workload, false).await
    }

    /// Attaches the hooks `workload` needs and takes off the ones it no longer does.
    pub async fn sync_auto_hooks(&self, workload: &str) -> Result<AutoHookChanges> {
        self.auto_hooks(workload, true).await
    }

    /// [`App::sync_auto_hooks`] for every workload; failures are logged, not returned.
    pub(crate) async fn sync_auto_hooks_all(&self) {
        let Ok(wls) = self.workload_list(None).await else {
            return;
        };
        for wl in wls {
            if let Err(e) = self.sync_auto_hooks(&wl.name).await {
                tracing::warn!("attaching hooks to {}: {e}", wl.name);
            }
        }
    }

    async fn auto_hooks(&self, workload: &str, write: bool) -> Result<AutoHookChanges> {
        let wl = self.workload_get(workload).await?;
        let scripts: Vec<Script> = self
            .store
            .scripts()
            .list()
            .await?
            .into_iter()
            .filter(|s| s.spec.attach.is_some())
            .collect();
        let hooks = self.store.hooks().list(wl.id).await?;
        let mut changes = AutoHookChanges::default();
        if scripts.is_empty() && hooks.iter().all(|h| h.auto.is_none()) {
            return Ok(changes);
        }
        let instances = self.services_list(workload).await?;
        let mut services = Vec::new();
        for s in &instances {
            let (_, version) = self.service_show(workload, &s.name).await?;
            let declared: BTreeSet<String> =
                version.spec.env.iter().map(|e| e.name.clone()).collect();
            services.push((s, declared));
        }
        let optouts = self.store.hooks().optouts(wl.id).await?;
        let mut keep = BTreeSet::new();
        for script in &scripts {
            let attach = script.spec.attach.as_ref().expect("filtered");
            for (hook, on) in wanted(script, &services) {
                keep.insert(hook.clone());
                let action = HookAction::Script(ScriptAction {
                    script: script.name.clone(),
                    params: Default::default(),
                    on,
                });
                match hooks.iter().find(|h| h.name == hook) {
                    // ikit's own, now in another service: put back with the new one.
                    Some(h) if h.auto.is_some() && h.action != action => {
                        if write {
                            self.store.hooks().delete(wl.id, &hook).await?;
                        }
                        changes.removed.push(hook.clone());
                    }
                    Some(_) => continue,
                    None if optouts.contains(&hook) => continue,
                    None => {}
                }
                if write {
                    self.store
                        .hooks()
                        .insert(
                            wl.id,
                            NewHook {
                                name: &hook,
                                phase: attach.phase,
                                fail_on_error: true,
                                action: &action,
                                auto: Some(&script.name),
                            },
                        )
                        .await?;
                }
                changes.added.push((hook, script.name.clone()));
            }
        }
        for h in hooks.iter().filter(|h| h.auto.is_some()) {
            if !keep.contains(&h.name) {
                if write {
                    self.store.hooks().delete(wl.id, &h.name).await?;
                }
                changes.removed.push(h.name.clone());
            }
        }
        if write && !changes.is_empty() {
            self.write_spec(workload).await?;
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ikit_core::registry::EnvVar;
    use ikit_core::{Category, Connection, HookPhase};

    use crate::testing::app;
    use ikit_core::{HookAction, ServiceInstance};

    use crate::{NewHookRequest, ScriptAddRequest, ServiceRequest, VersionChanges};

    const WL: &str = "dev-wl-acme-00001";
    const SCRIPT: &str = "#!/bin/sh\n# ikit:\n#   name: create-service-dbs\n#   runs_on: service:postgres\n#   input:\n#     csv:\n#       columns: [DB_NAME, DB_USER, DB_PASSWORD]\n#   attach: { hook: service-dbs, phase: post-data }\necho ok\n";

    fn req(registry: &str, env: &[(&str, &str)]) -> ServiceRequest {
        ServiceRequest {
            name: None,
            registry: registry.into(),
            constraint: "*".parse().unwrap(),
            group: Category::Data,
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            backends: Vec::new(),
        }
    }

    fn plain(name: &str) -> EnvVar {
        EnvVar {
            name: name.into(),
            required: false,
            secret: false,
            default: None,
            allowed: vec![],
            from: None,
            when: None,
            description: None,
            generate: None,
            ask: None,
            ask_key: None,
            ask_scope: None,
            keep: false,
        }
    }

    async fn hooks(app: &crate::App) -> Vec<(String, Option<String>)> {
        app.hook_list(WL)
            .await
            .unwrap()
            .into_iter()
            .map(|h| (h.name, h.auto))
            .collect()
    }

    #[tokio::test]
    async fn attaches_where_needed_and_respects_removal() {
        let (dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let file = dir.path().join("create-service-dbs.sh");
        std::fs::write(&file, SCRIPT).unwrap();
        app.script_add(ScriptAddRequest {
            file,
            name: None,
            runs_on: None,
            interpreter: None,
            description: None,
            params: BTreeMap::new(),
        })
        .await
        .unwrap();
        // redis reads DB_NAME, DB_USER and DB_PASSWORD, as an app with a database would.
        let entry = app.registry_show("redis").await.unwrap();
        let version = entry.versions.last().unwrap().version.clone();
        let changes = VersionChanges {
            env: vec![plain("DB_NAME"), plain("DB_USER"), plain("DB_PASSWORD")],
            ..Default::default()
        };
        app.registry_env_update("redis", &version, changes, true)
            .await
            .unwrap();

        // postgres alone: nothing has a database to make.
        app.services_add(WL, vec![req("postgres", &[("POSTGRES_PASSWORD", "pw")])])
            .await
            .unwrap();
        assert!(hooks(&app).await.is_empty());

        // An app with DB_* vars: attached, as post-data, by ikit.
        app.services_add(WL, vec![req("redis", &[])]).await.unwrap();
        assert_eq!(
            hooks(&app).await,
            [("service-dbs".into(), Some("create-service-dbs".into()))]
        );
        let h = &app.hook_list(WL).await.unwrap()[0];
        assert_eq!(h.phase, HookPhase::PostData);

        // Removed by someone: it stays off, and plan doesn't propose it.
        app.hook_remove(WL, "service-dbs").await.unwrap();
        assert!(app.sync_auto_hooks(WL).await.unwrap().is_empty());
        assert!(hooks(&app).await.is_empty());
        assert!(app.auto_hooks_pending(WL).await.unwrap().is_empty());

        // Added back by hand: a person's hook, kept as it is.
        app.hook_add(
            WL,
            NewHookRequest {
                name: "service-dbs".into(),
                phase: HookPhase::PostData,
                fail_on_error: None,
                action: crate::HookRequest::Script {
                    script: "create-service-dbs".into(),
                    params: BTreeMap::new(),
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(hooks(&app).await, [("service-dbs".into(), None)]);

        // Taken off by hand again, then the app goes: an attached one would go with it.
        app.hook_remove(WL, "service-dbs").await.unwrap();
        app.store
            .hooks()
            .set_optout(app.workload_get(WL).await.unwrap().id, "service-dbs", false)
            .await
            .unwrap();
        assert_eq!(app.sync_auto_hooks(WL).await.unwrap().added.len(), 1);
        app.services_remove(WL, &["redis".into()]).await.unwrap();
        assert!(hooks(&app).await.is_empty(), "no app needs a database now");
    }

    async fn on(app: &crate::App) -> Vec<(String, Option<String>)> {
        app.hook_list(WL)
            .await
            .unwrap()
            .into_iter()
            .map(|h| match h.action {
                HookAction::Script(a) => (h.name, a.on),
                _ => unreachable!("only script hooks here"),
            })
            .collect()
    }

    #[tokio::test]
    async fn runs_once_in_each_postgres_apps_use() {
        let (dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let file = dir.path().join("create-service-dbs.sh");
        std::fs::write(&file, SCRIPT).unwrap();
        app.script_add(ScriptAddRequest {
            file,
            name: None,
            runs_on: None,
            interpreter: None,
            description: None,
            params: BTreeMap::new(),
        })
        .await
        .unwrap();
        // redis as an app with a database user and a URL built from postgres.
        let entry = app.registry_show("redis").await.unwrap();
        let version = entry.versions.last().unwrap().version.clone();
        let url = EnvVar {
            from: Some("template:postgresql://{{service:postgres.host}}/app".into()),
            ..plain("DATABASE_URL")
        };
        let changes = VersionChanges {
            env: vec![
                plain("DB_NAME"),
                plain("DB_USER"),
                plain("DB_PASSWORD"),
                url,
            ],
            ..Default::default()
        };
        app.registry_env_update("redis", &version, changes, true)
            .await
            .unwrap();
        let pw = [("POSTGRES_PASSWORD", "pw")];
        let pg2 = ServiceRequest {
            name: Some("pg2".into()),
            ..req("postgres", &pw)
        };
        app.services_add(WL, vec![req("postgres", &pw), pg2, req("redis", &[])])
            .await
            .unwrap();
        // Nothing picked: the one named postgres.
        assert_eq!(on(&app).await, [("service-dbs".into(), None)]);

        assert_eq!(
            app.service_db(WL, "redis", Some("pg2")).await.unwrap(),
            ["redis"]
        );
        assert_eq!(
            on(&app).await,
            [("service-dbs-pg2".into(), Some("pg2".into()))]
        );
        let (redis, _) = app.service_show(WL, "redis").await.unwrap();
        assert_eq!(redis.uses["postgres"], "pg2");
        assert!(
            app.services_remove(WL, &["pg2".into()]).await.is_err(),
            "redis still uses it"
        );
        assert!(
            app.service_db(WL, "redis", Some("redis")).await.is_err(),
            "not a postgres"
        );

        assert_eq!(app.service_db(WL, "redis", None).await.unwrap(), ["redis"]);
        assert_eq!(on(&app).await, [("service-dbs".into(), None)]);
        app.services_remove(WL, &["pg2".into()]).await.unwrap();
    }

    #[test]
    fn run_in_moves_the_script_and_its_service_params() {
        let mut script = sample_script();
        script.spec.params = vec![ikit_core::ScriptParam {
            name: "PGUSER".into(),
            from: Some("service.postgres.env.POSTGRES_USER".parse().unwrap()),
            value: None,
            default: Some("postgres".into()),
            required: true,
            secret: false,
        }];
        crate::scripts::run_in(&mut script, "pg2");
        assert_eq!(script.runs_on, ikit_core::RunsOn::Service("pg2".into()));
        let from = script.spec.params[0].from.as_ref().unwrap().to_string();
        assert_eq!(from, "service.pg2.env.POSTGRES_USER");
    }

    fn sample_script() -> ikit_core::Script {
        ikit_core::Script {
            id: 1,
            name: "s".into(),
            description: String::new(),
            interpreter: ikit_core::Interpreter::Sh,
            runs_on: ikit_core::RunsOn::Service("postgres".into()),
            body: String::new(),
            checksum: String::new(),
            spec: ikit_core::ScriptSpec {
                csv: Some(ikit_core::CsvInput {
                    header: "h".into(),
                    columns: vec!["DB_NAME".into()],
                    optional: vec![],
                    services: None,
                    arg: true,
                }),
                attach: Some(ikit_core::ScriptAttach {
                    services: vec![],
                    hook: "h".into(),
                    phase: HookPhase::PostData,
                }),
                ..Default::default()
            },
            source: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn each_row_goes_to_the_postgres_its_service_uses() {
        let inst = |name: &str, registry: &str, image: &str| ServiceInstance {
            id: 1,
            name: name.into(),
            group: Category::Data,
            registry_service: registry.into(),
            constraint: "latest".parse().unwrap(),
            version_id: 1,
            version: "1.0.0".parse().unwrap(),
            image: image.into(),
            digest: None,
            deprecated: false,
            env: BTreeMap::new(),
            secret_env: vec![],
            publish: vec![],
            hardening: Default::default(),
            replicas: None,
            uses: BTreeMap::new(),
            depends_on: vec![],
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let pg = inst("postgres", "postgres", "postgres:17");
        let gis = inst("maps-db", "postgis", "postgis/postgis:17-3.5");
        let mut app = inst("api", "api", "acme/api:1");
        let all = [pg.clone(), gis.clone(), app.clone()];
        let targets = super::run_targets("postgres", &all);
        assert_eq!(targets.len(), 2, "postgis is a postgres too");
        let to =
            |s: &ServiceInstance| super::target_of(s, "postgres", &targets).map(|t| t.name.clone());
        assert_eq!(to(&app).as_deref(), Some("postgres"));
        app.uses.insert("postgis".into(), "maps-db".into());
        assert_eq!(to(&app).as_deref(), Some("maps-db"));
        // Neither named postgres and no pick: no default to guess.
        let none = [inst("a", "postgres", "postgres:17"), gis];
        let targets = super::run_targets("postgres", &none);
        assert_eq!(
            super::target_of(&none[0], "postgres", &[targets[1]]).map(|t| t.name.as_str()),
            Some("maps-db")
        );
        assert!(super::target_of(&inst("x", "x", "x"), "postgres", &targets).is_none());
    }

    #[test]
    fn needs_the_service_it_runs_on_and_a_row() {
        assert!(
            super::wanted(&sample_script(), &[]).is_empty(),
            "no postgres"
        );
    }
}
