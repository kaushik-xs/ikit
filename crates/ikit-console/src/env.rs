//! Env vars at two levels, as ikit keeps them:
//!
//! - the image's (a registry version's spec): which vars it reads, each required or
//!   optional, secret or not, with a default and a description. Changes go to the version
//!   picked and, by default, every later one (`registry version set --onward`), so they
//!   aren't lost on the next upgrade.
//! - an environment's (a workload service): the value it sets for each, over the image's
//!   default (`svc set`). Secret values go to the keychain.
//!
//! Both take a `.env` (pasted), shown as a review of what changes before anything is
//! written, and both export one. Everything is done by the ikit CLI, as jobs.

use std::collections::{BTreeSet, HashMap};

use axum::Json as AxJson;
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use ikit_core::dotenv;
use serde_json::{Value as Json, json};

use crate::pages::{arr, st};
use crate::{
    Shared, bad, key_ok, lost, name_ok, page, request_key, s, secret_var, started, version_ok,
};

/// Largest `.env` taken: well over any real one.
const MAX_ENV_TEXT: usize = 256 * 1024;

/// A default or value: any text but NUL, up to 16 KB (a PEM key fits).
fn value_ok(v: &str) -> bool {
    v.len() <= 16 * 1024 && !v.contains('\0')
}

/// A body's string field without trimming: values keep their blanks.
fn raw(b: &Json, k: &str) -> String {
    b[k].as_str().unwrap_or("").to_string()
}

fn parse_text(text: &str) -> Result<Vec<(String, String)>, String> {
    if text.len() > MAX_ENV_TEXT {
        return Err("that .env is too big (256 KB at most)".into());
    }
    let pairs = dotenv::parse(text).map_err(|e| format!("couldn't read the .env: {e}"))?;
    if pairs.is_empty() {
        return Err("paste a .env with at least one NAME=value line".into());
    }
    match pairs.iter().find(|(n, v)| !key_ok(n) || !value_ok(v)) {
        Some((n, _)) => Err(format!("{n}: the name or its value isn't accepted")),
        None => Ok(pairs),
    }
}

/// Names from a comma or newline separated list, each a valid env var name.
fn name_list(b: &Json, k: &str) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for n in raw(b, k)
        .split([',', '\n'])
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        if !key_ok(n) {
            return Err(format!("`{n}` isn't an env var name"));
        }
        out.insert(n.to_string());
    }
    Ok(out)
}

/// The new names to treat as secret: the list the person gave (`secrets`, once they've
/// seen a review), else the new names that read like a secret's.
fn suggested_or_given(
    b: &Json,
    pairs: &[(String, String)],
    is_new: impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>, String> {
    if b["secrets"].is_string() {
        return name_list(b, "secrets");
    }
    Ok(pairs
        .iter()
        .filter(|(n, _)| is_new(n) && dotenv::looks_secret(n))
        .map(|(n, _)| n.clone())
        .collect())
}

fn mask(v: &str) -> String {
    if v.is_empty() {
        String::new()
    } else {
        "••••••".into()
    }
}

/// A short, one-line view of a value for a table.
fn short(v: &str) -> String {
    let one = v.replace(['\n', '\r'], "⏎");
    if one.chars().count() > 60 {
        format!("{}…", one.chars().take(59).collect::<String>())
    } else {
        one
    }
}

fn var_of<'a>(spec: &'a Json, name: &str) -> Option<&'a Json> {
    spec["env"].as_array()?.iter().find(|e| e["name"] == name)
}

fn text_download(name: &str, body: String) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response()
}

// ───────────────────────────── the image's env (a registry version)

/// What kind of var it is, in words, and whether only its description can change.
fn kind_of(e: &Json) -> (&'static str, String, bool) {
    if let Some(from) = e["from"].as_str() {
        return ("from", format!("Filled at deploy from {from}"), true);
    }
    if !e["generate"].is_null() {
        return ("generated", "Generated secret".into(), true);
    }
    let required = e["required"] == true;
    match (e["secret"] == true, required && e["default"].is_null()) {
        (true, true) => ("secret", "Secret, required".into(), false),
        (true, false) => ("optional-secret", "Secret, optional".into(), false),
        (false, true) => ("required", "Required".into(), false),
        (false, false) => ("optional", "Optional".into(), false),
    }
}

