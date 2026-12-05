//! Promote (/environments/promote): move one workload to the versions another runs, e.g.
//! uat to dev's, through `ikit wl promote`; then deploy it. Values stay per environment.

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::ikit::json_or;
use crate::jobs::Jobs;
use crate::pages::{arr, st};

/// The page: the org's workloads, the two picked (default: the first two environments that
/// have one, in the org's order) and what promoting would change.
pub async fn page(org: &str, from: Option<&str>, to: Option<&str>) -> Json {
    let orgs = json_or(&["org", "list"], json!([])).await;
    let envs: Vec<String> = arr(&orgs)
        .iter()
        .find(|o| o["name"] == org)
        .map(|o| arr(&o["envs"]).iter().map(st).collect())
        .unwrap_or_default();
    let wls = arr(&json_or(&["--org", org, "wl", "list"], json!([])).await);
    let mut names: Vec<(usize, String)> = wls
        .iter()
        .map(|w| {
            let env = st(&w["env"]);
            (
                envs.iter().position(|e| *e == env).unwrap_or(usize::MAX),
                st(&w["name"]),
            )
        })
        .collect();
    names.sort();
    let names: Vec<String> = names.into_iter().map(|(_, n)| n).collect();
    let pick = |want: Option<&str>, default: Option<&String>| {
        want.filter(|w| names.iter().any(|n| n == w))
            .map(String::from)
            .or_else(|| default.cloned())
            .unwrap_or_default()
    };
    // Given only where to promote, take the versions from another workload.
    let want_to = to.filter(|w| names.iter().any(|n| n == w));
    let from = pick(from, names.iter().find(|n| Some(n.as_str()) != want_to));
    let to = pick(to, names.iter().find(|n| **n != from));
    let mut d = json!({
        "org": org,
        "from": from,
        "to": to,
        "wlOptions": names.iter().map(|n| json!({ "value": n, "label": n })).collect::<Vec<_>>(),
        "rows": [],
        "moving": 0,
        "crumbs": [ { "label": "Environments", "href": format!("/environments?org={org}") }, { "label": "Promote" } ],
    });
    if from.is_empty() || to.is_empty() || from == to {
        return d;
    }
    let plan = json_or(
        &[
            "--org",
            org,
            "--wl",
            &to,
            "wl",
            "promote",
            "--from",
            &from,
            "--dry-run",
        ],
        Json::Null,
    )
    .await;
    let rows: Vec<Json> = arr(&plan["plan"])
        .iter()
        .map(|c| {
            let action = st(&c["action"]);
            let label = match action.as_str() {
                "upgrade" => "Moves up".to_string(),
                "downgrade" => "Moves back".to_string(),
                "same" => "Same".to_string(),
                "missing" => format!("Not in {to}: add it there (it needs that environment's values)"),
                _ => format!("Only in {to}: left as it is"),
            };
            json!({ "service": c["service"], "from": c["from"].as_str().unwrap_or("—"), "to": c["to"].as_str().unwrap_or("—"), "action": action, "label": label })
        })
        .collect();
    d["moving"] = json!(
        rows.iter()
            .filter(|r| r["action"] == "upgrade" || r["action"] == "downgrade")
            .count()
    );
    d["rows"] = json!(rows);
    d
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Request {
    pub org: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub deploy: bool,
}

/// Starts the promote job (then a deploy, when asked); its id.
pub fn start(jobs: &Jobs, key: u64, r: Request) -> u64 {
    let title = format!("Promote {} to {}'s versions", r.to, r.from);
    let mut steps = vec!["Promote"];
    if r.deploy {
        steps.push("Deploy");
    }
    jobs.start(key, &title, "promote", &steps, move |ctx| async move {
        ctx.about(&r.org, &r.to);
        ctx.step("Promote");
        ctx.ikit(&[
            "--org", &r.org, "--wl", &r.to, "wl", "promote", "--from", &r.from,
        ])
        .await?;
        if r.deploy {
            ctx.step("Deploy");
            ctx.ikit(&["--org", &r.org, "--wl", &r.to, "apply", "--yes"])
                .await?;
        }
        ctx.link(
            &format!("Open {}", r.to),
            format!("/workloads/{}?org={}", r.to, r.org),
        );
        Ok(())
    })
}
