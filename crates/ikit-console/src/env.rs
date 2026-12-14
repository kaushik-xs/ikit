//! Env vars at two levels, as ikit keeps them:
//!
//! - the image's (a registry version's spec): which vars it reads, each required or
//!   optional, secret or not, with a default and a description. Changes go to the version
//!   picked and, by default, every later one (`registry version set --onward`), so they
//!   aren't lost on the next upgrade.
//! - an environment's (a workload service): the value it sets for each, over the image's
//!   default (`svc set`). Secret values go to the org's encrypted secrets.
//!
//! Each of an environment's vars also shows whether it is live: the same as in the files
//! last deployed, or waiting for the next deploy (from `ikit plan`).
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

use crate::ikit::json_or;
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

/// `ikit registry add` flags for a pasted `.env`: the org-wide defaults every environment
/// starts from. A value becomes the default; an empty one, or one whose name reads like a
/// secret, is asked for per environment, and a secret's value is never kept in the registry.
/// Names in `declared` (typed in the other fields) are left to those.
pub fn dotenv_add_flags(text: &str, declared: &BTreeSet<String>) -> Result<Vec<String>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(parse_text(text)?
        .into_iter()
        .filter(|(n, _)| !declared.contains(n))
        .map(|(n, v)| match v.as_str() {
            _ if dotenv::looks_secret(&n) => format!("--secret-env={n}"),
            "" => format!("--env={n}"),
            _ => format!("--env={n}={v}"),
        })
        .collect())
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
        // The source itself can be long (a template): it's shown, shortened, as the value.
        let _ = from;
        return ("from", "Filled at deploy".into(), true);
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

/// Removes vars from the image (`registry version set --remove-env`, once per var): `var`
/// for one, or `vars` comma separated for the ones picked in the Env table.
pub async fn registry_env_remove(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    if let Err(e) = registry_ids(&b) {
        return bad(e);
    }
    let mut vars: Vec<String> = s(&b, "vars")
        .split(',')
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect();
    if vars.is_empty() {
        vars.push(s(&b, "var"));
    }
    vars.sort();
    vars.dedup();
    if let Some(v) = vars.iter().find(|v| !key_ok(v)) {
        return bad(if v.is_empty() {
            "pick a variable".to_string()
        } else {
            format!("{v} isn't a variable name")
        });
    }
    let what = match vars.as_slice() {
        [one] => one.clone(),
        many => format!("{} variables", many.len()),
    };
    let title = format!("Remove {what} from {} {}", s(&b, "name"), s(&b, "version"));
    let flags = vars.iter().map(|v| format!("--remove-env={v}")).collect();
    registry_env_job(&app, &b, title, flags)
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

/// How long the env page waits for `ikit plan` (it reads the target, over SSH for a remote
/// one) before showing the live state as unknown.
const PLAN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The workload's `ikit plan`, or why it isn't known.
async fn plan_of(org: &str, wl: &str) -> Result<Json, String> {
    match tokio::time::timeout(
        PLAN_WAIT,
        crate::ikit::json(&["--org", org, "--wl", wl, "plan"]),
    )
    .await
    {
        Ok(Ok(p)) => Ok(p),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "the target didn't answer within {}s",
            PLAN_WAIT.as_secs()
        )),
    }
}

/// Whether each var of `svc` is live, from the workload's plan: `(summary, per var)`.
/// The summary's `state` is `live` (deployed; `pending` says how many vars wait for the
/// next deploy), `never` (not deployed yet) or `unknown` (`reason`). Per var: a label, a
/// badge tone and what the next deploy changes (plain values only).
fn live_status(plan: &Result<Json, String>, svc: &str) -> (Json, HashMap<String, Json>) {
    let mut per = HashMap::new();
    let plan = match plan {
        Err(e) => {
            return (
                json!({ "state": "unknown", "reason": e, "pending": 0 }),
                per,
            );
        }
        Ok(p) => &p["plan"],
    };
    let changes = arr(&plan["changes"]);
    let mine = changes.iter().find(|c| st(&c["service"]) == svc);
    if plan["first_apply"] == true || mine.is_some_and(|c| c["action"] == "add") {
        return (json!({ "state": "never", "pending": 0 }), per);
    }
    for e in mine.map(|c| arr(&c["env"])).unwrap_or_default() {
        let detail = if e["secret"] == true {
            match e["change"].as_str() {
                Some("removed") => "removed".to_string(),
                _ => "changed".to_string(),
            }
        } else {
            match e["change"].as_str() {
                Some("added") => format!("now: {}", short(&st(&e["to"]))),
                Some("removed") => format!("was {}; removed", short(&st(&e["from"]))),
                _ => format!("{} → {}", short(&st(&e["from"])), short(&st(&e["to"]))),
            }
        };
        per.insert(
            st(&e["name"]),
            json!({ "label": "Waiting for deploy", "tone": "warning", "detail": detail }),
        );
    }
    (json!({ "state": "live", "pending": per.len() }), per)
}

