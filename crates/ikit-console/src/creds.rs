//! Credentials (/credentials): every secret ikit keeps for an org (`ikit cred list`), where
//! each is used, and rotation (`ikit cred rotate`, the new value through IKIT_SECRET_VALUE,
//! never a command line). Rotation names the workloads to redeploy; it redeploys none.

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::ikit::json_or;
use crate::jobs::Jobs;
use crate::pages::{arr, st};

pub async fn page(org: &str) -> Json {
    let list = json_or(&["--org", org, "cred", "list"], json!([])).await;
    let kind = |k: &str| match k {
        "service-secret" => "Service secret",
        "registry-login" => "Image registry login",
        "profile" => "Provider profile",
        "mcp-token" => "MCP token",
        _ => "Other",
    };
    let rows: Vec<Json> = arr(&list)
        .iter()
        .map(|c| {
            json!({
                "id": c["id"],
                "name": c["name"],
                "kind": kind(&st(&c["kind"])),
                "scope": c["scope"],
                "usedBy": arr(&c["used_by"]).iter().map(st).collect::<Vec<_>>().join(", "),
                "rotate": c["rotate"],
                "how": c["how"],
            })
        })
        .collect();
    json!({ "org": org, "rows": rows })
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Rotate {
    pub org: String,
    pub id: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub generate: bool,
}

/// Starts the rotation job; its id.
pub fn start(jobs: &Jobs, key: u64, r: Rotate) -> u64 {
    jobs.start(
        key,
        &format!("Rotate {}", r.id),
        "credential",
        &["Rotate"],
        move |ctx| async move {
            ctx.step("Rotate");
            let mut a = vec![
                "--org",
                r.org.as_str(),
                "-o",
                "json",
                "cred",
                "rotate",
                r.id.as_str(),
            ];
            let env = if r.generate {
                a.push("--generate");
                Vec::new()
            } else {
                ctx.secret(&r.value);
                vec![("IKIT_SECRET_VALUE".to_owned(), r.value.clone())]
            };
            let out = ctx.ikit_env(&a, &env).await?;
            let done: Json = serde_json::from_str(&out).unwrap_or(Json::Null);
            ctx.info(format!("rotated: {}", st(&done["note"])));
            for w in arr(&done["redeploy"]) {
                let w = st(&w);
                ctx.link(
                    &format!("Redeploy {w}"),
                    format!("/workloads/{w}?org={}", r.org),
                );
            }
            ctx.link("Credentials", format!("/credentials?org={}", r.org));
            Ok(())
        },
    )
}