/// The Env card of a registry service, by version: every var the version declares, and
/// which environments set a value for it. `services` are `wl show`'s services by workload.
pub fn version_rows(
    version: &Json,
    usage: &[Json],
    services: &HashMap<String, Vec<Json>>,
) -> Vec<Json> {
    let v = st(&version["version"]);
    let users: Vec<&Json> = usage.iter().filter(|u| st(&u["version"]) == v).collect();
    arr(&version["spec"]["env"])
        .iter()
        .map(|e| {
            let name = st(&e["name"]);
            let (kind, kind_label, locked) = kind_of(e);
            let mut set_in = Vec::new();
            for u in &users {
                let (wl, svc) = (st(&u["workload"]), st(&u["service"]));
                let Some(s) = services
                    .get(&wl)
                    .and_then(|l| l.iter().find(|s| st(&s["name"]) == svc))
                else {
                    continue;
                };
                if let Some(val) = s["env"].get(&name).and_then(Json::as_str) {
                    set_in.push(format!("{wl} = {}", short(val)));
                } else if arr(&s["secret_env"]).iter().any(|k| st(k) == name) {
                    set_in.push(format!("{wl} (secret)"));
                }
            }
            json!({
                "name": name,
                "kind": kind,
                "kindLabel": kind_label,
                "locked": locked,
                "secret": e["secret"] == true,
                "default": e["default"].as_str().unwrap_or(""),
                "defaultShown": e["default"].as_str().map(short).unwrap_or_default(),
                "description": e["description"].as_str().unwrap_or(""),
                "setCount": set_in.len(),
                "setIn": if set_in.is_empty() { "No environment sets it".to_string() } else { set_in.join(", ") },
            })
        })
        .collect()
}

/// `registry version set` for the image's env, as a job; `--onward` unless told not to.
fn registry_env_job(app: &Shared, b: &Json, title: String, flags: Vec<String>) -> Response {
    let (org, name, version) = (s(b, "org"), s(b, "name"), s(b, "version"));
    let onward = b["onward"] != false;
    let mut args: Vec<String> = [
        "--org", &org, "registry", "version", "set", &name, &version, "--yes",
    ]
    .iter()
    .map(|x| x.to_string())
    .collect();
    if onward {
        args.push("--onward".into());
    }
    args.extend(flags);
    let title = if onward {
        format!("{title} and later")
    } else {
        title
    };
    let id = app.jobs.start(
        request_key(&("registry-env", b)),
        &title,
        "registry",
        &["Save"],
        move |ctx| async move {
            ctx.step("Save");
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            ctx.ikit(&refs).await?;
            ctx.link(
                "Back to the service",
                format!("/registry/edit?org={org}&name={name}#env"),
            );
            Ok(())
        },
    );
    started(id)
}

fn registry_ids(b: &Json) -> Result<(), String> {
    if !name_ok(&s(b, "org")) || !name_ok(&s(b, "name")) || !version_ok(&s(b, "version")) {
        return Err("pick a version".into());
    }
    Ok(())
}

async fn registry_spec(b: &Json) -> Result<Json, String> {
    let (org, name, version) = (s(b, "org"), s(b, "name"), s(b, "version"));
    let entry = crate::ikit::json(&["--org", &org, "registry", "show", &name])
        .await
        .map_err(|e| e.to_string())?;
    arr(&entry["versions"])
        .into_iter()
        .find(|v| st(&v["version"]) == version)
        .map(|v| v["spec"].clone())
        .ok_or_else(|| format!("{name} has no version {version}"))
}

