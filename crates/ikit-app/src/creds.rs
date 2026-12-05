//! Credentials: one view over every secret ikit keeps for an org (the encrypted secrets
//! file or the keychain): services' secret env values, image registry logins, provider
//! profiles and MCP tokens. Values are never shown. Each says where it's used, and the ones
//! ikit can change safely can be rotated: a new value (or a generated one) is stored, and the
//! workloads that read it are named so they can be redeployed. Nothing is redeployed by
//! itself: that stays a person's decision (a restart in prod can cut traffic). A database
//! password rotated this way reaches the database on the next apply, through the attached
//! `create-service-dbs` hook, which resets the role's password every run.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::{App, AppError, Result};

/// One credential, without its value.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Credential {
    /// `svc/<workload>/<service>/<VAR>`, `registry/<host>`, `profile/<kind>/<name>` or
    /// `mcp/<name>`.
    pub id: String,
    /// `service-secret`, `registry-login`, `profile` or `mcp-token`.
    pub kind: String,
    /// `org`, or the environment and workload it belongs to.
    pub scope: String,
    pub name: String,
    /// What reads it: services, registry images, backends.
    pub used_by: Vec<String>,
    /// `generate` (ikit can make a new value), `value` (give the new value) or `manual`
    /// (see `how`).
    pub rotate: String,
    /// How to change it when ikit can't rotate it here.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub how: String,
}

/// What a rotation changed.
#[derive(Debug, Clone, Serialize)]
pub struct Rotated {
    pub id: String,
    /// Workloads that read it: redeploy them for the new value to take effect.
    pub redeploy: Vec<String>,
    pub note: String,
}

impl App {
    /// Every credential the org keeps, without values.
    pub async fn cred_list(&self) -> Result<Vec<Credential>> {
        let mut out = Vec::new();
        for w in self.workload_list(None).await? {
            let services = self.services_list(&w.name).await?;
            for s in &services {
                let (_, version) = self.service_show(&w.name, &s.name).await?;
                for key in &s.secret_env {
                    let generate = version
                        .spec
                        .env
                        .iter()
                        .any(|e| &e.name == key && e.generate.is_some());
                    // Services that read it through `from: service:<svc>.env.<KEY>`.
                    let wanted = format!("service:{}.env.{key}", s.name);
                    let mut used_by = vec![format!("{} / {}", w.name, s.name)];
                    for other in services.iter().filter(|o| o.name != s.name) {
                        let (_, v) = self.service_show(&w.name, &other.name).await?;
                        if v.spec
                            .env
                            .iter()
                            .any(|e| e.from.as_deref() == Some(wanted.as_str()))
                        {
                            used_by.push(format!("{} / {}", w.name, other.name));
                        }
                    }
                    out.push(Credential {
                        id: format!("svc/{}/{}/{key}", w.name, s.name),
                        kind: "service-secret".into(),
                        scope: format!("{} · {}", w.env, w.name),
                        name: format!("{} {key}", s.name),
                        used_by,
                        rotate: if generate { "generate" } else { "value" }.into(),
                        how: String::new(),
                    });
                }
            }
        }
        let registry = self.registry_export().await?;
        for login in self.store.registry().logins().await? {
            let used_by = registry
                .services
                .iter()
                .filter(|s| {
                    s.versions
                        .iter()
                        .any(|v| v.image.split('/').next() == Some(login.host.as_str()))
                })
                .map(|s| s.name.clone())
                .collect();
            out.push(Credential {
                id: format!("registry/{}", login.host),
                kind: "registry-login".into(),
                scope: "org".into(),
                name: format!("{} as {}", login.host, login.username),
                used_by,
                rotate: "value".into(),
                how: String::new(),
            });
        }
        let backends = self.resource_backend_list().await?;
        for p in self.store.profiles().list(None).await? {
            if p.secret_keys.is_empty() {
                continue;
            }
            let used_by = backends
                .iter()
                .filter(|b| b.profile.as_deref() == Some(p.name.as_str()))
                .map(|b| format!("backend {}", b.name))
                .collect();
            out.push(Credential {
                id: format!("profile/{}/{}", p.kind, p.name),
                kind: "profile".into(),
                scope: "org".into(),
                name: format!(
                    "{} profile {} ({})",
                    p.kind,
                    p.name,
                    p.secret_keys.join(", ")
                ),
                used_by,
                rotate: "manual".into(),
                how: format!("ikit profile set {} {} --secret <field>", p.kind, p.name),
            });
        }
        for t in self.mcp_token_list()? {
            out.push(Credential {
                id: format!("mcp/{}", t.name),
                kind: "mcp-token".into(),
                scope: "org".into(),
                name: format!("MCP token {}", t.name),
                used_by: if t.workloads.is_empty() {
                    vec!["every workload".into()]
                } else {
                    t.workloads.clone()
                },
                rotate: "manual".into(),
                how: format!("ikit mcp token rm {0}, then ikit mcp token add {0}", t.name),
            });
        }
        Ok(out)
    }

