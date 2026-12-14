//! Hardening: a service's own settings, its env's profile (config.yaml `hardening:`), and a
//! report of what runs now (the applied compose file) against what the next deploy writes.

use ikit_core::hardening::{self, Check, Hardening, Profile};
use ikit_provider::compose::COMPOSE_FILE;
use serde::Serialize;
use serde_yaml_ng::Value;

use crate::orgs::write_org_config;
use crate::{App, AppError, Result};

/// One service's hardening in a workload.
#[derive(Debug, Clone, Serialize)]
pub struct ServiceHardening {
    pub service: String,
    /// What the applied compose file on the target says (empty before the first apply).
    pub now: Hardening,
    /// What the next deploy writes: the service's own settings over the env's profile.
    pub next: Hardening,
    /// The fields set on the service itself (the rest come from the profile).
    pub own: Vec<&'static str>,
    pub score_now: u8,
    pub score_next: u8,
    pub checks: Vec<Check>,
    /// It publishes a port on every interface.
    pub exposed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardeningReport {
    pub workload: String,
    pub env: String,
    pub profile: Profile,
    /// What the profile sets.
    pub profile_settings: Hardening,
    pub services: Vec<ServiceHardening>,
}

/// What a service's compose YAML hardens, read back into [`Hardening`].
pub fn from_compose(svc: &Value) -> Hardening {
    let s = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let list = |v: &Value| -> Option<Vec<String>> {
        let l: Vec<String> = v.as_sequence()?.iter().filter_map(s).collect();
        (!l.is_empty()).then_some(l)
    };
    let limits = &svc["deploy"]["resources"]["limits"];
    let opts = &svc["logging"]["options"];
    Hardening {
        user: s(&svc["user"]),
        read_only: svc["read_only"].as_bool().filter(|b| *b),
        tmpfs: list(&svc["tmpfs"]),
        cap_drop_all: list(&svc["cap_drop"])
            .is_some_and(|l| l.iter().any(|c| c == "ALL"))
            .then_some(true),
        cap_add: list(&svc["cap_add"]),
        no_new_privileges: list(&svc["security_opt"])
            .is_some_and(|l| l.iter().any(|o| o == "no-new-privileges:true"))
            .then_some(true),
        pids_limit: svc["pids_limit"].as_u64().map(|n| n as u32),
        memory: s(&limits["memory"]),
        cpus: s(&limits["cpus"]),
        log_max_size: s(&opts["max-size"]),
        log_max_file: s(&opts["max-file"]).and_then(|n| n.parse().ok()),
    }
}

/// Refuses values Docker would choke on, so a bad one fails here and not mid-deploy.
fn validate(h: &Hardening) -> Result<()> {
    let bad = |m: String| Err(AppError::Invalid(m));
    if let Some(u) = &h.user
        && (u.is_empty()
            || !u
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-' | '.')))
    {
        return bad(format!(
            "`{u}` is not a user: a name or uid[:gid], e.g. 101 or 65532:65532"
        ));
    }
    for p in h.tmpfs.iter().flatten() {
        if !p.starts_with('/') || p.contains(char::is_whitespace) {
            return bad(format!("tmpfs path `{p}` must be absolute, e.g. /tmp"));
        }
    }
    for c in h.cap_add.iter().flatten() {
        if c.is_empty() || !c.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
            return bad(format!("`{c}` is not a capability, e.g. NET_BIND_SERVICE"));
        }
    }
    let size = |v: &str| {
        let n = v.trim_end_matches(['k', 'K', 'm', 'M', 'g', 'G', 'b', 'B']);
        !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
    };
    for (what, v) in [("memory", &h.memory), ("log size", &h.log_max_size)] {
        if let Some(v) = v
            && !size(v)
        {
            return bad(format!("{what} `{v}` is a size like 512M or 10m"));
        }
    }
    if let Some(c) = &h.cpus
        && c.parse::<f64>().map_or(true, |c| c <= 0.0)
    {
        return bad(format!("cpus `{c}` is a number above 0, e.g. 1.0"));
    }
    if h.pids_limit == Some(0) || h.log_max_file == Some(0) {
        return bad("a limit of 0 means none: unset it instead".into());
    }
    Ok(())
}

impl App {
    /// The settings `instance` deploys with: its own over its env's profile.
    pub(crate) fn effective_hardening(&self, env: &str, own: &Hardening) -> Result<Hardening> {
        Ok(own.over(&self.config()?.hardening.for_env(env)))
    }

    /// Sets fields of a service's own hardening (`set`'s set fields win) and clears
    /// `unset` ones (then the profile's value applies). Takes effect on the next apply.
    pub async fn service_harden(
        &self,
        workload: &str,
        name: &str,
        set: Hardening,
        unset: &[String],
    ) -> Result<Hardening> {
        let wl = self.workload_get(workload).await?;
        let (svc, _) = self.service_show(workload, name).await?;
        let mut h = set.over(&svc.hardening);
        for f in unset {
            if !h.unset(f) {
                return Err(AppError::Invalid(format!(
                    "unknown hardening field `{f}` (one of {})",
                    hardening::FIELDS.join(", ")
                )));
            }
        }
        validate(&h)?;
        if !self
            .store
            .workloads()
            .set_service_hardening(wl.id, name, &h)
            .await?
        {
            return Err(AppError::NotFound(format!(
                "service `{name}` in {workload}"
            )));
        }
        self.write_spec(workload).await?;
        Ok(h)
    }

