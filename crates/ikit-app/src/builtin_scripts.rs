//! Scripts built into ikit (`seeds/`), so they don't live only in an org: every org gets them
//! when it creates a workload and before each apply, and a script that says `attach:` is
//! hooked onto the workloads that need it. Deleting an org, or a script, loses nothing: the
//! next workload or apply brings it back. `create-service-dbs` is one too, added when a
//! service first gets its own database (`wire.rs`).

use crate::scripts::ScriptAddRequest;
use crate::{App, AppError, Result};

struct Builtin {
    /// The script's name, as its header says.
    name: &'static str,
    /// File name: its extension picks the interpreter.
    file: &'static str,
    body: &'static str,
    /// Checksums of earlier versions: an org holding one unchanged gets the current one; a
    /// copy someone edited is left alone.
    old: &'static [&'static str],
}

const BUILTIN: &[Builtin] = &[
    Builtin {
        name: "seed-app",
        file: "seed-app.sh",
        body: include_str!("../seeds/seed-app.sh"),
        old: &["243ad3ed93a82b07867cb6534b9fe024131455b8e4ad8e8cbcc60e542990f128"],
    },
    Builtin {
        name: "seed-platform-gw",
        file: "seed-platform-gw.sh",
        body: include_str!("../seeds/seed-platform-gw.sh"),
        old: &["b090f817fa5fe230e9f1fc9b376ef795be61cfecda28c12272ed932a4f324a7f"],
    },
    Builtin {
        name: "vacuum-health",
        file: "vacuum-health.sh",
        body: include_str!("../seeds/vacuum-health.sh"),
        old: &[],
    },
    Builtin {
        name: "workflow-engine-registry",
        file: "workflow-engine-registry.sql",
        body: include_str!("../seeds/workflow-engine-registry.sql"),
        old: &["e56bcc43dce109db207f30e96c6473f1eba03c92c1a7a77c901dc5e8239ff949"],
    },
];

impl App {
    /// Adds each built-in script the org lacks and replaces an unchanged earlier version.
    /// The names it wrote.
    pub async fn ensure_builtin_scripts(&self) -> Result<Vec<&'static str>> {
        let mut wrote = Vec::new();
        for b in BUILTIN {
            let write = match self.script_show(b.name).await {
                Ok(s) => b.old.contains(&s.checksum.as_str()),
                Err(AppError::NotFound(_)) => true,
                Err(e) => return Err(e),
            };
            if !write {
                continue;
            }
            let dir = tempfile::tempdir().map_err(|e| AppError::Invalid(e.to_string()))?;
            let file = dir.path().join(b.file);
            std::fs::write(&file, b.body)
                .map_err(|e| AppError::Invalid(format!("writing {}: {e}", file.display())))?;
            self.script_add(ScriptAddRequest {
                file,
                name: None,
                runs_on: None,
                interpreter: None,
                description: None,
                params: Default::default(),
            })
            .await?;
            wrote.push(b.name);
        }
        Ok(wrote)
    }
}

#[cfg(test)]
mod tests {
    use ikit_core::Connection;

    #[tokio::test]
    async fn every_org_gets_them_back() {
        let (_dir, app, _) = crate::testing::app().await;
        app.target_attach("box", Connection::Local).await.unwrap();
        app.workload_create("dev", "box", None).await.unwrap();
        let names: Vec<String> = app
            .script_list()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        for b in super::BUILTIN {
            assert!(
                names.iter().any(|n| n == b.name),
                "{} missing: {names:?}",
                b.name
            );
        }
        app.script_remove("seed-app").await.unwrap();
        assert_eq!(app.ensure_builtin_scripts().await.unwrap(), ["seed-app"]);
        assert!(app.ensure_builtin_scripts().await.unwrap().is_empty());
    }
}