/// Adds or changes one var of the image (`registry version set --env …`).
pub async fn registry_env_save(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    if let Err(e) = registry_ids(&b) {
        return bad(e);
    }
    let var = s(&b, "var");
    if !key_ok(&var) || !dotenv::name_ok(&var) {
        return bad("give the variable a name: letters, digits and _, e.g. LOG_LEVEL");
    }
    let (kind, default, description) = (s(&b, "kind"), raw(&b, "default"), s(&b, "description"));
    if !value_ok(&default) || description.len() > 500 || description.contains(['\n', '\r']) {
        return bad("the default or the description is too long");
    }
    let spec = match registry_spec(&b).await {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    let existing = var_of(&spec, &var);
    if b["isNew"] == true && existing.is_some() {
        return bad(format!("{var} is already declared: edit it from its row"));
    }
    let mut flags = Vec::new();
    let locked = existing.is_some_and(|e| kind_of(e).2);
    if !locked {
        match kind.as_str() {
            "required" => flags.push(format!("--env={var}")),
            "optional" if default.is_empty() => flags.push(format!("--optional-env={var}")),
            "optional" => flags.push(format!("--env={var}={default}")),
            "secret" => flags.push(format!("--secret-env={var}")),
            "optional-secret" => flags.push(format!("--optional-secret-env={var}")),
            _ => return bad("pick what kind of variable it is"),
        }
    }
    let had = existing
        .and_then(|e| e["description"].as_str())
        .unwrap_or("");
    if description != had {
        flags.push(format!("--env-description={var}={description}"));
    }
    if flags.is_empty() {
        return bad("nothing changed");
    }
    let what = if existing.is_some() { "Change" } else { "Add" };
    let title = format!("{what} {var} on {} {}", s(&b, "name"), s(&b, "version"));
    registry_env_job(&app, &b, title, flags)
}

/// Removes one var from the image (`registry version set --remove-env`).
pub async fn registry_env_remove(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    if let Err(e) = registry_ids(&b) {
        return bad(e);
    }
    let var = s(&b, "var");
    if !key_ok(&var) {
        return bad("pick a variable");
    }
    let title = format!("Remove {var} from {} {}", s(&b, "name"), s(&b, "version"));
    registry_env_job(&app, &b, title, vec![format!("--remove-env={var}")])
}

/// What importing `pairs` into the image would do, var by var, and the flags that do it.
/// New vars are optional (so services already on the version keep working); a name in
/// `secrets` is declared secret and its value isn't kept. A declared var only changes when
/// it's a plain one whose default the file changes.
fn registry_import_plan(
    spec: &Json,
    pairs: &[(String, String)],
    secrets: &BTreeSet<String>,
) -> (Vec<Json>, Vec<String>) {
    let mut rows = Vec::new();
    let mut flags = Vec::new();
    for (n, v) in pairs {
        let (status, tone, shown) = match var_of(spec, n) {
            None if secrets.contains(n) => {
                flags.push(format!("--optional-secret-env={n}"));
                (
                    "New secret: its value is set per environment, not kept here".to_string(),
                    "info",
                    mask(v),
                )
            }
            None if v.is_empty() => {
                flags.push(format!("--optional-env={n}"));
                (
                    "New, optional, no default".to_string(),
                    "info",
                    String::new(),
                )
            }
            None => {
                flags.push(format!("--env={n}={v}"));
                (
                    "New, optional, with this default".to_string(),
                    "info",
                    short(v),
                )
            }
            Some(e) => {
                let (_, label, locked) = kind_of(e);
                let had = e["default"].as_str();
                if locked || e["secret"] == true {
                    (
                        format!("Already declared ({label}): left as it is"),
                        "outline",
                        mask(v),
                    )
                } else if v.is_empty() || had == Some(v.as_str()) {
                    (
                        "Already declared: left as it is".to_string(),
                        "outline",
                        short(v),
                    )
                } else {
                    flags.push(format!("--env={n}={v}"));
                    let was = had.map(short).unwrap_or_else(|| "none".into());
                    (format!("Default changes (was {was})"), "warning", short(v))
                }
            }
        };
        rows.push(json!({ "name": n, "value": shown, "status": status, "tone": tone }));
    }
    (rows, flags)
}

/// The review of a `.env` before it's imported into the image.
pub async fn registry_env_preview(AxJson(b): AxJson<Json>) -> Response {
    if let Err(e) = registry_ids(&b) {
        return bad(e);
    }
    let pairs = match parse_text(&raw(&b, "text")) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let spec = match registry_spec(&b).await {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    // New names that read like secrets start as secret; the person can change the list.
    let secrets = match suggested_or_given(&b, &pairs, |n| var_of(&spec, n).is_none()) {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    let (rows, flags) = registry_import_plan(&spec, &pairs, &secrets);
    AxJson(json!({
        "rows": rows,
        "secrets": secrets.into_iter().collect::<Vec<_>>().join(", "),
        "changes": flags.len(),
    }))
    .into_response()
}

pub async fn registry_env_import(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    if let Err(e) = registry_ids(&b) {
        return bad(e);
    }
    let pairs = match parse_text(&raw(&b, "text")) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let secrets = match name_list(&b, "secrets") {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    let spec = match registry_spec(&b).await {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    let (_, flags) = registry_import_plan(&spec, &pairs, &secrets);
    if flags.is_empty() {
        return bad("nothing to import: every variable is already declared as it is");
    }
    let title = format!(
        "Import {} variable{} into {} {}",
        flags.len(),
        if flags.len() == 1 { "" } else { "s" },
        s(&b, "name"),
        s(&b, "version")
    );
    registry_env_job(&app, &b, title, flags)
}

/// A `.env` template of the image's vars: defaults filled in, the rest as comments.
pub async fn registry_env_export(Query(q): Query<HashMap<String, String>>) -> Response {
    let b = json!(q);
    if let Err(e) = registry_ids(&b) {
        return bad(e);
    }
    let spec = match registry_spec(&b).await {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    let (name, version) = (s(&b, "name"), s(&b, "version"));
    let mut out = format!(
        "# {name} {version}: the env vars it reads, with its defaults.\n# Set an environment's own values with `ikit svc set {name} --env-file <file>`.\n"
    );
    for e in arr(&spec["env"]) {
        let n = st(&e["name"]);
        out.push('\n');
        if let Some(d) = e["description"].as_str() {
            out.push_str(&format!("# {d}\n"));
        }
        let (_, label, _) = kind_of(&e);
        match e["default"].as_str() {
            Some(d) if e["secret"] != true && e["from"].is_null() => {
                out.push_str(&dotenv::line(&n, d));
                out.push('\n');
            }
            _ => out.push_str(&format!("# {n}=  ({label})\n")),
        }
    }
    text_download(&format!("{name}-{version}.env"), out)
}

// ───────────────────────────── an environment's env (a workload service)

struct Svc {
    org: String,
    wl: String,
    svc: String,
    /// `svc show`: { service, version }.
    show: Json,
}

impl Svc {
    fn spec(&self) -> &Json {
        &self.show["version"]["spec"]
    }
    fn registry(&self) -> String {
        st(&self.show["service"]["registry_service"])
    }
    fn version(&self) -> String {
        st(&self.show["service"]["version"])
    }
    fn set_value(&self, name: &str) -> Option<&str> {
        self.show["service"]["env"].get(name).and_then(Json::as_str)
    }
    fn secret_set(&self, name: &str) -> bool {
        arr(&self.show["service"]["secret_env"])
            .iter()
            .any(|k| st(k) == name)
    }
}

async fn load_svc(org: &str, wl: &str, svc: &str) -> Result<Svc, String> {
    if !name_ok(org) || !name_ok(wl) || !name_ok(svc) {
        return Err("no such service".into());
    }
    let show = crate::ikit::json(&["--org", org, "--wl", wl, "svc", "show", svc])
        .await
        .map_err(|e| e.to_string())?;
    Ok(Svc {
        org: org.into(),
        wl: wl.into(),
        svc: svc.into(),
        show,
    })
}

async fn load_svc_body(b: &Json) -> Result<Svc, String> {
    load_svc(&s(b, "org"), &s(b, "wl"), &s(b, "svc")).await
}

/// The Env page of one service in one environment.
pub async fn service_env_data(org: &str, wl: &str, svc: &str) -> anyhow::Result<Json> {
    let x = load_svc(org, wl, svc).await.map_err(anyhow::Error::msg)?;
    let mut rows = Vec::new();
    let mut missing = 0;
    for e in arr(&x.spec()["env"]) {
        let n = st(&e["name"]);
        let (kind, kind_label, _) = kind_of(&e);
        let secret = e["secret"] == true;
        let default = e["default"].as_str().unwrap_or("");
        let (value, source, tone, is_set) = if let Some(from) = e["from"].as_str() {
            (from.to_string(), "Filled at deploy", "outline", false)
        } else if secret {
            if x.secret_set(&n) {
                (mask("x"), "In the keychain", "success", true)
            } else if kind == "generated" {
                (String::new(), "Generated when deployed", "outline", false)
            } else if kind == "secret" {
                missing += 1;
                (String::new(), "Required, not set", "destructive", false)
            } else {
                (String::new(), "Not set", "outline", false)
            }
        } else if let Some(v) = x.set_value(&n) {
            (short(v), "Set here", "success", true)
        } else if !default.is_empty() || e["default"].is_string() {
            (short(default), "Image default", "outline", false)
        } else if kind == "required" {
            missing += 1;
            (String::new(), "Required, not set", "destructive", false)
        } else {
            (String::new(), "Not set", "outline", false)
        };
        rows.push(json!({
            "name": n,
            "value": value,
            "full": if secret { String::new() } else { x.set_value(&n).unwrap_or(default).to_string() },
            "source": source,
            "tone": tone,
            "isSet": is_set,
            "secret": secret,
            "kindLabel": kind_label,
            "editable": e["from"].is_null(),
            "generate": kind == "generated",
            "default": default,
            "description": e["description"].as_str().unwrap_or(""),
            "choices": e["enum"].clone(),
        }));
    }
    Ok(json!({
        "org": org,
        "wl": wl,
        "service": {
            "name": svc,
            "registry": x.registry(),
            "version": x.version(),
            "image": x.show["service"]["image"],
        },
        "rows": rows,
        "missing": missing,
        "crumbs": [
            { "label": "Environments", "href": "/workloads" },
            { "label": wl, "href": format!("/workloads/{wl}?org={org}") },
            { "label": format!("{svc} env") },
        ],
    }))
}

pub async fn service_env_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let g = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
    let (org, wl, svc) = (g("org"), g("wl"), g("svc"));
    if !name_ok(org) || !name_ok(wl) || !name_ok(svc) {
        return lost(&app, "There's no such service.").await;
    }
    let d = service_env_data(org, wl, svc).await;
    page(&app, "service-env", "workloads", &format!("{svc} env"), d).await
}

/// One `svc set` run: plain values as arguments, secrets through `IKIT_SECRET_*` (never in
/// the arguments or the job log), unsets and regenerations.
#[derive(Default)]
struct SetPlan {
    /// Vars to declare on the image first (optional), with whether each is secret.
    declare: Vec<(String, bool)>,
    plain: Vec<(String, String)>,
    secret: Vec<(String, String)>,
    unset: Vec<String>,
    generate: Vec<String>,
}

impl SetPlan {
    fn is_empty(&self) -> bool {
        self.plain.is_empty()
            && self.secret.is_empty()
            && self.unset.is_empty()
            && self.generate.is_empty()
    }
}

fn set_job(app: &Shared, b: &Json, x: Svc, plan: SetPlan, title: String) -> Response {
    let apply = b["apply"] == true;
    let mut steps = Vec::new();
    if !plan.declare.is_empty() {
        steps.push("Declare");
    }
    steps.push("Set");
    if apply {
        steps.extend(["Apply", "Status"]);
    }
    let (registry, version) = (x.registry(), x.version());
    let Svc { org, wl, svc, .. } = x;
    let id = app.jobs.start(
        request_key(&("service-env", b)),
        &title,
        "workload",
        &steps,
        move |ctx| async move {
            ctx.about(&org, &wl);
            if !plan.declare.is_empty() {
                ctx.step("Declare");
                let mut args: Vec<String> = [
                    "--org", &org, "registry", "version", "set", &registry, &version, "--onward",
                    "--yes",
                ]
                .iter()
                .map(|x| x.to_string())
                .collect();
                for (n, secret) in &plan.declare {
                    let flag = if *secret {
                        "--optional-secret-env"
                    } else {
                        "--optional-env"
                    };
                    args.push(format!("{flag}={n}"));
                }
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit(&refs).await?;
            }
            ctx.step("Set");
            let mut args: Vec<String> = ["--org", &org, "--wl", &wl, "svc", "set", &svc]
                .iter()
                .map(|x| x.to_string())
                .collect();
            args.extend(plan.plain.iter().map(|(k, v)| format!("{k}={v}")));
            let mut env = Vec::new();
            for (k, v) in &plan.secret {
                ctx.secret(v);
                args.push(format!("--secret={k}"));
                env.push((secret_var(&svc, k), v.clone()));
            }
            args.extend(plan.unset.iter().map(|k| format!("--unset={k}")));
            args.extend(plan.generate.iter().map(|k| format!("--generate={k}")));
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            ctx.ikit_env(&refs, &env).await?;
            if apply {
                let w = ["--org", org.as_str(), "--wl", wl.as_str()];
                ctx.step("Apply");
                ctx.ikit(&[&w[..], &["apply", "-y"]].concat()).await?;
                ctx.step("Status");
                ctx.ikit(&[&w[..], &["status"]].concat()).await?;
            }
            ctx.link(
                "Back to its env",
                format!("/services/env?org={org}&wl={wl}&svc={svc}"),
            );
            ctx.link("Open the environment", format!("/workloads/{wl}?org={org}"));
            Ok(())
        },
    );
    started(id)
}

/// Sets, unsets or regenerates one var of a service; a var the image doesn't declare yet
/// is declared on it first (optional, from this version on).
pub async fn service_env_set(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let x = match load_svc_body(&b).await {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    let var = s(&b, "var");
    if !key_ok(&var) || !dotenv::name_ok(&var) {
        return bad("give the variable a name: letters, digits and _, e.g. LOG_LEVEL");
    }
    let value = raw(&b, "value");
    if !value_ok(&value) {
        return bad("that value is too long");
    }
    let declared = var_of(x.spec(), &var).cloned();
    let mut plan = SetPlan::default();
    let title = match s(&b, "mode").as_str() {
        "unset" => {
            if declared.is_none() {
                return bad(format!("{} doesn't declare {var}", x.registry()));
            }
            plan.unset.push(var.clone());
            format!("Unset {} {var} in {}", x.svc, x.wl)
        }
        "generate" => {
            if declared.as_ref().is_none_or(|e| e["generate"].is_null()) {
                return bad(format!("{var} isn't a generated secret"));
            }
            plan.generate.push(var.clone());
            format!("Generate {} {var} in {}", x.svc, x.wl)
        }
        _ => {
            if value.is_empty() {
                return bad("enter the value, or Unset it to use the image's default");
            }
            let secret = match &declared {
                Some(e) if !e["from"].is_null() => {
                    return bad(format!("{var} is filled at deploy; it can't be set"));
                }
                Some(e) => e["secret"] == true,
                None => {
                    let secret = b["secret"] == true;
                    plan.declare.push((var.clone(), secret));
                    secret
                }
            };
            if secret {
                plan.secret.push((var.clone(), value));
            } else {
                plan.plain.push((var.clone(), value));
            }
            format!("Set {} {var} in {}", x.svc, x.wl)
        }
    };
    set_job(&app, &b, x, plan, title)
}

/// What importing `pairs` into the service would do, and the plan that does it. Empty
/// values and vars filled at deploy are skipped; a value equal to what's set already is
/// left; a name the image doesn't declare is declared (secret if in `secrets`).
fn service_import_plan(
    x: &Svc,
    pairs: &[(String, String)],
    secrets: &BTreeSet<String>,
) -> (Vec<Json>, SetPlan) {
    let mut rows = Vec::new();
    let mut plan = SetPlan::default();
    let image = format!("{} {}", x.registry(), x.version());
    for (n, v) in pairs {
        let declared = var_of(x.spec(), n);
        let secret = declared.map_or(secrets.contains(n), |e| e["secret"] == true);
        let shown = if secret { mask(v) } else { short(v) };
        let (status, tone) = if v.is_empty() {
            ("Skipped: no value".to_string(), "outline")
        } else {
            match declared {
                Some(e) if !e["from"].is_null() => {
                    ("Skipped: filled at deploy".to_string(), "outline")
                }
                Some(_) if secret => {
                    plan.secret.push((n.clone(), v.clone()));
                    if x.secret_set(n) {
                        ("Replaces the secret in the keychain".to_string(), "warning")
                    } else {
                        ("Sets the secret".to_string(), "info")
                    }
                }
                Some(e) => match x.set_value(n) {
                    Some(now) if now == v => ("Unchanged".to_string(), "outline"),
                    Some(now) => {
                        plan.plain.push((n.clone(), v.clone()));
                        (format!("Changes (was {})", short(now)), "warning")
                    }
                    // The image's default already: left to it, so a later change of the
                    // default reaches this environment too.
                    None if e["default"].as_str() == Some(v.as_str()) => (
                        "Same as the image's default: left to it".to_string(),
                        "outline",
                    ),
                    None => {
                        plan.plain.push((n.clone(), v.clone()));
                        match e["default"].as_str() {
                            Some(d) => (format!("Sets it over the default ({})", short(d)), "info"),
                            None => ("Sets it".to_string(), "info"),
                        }
                    }
                },
                None => {
                    plan.declare.push((n.clone(), secret));
                    if secret {
                        plan.secret.push((n.clone(), v.clone()));
                    } else {
                        plan.plain.push((n.clone(), v.clone()));
                    }
                    (
                        format!(
                            "Not on {image} yet: added to it{} (optional), then set",
                            if secret { " as a secret" } else { "" }
                        ),
                        "info",
                    )
                }
            }
        };
        rows.push(json!({ "name": n, "value": shown, "status": status, "tone": tone }));
    }
    (rows, plan)
}

pub async fn service_env_preview(AxJson(b): AxJson<Json>) -> Response {
    let x = match load_svc_body(&b).await {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    let pairs = match parse_text(&raw(&b, "text")) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let secrets = match suggested_or_given(&b, &pairs, |n| var_of(x.spec(), n).is_none()) {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    let (rows, plan) = service_import_plan(&x, &pairs, &secrets);
    let undeclared: Vec<&str> = plan.declare.iter().map(|(n, _)| n.as_str()).collect();
    AxJson(json!({
        "rows": rows,
        "secrets": secrets.into_iter().collect::<Vec<_>>().join(", "),
        "undeclared": undeclared.len(),
        "changes": plan.plain.len() + plan.secret.len(),
    }))
    .into_response()
}

pub async fn service_env_import(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let x = match load_svc_body(&b).await {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    let pairs = match parse_text(&raw(&b, "text")) {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let secrets = match name_list(&b, "secrets") {
        Ok(s) => s,
        Err(e) => return bad(e),
    };
    let (_, plan) = service_import_plan(&x, &pairs, &secrets);
    if plan.is_empty() {
        return bad("nothing changes: every value is already set as it is");
    }
    let n = plan.plain.len() + plan.secret.len();
    let title = format!(
        "Import {n} value{} into {} in {}",
        if n == 1 { "" } else { "s" },
        x.svc,
        x.wl
    );
    set_job(&app, &b, x, plan, title)
}

/// The service's env as a `.env` (`svc env`); with `secrets=1`, secret values in clear
/// text, which is logged.
pub async fn service_env_export(Query(q): Query<HashMap<String, String>>) -> Response {
    let g = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, wl, svc) = (g("org"), g("wl"), g("svc"));
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&svc) {
        return bad("no such service");
    }
    let with_secrets = g("secrets") == "1";
    let mut args: Vec<String> = ["--org", &org, "--wl", &wl, "svc", "env", &svc]
        .iter()
        .map(|x| x.to_string())
        .collect();
    if with_secrets {
        args.extend(["--secrets".into(), "--yes".into()]);
        tracing::warn!(org, wl, svc, "env exported with its secret values");
    }
    match crate::ikit::stream(&args, &[], |_, _| {}).await {
        Ok(o) if o.ok => text_download(&format!("{svc}-{wl}.env"), o.stdout),
        Ok(o) => bad(crate::ikit::last_lines(&o.stderr, 2)),
        Err(e) => bad(e),
    }
}

/// The values a `.env` sets, for tests.
#[cfg(test)]
fn pairs_of(text: &str) -> std::collections::BTreeMap<String, String> {
    dotenv::parse(text).unwrap().into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Json {
        json!({ "env": [
            { "name": "LOG_LEVEL", "default": "info" },
            { "name": "DB_URL", "from": "service:postgres.url" },
            { "name": "SMTP_PASS", "secret": true, "required": true },
            { "name": "TOKEN", "secret": true, "generate": "hex32" },
            { "name": "FRONTEND_URL", "required": true },
            { "name": "PORT", "default": "80" },
        ] })
    }

    fn svc() -> Svc {
        Svc {
            org: "o".into(),
            wl: "wl-o-dev-001".into(),
            svc: "authrs".into(),
            show: json!({
                "service": { "registry_service": "authrs", "version": "1.4.2", "env": { "FRONTEND_URL": "http://a" }, "secret_env": ["SMTP_PASS"] },
                "version": { "spec": spec() },
            }),
        }
    }

    #[test]
    fn importing_into_the_image_adds_optional_vars_and_changes_only_plain_defaults() {
        let pairs: Vec<_> =
            pairs_of("LOG_LEVEL=warn\nNEW=1\nEMPTY=\nJWT_SECRET=x\nSMTP_PASS=y\nDB_URL=z")
                .into_iter()
                .collect();
        let secrets = BTreeSet::from(["JWT_SECRET".to_string()]);
        let (rows, flags) = registry_import_plan(&spec(), &pairs, &secrets);
        assert_eq!(rows.len(), 6);
        assert_eq!(
            flags,
            [
                "--optional-env=EMPTY",
                "--optional-secret-env=JWT_SECRET",
                "--env=LOG_LEVEL=warn",
                "--env=NEW=1",
            ]
        );
        let jwt = rows.iter().find(|r| r["name"] == "JWT_SECRET").unwrap();
        assert_eq!(
            jwt["value"], "••••••",
            "a secret's value is never shown back"
        );
    }

    #[test]
    fn importing_into_an_environment_declares_what_the_image_lacks() {
        let pairs: Vec<_> = pairs_of(
            "LOG_LEVEL=warn\nFRONTEND_URL=http://a\nSMTP_PASS=new\nDB_URL=x\nAPI_KEY=k\nFLAG=on\nBLANK=\nPORT=80",
        )
        .into_iter()
        .collect();
        let secrets = BTreeSet::from(["API_KEY".to_string()]);
        let (rows, plan) = service_import_plan(&svc(), &pairs, &secrets);
        assert_eq!(
            plan.declare,
            [("API_KEY".to_string(), true), ("FLAG".to_string(), false)]
        );
        assert_eq!(
            plan.plain,
            [
                ("FLAG".to_string(), "on".to_string()),
                ("LOG_LEVEL".to_string(), "warn".to_string())
            ]
        );
        assert_eq!(
            plan.secret,
            [
                ("API_KEY".to_string(), "k".to_string()),
                ("SMTP_PASS".to_string(), "new".to_string())
            ]
        );
        let status = |n: &str| st(&rows.iter().find(|r| r["name"] == n).unwrap()["status"]);
        assert_eq!(status("FRONTEND_URL"), "Unchanged");
        assert_eq!(status("DB_URL"), "Skipped: filled at deploy");
        assert_eq!(status("BLANK"), "Skipped: no value");
        assert!(status("PORT").starts_with("Same as the image's default"));
        assert!(status("SMTP_PASS").starts_with("Replaces"));
    }

    #[test]
    fn kinds_read_as_words() {
        let e = |v: Json| kind_of(&v).0;
        assert_eq!(e(json!({ "name": "A", "required": true })), "required");
        assert_eq!(
            e(json!({ "name": "A", "required": true, "default": "x" })),
            "optional"
        );
        assert_eq!(e(json!({ "name": "A", "secret": true })), "optional-secret");
        assert_eq!(
            e(json!({ "name": "A", "secret": true, "generate": "password" })),
            "generated"
        );
        assert!(
            kind_of(&json!({ "name": "A", "from": "service:x.url" })).2,
            "locked"
        );
    }
}