    /// Sets `env`'s hardening profile in config.yaml. Envs in `hardening.locked` take only
    /// `restricted`.
    pub fn hardening_set_profile(&self, env: &str, profile: Profile) -> Result<()> {
        let mut config = self.config()?;
        if !config.envs.iter().any(|e| e == env) {
            return Err(AppError::NotFound(format!("environment `{env}`")));
        }
        if config.hardening.locked.iter().any(|e| e == env) && profile != Profile::Restricted {
            return Err(AppError::Invalid(format!(
                "`{env}` is locked to the restricted profile (hardening.locked in config.yaml)"
            )));
        }
        config.hardening.envs.insert(env.to_owned(), profile);
        write_org_config(&self.paths, &self.org.name, &config)
    }

    /// Each service's hardening now and after the next deploy.
    pub async fn hardening_report(&self, workload: &str) -> Result<HardeningReport> {
        let wl = self.workload_get(workload).await?;
        let config = self.config()?;
        let profile = config.hardening.profile(&wl.env);
        let target = self.target_show(&wl.target).await?;
        let place = self.place(&target, workload)?;
        let applied: Value = self
            .read_file(&place, COMPOSE_FILE)
            .await?
            .and_then(|t| serde_yaml_ng::from_str(&t).ok())
            .unwrap_or_default();
        let base = config.hardening.for_env(&wl.env);
        let services = self
            .store
            .workloads()
            .services(wl.id)
            .await?
            .into_iter()
            .map(|s| {
                let exposed = s
                    .publish
                    .iter()
                    .any(|p| p.exposure() == ikit_core::Exposure::All);
                let next = s.hardening.over(&base);
                let now = from_compose(&applied["services"][s.name.as_str()]);
                ServiceHardening {
                    own: s.hardening.set_fields(),
                    score_now: hardening::score(&now, exposed),
                    score_next: hardening::score(&next, exposed),
                    checks: hardening::checks(&next, exposed),
                    service: s.name,
                    now,
                    next,
                    exposed,
                }
            })
            .collect();
        Ok(HardeningReport {
            workload: workload.to_owned(),
            env: wl.env,
            profile,
            profile_settings: base,
            services,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ikit_core::{Category, Connection};

    use super::*;
    use crate::ServiceRequest;

    #[test]
    fn reads_back_what_render_writes() {
        let svc: Value = serde_yaml_ng::from_str(
            "user: '101'\nread_only: true\ntmpfs: [/tmp]\ncap_drop: [ALL]\nsecurity_opt: [no-new-privileges:true]\npids_limit: 512\nlogging: {driver: json-file, options: {max-size: 10m, max-file: '3'}}\ndeploy: {resources: {limits: {memory: 512M, cpus: '1.0'}}}\n",
        )
        .unwrap();
        let h = from_compose(&svc);
        assert_eq!(hardening::score(&h, false), 100, "{h:?}");
        assert_eq!(from_compose(&Value::Null), Hardening::default());
    }

    #[tokio::test]
    async fn service_settings_profiles_and_the_report() {
        let (_dir, app, _) = crate::testing::app().await;
        app.target_attach("box", Connection::Local).await.unwrap();
        let wl = "dev-wl-acme-00001";
        app.workload_create("dev", "box", None).await.unwrap();
        app.services_add(
            wl,
            vec![ServiceRequest {
                name: None,
                registry: "nginx".into(),
                constraint: "*".parse().unwrap(),
                group: Category::Platform,
                env: BTreeMap::new(),
                backends: Vec::new(),
            }],
        )
        .await
        .unwrap();

        let r = app.hardening_report(wl).await.unwrap();
        assert_eq!(r.profile, Profile::Off);
        assert_eq!(r.services[0].score_next, 11);

        app.hardening_set_profile("dev", Profile::Restricted)
            .unwrap();
        let set = Hardening {
            user: Some("101".into()),
            ..Hardening::default()
        };
        app.service_harden(wl, "nginx", set, &[]).await.unwrap();
        let r = app.hardening_report(wl).await.unwrap();
        assert_eq!(r.services[0].own, ["user"]);
        assert_eq!(r.services[0].score_next, 100);
        // The rendered compose carries it.
        let compose = app.render_workload(wl).await.unwrap().compose;
        assert!(
            compose.contains("no-new-privileges:true") && compose.contains("user: '101'"),
            "{compose}"
        );

        let after = app
            .service_harden(wl, "nginx", Hardening::default(), &["user".into()])
            .await
            .unwrap();
        assert!(after.is_empty());
        let e = app
            .service_harden(
                wl,
                "nginx",
                Hardening {
                    memory: Some("lots".into()),
                    ..Hardening::default()
                },
                &[],
            )
            .await
            .unwrap_err();
        assert!(e.to_string().contains("512M"), "{e}");
        assert!(
            app.hardening_set_profile("prod", Profile::Baseline)
                .is_err()
        );
        app.hardening_set_profile("prod", Profile::Restricted)
            .unwrap();
    }
}
