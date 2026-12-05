//! Hooks ikit attaches itself. A script whose header says `attach: { hook, phase }` is
//! added as that hook to every workload that needs it:
//!
//! - the workload has the service the script runs on (`runs_on: service:postgres`), and
//! - for a CSV script, a service gives it a row: its image declares every column
//!   (`create-service-dbs`: DB_NAME, DB_USER and DB_PASSWORD).
//!
//! It is kept in step whenever a workload's services change, when such a script is added,
//! and before each apply; a workload that stops needing it loses it. Someone removing it
//! is remembered (`hook_optouts`): ikit doesn't add it back to that workload.

use std::collections::BTreeSet;

use ikit_core::{HookAction, RunsOn, Script, ScriptAction, ServiceInstance};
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

/// Whether `script` is needed by a workload with `services`, each with the env var names
/// its image declares.
pub(crate) fn needed(script: &Script, services: &[(&ServiceInstance, BTreeSet<String>)]) -> bool {
    let Some(attach) = &script.spec.attach else {
        return false;
    };
    if !attach.services.iter().all(|want| {
        services
            .iter()
            .any(|(s, _)| &s.name == want || &s.registry_service == want)
    }) {
        return false;
    }
    if let RunsOn::Service(name) = &script.runs_on
        && !services.iter().any(|(s, _)| &s.name == name)
    {
        return false;
    }
    match &script.spec.csv {
        None => true,
        Some(csv) => services.iter().any(|(s, declared)| {
            csv.services.is_none_or(|g| s.group == g)
                && csv.columns.iter().all(|c| declared.contains(c))
        }),
    }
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
        let mut wanted = BTreeSet::new();
        for script in scripts.iter().filter(|s| needed(s, &services)) {
            let attach = script.spec.attach.as_ref().expect("filtered");
            wanted.insert(attach.hook.clone());
            if hooks.iter().any(|h| h.name == attach.hook) || optouts.contains(&attach.hook) {
                continue;
            }
            if write {
                let action = HookAction::Script(ScriptAction {
                    script: script.name.clone(),
                    params: Default::default(),
                });
                self.store
                    .hooks()
                    .insert(
                        wl.id,
                        NewHook {
                            name: &attach.hook,
                            phase: attach.phase,
                            fail_on_error: true,
                            action: &action,
                            auto: Some(&script.name),
                        },
                    )
                    .await?;
            }
            changes
                .added
                .push((attach.hook.clone(), script.name.clone()));
        }
        for h in hooks.iter().filter(|h| h.auto.is_some()) {
            if !wanted.contains(&h.name) {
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

    #[test]
    fn needs_the_service_it_runs_on_and_a_row() {
        let script: ikit_core::Script = ikit_core::Script {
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
        };
        assert!(!super::needed(&script, &[]), "no postgres");
    }
}
