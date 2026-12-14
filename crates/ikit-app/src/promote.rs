//! Promote: move one workload's services to the versions another runs, e.g. uat to what
//! dev runs now. Versions move; values don't: each environment keeps its own
//! (`LOG_LEVEL=warn` in uat stays). A service the target lacks is listed, not added: it needs
//! that environment's values (Add services asks for them).

use ikit_core::VersionConstraint;
use serde::Serialize;

use crate::{App, Result};

/// One service's change.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PromoteChange {
    pub service: String,
    /// The version the source runs (`None`: only the target has it).
    pub from: Option<String>,
    /// The version the target runs (`None`: the target lacks it).
    pub to: Option<String>,
    /// `upgrade`, `downgrade`, `same`, `missing` (the target lacks it) or `extra` (only the
    /// target has it).
    pub action: String,
}

impl PromoteChange {
    /// Whether promoting changes it.
    pub fn moves(&self) -> bool {
        matches!(self.action.as_str(), "upgrade" | "downgrade")
    }
}

impl App {
    /// What promoting `to` to `from`'s versions would change, by service.
    pub async fn promote_plan(&self, from: &str, to: &str) -> Result<Vec<PromoteChange>> {
        let (a, b) = (
            self.services_list(from).await?,
            self.services_list(to).await?,
        );
        let mut out = Vec::new();
        for s in &a {
            let there = b.iter().find(|t| t.name == s.name);
            let action = match there {
                None => "missing",
                Some(t) if t.version == s.version => "same",
                Some(t) if t.version < s.version => "upgrade",
                Some(_) => "downgrade",
            };
            out.push(PromoteChange {
                service: s.name.clone(),
                from: Some(s.version.to_string()),
                to: there.map(|t| t.version.to_string()),
                action: action.into(),
            });
        }
        for t in b.iter().filter(|t| !a.iter().any(|s| s.name == t.name)) {
            out.push(PromoteChange {
                service: t.name.clone(),
                from: None,
                to: Some(t.version.to_string()),
                action: "extra".into(),
            });
        }
        Ok(out)
    }

    /// Moves `to`'s services to `from`'s versions, each pinned to that version. Returns the
    /// changes made; nothing is deployed.
    pub async fn promote(&self, from: &str, to: &str) -> Result<Vec<PromoteChange>> {
        let plan = self.promote_plan(from, to).await?;
        let mut done = Vec::new();
        for c in plan.into_iter().filter(PromoteChange::moves) {
            let version = c
                .from
                .as_deref()
                .expect("moves")
                .parse()
                .map_err(|e| crate::AppError::Invalid(format!("{}: {e}", c.service)))?;
            self.service_upgrade(to, &c.service, Some(VersionConstraint::Exact(version)))
                .await?;
            done.push(c);
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use ikit_core::Connection;
    use ikit_core::registry::Category;

    use crate::ServiceRequest;
    use crate::testing::app;

    fn req(registry: &str, constraint: &str) -> ServiceRequest {
        ServiceRequest {
            name: None,
            registry: registry.into(),
            constraint: constraint.parse().unwrap(),
            group: Category::Data,
            env: Default::default(),
            backends: Vec::new(),
        }
    }

    #[tokio::test]
    async fn moves_versions_not_values() {
        let (_dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        app.workload_create("qa", "laptop", None).await.unwrap();
        let (dev, qa) = ("dev-wl-acme-00001", "qa-wl-acme-00001");
        let old = app.registry_show("redis").await.unwrap().versions[0]
            .version
            .clone();
        let next = semver::Version::new(old.major + 1, 0, 0);
        app.registry_version_add(
            "redis",
            crate::AddVersion {
                version: next.clone(),
                image: format!("redis:{next}"),
                digest: None,
                release_notes: None,
                spec: None,
                copy_from: Some(old.clone()),
            },
        )
        .await
        .unwrap();
        app.services_add(qa, vec![req("redis", &old.to_string())])
            .await
            .unwrap();
        app.services_add(dev, vec![req("redis", &next.to_string())])
            .await
            .unwrap();

        let plan = app.promote_plan(dev, qa).await.unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, "upgrade");
        let done = app.promote(dev, qa).await.unwrap();
        assert_eq!(done.len(), 1);
        let qa_redis = &app.services_list(qa).await.unwrap()[0];
        assert_eq!(qa_redis.version, next);
        assert_eq!(app.promote_plan(dev, qa).await.unwrap()[0].action, "same");
    }
}