/// A recorded env change in a few words, as `ikit svc env-history` says it.
pub(crate) fn change_text(r: &Json) -> String {
    let v = |k: &str| match r[k].as_str() {
        Some(x) => short(x),
        None => "(none)".to_string(),
    };
    let secret = r["secret"] == true;
    let mut out = match (r["change"].as_str().unwrap_or(""), secret) {
        ("set", false) => format!("{} → {}", v("old_value"), v("new_value")),
        ("unset", false) => format!("unset (was {})", v("old_value")),
        ("set", true) => "secret set".into(),
        ("unset", true) => "secret unset".into(),
        ("generated", _) => "secret generated".into(),
        ("exported", _) => "secret exported in clear text".into(),
        ("declared", _) => "declared".into(),
        ("removed", _) => "no longer declared".into(),
        ("changed", _) => "declaration changed".into(),
        (other, _) => other.to_string(),
    };
    if let Some(d) = r["detail"].as_str() {
        out.push_str(&format!(" ({d})"));
    }
    out
}

/// History rows for a table: {id, batch, when, ago, who, where, name, change, restorable}.
fn history_rows(list: &Json) -> Vec<Json> {
    arr(list)
        .iter()
        .map(|r| {
            let at = st(&r["at"]);
            let place = match (r["workload"].as_str(), r["service"].as_str()) {
                (Some(w), Some(s)) => format!("{w} · {s}"),
                _ => format!("Image {}", st(&r["version"])),
            };
            json!({
                "id": r["id"],
                "batch": r["batch"],
                "when": at.get(..16).unwrap_or(&at).replace('T', " "),
                "ago": crate::pages::ago(&at),
                "who": r["actor"],
                "where": place,
                "name": r["name"],
                "change": change_text(r),
                "secret": r["secret"],
                "restorable": r["change"] != "exported" && r["workload"].is_string(),
            })
        })
        .collect()
}

/// How a workload value that links to a service starts (ikit resolves it at deploy).
const LINK_PREFIX: &str = "template:{{service:";

/// What the link picker reads: `{ own, linked: [{ wl, services }], registry }`.
async fn link_sources(org: &str, wl: &str) -> Json {
    let list = |w: String| async move {
        json_or(&["--org", org, "--wl", &w, "svc", "list"], json!([])).await
    };
    let (links_args, registry_args) = (
        ["--org", org, "wl", "links", wl],
        ["--org", org, "registry", "list"],
    );
    let (own, links, registry) = tokio::join!(
        list(wl.to_string()),
        json_or(&links_args, json!({})),
        json_or(&registry_args, json!([]))
    );
    let mut linked = Vec::new();
    for l in arr(&links["links_to"]) {
        let w = st(&l);
        linked.push(json!({ "wl": w, "services": list(w.clone()).await }));
    }
    json!({ "own": own, "linked": linked, "registry": registry })
}

/// The services `svc` (in `group`) can reach, as picker options: the value links the var
/// to the service's internal URL, the label shows the URL ikit fills in. Mirrors the
/// compose render: own services by name over the group networks, a linked workload's app
/// and platform services as `<wl>-<name>`, the first container port.
pub(crate) fn link_options(svc: &str, group: &str, src: &Json) -> Vec<Json> {
    let mut port = HashMap::new();
    for e in arr(&src["registry"]) {
        for v in arr(&e["versions"]) {
            if let Some(p) = v["spec"]["ports"][0]["container"].as_u64() {
                port.insert(v["id"].as_i64().unwrap_or(-1), p);
            }
        }
    }
    let reaches: &[&str] = match group {
        "app" => &["app", "platform", "data"],
        "platform" => &["platform", "data"],
        _ => &["data"],
    };
    let mut out = vec![json!({ "value": "", "label": "Link to a service…" })];
    let mut add = |s: &Json, wl: Option<&str>| {
        let name = st(&s["name"]);
        let Some(p) = s["version_id"].as_i64().and_then(|id| port.get(&id)) else {
            return;
        };
        let (host, reference) = match wl {
            None => (name.clone(), name.clone()),
            Some(w) => (format!("{w}-{name}"), format!("{w}/{name}")),
        };
        let place = wl.map_or(String::new(), |w| format!(" (in {w})"));
        out.push(json!({
            "value": format!("{LINK_PREFIX}{reference}.internal_url}}}}"),
            "label": format!("{name}{place} · http://{host}:{p}"),
        }));
    };
    for s in arr(&src["own"]) {
        if st(&s["name"]) != svc && reaches.contains(&st(&s["group"]).as_str()) {
            add(&s, None);
        }
    }
    if group != "data" {
        for l in arr(&src["linked"]) {
            for s in arr(&l["services"]).iter().filter(|s| s["group"] != "data") {
                add(s, Some(&st(&l["wl"])));
            }
        }
    }
    out
}