    /// The credential `id`.
    pub async fn cred_show(&self, id: &str) -> Result<Credential> {
        self.cred_list()
            .await?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| AppError::NotFound(format!("credential `{id}` (see `ikit cred list`)")))
    }

    /// Gives `id` a new value: `value`, or a generated one with `generate` (service secrets
    /// declared `generate:`). Names the workloads to redeploy; redeploys none.
    pub async fn cred_rotate(
        &self,
        id: &str,
        value: Option<String>,
        generate: bool,
    ) -> Result<Rotated> {
        let cred = self.cred_show(id).await?;
        if value.as_deref().is_some_and(str::is_empty) {
            return Err(AppError::Invalid("the new value is empty".into()));
        }
        match cred.kind.as_str() {
            "service-secret" => {
                let mut parts = id.splitn(4, '/').skip(1);
                let (Some(wl), Some(svc), Some(key)) = (parts.next(), parts.next(), parts.next())
                else {
                    return Err(AppError::Invalid(format!("bad credential id `{id}`")));
                };
                match (value, generate) {
                    (Some(_), true) => {
                        return Err(AppError::Invalid(
                            "give a value or --generate, not both".into(),
                        ));
                    }
                    (None, true) if cred.rotate != "generate" => {
                        return Err(AppError::Invalid(format!(
                            "{key} isn't generated by ikit: give the new value"
                        )));
                    }
                    (None, true) => {
                        self.service_set_env_generating(
                            wl,
                            svc,
                            BTreeMap::new(),
                            &[],
                            &[key.to_owned()],
                        )
                        .await?;
                    }
                    (Some(v), false) => {
                        self.service_set_env(wl, svc, BTreeMap::from([(key.to_owned(), v)]), &[])
                            .await?;
                    }
                    (None, false) => {
                        return Err(AppError::Invalid(
                            "give the new value, or --generate".into(),
                        ));
                    }
                }
                let mut redeploy: Vec<String> = cred
                    .used_by
                    .iter()
                    .filter_map(|u| u.split(" / ").next().map(str::to_owned))
                    .collect();
                redeploy.dedup();
                Ok(Rotated {
                    id: id.to_owned(),
                    redeploy,
                    note: if key.ends_with("PASSWORD") {
                        "a database user's password reaches the database on the next apply (the create-service-dbs hook resets it)".into()
                    } else {
                        "takes effect on the next apply".into()
                    },
                })
            }
            "registry-login" => {
                let Some(v) = value else {
                    return Err(AppError::Invalid("give the new token".into()));
                };
                let host = id.trim_start_matches("registry/");
                let user = self
                    .store
                    .registry()
                    .logins()
                    .await?
                    .into_iter()
                    .find(|l| l.host == host)
                    .map(|l| l.username)
                    .unwrap_or_default();
                self.registry_login(host, &user, &v).await?;
                Ok(Rotated {
                    id: id.to_owned(),
                    redeploy: Vec::new(),
                    note: "the next pull uses it; running containers aren't affected".into(),
                })
            }
            _ => Err(AppError::Invalid(format!(
                "ikit doesn't rotate {} here: {}",
                cred.kind, cred.how
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use ikit_core::Connection;
    use ikit_core::registry::Category;

    use crate::ServiceRequest;
    use crate::testing::app;

    #[tokio::test]
    async fn lists_and_rotates_a_service_secret() {
        let (_dir, app, _) = app().await;
        app.target_attach("laptop", Connection::Local)
            .await
            .unwrap();
        app.workload_create("dev", "laptop", None).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.services_add(
            wl,
            vec![ServiceRequest {
                name: None,
                registry: "postgres".into(),
                constraint: "*".parse().unwrap(),
                group: Category::Data,
                env: [("POSTGRES_PASSWORD".to_owned(), "first".to_owned())].into(),
                backends: Vec::new(),
            }],
        )
        .await
        .unwrap();
        let list = app.cred_list().await.unwrap();
        let pg = list
            .iter()
            .find(|c| c.id == format!("svc/{wl}/postgres/POSTGRES_PASSWORD"))
            .expect("listed");
        assert_eq!(pg.kind, "service-secret");
        let before = app
            .service_secret_value(wl, "postgres", "POSTGRES_PASSWORD")
            .await
            .unwrap();
        let r = app
            .cred_rotate(&pg.id, Some("second".into()), false)
            .await
            .unwrap();
        assert_eq!(r.redeploy, [wl]);
        let after = app
            .service_secret_value(wl, "postgres", "POSTGRES_PASSWORD")
            .await
            .unwrap();
        assert_ne!(before, after);
        assert!(
            app.cred_rotate(&pg.id, None, false).await.is_err(),
            "needs a value"
        );
        assert!(
            app.cred_rotate("svc/x/y/Z", Some("v".into()), false)
                .await
                .is_err()
        );
    }
}
