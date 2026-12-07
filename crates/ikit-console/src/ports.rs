//! A target's host ports (/targets/ports): who holds each (this org's services and routes,
//! other orgs, other containers, host processes), what ikit keeps off (`ports.reserved`) and
//! what it can still hand out (`ikit target ports`).

use serde_json::{Value as Json, json};

use crate::ikit::json_or;
use crate::pages::{arr, st};

pub async fn page(org: &str, name: &str) -> Json {
    let report = json_or(&["--org", org, "target", "ports", name], Json::Null).await;
    let kind = |k: &str| match k {
        "service" => "This org: published",
        "route" => "This org: route",
        "org-route" | "org-claim" => "Another org",
        "container" => "Other container",
        "process" => "Host process",
        "proxy" => "Caddy config",
        _ => "Other",
    };
    let rows: Vec<Json> = arr(&report["ports"])
        .iter()
        .map(|p| {
            let k = st(&p["kind"]);
            json!({
                "key": format!("{}/{}/{}", p["port"], st(&p["protocol"]), p["bind"].as_str().unwrap_or("*")),
                "port": p["port"],
                "protocol": p["protocol"],
                "address": p["bind"].as_str().unwrap_or("all addresses"),
                "kind": kind(&k),
                "ikit": matches!(k.as_str(), "service" | "route"),
                "holder": p["holder"],
                "workload": p["workload"],
            })
        })
        .collect();
    json!({
        "org": org,
        "target": name,
        "error": if report.is_null() { json!(format!("couldn't read the ports of {name}")) } else { Json::Null },
        "range": report["range"],
        "free": report["free_in_range"],
        "next": report["next_free"],
        "upstream": report["upstream_range"],
        "reserved": report["reserved"],
        "notes": report["notes"],
        "rows": rows,
        "outside": rows.iter().filter(|r| r["ikit"] == false).count(),
        "crumbs": [ { "label": "Targets", "href": format!("/targets?org={org}") }, { "label": name }, { "label": "Ports" } ],
    })
}
