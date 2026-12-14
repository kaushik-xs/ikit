use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ikit_core::{RoleRun, RoleSelection, UnknownVariant};
use sqlx::SqlitePool;

use crate::{NewRoleRun, Result, RoleRepo, StateError};

pub(super) struct SqliteRoles {
    pool: SqlitePool,
}

impl SqliteRoles {
    pub(super) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn params(what: &str, json: &str) -> Result<BTreeMap<String, String>> {
    serde_json::from_str(json).map_err(|e| StateError::Corrupt(format!("{what}: {e}")))
}

#[async_trait]
impl RoleRepo for SqliteRoles {
    async fn selection(&self, target_id: i64) -> Result<Vec<RoleSelection>> {
        let rows = sqlx::query!(
            r#"SELECT t.name AS "target!", r.role, r.params_json,
                      r.updated_at AS "updated_at: DateTime<Utc>"
               FROM target_roles r JOIN targets t ON t.id = r.target_id
               WHERE r.target_id = ? ORDER BY r.role"#,
            target_id,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(RoleSelection {
                    params: params(&format!("role {} selection", r.role), &r.params_json)?,
                    target: r.target,
                    role: r.role,
                    updated_at: r.updated_at,
                })
            })
            .collect()
    }

    async fn select(
        &self,
        target_id: i64,
        role: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<()> {
        let json = serde_json::to_string(params).expect("a map serializes");
        let now = Utc::now();
        sqlx::query!(
            r#"INSERT INTO target_roles (target_id, role, params_json, updated_at)
               VALUES (?, ?, ?, ?)
               ON CONFLICT (target_id, role) DO UPDATE SET
                   params_json = excluded.params_json, updated_at = excluded.updated_at"#,
            target_id,
            role,
            json,
            now,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn unselect(&self, target_id: i64, role: &str) -> Result<bool> {
        let r = sqlx::query!(
            "DELETE FROM target_roles WHERE target_id = ? AND role = ?",
            target_id,
            role,
        )
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() > 0)
    }

    async fn record(&self, target_id: i64, run: NewRoleRun<'_>) -> Result<i64> {
        let action = run.action.as_str();
        let result = run.result.as_str();
        let json = serde_json::to_string(run.params).expect("a map serializes");
        let exit_code = run.exit_code.map(i64::from);
        let now = Utc::now();
        let id = sqlx::query_scalar!(
            r#"INSERT INTO role_runs (target_id, role, action, checksum, params_json, result,
                                      exit_code, error, output_tail, ran_by, ran_at)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
               RETURNING id AS "id!""#,
            target_id,
            run.role,
            action,
            run.checksum,
            json,
            result,
            exit_code,
            run.error,
            run.output_tail,
            run.ran_by,
            now,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    async fn history(
        &self,
        target: Option<&str>,
        role: Option<&str>,
        limit: i64,
    ) -> Result<Vec<RoleRun>> {
        let rows = sqlx::query!(
            r#"SELECT r.id AS "id!", t.name AS "target!", r.role, r.action, r.checksum,
                      r.params_json, r.result, r.exit_code, r.error, r.output_tail, r.ran_by,
                      r.ran_at AS "ran_at: DateTime<Utc>"
               FROM role_runs r JOIN targets t ON t.id = r.target_id
               WHERE (?1 IS NULL OR t.name = ?1) AND (?2 IS NULL OR r.role = ?2)
               ORDER BY r.id DESC LIMIT ?3"#,
            target,
            role,
            limit,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                let corrupt = |e: UnknownVariant| StateError::Corrupt(format!("role run: {e}"));
                Ok(RoleRun {
                    id: r.id,
                    action: r.action.parse().map_err(corrupt)?,
                    result: r.result.parse().map_err(corrupt)?,
                    params: params("role run", &r.params_json)?,
                    exit_code: r.exit_code.and_then(|c| i32::try_from(c).ok()),
                    target: r.target,
                    role: r.role,
                    checksum: r.checksum,
                    error: r.error,
                    output_tail: r.output_tail,
                    ran_by: r.ran_by,
                    ran_at: r.ran_at,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use ikit_core::target::TargetOrigin;
    use ikit_core::{Connection, RoleAction, RunResult};

    use super::*;
    use crate::{SqliteStore, StateStore};

    #[tokio::test]
    async fn selection_and_runs_follow_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = SqliteStore::open(&dir.path().join("state.db"))
            .await
            .unwrap();
        let t = store
            .targets()
            .insert("box", TargetOrigin::Attached, &Connection::Local)
            .await
            .unwrap();
        let roles = store.roles();
        let p = BTreeMap::from([("LOG_MAX_SIZE".to_owned(), "50m".to_owned())]);
        roles.select(t.id, "docker", &p).await.unwrap();
        roles.select(t.id, "ufw", &BTreeMap::new()).await.unwrap();
        roles
            .select(t.id, "docker", &BTreeMap::new())
            .await
            .unwrap();
        let sel = roles.selection(t.id).await.unwrap();
        assert_eq!(
            sel.iter().map(|s| s.role.as_str()).collect::<Vec<_>>(),
            ["docker", "ufw"]
        );
        assert!(
            sel[0].params.is_empty(),
            "the newest values replace the old"
        );
        assert!(roles.unselect(t.id, "ufw").await.unwrap());
        assert!(!roles.unselect(t.id, "ufw").await.unwrap());

        for (role, result) in [("docker", RunResult::Ok), ("ufw", RunResult::Failed)] {
            roles
                .record(
                    t.id,
                    NewRoleRun {
                        role,
                        action: RoleAction::Install,
                        checksum: "abc",
                        params: &p,
                        result,
                        exit_code: Some(0),
                        error: None,
                        output_tail: Some("done"),
                        ran_by: "cli:me",
                    },
                )
                .await
                .unwrap();
        }
        let all = roles.history(Some("box"), None, 10).await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].role, "ufw", "newest first");
        assert_eq!(all[1].params, p);
        assert_eq!(
            roles.history(None, Some("docker"), 10).await.unwrap().len(),
            1
        );

        store.targets().delete("box").await.unwrap();
        assert!(roles.history(None, None, 10).await.unwrap().is_empty());
    }
}