/// The Env page of one service in one environment.
pub async fn service_env_data(org: &str, wl: &str, svc: &str) -> anyhow::Result<Json> {
    if !name_ok(org) || !name_ok(wl) || !name_ok(svc) {
        anyhow::bail!("no such service");
    }
    let history_args = [
        "--org",
        org,
        "--wl",
        wl,
        "svc",
        "env-history",
        svc,
        "--limit",
        "200",
    ];
    let (x, plan, history, links) = tokio::join!(
        load_svc(org, wl, svc),
        plan_of(org, wl),
        crate::ikit::json(&history_args),
        link_sources(org, wl)
    );
    let x = x.map_err(anyhow::Error::msg)?;
    let links = link_options(svc, &st(&x.show["service"]["group"]), &links);
    let (live, mut live_of) = live_status(&plan, svc);
    let mut rows = Vec::new();
    let mut missing = 0;
    for e in arr(&x.spec()["env"]) {
        let n = st(&e["name"]);
        let (kind, kind_label, _) = kind_of(&e);
        let secret = e["secret"] == true;
        let default = e["default"].as_str().unwrap_or("");
        let (value, source, tone, is_set) = if let Some(from) = e["from"].as_str() {
            (short(from), "Filled at deploy", "outline", false)
        } else if secret {
            if x.secret_set(&n) {
                (mask("x"), "Set here (secret)", "success", true)
            } else if kind == "generated" {
                (String::new(), "Generated when deployed", "outline", false)
            } else if kind == "secret" {
                missing += 1;
                (String::new(), "Required, not set", "destructive", false)
            } else {
                (String::new(), "Not set", "outline", false)
            }
        } else if let Some(v) = x.set_value(&n) {
            let linked = v.starts_with(LINK_PREFIX);
            (
                short(v),
                if linked {
                    "Linked to a service"
                } else {
                    "Set here"
                },
                "success",
                true,
            )
        } else if !default.is_empty() || e["default"].is_string() {
            (short(default), "Image default", "outline", false)
        } else if kind == "required" {
            missing += 1;
            (String::new(), "Required, not set", "destructive", false)
        } else {
            (String::new(), "Not set", "outline", false)
        };
        // Unchanged since the last deploy: live, if it's there at all.
        let live = match (live_of.remove(&n), live["state"].as_str()) {
            (Some(l), _) => l,
            (None, Some("live")) if is_set || !value.is_empty() || kind == "generated" => {
                json!({ "label": "Live", "tone": "success", "detail": "" })
            }
            (None, Some("never")) => {
                json!({ "label": "Not deployed yet", "tone": "outline", "detail": "" })
            }
            (None, Some("unknown")) => {
                json!({ "label": "Unknown", "tone": "outline", "detail": "" })
            }
            _ => json!({ "label": "", "tone": "outline", "detail": "" }),
        };
        rows.push(json!({
            "name": n,
            "value": value,
            "live": live,
            "full": match e["from"].as_str() {
                Some(from) => from.to_string(),
                None if secret => String::new(),
                None => x.set_value(&n).unwrap_or(default).to_string(),
            },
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
        "links": links,
        "genOptions": crate::genvalue::options(),
        "missing": missing,
        "history": history.map(|h| history_rows(&h)).unwrap_or_default(),
        // Changes to vars the page doesn't list (filled in by ikit, e.g. from a link) still
        // wait for the deploy, so they count.
        "live": {
            "state": live["state"],
            "reason": live["reason"],
            "pending": live["pending"],
        },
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

/// What restoring a service's env to before change `to` would do, as rows for the
/// dialog: {rows [{name, value, status, tone}], changes, reenter, undoes}.
pub async fn service_env_restore_preview(AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, svc) = (s(&b, "org"), s(&b, "wl"), s(&b, "svc"));
    let to = b["to"].as_i64().unwrap_or(0);
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&svc) || to <= 0 {
        return bad("no such change");
    }
    let to_s = to.to_string();
    let plan = match crate::ikit::json(&[
        "--org",
        &org,
        "--wl",
        &wl,
        "svc",
        "env-restore",
        &svc,
        "--to",
        &to_s,
        "--dry-run",
    ])
    .await
    {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let mut rows = Vec::new();
    if let Some(set) = plan["set"].as_object() {
        for (k, v) in set {
            rows.push(
                json!({ "name": k, "value": short(&st(v)), "status": "Put back", "tone": "info" }),
            );
        }
    }
    for k in arr(&plan["unset"]) {
        rows.push(json!({ "name": k, "value": "", "status": "Unset (wasn't set then)", "tone": "outline" }));
    }
    for k in arr(&plan["reenter"]) {
        rows.push(json!({ "name": k, "value": "", "status": "Secret: enter it again", "tone": "warning" }));
    }
    let changes = plan["set"].as_object().map_or(0, |m| m.len()) + arr(&plan["unset"]).len();
    AxJson(json!({
        "rows": rows,
        "changes": changes,
        "reenter": arr(&plan["reenter"]).len(),
        "undoes": plan["undoes"],
        "to": to,
    }))
    .into_response()
}

/// Restores a service's env to before change `to`, as a job; deploys after it with `apply`.
pub async fn service_env_restore(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, svc) = (s(&b, "org"), s(&b, "wl"), s(&b, "svc"));
    let to = b["to"].as_i64().unwrap_or(0);
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&svc) || to <= 0 {
        return bad("no such change");
    }
    let apply = b["apply"] == true;
    let mut steps = vec!["Restore"];
    if apply {
        steps.extend(["Apply", "Status"]);
    }
    let id = app.jobs.start(
        request_key(&("service-env-restore", &b)),
        &format!("Restore {svc} env in {wl} to before #{to}"),
        "workload",
        &steps,
        move |ctx| async move {
            ctx.about(&org, &wl);
            let to = to.to_string();
            let w = ["--org", org.as_str(), "--wl", wl.as_str()];
            ctx.step("Restore");
            ctx.ikit(&[&w[..], &["svc", "env-restore", &svc, "--to", &to, "-y"]].concat())
                .await?;
            if apply {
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

// ───────────────────────────── one service's env across environments

/// `/registry/env-compare`: a registry service's env side by side in every environment
/// running it (`ikit registry env-compare`).
pub async fn env_compare_data(org: &str, name: &str) -> anyhow::Result<Json> {
    if !name_ok(org) || !name_ok(name) {
        anyhow::bail!("no such service");
    }
    let c = crate::ikit::json(&["--org", org, "registry", "env-compare", name]).await?;
    let columns = arr(&c["columns"]);
    let rows: Vec<Json> = arr(&c["rows"])
        .iter()
        .map(|r| {
            let cells: Vec<Json> = arr(&r["cells"])
                .iter()
                .map(|cell| {
                    let v = cell["value"].as_str().map(short).unwrap_or_default();
                    let (text, tone) = match cell["source"].as_str().unwrap_or("") {
                        "set" => (v, "set"),
                        "default" => (v, "default"),
                        "from" => (format!("from {v}"), "default"),
                        "secret-set" => ("set (secret)".to_string(), "set"),
                        "generated" => ("generated at deploy".to_string(), "default"),
                        "undeclared" => ("not declared".to_string(), "none"),
                        _ => ("—".to_string(), "none"),
                    };
                    json!({ "text": text, "tone": tone })
                })
                .collect();
            json!({
                "name": r["name"],
                "secret": r["secret"],
                "differs": r["differs"],
                "cells": cells,
            })
        })
        .collect();
    let differ = rows.iter().filter(|r| r["differs"] == true).count();
    Ok(json!({
        "org": org,
        "name": name,
        "columns": columns.iter().map(|col| json!({
            "env": col["env"],
            "workload": col["workload"],
            "service": col["service"],
            "version": col["version"],
            "href": format!("/services/env?org={org}&wl={}&svc={}", st(&col["workload"]), st(&col["service"])),
        })).collect::<Vec<_>>(),
        "rows": rows,
        "differ": differ,
        "crumbs": [
            { "label": "Services", "href": format!("/registry?org={org}") },
            { "label": name, "href": format!("/registry/edit?org={org}&name={name}#env") },
            { "label": "Compare environments" },
        ],
    }))
}

pub async fn env_compare_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let g = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
    let (org, name) = (g("org"), g("name"));
    if !name_ok(org) || !name_ok(name) {
        return lost(&app, "There's no such service.").await;
    }
    let d = env_compare_data(org, name).await;
    page(
        &app,
        "env-compare",
        "registry",
        &format!("{name} env across environments"),
        d,
    )
    .await
}

/// The image's env history for the registry edit page: every change to `name`'s env,
/// the image's and the environments'.
pub async fn registry_history(org: &str, name: &str) -> Vec<Json> {
    match crate::ikit::json(&[
        "--org",
        org,
        "registry",
        "env-history",
        name,
        "--limit",
        "200",
    ])
    .await
    {
        Ok(h) => history_rows(&h),
        Err(e) => {
            tracing::debug!("{e}");
            Vec::new()
        }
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
    fn live_status_reads_the_plan() {
        let plan = Ok(json!({ "plan": { "first_apply": false, "changes": [
            { "action": "update", "service": "authrs", "details": [], "env": [
                { "name": "LOG_LEVEL", "change": "changed", "from": "debug", "to": "warn" },
                { "name": "SMTP_PASS", "change": "changed", "secret": true },
                { "name": "LINKED_URL", "change": "added", "to": "http://x" },
            ] },
            { "action": "update", "service": "other", "details": [], "env": [
                { "name": "LOG_LEVEL", "change": "removed", "from": "x" },
            ] },
        ] } }));
        let (sum, per) = live_status(&plan, "authrs");
        assert_eq!(sum["state"], "live");
        assert_eq!(sum["pending"], 3, "vars the page doesn't list count too");
        assert_eq!(per["LOG_LEVEL"]["detail"], "debug → warn");
        assert_eq!(
            per["SMTP_PASS"]["detail"], "changed",
            "never a secret's value"
        );
        assert_eq!(per["LINKED_URL"]["detail"], "now: http://x");

        let never = Ok(json!({ "plan": { "first_apply": true, "changes": [] } }));
        assert_eq!(live_status(&never, "authrs").0["state"], "never");
        let added = Ok(json!({ "plan": { "first_apply": false, "changes": [
            { "action": "add", "service": "authrs", "image": "x" } ] } }));
        assert_eq!(live_status(&added, "authrs").0["state"], "never");
        let (unknown, _) = live_status(&Err("no answer".into()), "authrs");
        assert_eq!(
            (unknown["state"].as_str(), unknown["reason"].as_str()),
            (Some("unknown"), Some("no answer"))
        );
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
    fn link_options_list_what_the_service_can_reach_with_its_url() {
        let src = json!({
            "own": [
                { "name": "api", "group": "app", "version_id": 1 },
                { "name": "worker", "group": "app", "version_id": 2 },
                { "name": "postgres", "group": "data", "version_id": 3 },
                { "name": "noport", "group": "app", "version_id": 9 },
            ],
            "linked": [{ "wl": "wl-p", "services": [
                { "name": "hub", "group": "platform", "version_id": 4 },
                { "name": "pg", "group": "data", "version_id": 3 },
            ] }],
            "registry": [{ "versions": [
                { "id": 1, "spec": { "ports": [{ "container": 3000 }] } },
                { "id": 2, "spec": { "ports": [{ "container": 8077 }, { "container": 9 }] } },
                { "id": 3, "spec": { "ports": [{ "container": 5432 }] } },
                { "id": 4, "spec": { "ports": [{ "container": 8080 }] } },
            ] }],
        });
        let labels = |o: &[Json]| o.iter().map(|x| st(&x["label"])).collect::<Vec<_>>();
        let app = link_options("api", "app", &src);
        assert_eq!(
            labels(&app),
            [
                "Link to a service…",
                "worker · http://worker:8077",
                "postgres · http://postgres:5432",
                "hub (in wl-p) · http://wl-p-hub:8080",
            ]
        );
        assert_eq!(app[1]["value"], "template:{{service:worker.internal_url}}");
        assert_eq!(
            app[3]["value"],
            "template:{{service:wl-p/hub.internal_url}}"
        );
        // A data service reaches only data services, and nothing across a link.
        assert_eq!(
            labels(&link_options("pg2", "data", &src)),
            ["Link to a service…", "postgres · http://postgres:5432"]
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
