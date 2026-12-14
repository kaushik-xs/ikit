//! Env history: listing what changed, recording secret exports, and restoring a service's
//! env to how it was before a change.
//!
//! Changes are recorded where they are made ([`App::service_edit`], registry version
//! edits), in the same transaction, so a change from the CLI, the console or MCP is never
//! missing from the history and a failed one is never in it.

use std::collections::{BTreeMap, BTreeSet};

use ikit_core::env_history::{EnvChangeEntry, EnvChangeKind, EnvChangeRecord, EnvHistoryQuery};
use ikit_state::EnvHistoryWrite;
use serde::Serialize;

use crate::services::ServiceEdit;
use crate::{App, AppError, Result};

/// `detail` of a secret's change when it had no value before: restoring to before it
/// unsets it (its old value isn't kept, but there wasn't one).
pub(crate) const NOT_SET_BEFORE: &str = "was not set before";

/// A new batch id: one per action, shared by the changes it makes.
pub(crate) fn batch_id() -> String {
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes).expect("system randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What restoring a service's env to before a change does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RestorePlan {
    /// The change restored to before (its batch, and every later change).
    pub to: i64,
    pub batch: String,
    /// Plain values to put back.
    pub set: BTreeMap<String, String>,
    /// Values (plain or secret) that weren't set before.
    pub unset: Vec<String>,
    /// Secrets that had another value before: it isn't kept, so they need entering again
    /// (or generating, if ikit generates them).
    pub reenter: Vec<String>,
    /// How many changes it undoes.
    pub undoes: usize,
}

impl RestorePlan {
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.unset.is_empty()
    }
}

impl App {
    /// Env changes, newest first.
    pub async fn env_history(&self, q: &EnvHistoryQuery<'_>) -> Result<Vec<EnvChangeRecord>> {
        Ok(self.store.workloads().env_history(q).await?)
    }

