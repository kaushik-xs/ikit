//! Env history rows (`env_changes`), written in the transaction of the change they record.

use chrono::{DateTime, Utc};
use ikit_core::env_history::{EnvChangeKind, EnvChangeRecord, EnvHistoryQuery};
use sqlx::SqliteConnection;

use crate::{EnvHistoryWrite, Result, StateError};

/// Records `w`'s changes. The workload and registry service are looked up by name.
pub(super) async fn insert(conn: &mut SqliteConnection, w: &EnvHistoryWrite<'_>) -> Result<()> {
    let now = Utc::now();
    for e in w.entries {
        // Never a secret's value, whatever the caller passed.
        let (old, new) = if e.secret {
            (None, None)
        } else {
            (e.old_value.as_deref(), e.new_value.as_deref())
        };
        let change = e.change.as_str();
        sqlx::query!(
            "INSERT INTO env_changes
                 (batch, workload_id, service, registry_service_id, version, name, change,
                  secret, old_value, new_value, detail, actor, at)
             VALUES (?, (SELECT id FROM workloads WHERE name = ?), ?,
                     (SELECT id FROM registry_services WHERE name = ?), ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            w.batch,
            e.workload,
            e.service,
            e.registry,
            e.version,
            e.name,
            change,
            e.secret,
            old,
            new,
            e.detail,
            w.actor,
            now,
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub(super) async fn list(
    conn: &mut SqliteConnection,
    q: &EnvHistoryQuery<'_>,
) -> Result<Vec<EnvChangeRecord>> {
    let limit = if q.limit <= 0 { 200 } else { q.limit };
    let since = q.since_id.unwrap_or(0);
    let rows = sqlx::query!(
        r#"SELECT c.id AS "id!", c.batch, w.name AS "workload?", c.service, r.name AS registry,
                  c.version, c.name, c.change, c.secret AS "secret: bool", c.old_value,
                  c.new_value, c.detail, c.actor, c.at AS "at: DateTime<Utc>"
           FROM env_changes c
           JOIN registry_services r ON r.id = c.registry_service_id
           LEFT JOIN workloads w ON w.id = c.workload_id
           WHERE (? IS NULL OR w.name = ?)
             AND (? IS NULL OR c.service = ?)
             AND (? IS NULL OR r.name = ?)
             AND (? = 0 OR c.workload_id IS NULL)
             AND (? IS NULL OR c.name = ?)
             AND c.id >= ?
           ORDER BY c.id DESC
           LIMIT ?"#,
        q.workload,
        q.workload,
        q.service,
        q.service,
        q.registry,
        q.registry,
        q.image_only,
        q.name,
        q.name,
        since,
        limit,
    )
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(EnvChangeRecord {
                id: r.id,
                batch: r.batch,
                workload: r.workload,
                service: r.service,
                registry: r.registry,
                version: r.version,
                name: r.name,
                change: r
                    .change
                    .parse::<EnvChangeKind>()
                    .map_err(|e| StateError::Corrupt(format!("env change {}: {e}", r.id)))?,
                secret: r.secret,
                old_value: r.old_value,
                new_value: r.new_value,
                detail: r.detail,
                actor: r.actor,
                at: r.at,
            })
        })
        .collect()
}