    /// Records that `service`'s secrets in `names` left ikit in a `.env`.
    pub async fn env_record_export(
        &self,
        workload: &str,
        service: &str,
        names: &[String],
    ) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let (svc, _) = self.service_show(workload, service).await?;
        let entries: Vec<EnvChangeEntry> = names
            .iter()
            .map(|n| EnvChangeEntry {
                workload: Some(workload.to_owned()),
                service: Some(service.to_owned()),
                registry: svc.registry_service.clone(),
                version: svc.version.to_string(),
                name: n.clone(),
                change: EnvChangeKind::Exported,
                secret: true,
                old_value: None,
                new_value: None,
                detail: None,
            })
            .collect();
        let batch = batch_id();
        self.store
            .workloads()
            .record_env(EnvHistoryWrite {
                batch: &batch,
                actor: &self.actor,
                entries: &entries,
            })
            .await?;
        Ok(())
    }

    /// What putting `service`'s env back to how it was before change `to` (and everything
    /// after it) would do.
    pub async fn env_restore_plan(
        &self,
        workload: &str,
        service: &str,
        to: i64,
    ) -> Result<RestorePlan> {
        let all = self
            .env_history(&EnvHistoryQuery {
                workload: Some(workload),
                service: Some(service),
                limit: i64::MAX,
                ..Default::default()
            })
            .await?;
        let target = all.iter().find(|r| r.id == to).ok_or_else(|| {
            AppError::NotFound(format!("env change #{to} of {service} in {workload}"))
        })?;
        let from = all
            .iter()
            .filter(|r| r.batch == target.batch)
            .map(|r| r.id)
            .min()
            .unwrap_or(to);
        // Oldest first: each var's first change in the range says how it was before.
        let mut range: Vec<&EnvChangeRecord> = all
            .iter()
            .filter(|r| r.id >= from && r.change != EnvChangeKind::Exported)
            .collect();
        range.sort_by_key(|r| r.id);
        let (svc, _) = self.service_show(workload, service).await?;
        let mut plan = RestorePlan {
            to,
            batch: target.batch.clone(),
            undoes: range.len(),
            ..Default::default()
        };
        let mut seen = BTreeSet::new();
        for r in range {
            if !seen.insert(r.name.clone()) {
                continue;
            }
            if r.secret {
                let was_unset = r
                    .detail
                    .as_deref()
                    .is_some_and(|d| d.contains(NOT_SET_BEFORE));
                let is_set = svc.secret_env.contains(&r.name);
                match (was_unset, is_set) {
                    (true, true) => plan.unset.push(r.name.clone()),
                    (true, false) => {}
                    // Set before: its old value isn't kept.
                    (false, _) => plan.reenter.push(r.name.clone()),
                }
                continue;
            }
            match (&r.old_value, svc.env.get(&r.name)) {
                (Some(old), now) if now != Some(old) => {
                    plan.set.insert(r.name.clone(), old.clone());
                }
                (None, Some(_)) => plan.unset.push(r.name.clone()),
                _ => {}
            }
        }
        Ok(plan)
    }

    /// Puts `service`'s plain values back as they were before change `to`, and unsets
    /// what wasn't set then. Secrets that had another value are left for someone to
    /// enter again ([`RestorePlan::reenter`]). Recorded as a change of its own.
    pub async fn env_restore(&self, workload: &str, service: &str, to: i64) -> Result<RestorePlan> {
        let plan = self.env_restore_plan(workload, service, to).await?;
        if plan.is_empty() {
            return Ok(plan);
        }
        let edit = ServiceEdit {
            set: plan.set.clone(),
            unset: plan.unset.clone(),
            ..ServiceEdit::default()
        };
        let note = format!("restored to before #{to}");
        self.service_edit_noted(workload, service, edit, Some(&note))
            .await?;
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ikit_core::{Category, Connection};

    use super::*;
    use crate::ServiceRequest;
    use crate::testing::app;

    const WL: &str = "dev-wl-acme-00001";

    async fn setup() -> (tempfile::TempDir, App) {
        let (dir, app, _) = app().await;
        let app = app.with_actor("cli:tester");
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        app.services_add(
            WL,
            vec![ServiceRequest {
                name: None,
                registry: "redis".into(),
                constraint: "*".parse().unwrap(),
                group: Category::Data,
                env: BTreeMap::new(),
                backends: Vec::new(),
            }],
        )
        .await
        .unwrap();
        (dir, app)
    }

    fn set(pairs: &[(&str, &str)]) -> ServiceEdit {
        ServiceEdit {
            set: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..ServiceEdit::default()
        }
    }

    async fn history(app: &App) -> Vec<EnvChangeRecord> {
        app.env_history(&EnvHistoryQuery {
            workload: Some(WL),
            service: Some("redis"),
            ..Default::default()
        })
        .await
        .unwrap()
    }

    /// A plain var redis's registry entry declares (optional).
    async fn declare(app: &App, names: &[&str]) {
        let entry = app.registry_show("redis").await.unwrap();
        let version = entry.versions.last().unwrap().version.clone();
        let changes = crate::VersionChanges {
            env: names
                .iter()
                .map(|n| ikit_core::registry::EnvVar {
                    name: n.to_string(),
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
                })
                .collect(),
            ..Default::default()
        };
        app.registry_env_update("redis", &version, changes, true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn changes_are_recorded_with_who_and_restored() {
        let (_dir, app) = setup().await;
        declare(&app, &["LOG_LEVEL", "FLAG"]).await;
        let image = app
            .env_history(&EnvHistoryQuery {
                registry: Some("redis"),
                image_only: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(image.len(), 2, "{image:?}");
        assert!(image.iter().all(|r| r.change == EnvChangeKind::Declared
            && r.workload.is_none()
            && r.actor == "cli:tester"));

        app.service_edit(WL, "redis", set(&[("LOG_LEVEL", "debug")]))
            .await
            .unwrap();
        app.service_edit(WL, "redis", set(&[("LOG_LEVEL", "warn"), ("FLAG", "on")]))
            .await
            .unwrap();
        let h = history(&app).await;
        assert_eq!(h.len(), 3);
        assert_eq!(
            (h[0].batch == h[1].batch, h[1].batch == h[2].batch),
            (true, false),
            "one edit is one batch"
        );
        let warn = h
            .iter()
            .find(|r| r.new_value.as_deref() == Some("warn"))
            .unwrap();
        assert_eq!(warn.old_value.as_deref(), Some("debug"));

        // Back to before the second edit: LOG_LEVEL=debug again, FLAG unset.
        let plan = app.env_restore(WL, "redis", warn.id).await.unwrap();
        assert_eq!(
            plan.set,
            BTreeMap::from([("LOG_LEVEL".into(), "debug".into())])
        );
        assert_eq!(plan.unset, ["FLAG"]);
        let (svc, _) = app.service_show(WL, "redis").await.unwrap();
        assert_eq!(
            svc.env,
            BTreeMap::from([("LOG_LEVEL".into(), "debug".into())])
        );
        let after = history(&app).await;
        assert!(
            after[0]
                .detail
                .as_deref()
                .unwrap()
                .contains(&format!("#{}", warn.id))
        );

        // Back to before the very first change: nothing set.
        let first = after.iter().map(|r| r.id).min().unwrap();
        app.env_restore(WL, "redis", first).await.unwrap();
        assert!(
            app.service_show(WL, "redis")
                .await
                .unwrap()
                .0
                .env
                .is_empty()
        );
        assert!(
            app.env_restore_plan(WL, "redis", first)
                .await
                .unwrap()
                .is_empty(),
            "a second restore has nothing to do"
        );
    }

    #[tokio::test]
    async fn secrets_are_recorded_without_values() {
        let (_dir, app) = setup().await;
        let entry = app.registry_show("redis").await.unwrap();
        let version = entry.versions.last().unwrap().version.clone();
        let token = ikit_core::registry::EnvVar {
            name: "TOKEN".into(),
            required: false,
            secret: true,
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
        };
        let changes = crate::VersionChanges {
            env: vec![token],
            ..Default::default()
        };
        app.registry_env_update("redis", &version, changes, false)
            .await
            .unwrap();

        app.service_edit(WL, "redis", set(&[("TOKEN", "first-secret")]))
            .await
            .unwrap();
        app.service_edit(WL, "redis", set(&[("TOKEN", "second-secret")]))
            .await
            .unwrap();
        // The same value again is no change.
        app.service_edit(WL, "redis", set(&[("TOKEN", "second-secret")]))
            .await
            .unwrap();
        app.env_record_export(WL, "redis", &["TOKEN".into()])
            .await
            .unwrap();
        let h = history(&app).await;
        let kinds: Vec<EnvChangeKind> = h.iter().map(|r| r.change).collect();
        assert_eq!(
            kinds,
            [
                EnvChangeKind::Exported,
                EnvChangeKind::Set,
                EnvChangeKind::Set
            ]
        );
        assert!(
            h.iter()
                .all(|r| r.secret && r.old_value.is_none() && r.new_value.is_none())
        );
        let text = serde_json::to_string(&h).unwrap();
        assert!(!text.contains("secret-"), "{text}");

        // Before the second set it had another value, which isn't kept: enter it again.
        let plan = app.env_restore_plan(WL, "redis", h[1].id).await.unwrap();
        assert_eq!(
            (plan.reenter.clone(), plan.is_empty()),
            (vec!["TOKEN".to_string()], true)
        );
        // Before the first, it wasn't set: restoring unsets it.
        let plan = app.env_restore(WL, "redis", h[2].id).await.unwrap();
        assert_eq!(plan.unset, ["TOKEN"]);
        assert!(
            app.service_show(WL, "redis")
                .await
                .unwrap()
                .0
                .secret_env
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_failed_edit_records_nothing() {
        let (_dir, app) = setup().await;
        let err = app
            .service_edit(WL, "redis", set(&[("NOT_DECLARED", "x")]))
            .await;
        assert!(err.is_err());
        assert!(history(&app).await.is_empty());
    }
}
