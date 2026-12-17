//! ikit-console: a local web console for ikit.
//!
//! Server-rendered iRender screens (`ui/`) over the ikit CLI on this machine: pages read
//! with `ikit … -o json`, and every change runs as a job (`jobs`) whose log streams to its
//! page. It listens on loopback only and refuses requests from other sites.
//!
//!   ikit-console                 serve on IKIT_CONSOLE_ADDR (default 127.0.0.1:7700)
//!   ikit-console check           render every screen with sample data and exit
//!
//! Environment: IKIT_BIN (the ikit binary), IKIT_HOME (passed to ikit), IKIT_DEPLOY_DIR
//! (deploy/regere for Launch), IKIT_CONSOLE_UI (read the screens from a folder).

mod access;
mod alerts;
mod backup_storage;
mod creds;
mod drafts;
mod env;
mod environment;
mod genvalue;
mod host_roles;
mod ikit;
mod jobs;
mod launch;
mod manage;
mod ops;
mod pages;
mod ports;
mod promote;
mod render;
mod runbooks;
mod scripts;
mod security;
mod setup;
mod shared_state;
mod stacks;
mod timeline;
mod version;
mod watch;

use anyhow::{Result, bail};
use axum::{
    Json as AxJson, Router,
    extract::{Path as AxPath, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use jobs::Jobs;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::collections::HashMap;
use std::sync::Arc;

pub struct App {
    pub jobs: Jobs,
    pub ui: render::Ui,
    pub port: u16,
    /// The login token (`None`: IKIT_CONSOLE_AUTH=off). The link printed at start carries
    /// it once; the console then keeps it in an HttpOnly, SameSite=Strict cookie.
    pub token: Option<String>,
    pub watch: watch::Watch,
    /// Alerts sent from here.
    pub alerts: alerts::Log,
    /// The listener for teammates (viewer links only), if IKIT_CONSOLE_SHARE_ADDR is set.
    pub share: Option<std::net::SocketAddr>,
    /// Answers of the launches started here, to try again with. In memory only: they hold
    /// secrets.
    pub news: std::sync::Mutex<HashMap<u64, environment::New>>,
}

const COOKIE: &str = "ikit_console";

/// A random token: 32 hex characters from the OS.
fn new_token() -> Result<String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Compares in time that doesn't depend on where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn cookie_token(req: &Request) -> Option<String> {
    req.headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == COOKIE).then(|| v.to_string())
        })
}

const LOCKED: &str = r#"<!doctype html><meta charset=utf-8><title>ikit console</title><style>body{font:15px system-ui;display:grid;place-items:center;height:100vh;margin:0;background:#f4f4f5;color:#18181b}main{max-width:420px;padding:32px;background:#fff;border:1px solid #e4e4e7;border-radius:12px}code{background:#f4f4f5;padding:2px 6px;border-radius:4px}</style><main><h2>Sign in to ikit console</h2><p>Open the link the console printed in its terminal when it started (it ends in <code>?token=…</code>). It signs this browser in.</p></main>"#;

type Shared = Arc<App>;

/// Requests must name this console as their host (no DNS rebinding) and, when they change
/// something, come from its own pages (no cross-site posts).
///
/// On the share listener (`shared`) only viewer links sign in. A viewer can look at every
/// page, but not run, change or reveal anything.
async fn guard(State((app, shared)): State<(Shared, bool)>, req: Request, next: Next) -> Response {
    let ok_host = |h: &str| {
        let h = h.trim();
        if shared {
            return app.share.is_some_and(|a| a.to_string() == h);
        }
        [
            format!("127.0.0.1:{}", app.port),
            format!("localhost:{}", app.port),
            format!("[::1]:{}", app.port),
        ]
        .iter()
        .any(|x| x == h)
    };
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if !ok_host(host) {
        return (
            StatusCode::FORBIDDEN,
            "ikit-console answers on 127.0.0.1 / localhost only",
        )
            .into_response();
    }
    // Login: the token in the link once, then the cookie. The owner's token, or a viewer's.
    let role_of = |t: &str| -> Option<access::Role> {
        if !shared && app.token.as_deref().is_some_and(|o| same(t, o)) {
            return Some(access::Role::Owner);
        }
        access::viewer(t).map(|_| access::Role::Viewer)
    };
    let role = match &app.token {
        None if !shared => access::Role::Owner,
        None => return (StatusCode::FORBIDDEN, "sign-in is off").into_response(),
        Some(_) => {
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find_map(|kv| kv.strip_prefix("token="))
                    .map(String::from)
            });
            if let Some(t) = from_query
                && role_of(&t).is_some()
            {
                let path = req.uri().path().to_string();
                let cookie =
                    format!("{COOKIE}={t}; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000");
                return (
                    [(header::SET_COOKIE, cookie), (header::LOCATION, path)],
                    StatusCode::SEE_OTHER,
                )
                    .into_response();
            }
            match cookie_token(&req).and_then(|c| role_of(&c)) {
                Some(r) => r,
                None => {
                    if req.uri().path().starts_with("/api/") {
                        return (
                            StatusCode::UNAUTHORIZED,
                            AxJson(
                                json!({ "error": "signed out: open the link the console printed" }),
                            ),
                        )
                            .into_response();
                    }
                    return (StatusCode::UNAUTHORIZED, Html(LOCKED)).into_response();
                }
            }
        }
    };
    if role == access::Role::Viewer {
        let path = req.uri().path();
        let reveals = path == "/api/secret" || path == "/access" || path.starts_with("/api/access");
        if req.method() != axum::http::Method::GET || reveals {
            return (
                StatusCode::FORBIDDEN,
                AxJson(json!({ "error": "This is a read-only link: it can look, not change. Ask whoever runs the console." })),
            )
                .into_response();
        }
    }
    if req.method() != axum::http::Method::GET {
        if app.jobs.draining() {
            return (StatusCode::SERVICE_UNAVAILABLE, AxJson(json!({ "error": "the console is shutting down: it finishes the running jobs and starts no new ones" }))).into_response();
        }
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|h| h.to_str().ok());
        let same = origin.is_none_or(|o| ok_host(o.trim_start_matches("http://")));
        let json = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|c| c.starts_with("application/json"));
        if !same || !json {
            return (
                StatusCode::FORBIDDEN,
                "cross-site or non-JSON request refused",
            )
                .into_response();
        }
    }
    access::ROLE.scope(role, next.run(req)).await
}

fn bad(msg: impl std::fmt::Display) -> Response {
    (
        StatusCode::BAD_REQUEST,
        AxJson(json!({ "error": msg.to_string() })),
    )
        .into_response()
}

fn started(id: u64) -> Response {
    AxJson(json!({ "id": id, "url": format!("/jobs/{id}") })).into_response()
}

/// The same request gives the same key, so a double click is recognised (`Jobs::start`).
/// A hash: request bodies carry secrets, which the job list must not keep.
fn request_key(request: &impl serde::Serialize) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(request)
        .unwrap_or_default()
        .hash(&mut h);
    h.finish()
}

/// A name ikit can be given as an argument: never one that starts with `-`, which it would
/// read as an option.
/// A name as typed, the way ikit takes names: spaces become `-` and letters lowercase
/// ("My Server" → "my-server"). Anything else (`_`, `.`) is left for [`slug_ok`] to refuse.
pub(crate) fn slug_name(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

/// A new org's name or workload prefix, as ikit takes them (`ikit_core::is_slug`):
/// lowercase letters, digits and `-`, starting with a letter or digit, not ending with `-`.
pub(crate) fn slug_ok(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && !s.ends_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// A workload name as typed: empty (the generated name), or slug characters and the
/// `{…}` placeholders `ikit wl create --name` fills in. ikit checks the rest.
fn wl_name_ok(s: &str) -> bool {
    s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-{}".contains(c))
}

/// A workload name for a query string: its only characters a URL needs escaped are braces.
fn wl_name_query(s: &str) -> String {
    s.replace('{', "%7B").replace('}', "%7D")
}

fn s(v: &Json, k: &str) -> String {
    match &v[k] {
        Json::String(x) => x.trim().to_string(),
        Json::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

// ───────────────────────────── pages

async fn page(app: &App, screen: &str, nav: &str, title: &str, data: Result<Json>) -> Response {
    let mut data = data.unwrap_or_else(|e| json!({ "loadError": format!("{e:#}") }));
    app.watch.looked();
    if let Json::Object(d) = &mut data {
        d.insert("sys".into(), app.watch.status());
        d.insert("buildInfo".into(), version::current().await);
        d.insert(
            "today".into(),
            json!(
                chrono::Local::now()
                    .format("%a, %b %-d, %Y · %-I:%M %p")
                    .to_string()
            ),
        );
        let envs = app.watch.workloads();
        d.insert("envCount".into(), json!(envs.len()));
        d.insert("readOnly".into(), json!(access::read_only()));
    }
    if let (Json::Object(d), Json::Object(c)) = (&mut data, pages::chrome(&app.jobs).await) {
        for (k, v) in c {
            d.entry(k).or_insert(v);
        }
        let current = d.get("currentOrg").cloned().unwrap_or(Json::Null);
        d.entry("org").or_insert(current);
    }
    // The shown org's color (the page's theme) and logo.
    if let Json::Object(d) = &mut data {
        let shown = d
            .get("org")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        let orgs = ikit::json_or(&["org", "list"], json!([])).await;
        let o = orgs
            .as_array()
            .and_then(|a| a.iter().find(|o| o["name"] == shown.as_str()))
            .cloned()
            .unwrap_or(Json::Null);
        d.insert("orgColor".into(), json!(o["color"].as_str().unwrap_or("")));
        d.insert("orgLogo".into(), json!(o["logo"].as_str().unwrap_or("")));
        let label = o["display_name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .unwrap_or(&shown)
            .to_string();
        let initial: String = shown
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase())
            .into_iter()
            .collect();
        d.insert("orgLabel".into(), json!(label));
        d.insert("orgInitial".into(), json!(initial));
        // No org yet: the menu items that need one are greyed out, saying so.
        d.insert(
            "noOrg".into(),
            json!(orgs.as_array().is_none_or(|a| a.is_empty())),
        );
    }
    app.ui.page(screen, nav, title, data).await
}

async fn dashboard(State(app): State<Shared>) -> Response {
    let org = pages::current_org().await;
    let d = json!({ "o": app.watch.overview(&app.jobs), "gs": pages::getting_started(&org).await });
    page(&app, "overview", "overview", "Overview", Ok(d)).await
}

async fn orgs(State(app): State<Shared>) -> Response {
    let d = pages::orgs().await;
    page(&app, "orgs", "orgs", "Orgs", d).await
}

async fn targets(State(app): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Response {
    let d = pages::targets(q.get("org").map(String::as_str)).await;
    page(&app, "targets", "targets", "Targets", d).await
}

async fn registry(State(app): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Response {
    let d = pages::registry(q.get("org").map(String::as_str)).await;
    page(&app, "registry", "registry", "Services", d).await
}

async fn workloads(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = q.get("org").map(String::as_str).filter(|o| name_ok(o));
    let env = q
        .get("env")
        .map(String::as_str)
        .filter(|e| environment::env_ok(e));
    let d = pages::workloads(org, env).await;
    page(&app, "workloads", "workloads", "Workloads", d).await
}

async fn environments(State(app): State<Shared>) -> Response {
    let d = pages::environments().await;
    page(&app, "environments", "environments", "Environments", d).await
}

async fn environment_new(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = pages::environment_new(q.get("org").map(String::as_str)).await;
    page(
        &app,
        "environment-new",
        "environments",
        "New environment",
        d,
    )
    .await
}

/// Adds an environment to an org (`ikit org add-env`): a name in its config, nothing else.
async fn environment_add(AxJson(b): AxJson<Json>) -> Response {
    let (org, env) = (s(&b, "org"), s(&b, "env"));
    if !name_ok(&org) {
        return bad("pick an org");
    }
    if !environment::env_ok(&env) {
        return bad(
            "an environment name is lowercase letters and digits, at most 16, starting with a letter (e.g. uat)",
        );
    }
    let added = ikit::json(&["--org", &org, "org", "add-env", &env]).await;
    ikit::invalidate();
    match added {
        Ok(r) if r["added"] == false => {
            bad(format!("{org} already has an environment called {env}"))
        }
        Ok(_) => AxJson(json!({ "url": format!("/environments?org={org}") })).into_response(),
        Err(e) => bad(e),
    }
}

async fn workload(
    State(app): State<Shared>,
    AxPath(name): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if !name_ok(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let d = pages::workload(&name, q.get("org").map(String::as_str), &app.jobs).await;
    if d.as_ref()
        .is_err_and(|e| format!("{e}").contains("not found"))
    {
        return lost(&app, &format!("There is no workload called {name}.")).await;
    }
    let problem = app
        .watch
        .problems()
        .into_iter()
        .find(|p| p["wl"] == name.as_str() && d.as_ref().is_ok_and(|d| d["org"] == p["org"]))
        .unwrap_or(Json::Null);
    let d = d.map(|mut d| {
        d["pageProblem"] = problem;
        d
    });
    page(&app, "workload", "workloads", &name, d).await
}

/// A screen with its sample data (`ui/samples/<name>[~<variant>].json`), for screenshots and
/// review: only with `IKIT_CONSOLE_SAMPLES=1`. Query values go into the data as strings,
/// e.g. `?openTab=network&variant=exposed`.
async fn sample_page(
    State(app): State<Shared>,
    AxPath(name): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if std::env::var("IKIT_CONSOLE_SAMPLES").as_deref() != Ok("1") || !name_ok(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let file = match q.get("variant").filter(|v| name_ok(v)) {
        Some(v) => format!("samples/{name}~{v}.json"),
        None => format!("samples/{name}.json"),
    };
    let Some(mut data) = app
        .ui
        .files
        .read(&file)
        .ok()
        .and_then(|s| serde_json::from_str::<Json>(&s).ok())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    for (k, v) in &q {
        data[k] = json!(v);
    }
    page(&app, &name, &name, &name, Ok(data)).await
}

/// What a deploy of the workload would change, field by field (`ikit plan`), its drift, or
/// that another run is changing it now.
async fn plan_page(
    State(app): State<Shared>,
    AxPath(name): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    if !name_ok(&name) || !name_ok(&org) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut d = pages::plan(&name, &org).await;
    if let Ok(d) = &mut d {
        d["openTab"] = json!(q.get("view").map_or("changes", String::as_str));
    }
    page(&app, "plan", "workloads", &format!("Plan · {name}"), d).await
}

/// One service's hardening: its controls now and after the next deploy, and its settings.
async fn service_security_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, wl, svc) = (get("org"), get("wl"), get("svc"));
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&svc) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let d = security::service(&org, &wl, &svc).await.map(|mut d| {
        d["openTab"] = json!(q.get("view").map_or("controls", String::as_str));
        d
    });
    page(
        &app,
        "service-security",
        "workloads",
        &format!("Security of {svc}"),
        d,
    )
    .await
}

/// An env's hardening profile, beside the other envs', and the services that set their own.
async fn env_security_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, env) = (get("org"), get("env"));
    if !name_ok(&org) || !name_ok(&env) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let wls: Vec<String> =
        pages::arr(&ikit::json_or(&["--org", &org, "wl", "list"], json!([])).await)
            .iter()
            .filter(|w| w["env"] == env.as_str() || w["workload"]["env"] == env.as_str())
            .map(|w| {
                pages::st(if w["name"].is_string() {
                    &w["name"]
                } else {
                    &w["workload"]["name"]
                })
            })
            .collect();
    let d = security::env(&org, &env, &wls).await;
    page(
        &app,
        "env-security",
        "environments",
        &format!("Security defaults · {env}"),
        Ok(d),
    )
    .await
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct HardeningAction {
    org: String,
    /// `service`: a service's own settings; `profile`: an env's profile.
    op: String,
    #[serde(default)]
    wl: String,
    #[serde(default)]
    svc: String,
    #[serde(default)]
    env: String,
    #[serde(default)]
    profile: String,
    /// service: field → value; an empty value unsets it (the profile's applies).
    #[serde(default)]
    set: std::collections::BTreeMap<String, String>,
    /// Plan the workload after saving.
    #[serde(default)]
    plan: bool,
}

/// Saves hardening (`ikit svc harden` or `ikit env hardening`), then plans if asked. Nothing
/// restarts until Deploy.
async fn hardening_action(
    State(app): State<Shared>,
    AxJson(b): AxJson<HardeningAction>,
) -> Response {
    if !name_ok(&b.org) {
        return bad("no such org");
    }
    let mut args: Vec<String> = vec!["--org".into(), b.org.clone()];
    let title = match b.op.as_str() {
        "service" => {
            if !name_ok(&b.wl) || !name_ok(&b.svc) {
                return bad("no such service");
            }
            args.extend([
                "--wl".into(),
                b.wl.clone(),
                "svc".into(),
                "harden".into(),
                b.svc.clone(),
            ]);
            let mut any = false;
            for (k, v) in &b.set {
                if !ikit_core::hardening::FIELDS.contains(&k.as_str()) {
                    return bad(format!("unknown setting `{k}`"));
                }
                let v = v.trim();
                if v.starts_with('-') {
                    return bad(format!("`{v}` is not a value for {k}"));
                }
                any = true;
                let flag = format!("--{}", k.replace('_', "-"));
                if v.is_empty() {
                    args.push(format!("--unset={k}"));
                } else if matches!(k.as_str(), "tmpfs" | "cap_add") {
                    for item in v.split([',', ' ']).filter(|x| !x.is_empty()) {
                        args.push(format!("{flag}={item}"));
                    }
                } else {
                    args.push(format!("{flag}={v}"));
                }
            }
            if !any {
                return bad("nothing to save");
            }
            format!("Harden {} in {}", b.svc, b.wl)
        }
        "profile" => {
            if !name_ok(&b.env) || b.profile.parse::<ikit_core::hardening::Profile>().is_err() {
                return bad("pick an environment and a profile");
            }
            args.extend([
                "env".into(),
                "hardening".into(),
                b.env.clone(),
                b.profile.clone(),
            ]);
            format!("Use the {} profile in {}", b.profile, b.env)
        }
        _ => return bad("unknown action"),
    };
    let plan = b.plan && name_ok(&b.wl);
    let steps: Vec<&str> = if plan {
        vec!["Save", "Plan"]
    } else {
        vec!["Save"]
    };
    let id = app.jobs.start(
        request_key(&("hardening", &b)),
        &title,
        "workload",
        &steps,
        move |ctx| async move {
            if name_ok(&b.wl) {
                ctx.about(&b.org, &b.wl);
            }
            ctx.step("Save");
            ctx.ikit(&args.iter().map(String::as_str).collect::<Vec<_>>())
                .await?;
            if plan {
                ctx.step("Plan");
                ctx.ikit(&["--org", &b.org, "--wl", &b.wl, "plan"]).await?;
                ctx.link(
                    "Review the plan",
                    format!("/workloads/{}/plan?org={}", b.wl, b.org),
                );
            }
            Ok(())
        },
    );
    started(id)
}

async fn org_new(State(app): State<Shared>) -> Response {
    let d = pages::org_new().await;
    page(&app, "org-new", "orgs", "Create org", d).await
}

async fn target_new(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = pages::targets(q.get("org").map(String::as_str)).await;
    page(&app, "target-new", "targets", "Attach target", d).await
}

async fn registry_import_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = pages::registry(q.get("org").map(String::as_str)).await;
    page(&app, "registry-import", "registry", "Import registry", d).await
}

async fn overview_api(State(app): State<Shared>) -> Response {
    app.watch.looked();
    (
        [(header::CACHE_CONTROL, "no-store")],
        AxJson(app.watch.overview(&app.jobs)),
    )
        .into_response()
}

async fn ask_api(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    AxJson(
        app.watch
            .ask(&s(&b, "q").chars().take(300).collect::<String>(), &app.jobs),
    )
    .into_response()
}

async fn stacks_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = stacks::index(q.get("org").map(String::as_str)).await;
    page(&app, "stacks", "stacks", "Stacks", d).await
}

async fn stack_page(
    State(app): State<Shared>,
    AxPath(id): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = stacks::page(&id, q.get("org").map(String::as_str)).await;
    page(&app, "stack", "stacks", "Launch a stack", d).await
}

/// One stack: what it deploys, asks and holds; Launch, Update and Delete.
async fn stack_view_page(
    State(app): State<Shared>,
    AxPath(id): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = stacks::view_page(&id, q.get("org").map(String::as_str)).await;
    page(&app, "stack-view", "stacks", "Stack", d).await
}

/// Deletes a stack saved in the org (`ikit stack rm`).
async fn stack_delete(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, id) = (s(&b, "org"), s(&b, "stack"));
    if !name_ok(&org) || !name_ok(&id) {
        return bad("pick a stack");
    }
    match stacks::delete_start(&app.jobs, request_key(&("stack-delete", &b)), org, id).await {
        Ok(id) => started(id),
        Err(e) => bad(e),
    }
}

/// A dry run of `ikit up` for the form's answers: what is missing, or what it would change.
async fn stack_check(AxJson(a): AxJson<stacks::Answers>) -> Response {
    let Some(stack) = stacks::get(&a.stack, &a.org).await else {
        return bad(format!("no stack `{}`", a.stack));
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        AxJson(stacks::check(&stack, &a).await),
    )
        .into_response()
}

/// Expose's check: the proxy and DNS for a domain (`ikit expose --check`).
async fn expose_check_api(Query(q): Query<HashMap<String, String>>) -> Response {
    let g = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, wl, svc, domain) = (g("org"), g("wl"), g("service"), g("domain"));
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&svc) || !ikit_core::edge::is_hostname(&domain) {
        return bad("give a domain, e.g. app.acme.com");
    }
    match ikit::json(&[
        "--org", &org, "--wl", &wl, "expose", &svc, "--domain", &domain, "--check",
    ])
    .await
    {
        Ok(v) => ([(header::CACHE_CONTROL, "no-store")], AxJson(v)).into_response(),
        Err(e) => bad(e),
    }
}

/// Exposes a service on a domain (`ikit expose`), then deploys when asked.
async fn expose_api(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, svc, domain, port, path) = (
        s(&b, "org"),
        s(&b, "wl"),
        s(&b, "service"),
        s(&b, "domain"),
        s(&b, "port"),
        s(&b, "path"),
    );
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&svc) {
        return bad("pick a service");
    }
    if !ikit_core::edge::is_hostname(&domain) {
        return bad("give a domain, e.g. app.acme.com");
    }
    if !port.is_empty() && !name_ok(&port) {
        return bad("the port is a number or a port name, e.g. http");
    }
    if !path.is_empty() && (!path.starts_with('/') || path.contains(char::is_whitespace)) {
        return bad("a path starts with /, e.g. /api");
    }
    let deploy = b["deploy"] == true;
    let keep = b["keepPrefix"] == true;
    let mut steps = vec!["Expose"];
    if deploy {
        steps.push("Deploy");
    }
    let id = app.jobs.start(
        request_key(&("expose", &b)),
        &format!("Expose {svc} on {domain}"),
        "route",
        &steps,
        move |ctx| async move {
            ctx.about(&org, &wl);
            ctx.step("Expose");
            let mut a = vec![
                "--org",
                org.as_str(),
                "--wl",
                wl.as_str(),
                "expose",
                svc.as_str(),
                "--domain",
                domain.as_str(),
            ];
            if !port.is_empty() {
                a.extend(["--port", port.as_str()]);
            }
            if !path.is_empty() {
                a.extend(["--path", path.as_str()]);
                if keep {
                    a.push("--keep-prefix");
                }
            }
            ctx.ikit(&a).await?;
            if deploy {
                ctx.step("Deploy");
                ctx.ikit(&["--org", &org, "--wl", &wl, "apply", "--yes"])
                    .await?;
            }
            ctx.link(
                &format!("https://{domain}{path}"),
                format!("https://{domain}{path}"),
            );
            ctx.link("Open the workload", format!("/workloads/{wl}?org={org}"));
            Ok(())
        },
    );
    ikit::invalidate();
    started(id)
}

/// Each domain's health (`ikit route status`).
async fn routes_status_api(Query(q): Query<HashMap<String, String>>) -> Response {
    let g = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, wl) = (g("org"), g("wl"));
    if !name_ok(&org) || !name_ok(&wl) {
        return bad("no such workload");
    }
    let v = ikit::json_or(&["--org", &org, "--wl", &wl, "route", "status"], json!([])).await;
    (
        [(header::CACHE_CONTROL, "no-store")],
        AxJson(json!({ "rows": v })),
    )
        .into_response()
}

/// Credentials: every secret the org keeps, where each is used, rotation.
async fn credentials_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = stacks::current_org(q.get("org").map(String::as_str)).await;
    let d = creds::page(&org).await;
    page(&app, "credentials", "credentials", "Credentials", Ok(d)).await
}

async fn credentials_rotate(
    State(app): State<Shared>,
    AxJson(r): AxJson<creds::Rotate>,
) -> Response {
    let id_ok = !r.id.is_empty()
        && r.id.len() <= 300
        && !r.id.starts_with('-')
        && r.id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/-_.".contains(c));
    if !name_ok(&r.org) || !id_ok {
        return bad("no such credential");
    }
    if !r.generate && r.value.is_empty() {
        return bad("give the new value");
    }
    if r.value.len() > 16 * 1024 || r.value.contains('\0') {
        return bad("that value isn't accepted");
    }
    let key = request_key(&("cred", &r.org, &r.id, r.generate));
    started(creds::start(&app.jobs, key, r))
}

/// A target's host ports: who holds each, reserved ones, what's free.
async fn ports_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = stacks::current_org(q.get("org").map(String::as_str)).await;
    let name = q.get("name").cloned().unwrap_or_default();
    if !name_ok(&name) {
        return lost(&app, "There's no such target.").await;
    }
    let d = ports::page(&org, &name).await;
    page(&app, "ports", "targets", "Ports", Ok(d)).await
}

/// Reserves a host port (keeps ikit off it) or frees it: `ikit target ports --reserve`.
async fn ports_reserve(AxJson(b): AxJson<Json>) -> Response {
    let (org, target) = (s(&b, "org"), s(&b, "target"));
    let port = s(&b, "port");
    if !name_ok(&org) || !name_ok(&target) || port.parse::<u16>().is_err() {
        return bad("give a port number, e.g. 9000");
    }
    let flag = if b["reserve"] == true {
        "--reserve"
    } else {
        "--unreserve"
    };
    let r = ikit::json(&["--org", &org, "target", "ports", &target, flag, &port]).await;
    ikit::invalidate();
    match r {
        Ok(v) => AxJson(json!({ "ok": true, "changed": v["changed"] })).into_response(),
        Err(e) => bad(e),
    }
}

/// Promote: one workload to the versions another runs (e.g. uat to dev's).
async fn promote_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = stacks::current_org(q.get("org").map(String::as_str)).await;
    let d = promote::page(
        &org,
        q.get("from").map(String::as_str),
        q.get("to").map(String::as_str),
    )
    .await;
    page(&app, "promote", "environments", "Promote", Ok(d)).await
}

async fn promote_api(State(app): State<Shared>, AxJson(r): AxJson<promote::Request>) -> Response {
    if !name_ok(&r.org) || !name_ok(&r.from) || !name_ok(&r.to) || r.from == r.to {
        return bad("pick two different workloads");
    }
    started(promote::start(&app.jobs, request_key(&("promote", &r)), r))
}

/// Save as stack: a workload written down as a stack with pinned versions.
async fn stack_save_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let links = q.get("links").map(|v| v == "1");
    let d = stacks::save_page(
        q.get("org").map(String::as_str),
        q.get("wl").map(String::as_str),
        links,
        q.get("name").map(String::as_str),
        q.get("replace").is_some_and(|v| v == "1"),
    )
    .await;
    page(&app, "stack-save", "stacks", "Save as stack", d).await
}

async fn stack_save(State(app): State<Shared>, AxJson(r): AxJson<stacks::SaveRequest>) -> Response {
    if !name_ok(&r.org) || !name_ok(&r.wl) {
        return bad("pick a workload");
    }
    match stacks::save_start(&app.jobs, request_key(&("stack-save", &r)), r) {
        Ok(id) => started(id),
        Err(e) => bad(e),
    }
}

async fn stack_launch(State(app): State<Shared>, AxJson(a): AxJson<stacks::Answers>) -> Response {
    let Some(stack) = stacks::get(&a.stack, &a.org).await else {
        return bad(format!("no stack `{}`", a.stack));
    };
    if !name_ok(&a.org) || !name_ok(&a.env) {
        return bad("pick an org and an environment");
    }
    let key = request_key(&("stack", &a));
    started(stacks::start(&app.jobs, key, stack, a))
}

async fn new_page(State(app): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Response {
    let d = environment::page(&app.watch, q.get("org").map(String::as_str), &app.jobs).await;
    page(&app, "new", "workloads", "Launch a stack", d).await
}

/// What Create would use and what stops it. A GET: the page sends "x" for secrets it has.
async fn ready_api(State(app): State<Shared>, Query(mut n): Query<environment::New>) -> Response {
    app.watch.looked();
    n.new_org = slug_name(&n.new_org);
    AxJson(environment::ready(&n, &app.watch).await).into_response()
}

fn start_new(app: &App, key: u64, n: environment::New, undo: Vec<(String, String)>) -> u64 {
    let title = format!("Launch {}", n.name.trim());
    let steps = environment::steps(&n);
    let (jobs, n2) = (app.jobs.clone(), n.clone());
    let id = app.jobs.start(key, &title, "launch", &steps, move |ctx| {
        environment::run(ctx, n2, jobs, undo)
    });
    app.news.lock().unwrap().insert(id, n);
    id
}

async fn environment_create(
    State(app): State<Shared>,
    AxJson(mut n): AxJson<environment::New>,
) -> Response {
    n.new_org = slug_name(&n.new_org);
    let check = environment::ready(&n, &app.watch).await;
    if check["ok"] != true {
        return bad(check["stop"].as_str().unwrap_or("not ready"));
    }
    let key = request_key(&("new", &n));
    started(start_new(&app, key, n, vec![]))
}

/// Attaches a server and tests it at once; one that doesn't answer isn't kept.
async fn server_add(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, ssh, identity) = (s(&b, "org"), s(&b, "ssh"), s(&b, "identity"));
    if !name_ok(&org) {
        return bad("create the org first (or run the first environment on this laptop)");
    }
    if ssh.is_empty() || ssh.contains(char::is_whitespace) || ssh.starts_with('-') {
        return bad("enter the server: a name from ~/.ssh/config, or user@host");
    }
    let host = ssh
        .rsplit('@')
        .next()
        .unwrap_or(&ssh)
        .split(':')
        .next()
        .unwrap_or("");
    let name: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    if !name_ok(&name) {
        return bad("that isn't a server address");
    }
    let run = |args: Vec<String>| async move { ikit::stream(&args, &[], |_, _| {}).await };
    let mut a: Vec<String> = [
        "--org",
        &org,
        "target",
        "attach",
        "vm",
        &name,
        "--ssh",
        &ssh,
        "--no-test",
    ]
    .map(String::from)
    .to_vec();
    if !identity.is_empty() {
        a.extend(["--identity".into(), identity]);
    }
    match run(a).await {
        Ok(o) if !o.ok => return bad(ikit::last_lines(&o.stderr, 2)),
        Err(e) => return bad(e),
        _ => {}
    }
    let test = ["--org", &org, "target", "test", &name]
        .map(String::from)
        .to_vec();
    let result = tokio::time::timeout(std::time::Duration::from_secs(45), run(test)).await;
    let why = match result {
        Ok(Ok(o)) if o.ok => None,
        Ok(Ok(o)) => Some(ikit::last_lines(&format!("{}\n{}", o.stdout, o.stderr), 2)),
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("no answer in 45 s".into()),
    };
    if let Some(why) = why {
        let _ = run(["--org", &org, "target", "detach", &name, "-y"]
            .map(String::from)
            .to_vec())
        .await;
        return bad(format!("{ssh} didn't pass the test: {why}"));
    }
    app.watch.refresh();
    let mut all = environment::page(&app.watch, Some(&org), &app.jobs)
        .await
        .map(|p| p["places"].clone())
        .unwrap_or(Json::Null);
    if let Some(p) = all[&org]
        .as_array_mut()
        .and_then(|a| a.iter_mut().find(|p| p["value"] == name.as_str()))
    {
        p["ready"] = json!(true);
        p["sub"] = json!("Ready · just tested");
    }
    AxJson(json!({ "ok": true, "name": name, "all": all })).into_response()
}

/// Asks a launch to stop, then undoes what it made.
async fn job_stop(
    State(app): State<Shared>,
    AxPath(id): AxPath<u64>,
    body: Option<AxJson<environment::RemoveOpts>>,
) -> Response {
    let opts = body.map(|AxJson(o)| o).unwrap_or_default();
    if let Err(e) = opts.check() {
        return bad(e);
    }
    let Some(job) = app.jobs.get(id) else {
        return bad("no such job");
    };
    if job.kind != "launch" || job.status != jobs::Status::Running {
        return bad("it isn't running any more");
    }
    if job.stopping {
        return AxJson(json!({ "ok": true })).into_response();
    }
    app.jobs.stop(id);
    let app2 = app.clone();
    tokio::spawn(async move {
        while app2
            .jobs
            .get(id)
            .is_some_and(|j| j.status == jobs::Status::Running)
        {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        let _ = clean_up(&app2, id, opts);
    });
    AxJson(json!({ "ok": true })).into_response()
}

async fn job_retry(State(app): State<Shared>, AxPath(id): AxPath<u64>) -> Response {
    let Some(job) = app.jobs.get(id) else {
        return bad("no such job");
    };
    if job.kind != "launch"
        || job.status != jobs::Status::Failed
        || job.meta.get("cleanedBy").is_some()
    {
        return bad("only a failed launch that hasn't been undone is tried again");
    }
    let made = environment::created(&job);
    let key = request_key(&("retry", id));
    if environment::configured(&job) && made.len() == 2 {
        let facts = job.facts.clone().into_iter().collect();
        let name = job.meta.get("environment").cloned();
        let jobs = app.jobs.clone();
        let new = app.jobs.start(
            key,
            &job.title,
            "launch",
            &["Deploy platform", "Deploy app", "Verify"],
            move |ctx| async move {
                if let Some(n) = name.and_then(|n| n[0].as_str().map(String::from)) {
                    ctx.meta_push("environment", json!(n));
                }
                jobs.mark_cleaned(id, ctx.id());
                environment::redeploy(ctx, made, facts).await
            },
        );
        if let Some(n) = { app.news.lock().unwrap().get(&id).cloned() } {
            app.news.lock().unwrap().insert(new, n);
        }
        return started(new);
    }
    let Some(n) = ({ app.news.lock().unwrap().get(&id).cloned() }) else {
        return bad(
            "the console was restarted since and doesn't keep secrets: start over (and undo this one if it made something)",
        );
    };
    let new = start_new(&app, key, n, made);
    app.jobs.mark_cleaned(id, new);
    started(new)
}

async fn connect_page(
    State(app): State<Shared>,
    AxPath(wl): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    match environment::connect_page(&app.watch, &org, &wl) {
        Ok(d) => {
            page(
                &app,
                "connect",
                "workloads",
                &format!("Connect {wl}"),
                Ok(d),
            )
            .await
        }
        Err(_) => lost(&app, &format!("There is no environment called {wl}.")).await,
    }
}

async fn connect_api(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, pf) = (s(&b, "org"), s(&b, "wl"), s(&b, "platform"));
    let all = app.watch.workloads();
    let find = |n: &str| all.iter().find(|w| w.org == org && w.name == n);
    let (Some(a), Some(p)) = (find(&wl), find(&pf)) else {
        return bad("pick a platform");
    };
    if !a.is_app() || !p.is_platform() || a.target != p.target {
        return bad("pick a platform on the same machine");
    }
    let key = request_key(&("connect", &b));
    let id = app.jobs.start(
        key,
        &format!("Connect {} to {}", a.short(), p.short()),
        "connect",
        &[
            "Open the platform's gateway",
            "Make the app's key",
            "Point the app at it",
            "Deploy the platform",
            "Deploy the app",
        ],
        move |ctx| environment::connect(ctx, org, wl, pf),
    );
    started(id)
}

async fn logs_page(
    State(app): State<Shared>,
    AxPath((wl, svc)): AxPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    if ![&wl, &svc, &org].iter().all(|x| name_ok(x)) {
        return lost(&app, "That address isn't right.").await;
    }
    let short = app
        .watch
        .workloads()
        .iter()
        .find(|w| w.name == wl && w.org == org)
        .map(|w| w.short())
        .unwrap_or_else(|| wl.clone());
    let d = json!({ "org": org, "wl": wl, "svc": svc, "short": short, "log": service_log(&app, &org, &wl, &svc).await });
    page(&app, "logs", "workloads", &format!("{svc} log"), Ok(d)).await
}

async fn logs_api(
    State(app): State<Shared>,
    AxPath((wl, svc)): AxPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    if ![&wl, &svc, &org].iter().all(|x| name_ok(x)) {
        return bad("no such log");
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        AxJson(service_log(&app, &org, &wl, &svc).await),
    )
        .into_response()
}

/// The last 200 lines of a service's containers on this machine.
async fn service_log(app: &App, org: &str, wl: &str, svc: &str) -> Json {
    let all = app.watch.workloads();
    let local = all
        .iter()
        .find(|w| w.org == org && w.name == wl)
        .is_some_and(|w| {
            app.watch
                .targets()
                .iter()
                .any(|t| t.org == org && t.name == w.target && t.local)
        });
    if !local {
        return json!({ "lines": [], "note": "Logs are read for environments on this laptop only." });
    }
    let docker = |args: Vec<String>| async move {
        tokio::process::Command::new("docker")
            .args(args)
            .output()
            .await
            .ok()
    };
    let ids = docker(vec![
        "ps".into(),
        "-aq".into(),
        "--filter".into(),
        format!("label=com.docker.compose.project={wl}"),
        "--filter".into(),
        format!("label=com.docker.compose.service={svc}"),
    ])
    .await;
    let ids: Vec<String> = ids
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut lines: Vec<(String, String)> = Vec::new();
    for id in ids.iter().take(6) {
        if let Some(o) = docker(vec![
            "logs".into(),
            "--timestamps".into(),
            "--tail".into(),
            "200".into(),
            id.clone(),
        ])
        .await
        {
            for text in [&o.stdout, &o.stderr] {
                lines.extend(String::from_utf8_lossy(text).lines().filter_map(|l| {
                    l.split_once(' ')
                        .map(|(a, b)| (a.to_string(), b.to_string()))
                }));
            }
        }
    }
    lines.sort();
    let n = lines.len().saturating_sub(400);
    let lines: Vec<Json> = lines[n..]
        .iter()
        .map(|(t, l)| {
            let low = l.to_lowercase();
            let level = if ["error", "exception", "fatal", "panic"]
                .iter()
                .any(|w| low.contains(w))
            {
                "error"
            } else if low.contains("warn") {
                "warn"
            } else {
                "info"
            };
            json!({ "time": t, "level": level, "text": l })
        })
        .collect();
    json!({ "lines": lines, "note": if ids.is_empty() { "It has no container." } else { "" } })
}

/// A page that isn't there, in the console's own frame.
async fn lost(app: &App, text: &str) -> Response {
    let mut r = page(app, "lost", "", "Not found", Ok(json!({ "text": text }))).await;
    *r.status_mut() = StatusCode::NOT_FOUND;
    r
}

async fn not_found(State(app): State<Shared>) -> Response {
    lost(&app, "That page doesn't exist.").await
}

/// The full launch form became part of New environment's Advanced section.
async fn launch_page(Query(q): Query<HashMap<String, String>>) -> Response {
    let to = match q.get("org").filter(|o| name_ok(o)) {
        Some(o) => format!("/new?org={o}"),
        None => "/new".into(),
    };
    axum::response::Redirect::to(&to).into_response()
}

async fn jobs_page(State(app): State<Shared>) -> Response {
    let d = Ok(
        json!({ "jobs": app.jobs.list().iter().map(pages::job_row).collect::<Vec<_>>(), "org": pages::current_org().await }),
    );
    page(&app, "jobs", "jobs", "Jobs", d).await
}

async fn job_page(State(app): State<Shared>, AxPath(id): AxPath<u64>) -> Response {
    match app.jobs.get(id) {
        Some(job) if job.kind == "launch" => {
            let can = app.news.lock().unwrap().contains_key(&id);
            let v = environment::view(&job, can).await;
            let storages = job_storages(&job).await;
            page(
                &app,
                "build",
                "new",
                &job.title,
                Ok(json!({ "job": v, "storages": storages })),
            )
            .await
        }
        Some(job) => {
            let storages = job_storages(&job).await;
            let org = pages::current_org().await;
            let crumbs =
                json!([{ "label": "Jobs", "href": "/jobs" }, { "label": format!("#{}", job.id) }]);
            page(
                &app,
                "job",
                "jobs",
                &job.title.clone(),
                Ok(json!({ "job": job_view(&job), "org": org, "crumbs": crumbs, "storages": storages })),
            )
            .await
        }
        None => lost(&app, "That activity isn't kept any more.").await,
    }
}

/// Where an undo could back up the databases of the workloads `job` made (their org's
/// storages). Empty when it made none.
async fn job_storages(job: &jobs::Job) -> Json {
    let made = environment::created(job);
    pages::storage_names(made.first().map_or("", |(org, _)| org.as_str())).await
}

/// A job as a read-only link sees it: the log of one that shows a secret is hidden.
fn job_view(job: &jobs::Job) -> Json {
    let mut v = job.view();
    if access::read_only() && job.meta.contains_key("sensitive") {
        v["lines"] = json!([{ "level": "warn", "text": "Hidden on a read-only link: this job shows a secret." }]);
    }
    v
}

async fn job_api(State(app): State<Shared>, AxPath(id): AxPath<u64>) -> Response {
    match app.jobs.get(id) {
        Some(job) if job.kind == "launch" => {
            let can = app.news.lock().unwrap().contains_key(&id);
            (
                [(header::CACHE_CONTROL, "no-store")],
                AxJson(environment::view(&job, can).await),
            )
                .into_response()
        }
        Some(job) => (
            [(header::CACHE_CONTROL, "no-store")],
            AxJson(job_view(&job)),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

// ───────────────────────────── actions

async fn org_create(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (name, prefix, envs, display, color, logo) = (
        slug_name(&s(&b, "name")),
        slug_name(&s(&b, "prefix")),
        s(&b, "envs"),
        s(&b, "displayName"),
        s(&b, "color").to_ascii_lowercase(),
        s(&b, "logo"),
    );
    if !slug_ok(&name) {
        return bad("name the org: letters, digits and - (spaces become -; no _), e.g. acme");
    }
    if !prefix.is_empty() && (!slug_ok(&prefix) || prefix.len() > 32) {
        return bad("the workload prefix: up to 32 letters, digits and - (spaces become -; no _)");
    }
    if !color.is_empty() && !color_ok(&color) {
        return bad("pick a color, e.g. #0d8af0");
    }
    if !icon_ok(&logo) {
        return bad("the logo must be an https:// image address");
    }
    let envs = if envs.is_empty() {
        "dev,qa,stg,prod".to_string()
    } else {
        envs.replace(' ', "")
    };
    // Optional: a GHCR login for the org's private images.
    let (ghcr_user, ghcr_token) = (s(&b, "ghcrUser"), s(&b, "ghcrToken"));
    if ghcr_token.is_empty() && !ghcr_user.is_empty() {
        return bad("enter the GitHub token too, or leave the user empty");
    }
    let backup = backup_storage::NewBackupStorage::from_form(&b);
    if backup.wanted()
        && let Err(e) = backup.check()
    {
        return bad(e);
    }
    let mut steps = vec!["Create org", "Select it"];
    if !ghcr_token.is_empty() {
        steps.push("Registry login");
    }
    if backup.wanted() {
        steps.extend(backup_storage::STEPS);
    }
    let id = app.jobs.start(
        request_key(&("org", &b)),
        &format!("Create org {name}"),
        "org",
        &steps,
        move |ctx| async move {
            ctx.step("Create org");
            let mut a = vec!["org", "create", name.as_str(), "--envs", envs.as_str()];
            if !prefix.is_empty() {
                a.extend(["--prefix", prefix.as_str()]);
            }
            if !display.is_empty() {
                a.extend(["--display-name", display.as_str()]);
            }
            let (c, l) = (format!("--color={color}"), format!("--logo={logo}"));
            if !color.is_empty() {
                a.push(&c);
            }
            if !logo.is_empty() {
                a.push(&l);
            }
            ctx.ikit(&a).await?;
            ctx.step("Select it");
            ctx.ikit(&["org", "use", &name]).await?;
            if !ghcr_token.is_empty() {
                ctx.step("Registry login");
                setup::registry_login(&ctx, &name, "ghcr.io", &ghcr_user, &ghcr_token).await?;
            }
            if backup.wanted() {
                // The org exists either way: a failed backup storage is set up again on its
                // Edit page.
                ctx.link("Backups", format!("/orgs/edit?name={name}"));
                backup_storage::add(&ctx, &name, &backup).await?;
            }
            ctx.link("Targets", format!("/targets?org={name}"));
            Ok(())
        },
    );
    started(id)
}

/// `#rrggbb`.
fn color_ok(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit())
}

async fn org_edit_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let name = q.get("name").map(String::as_str).unwrap_or("");
    if !name_ok(name) {
        return lost(&app, "There's no such org.").await;
    }
    let mut d = pages::org_edit(name).await;
    // Theme the page with the org being edited.
    if let Ok(Json::Object(m)) = &mut d {
        m.insert("org".into(), json!(name));
    }
    page(&app, "org-edit", "orgs", &format!("Edit {name}"), d).await
}

/// Sets an org's display name, color, logo and backup storage (`ikit org set`).
async fn org_update(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (name, display, color, logo) = (
        s(&b, "name"),
        s(&b, "displayName"),
        s(&b, "color").to_ascii_lowercase(),
        s(&b, "logo"),
    );
    if !name_ok(&name) {
        return bad("no such org");
    }
    if !text_ok(&display) {
        return bad("the display name is too long or has line breaks");
    }
    if !color.is_empty() && !color_ok(&color) {
        return bad("pick a color, e.g. #0d8af0");
    }
    if !icon_ok(&logo) {
        return bad("the logo must be an https:// image address");
    }
    let (backup, backup_was) = (s(&b, "backupStorage"), s(&b, "backupStorageWas"));
    if !backup.is_empty() && !name_ok(&backup) {
        return bad("pick a storage for the disaster-recovery copy");
    }
    let mut args: Vec<String> = vec![
        "org".into(),
        "set".into(),
        name.clone(),
        format!("--display-name={display}"),
        format!("--color={color}"),
        format!("--logo={logo}"),
    ];
    // Only when it changed: setting it checks the storage's credentials.
    if backup != backup_was {
        args.push(format!("--backup-storage={backup}"));
    }
    let id = app.jobs.start(
        request_key(&("org-set", &b)),
        &format!("Edit org {name}"),
        "org",
        &["Save"],
        move |ctx| async move {
            ctx.step("Save");
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            ctx.ikit(&refs).await?;
            ctx.link("Orgs", "/orgs".to_string());
            ctx.link("Edit it again", format!("/orgs/edit?name={name}"));
            Ok(())
        },
    );
    started(id)
}

/// Creates a backup storage for an org and makes it the org's, with its first copy.
async fn org_backup_storage(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let name = s(&b, "name");
    if !name_ok(&name) {
        return bad("no such org");
    }
    let new = backup_storage::NewBackupStorage::from_form(&b);
    if let Err(e) = new.check() {
        return bad(e);
    }
    let id = app.jobs.start(
        request_key(&("org-backup-storage", &b)),
        &format!("Backup storage for {name}"),
        "org",
        &backup_storage::STEPS,
        move |ctx| async move {
            // Before the steps, so a failed one links back to the form too.
            ctx.link("Back to the org", format!("/orgs/edit?name={name}"));
            backup_storage::add(&ctx, &name, &new).await
        },
    );
    started(id)
}

/// The org's shared state: share it, pull, push, restore, unlock or stop sharing.
async fn org_remote(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let name = s(&b, "name");
    if !name_ok(&name) {
        return bad("no such org");
    }
    let op = match shared_state::Op::from_body(&b) {
        Ok(op) => op,
        Err(e) => return bad(e),
    };
    let steps = op.steps();
    let id = app.jobs.start(
        request_key(&("org-remote", &b)),
        &op.title(&name),
        "org",
        &steps,
        move |ctx| async move {
            ctx.link("Back to the org", format!("/orgs/edit?name={name}"));
            shared_state::run(&ctx, &name, &op).await
        },
    );
    started(id)
}

async fn org_secrets_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let name = q.get("name").map(String::as_str).unwrap_or("");
    if !name_ok(name) {
        return lost(&app, "There's no such org.").await;
    }
    let mut d = pages::org_secrets(name).await;
    if let Ok(Json::Object(m)) = &mut d {
        m.insert("org".into(), json!(name));
    }
    page(
        &app,
        "org-secrets",
        "orgs",
        &format!("Secrets of {name}"),
        d,
    )
    .await
}

/// A public key someone pasted: `age1…` or `ssh-ed25519 AAAA…` (a trailing SSH comment is
/// fine). Labels go in their own field, so `#` is refused.
fn public_key_ok(k: &str) -> bool {
    let k = k.trim();
    k.len() <= 1000
        && text_ok(k)
        && !k.contains('#')
        && ((k.starts_with("age1") && k.chars().all(|c| c.is_ascii_alphanumeric()))
            || k.starts_with("ssh-ed25519 ")
            || k.starts_with("ssh-rsa "))
}

/// A recipient's label: who the key belongs to, e.g. alice@rg2k or recovery.
fn key_label_ok(l: &str) -> bool {
    l.len() <= 64 && text_ok(l) && !l.contains('#')
}

/// Runs an org-secrets change as a job, then links back to the org's Secrets page.
fn secrets_job(app: &App, b: &Json, title: String, args: Vec<String>) -> Response {
    let name = s(b, "name");
    let id = app.jobs.start(
        request_key(&("org-secrets", b)),
        &title,
        "org",
        &["Save"],
        move |ctx| async move {
            ctx.step("Save");
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            ctx.ikit(&refs).await?;
            ctx.link("Secrets", format!("/orgs/secrets?name={name}"));
            Ok(())
        },
    );
    started(id)
}

/// Moves an org's secrets from the keychain into `secrets/org.age` (`ikit org secrets init`),
/// readable by this machine's key and, when given, a recovery key.
async fn org_secrets_init(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (name, recovery, label) = (s(&b, "name"), s(&b, "recovery"), s(&b, "recoveryLabel"));
    if !name_ok(&name) {
        return bad("no such org");
    }
    let mut args: Vec<String> = vec![
        "--org".into(),
        name.clone(),
        "org".into(),
        "secrets".into(),
        "init".into(),
    ];
    let recovery = recovery.trim();
    if !recovery.is_empty() {
        if !public_key_ok(recovery) {
            return bad("the recovery key must be a public key: age1… or ssh-ed25519 …");
        }
        let label = if label.trim().is_empty() {
            "recovery"
        } else {
            label.trim()
        };
        if !key_label_ok(label) {
            return bad("the label is too long or has a # or line break");
        }
        args.push(format!("--recipient={recovery} # {label}"));
    }
    secrets_job(&app, &b, format!("Encrypt secrets of {name}"), args)
}

/// Lets a public key read the org's secrets, or one environment's (`ikit org secrets grant`).
async fn org_secrets_grant(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (name, key, label, env) = (s(&b, "name"), s(&b, "key"), s(&b, "label"), s(&b, "env"));
    if !name_ok(&name) {
        return bad("no such org");
    }
    if !public_key_ok(&key) {
        return bad("paste a public key: age1… or ssh-ed25519 …");
    }
    if label.trim().is_empty() || !key_label_ok(label.trim()) {
        return bad("say whose key it is, e.g. alice@rg2k, recovery or ci-deploy");
    }
    if !env.is_empty() && !name_ok(&env) {
        return bad("no such environment");
    }
    let mut args: Vec<String> = vec![
        "--org".into(),
        name.clone(),
        "org".into(),
        "secrets".into(),
        "grant".into(),
        format!("--as={}", label.trim()),
    ];
    if !env.is_empty() {
        args.push(format!("--env={env}"));
    }
    args.extend(["--".into(), key.trim().to_string()]);
    secrets_job(&app, &b, format!("Grant a key on {name}"), args)
}

/// Stops a key reading the org's secrets, or one environment's (`ikit org secrets revoke`).
async fn org_secrets_revoke(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (name, key, env) = (s(&b, "name"), s(&b, "key"), s(&b, "env"));
    if !name_ok(&name) {
        return bad("no such org");
    }
    if !public_key_ok(&key) {
        return bad("no such key");
    }
    if !env.is_empty() && !name_ok(&env) {
        return bad("no such environment");
    }
    let mut args: Vec<String> = vec![
        "--org".into(),
        name.clone(),
        "org".into(),
        "secrets".into(),
        "revoke".into(),
        "--yes".into(),
    ];
    if !env.is_empty() {
        args.push(format!("--env={env}"));
    }
    args.extend(["--".into(), key.trim().to_string()]);
    secrets_job(&app, &b, format!("Revoke a key on {name}"), args)
}

/// Deletes keychain copies, left by an older ikit, of secrets the org's file holds
/// (`ikit org secrets forget-keychain`).
async fn org_secrets_forget(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let name = s(&b, "name");
    if !name_ok(&name) {
        return bad("no such org");
    }
    let args: Vec<String> = vec![
        "--org".into(),
        name.clone(),
        "org".into(),
        "secrets".into(),
        "forget-keychain".into(),
        "--yes".into(),
    ];
    secrets_job(
        &app,
        &b,
        format!("Forget keychain leftovers of {name}"),
        args,
    )
}

/// A new key pair that ikit stores nowhere (`ikit identity create --print-only`), answered
/// straight to the page and never put in a job log: the private key is shown once.
async fn identity_keypair() -> Response {
    let args: Vec<String> = ["identity", "create", "--print-only", "-o", "json"]
        .map(String::from)
        .to_vec();
    match ikit::stream(&args, &[], |_, _| {}).await {
        Ok(out) if out.ok => match serde_json::from_str::<Json>(&out.stdout) {
            Ok(k) => AxJson(json!({ "ok": true, "public": k["public"], "private": k["private"] }))
                .into_response(),
            Err(e) => bad(format!("ikit's answer wasn't JSON: {e}")),
        },
        Ok(out) => bad(ikit::last_lines(&out.stderr, 3)),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn org_use(AxJson(b): AxJson<Json>) -> Response {
    let name = s(&b, "name");
    if !name_ok(&name) {
        return bad("no such org");
    }
    match ikit::stream(&["org".into(), "use".into(), name.clone()], &[], |_, _| {}).await {
        Ok(o) if o.ok => AxJson(json!({ "ok": true, "org": name })).into_response(),
        Ok(o) => bad(ikit::last_lines(&o.stderr, 2)),
        Err(e) => bad(e),
    }
}

async fn target_attach(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name, mode, ssh, identity) = (
        s(&b, "org"),
        s(&b, "name"),
        s(&b, "mode"),
        s(&b, "ssh"),
        s(&b, "identity"),
    );
    let name = slug_name(&name);
    if !slug_ok(&name) || !name_ok(&org) {
        return bad(
            "name the target: letters, digits and - (spaces become -; no _), e.g. my-server",
        );
    }
    if mode == "ssh"
        && (ssh.is_empty() || ssh.contains(char::is_whitespace) || ssh.starts_with('-'))
    {
        return bad("enter the SSH destination: an alias from ~/.ssh/config, or user@host[:port]");
    }
    let id = app.jobs.start(
        request_key(&("attach", &b)),
        &format!("Attach target {name}"),
        "target",
        &["Attach", "Test"],
        move |ctx| async move {
            ctx.step("Attach");
            let mut a = vec![
                "--org",
                org.as_str(),
                "target",
                "attach",
                "vm",
                name.as_str(),
            ];
            if mode == "ssh" {
                a.extend(["--ssh", ssh.as_str(), "--no-test"]);
                if !identity.is_empty() {
                    a.extend(["--identity", identity.as_str()]);
                }
            } else {
                a.extend(["--local", "--no-test"]);
            }
            ctx.ikit(&a).await?;
            ctx.step("Test");
            ctx.ikit(&["--org", &org, "target", "test", &name]).await?;
            ctx.link("Targets", format!("/targets?org={org}"));
            Ok(())
        },
    );
    started(id)
}

async fn runbooks_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = runbooks::list(q.get("org").map(String::as_str)).await;
    page(&app, "runbooks", "runbooks", "Runbooks", d).await
}

async fn runbook_page(
    State(app): State<Shared>,
    AxPath(name): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if !name_ok(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let d = runbooks::page(
        q.get("org").map(String::as_str),
        &name,
        q.get("wl").map(String::as_str),
    )
    .await;
    if d.as_ref()
        .is_err_and(|e| format!("{e}").starts_with("not found"))
    {
        return lost(&app, &format!("There is no runbook called {name}.")).await;
    }
    page(&app, "runbook", "runbooks", &name, d).await
}

/// A target's host roles: pick, check, set up (`ikit target roles` / `prepare`).
async fn host_roles_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = stacks::current_org(q.get("org").map(String::as_str)).await;
    let name = q.get("name").cloned().unwrap_or_default();
    if !name_ok(&name) {
        return lost(&app, "There's no such target.").await;
    }
    let d = host_roles::page(&org, &name).await;
    page(&app, "host-roles", "targets", "Host roles", Ok(d)).await
}

async fn host_roles_api(
    State(app): State<Shared>,
    AxJson(b): AxJson<host_roles::Prepare>,
) -> Response {
    let key = request_key(&("host-roles", &b));
    match host_roles::start(&app.jobs, key, b).await {
        Ok(id) => started(id),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn runbook_api(State(app): State<Shared>, AxJson(b): AxJson<runbooks::Run>) -> Response {
    let key = request_key(&("runbook", &b));
    match runbooks::start(&app.jobs, key, b).await {
        Ok(id) => started(id),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn timeline_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let g = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, wl) = match g("pick").split_once('/') {
        Some((o, w)) => (o.to_string(), w.to_string()),
        None => (g("org"), g("wl")),
    };
    let d = timeline::page(&app.jobs, Some(&org), Some(&wl)).await;
    page(&app, "timeline", "timeline", "Timeline", d).await
}

async fn access_page(State(app): State<Shared>) -> Response {
    let d = Ok(access::page(app.port, app.share));
    page(&app, "access", "access", "Access", d).await
}

async fn access_create(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    match access::create(&s(&b, "name")) {
        Ok(t) => AxJson(json!({
            "ok": true,
            "local": format!("http://127.0.0.1:{}/?token={t}", app.port),
            "share": app.share.map(|a| format!("http://{a}/?token={t}")).unwrap_or_default(),
        }))
        .into_response(),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn access_revoke(AxJson(b): AxJson<Json>) -> Response {
    match access::revoke(&s(&b, "name")) {
        Ok(()) => AxJson(json!({ "ok": true })).into_response(),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn alerts_page(State(app): State<Shared>) -> Response {
    let d = Ok(alerts::page(&app.alerts));
    page(&app, "alerts", "alerts", "Alerts", d).await
}

async fn alerts_api(State(app): State<Shared>, AxJson(b): AxJson<alerts::Save>) -> Response {
    match alerts::save(&app.alerts, b).await {
        Ok(m) => AxJson(json!({ "ok": true, "message": m })).into_response(),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn ops_page(State(app): State<Shared>) -> Response {
    let d = ops::page(&app.watch).await;
    page(&app, "ops", "ops", "Operations", d).await
}

async fn ops_api(State(app): State<Shared>, AxJson(b): AxJson<ops::Act>) -> Response {
    let key = request_key(&("ops", &b));
    match ops::start(&app.jobs, key, b).await {
        Ok(id) => started(id),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn ops_logs_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let g = |k: &str| q.get(k).cloned().unwrap_or_default();
    // `pick` is org/workload from the page's own select.
    let (org, wl) = match g("pick").split_once('/') {
        Some((o, w)) => (o.to_string(), w.to_string()),
        None => (g("org"), g("wl")),
    };
    let d = ops::logs(&org, &wl, &g("svcs"), &g("since"), &g("grep")).await;
    page(&app, "ops-logs", "ops", "Logs", d).await
}

async fn manage_index(State(app): State<Shared>) -> Response {
    let d = manage::index().await;
    page(&app, "manage-index", "manage", "Manage", d).await
}

async fn manage_page(
    State(app): State<Shared>,
    AxPath(id): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = manage::page(
        &id,
        q.get("org").map(String::as_str),
        q.get("wl").map(String::as_str),
    )
    .await;
    if d.as_ref()
        .is_err_and(|e| format!("{e}").starts_with("not found"))
    {
        return lost(&app, &format!("There is no section called {id}.")).await;
    }
    let title = d
        .as_ref()
        .ok()
        .and_then(|d| d["section"]["title"].as_str())
        .unwrap_or("Manage")
        .to_string();
    // Scripts and Backups have sidebar entries of their own.
    let nav = match id.as_str() {
        "scripts" => "scripts",
        "backups" => "backups",
        _ => "manage",
    };
    page(&app, "manage", nav, &title, d).await
}

async fn manage_api(State(app): State<Shared>, AxJson(b): AxJson<manage::Run>) -> Response {
    let key = request_key(&("manage", &b));
    match manage::start(&app.jobs, key, b) {
        Ok(id) => started(id),
        // About one input: the dialog shows it on that field (`field` is its place).
        Err(e) => match e.downcast_ref::<manage::FieldError>() {
            Some(f) => (
                StatusCode::BAD_REQUEST,
                AxJson(json!({ "error": f.msg, "field": f.index })),
            )
                .into_response(),
            None => bad(format!("{e:#}")),
        },
    }
}

async fn script_edit_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = scripts::page(
        q.get("org").map(String::as_str),
        q.get("name").map(String::as_str),
        q.get("lang").map(String::as_str),
    )
    .await;
    if d.as_ref()
        .is_err_and(|e| format!("{e}").starts_with("not found"))
    {
        return lost(&app, "There is no such script.").await;
    }
    let title = match q.get("name") {
        Some(n) if !n.is_empty() => n.clone(),
        _ => "New script".into(),
    };
    page(&app, "script-edit", "scripts", &title, d).await
}

async fn script_save(State(app): State<Shared>, AxJson(b): AxJson<scripts::Save>) -> Response {
    let key = request_key(&("script", &b));
    match scripts::save(&app.jobs, key, b).await {
        Ok(id) => started(id),
        Err(e) => bad(format!("{e:#}")),
    }
}

async fn target_test(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name) = (s(&b, "org"), s(&b, "name"));
    if !name_ok(&name) || !name_ok(&org) {
        return bad("no such target");
    }
    // `host`: only what setting the host up needs (no Docker yet); records nothing.
    if b["host"] == true {
        let id = app.jobs.start(
            request_key(&("test-host", &b)),
            &format!("Check host {name}"),
            "target",
            &["Check"],
            move |ctx| async move {
                ctx.step("Check");
                ctx.ikit(&["--org", &org, "target", "test", &name, "--host"])
                    .await?;
                ctx.link(
                    "Host roles",
                    format!("/targets/roles?org={org}&name={name}"),
                );
                Ok(())
            },
        );
        return started(id);
    }
    let id = app.jobs.start(
        request_key(&("test", &b)),
        &format!("Test target {name}"),
        "target",
        &["Test"],
        move |ctx| async move {
            ctx.step("Test");
            ctx.ikit(&["--org", &org, "target", "test", &name]).await?;
            ctx.ikit(&["--org", &org, "target", "ports", &name]).await?;
            Ok(())
        },
    );
    started(id)
}

async fn target_edge(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name, email) = (s(&b, "org"), s(&b, "name"), s(&b, "email"));
    if !name_ok(&name) || !name_ok(&org) || !email.contains('@') {
        return bad("pick a target and enter the certificates' email");
    }
    let id = app.jobs.start(
        request_key(&("edge", &b)),
        &format!("Install Caddy on {name}"),
        "target",
        &["Install", "Status"],
        move |ctx| async move {
            ctx.step("Install");
            ctx.ikit(&[
                "--org",
                &org,
                "target",
                "edge",
                "install",
                &name,
                "caddy",
                "--email",
                &email,
                "--open-firewall",
                "--yes",
            ])
            .await?;
            ctx.step("Status");
            ctx.ikit(&["--org", &org, "target", "edge", "status", &name])
                .await?;
            Ok(())
        },
    );
    started(id)
}

async fn registry_import(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, mut file, scripts) = (s(&b, "org"), s(&b, "file"), s(&b, "scripts"));
    if !name_ok(&org) {
        return bad("no such org");
    }
    // Pasted: checked here, then written where the job can read it.
    let text = b["text"].as_str().unwrap_or("");
    let pasted = !text.trim().is_empty();
    if pasted {
        if text.len() > 2 * 1024 * 1024 {
            return bad("that registry is too big (2 MB at most)");
        }
        if let Err(e) = serde_yaml_ng::from_str::<ikit_core::registry::RegistryFile>(text) {
            return bad(format!("couldn't read the registry: {e}"));
        }
        let path = std::env::temp_dir().join(format!(
            "ikit-console-import-{}-{}.yaml",
            std::process::id(),
            request_key(&("paste", text))
        ));
        if let Err(e) = std::fs::write(&path, text) {
            return bad(format!("couldn't keep the pasted registry: {e}"));
        }
        file = path.display().to_string();
    } else if !std::path::Path::new(&file).is_file() {
        return bad(format!("file not found: {file}"));
    }
    let id = app.jobs.start(
        request_key(&("import", &b)),
        &format!("Import registry into {org}"),
        "registry",
        &["Import registry", "Add scripts"],
        move |ctx| async move {
            ctx.step("Import registry");
            ctx.ikit(&["--org", &org, "registry", "import", &file])
                .await?;
            let list = ctx.ikit_json(&["--org", &org, "registry", "list"]).await?;
            let moving = pages::arr(&list)
                .iter()
                .flat_map(|s| pages::arr(&s["versions"]))
                .filter(|v| {
                    v["digest"].is_null()
                        && ikit_core::registry::is_moving_tag(v["image"].as_str().unwrap_or(""))
                })
                .count();
            if moving > 0 {
                ctx.warn(format!(
                    "{moving} service(s) run :latest: a deploy gets whatever it is then. Pin them in Services (filter Image tag: Moving tag, then Pin latest versions)."
                ));
                ctx.link("Pin the ones on :latest", format!("/registry?org={org}"));
            }
            ctx.step("Add scripts");
            let dir = std::path::Path::new(&scripts);
            if scripts.is_empty() || !dir.is_dir() {
                ctx.skip("Add scripts", "no scripts folder");
            } else {
                let mut files: Vec<_> = std::fs::read_dir(dir)?
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "sh"))
                    .collect();
                files.sort();
                for f in files {
                    ctx.ikit(&["--org", &org, "script", "add", &f.to_string_lossy()])
                        .await?;
                }
            }
            ctx.link("Registry", format!("/registry?org={org}"));
            if pasted {
                let _ = std::fs::remove_file(&file);
            }
            Ok(())
        },
    );
    started(id)
}

#[derive(Deserialize, serde::Serialize)]
struct WlAction {
    org: String,
    wl: String,
    action: String,
    #[serde(default)]
    volumes: bool,
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    resources: bool,
    /// Back up the databases to this storage before destroying their volumes. Empty: don't.
    #[serde(default)]
    storage: String,
    /// `open`: the address to publish on (empty: this machine only).
    #[serde(default)]
    bind: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct PortsAction {
    org: String,
    wl: String,
    /// `publish` one port, or `restrict` ports to this machine (127.0.0.1).
    op: String,
    /// publish: the service and container port; the host port is picked when empty.
    #[serde(default)]
    service: String,
    #[serde(default)]
    container: String,
    #[serde(default)]
    host: String,
    /// publish: `loopback`, `private` or `all`.
    #[serde(default)]
    reach: String,
    /// publish with `private`: one of the target's private addresses.
    #[serde(default)]
    address: String,
    /// publish with `all`: the person ticked "I understand".
    #[serde(default)]
    understand: bool,
    /// restrict: `service:host:container` of each port.
    #[serde(default)]
    ports: Vec<String>,
}

/// One `ikit svc publish` per port, then a Plan: nothing restarts until Deploy.
async fn ports_action(State(app): State<Shared>, AxJson(b): AxJson<PortsAction>) -> Response {
    if !name_ok(&b.org) || !name_ok(&b.wl) {
        return bad("no such workload");
    }
    let port = |p: &str| p.parse::<u16>().ok().filter(|p| *p > 0);
    // (service, ikit svc publish args)
    let mut calls: Vec<(String, Vec<String>)> = Vec::new();
    let title = match b.op.as_str() {
        "publish" => {
            if !name_ok(&b.service) {
                return bad("pick a service");
            }
            let Some(container) = port(&b.container) else {
                return bad("give the container port, e.g. 80");
            };
            let host = match b.host.trim() {
                "" => String::new(),
                h => match port(h) {
                    Some(h) => h.to_string(),
                    None => return bad("the host port is a number from 1 to 65535, or empty"),
                },
            };
            let bind = match b.reach.as_str() {
                "loopback" => "127.0.0.1".to_owned(),
                // shortcut: IPv4 only, as `[BIND:]HOST:CONTAINER` splits on `:`; add IPv6 when
                // ikit's port syntax takes brackets.
                "private" => match b.address.parse::<std::net::Ipv4Addr>() {
                    Ok(ip)
                        if ikit_core::Exposure::of(Some(&b.address))
                            == ikit_core::Exposure::Private =>
                    {
                        ip.to_string()
                    }
                    _ => return bad("pick one of this machine's private addresses"),
                },
                "all" if b.understand => "0.0.0.0".to_owned(),
                "all" => return bad("tick \"I understand\" to publish on every interface"),
                _ => return bad("pick where it can be reached from"),
            };
            // `BIND::CONTAINER` lets ikit pick the host port.
            let spec = format!("{bind}:{host}:{container}");
            calls.push((b.service.clone(), vec![spec]));
            format!("Publish {} of {}", container, b.service)
        }
        "restrict" => {
            if b.ports.is_empty() || b.ports.len() > 64 {
                return bad("no ports to restrict");
            }
            for p in &b.ports {
                let parts: Vec<&str> = p.split(':').collect();
                let [svc, host, container] = parts.as_slice() else {
                    return bad("bad port");
                };
                let (Some(host), Some(container)) = (port(host), port(container)) else {
                    return bad("bad port");
                };
                if !name_ok(svc) {
                    return bad("bad port");
                }
                calls.push((
                    (*svc).to_owned(),
                    vec![
                        format!("127.0.0.1:{host}:{container}"),
                        format!("--remove={host}"),
                    ],
                ));
            }
            format!(
                "Restrict {} port(s) of {} to this machine",
                calls.len(),
                b.wl
            )
        }
        _ => return bad("unknown action"),
    };
    let id = app.jobs.start(
        request_key(&("ports", &b)),
        &title,
        "workload",
        &["Save", "Plan"],
        move |ctx| async move {
            ctx.about(&b.org, &b.wl);
            ctx.step("Save");
            for (svc, args) in &calls {
                let mut a = vec![
                    "--org",
                    b.org.as_str(),
                    "--wl",
                    b.wl.as_str(),
                    "svc",
                    "publish",
                    svc.as_str(),
                ];
                a.extend(args.iter().map(String::as_str));
                ctx.ikit(&a).await?;
            }
            ctx.step("Plan");
            ctx.ikit(&["--org", &b.org, "--wl", &b.wl, "plan"]).await?;
            ctx.link(
                "Review and deploy",
                format!("/workloads/{}?org={}", b.wl, b.org),
            );
            Ok(())
        },
    );
    started(id)
}

/// Saves the values the registry says to ask (`ask:`, the First login card), then re-runs
/// the workload's seed hook so the admin exists with them. Secrets go through
/// `IKIT_SECRET_*`, never the arguments or the log.
async fn first_login_save(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, seed) = (s(&b, "org"), s(&b, "wl"), s(&b, "seed"));
    if !name_ok(&org) || !name_ok(&wl) || (!seed.is_empty() && !name_ok(&seed)) {
        return bad("no such workload");
    }
    // [(service, key, value, secret)], empty answers skipped.
    let mut values: Vec<(String, String, String, bool)> = Vec::new();
    for v in pages::arr(&b["values"]) {
        let (svc, key) = (pages::st(&v["service"]), pages::st(&v["key"]));
        let value = v["value"].as_str().unwrap_or("").to_string();
        if svc.is_empty() && key.is_empty() {
            continue; // an unused slot
        }
        if !name_ok(&svc) || !key_ok(&key) {
            return bad("that value isn't one this workload asks for");
        }
        if !value.is_empty() {
            let secret = v["secret"] == true || v["secret"] == "true";
            values.push((svc, key, value, secret));
        }
    }
    if values.is_empty() {
        return bad("fill in at least one value");
    }
    let mut steps = vec!["Save"];
    if !seed.is_empty() {
        steps.push("Seed");
    }
    let id = app.jobs.start(
        request_key(&("first-login", &b)),
        &format!("First login of {wl}"),
        "workload",
        &steps,
        move |ctx| async move {
            ctx.about(&org, &wl);
            ctx.step("Save");
            let mut services: Vec<String> = values.iter().map(|v| v.0.clone()).collect();
            services.dedup();
            for svc in &services {
                let mut args: Vec<String> = ["--org", &org, "--wl", &wl, "svc", "set", svc]
                    .iter()
                    .map(|x| x.to_string())
                    .collect();
                let mut env = Vec::new();
                for (_, key, value, secret) in values.iter().filter(|v| &v.0 == svc) {
                    if *secret {
                        ctx.secret(value);
                        args.push(format!("--secret={key}"));
                        env.push((secret_var(svc, key), value.clone()));
                    } else {
                        args.push(format!("{key}={value}"));
                    }
                }
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit_env(&refs, &env).await?;
            }
            if !seed.is_empty() {
                ctx.step("Seed");
                ctx.ikit(&["--org", &org, "--wl", &wl, "hook", "run", &seed])
                    .await?;
            }
            ctx.link("Open the environment", format!("/workloads/{wl}?org={org}"));
            Ok(())
        },
    );
    started(id)
}

async fn workload_action(State(app): State<Shared>, AxJson(b): AxJson<WlAction>) -> Response {
    if !name_ok(&b.org) || !name_ok(&b.wl) {
        return bad("no such workload");
    }
    if !b.storage.is_empty() && !name_ok(&b.storage) {
        return bad("no such storage");
    }
    // Only data that's about to be deleted is backed up: a destroy that keeps the volumes
    // loses nothing.
    let backup = !b.storage.is_empty() && (b.action == "remove" || b.volumes);
    let (title, steps): (String, Vec<&str>) = match b.action.as_str() {
        "plan" => (format!("Plan {}", b.wl), vec!["Plan"]),
        "open" => {
            let ok = b.bind.is_empty() || b.bind.parse::<std::net::IpAddr>().is_ok();
            if !ok {
                return bad("give an IP address to open it on, or leave it empty for this machine");
            }
            (
                format!("Open {} in a browser", b.wl),
                vec!["Open", "Deploy"],
            )
        }
        "apply" => (format!("Deploy {}", b.wl), vec!["Plan", "Apply", "Status"]),
        "redeploy" => (
            format!("Redeploy {}", b.wl),
            vec!["Apply (force)", "Status"],
        ),
        "status" => (format!("Status of {}", b.wl), vec!["Status", "Drift"]),
        "hooks" => (format!("Run hooks of {}", b.wl), vec!["Run hooks"]),
        "destroy" => {
            if b.confirm != b.wl {
                return bad(format!("type the workload's name ({}) to confirm", b.wl));
            }
            let mut steps = vec!["Destroy"];
            if backup {
                steps.insert(0, "Back up");
            }
            (format!("Destroy {}", b.wl), steps)
        }
        "remove" => {
            if b.confirm != b.wl {
                return bad(format!("type the workload's name ({}) to confirm", b.wl));
            }
            let mut steps = vec!["Destroy", "Remove"];
            if backup {
                steps.insert(0, "Back up");
            }
            (format!("Remove {}", b.wl), steps)
        }
        _ => return bad("unknown action"),
    };
    let id = app.jobs.start(
        request_key(&("workload", &b)),
        &title,
        "workload",
        &steps,
        move |ctx| async move {
            ctx.about(&b.org, &b.wl);
            let w = ["--org", b.org.as_str(), "--wl", b.wl.as_str()];
            let run = |extra: &'static [&'static str]| {
                let ctx = ctx.clone();
                let args: Vec<String> = w
                    .iter()
                    .map(|s| s.to_string())
                    .chain(extra.iter().map(|s| s.to_string()))
                    .collect();
                async move {
                    ctx.ikit(&args.iter().map(String::as_str).collect::<Vec<_>>())
                        .await
                }
            };
            match b.action.as_str() {
                "plan" => {
                    ctx.step("Plan");
                    run(&["plan"]).await?;
                }
                "open" => {
                    ctx.step("Open");
                    let mut a: Vec<&str> = w.to_vec();
                    a.push("open");
                    let bind = format!("--bind={}", b.bind);
                    if !b.bind.is_empty() {
                        a.push(&bind);
                    }
                    let opened = ctx.ikit_json(&a).await?;
                    let mut wls: Vec<String> = Vec::new();
                    for p in opened.as_array().into_iter().flatten() {
                        let wl = pages::st(&p["workload"]);
                        if !wls.contains(&wl) {
                            wls.push(wl);
                        }
                        if let Some(url) = p["url"].as_str() {
                            ctx.info(format!(
                                "{} {}: {url}",
                                pages::st(&p["workload"]),
                                pages::st(&p["service"])
                            ));
                        }
                    }
                    // Its own workload last, so what it links to is ready first.
                    wls.sort_by_key(|x| x == &b.wl);
                    ctx.step("Deploy");
                    for wl in &wls {
                        ctx.ikit(&["--org", &b.org, "--wl", wl, "apply", "-y"])
                            .await?;
                    }
                    if let Some(url) = opened
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|p| p["workload"] == b.wl.as_str())
                        .find_map(|p| p["url"].as_str())
                    {
                        ctx.link("Open it ↗", url.to_string());
                    }
                }
                "apply" => {
                    ctx.step("Plan");
                    run(&["plan"]).await?;
                    ctx.step("Apply");
                    run(&["apply", "-y"]).await?;
                    ctx.step("Status");
                    run(&["status"]).await?;
                }
                "redeploy" => {
                    ctx.step("Apply (force)");
                    run(&["apply", "--force", "-y"]).await?;
                    ctx.step("Status");
                    run(&["status"]).await?;
                }
                "status" => {
                    ctx.step("Status");
                    run(&["status"]).await?;
                    ctx.step("Drift");
                    // Exit 2 means drift: shown in the log, not a failure of the job.
                    if let Err(e) = run(&["status", "--drift"]).await {
                        ctx.warn(format!("{e}"));
                    }
                }
                "hooks" => {
                    ctx.step("Run hooks");
                    run(&["hook", "run"]).await?;
                }
                "destroy" => {
                    if backup {
                        ctx.step("Back up");
                        environment::backup(&ctx, &b.org, &b.wl, &b.storage).await?;
                    }
                    ctx.step("Destroy");
                    if b.volumes {
                        run(&["destroy", "--volumes", "-y"]).await?;
                    } else {
                        run(&["destroy", "-y"]).await?;
                    }
                }
                "remove" => {
                    if backup {
                        ctx.step("Back up");
                        environment::backup(&ctx, &b.org, &b.wl, &b.storage).await?;
                    }
                    ctx.step("Destroy");
                    // If this fails, removing the workload would orphan its containers.
                    run(&["destroy", "--volumes", "-y"]).await?;
                    ctx.step("Remove");
                    environment::forget(&ctx, &b.org, &b.wl, b.resources).await?;
                    ctx.link("Workloads", "/workloads");
                }
                _ => bail!("unknown action"),
            }
            Ok(())
        },
    );
    started(id)
}

// ───────────────────────────── create a workload, set a value

/// `IKIT_SECRET_<SERVICE>_<KEY>`: how ikit reads a secret it would otherwise prompt for.
fn secret_var(service: &str, key: &str) -> String {
    format!("IKIT_SECRET_{}_{}", service.replace('-', "_"), key).to_ascii_uppercase()
}

fn key_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

async fn workload_new(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let instances =
        instances_of(&json!({ "instances": q.get("instances").cloned().unwrap_or_default() }))
            .unwrap_or_default();
    let services = q.get("services").map(String::as_str).unwrap_or("");
    let picks = match (q.get("env"), q.get("target")) {
        (Some(e), Some(t))
            if name_ok(e)
                && name_ok(t)
                && (q.contains_key("services") || !instances.is_empty()) =>
        {
            Some((e.as_str(), t.as_str(), services, instances))
        }
        _ => None,
    };
    let name = q.get("name").map(String::as_str).filter(|n| wl_name_ok(n));
    let d = pages::workload_new(q.get("org").map(String::as_str), picks, name).await;
    page(&app, "workload-new", "workloads", "Create a workload", d).await
}

/// Part one of Create workload: checks the picks and answers with the address of part two,
/// which asks for the values they need.
/// A value for one field of a form, made with the strategy picked next to it
/// (`genvalue::STRATEGIES`). `slot` comes back as it was sent, so the page knows the field.
async fn value_generate(AxJson(b): AxJson<Json>) -> Response {
    let slot = s(&b, "slot");
    match genvalue::generate(&s(&b, "strategy")).await {
        Ok(v) => AxJson(json!({ "slot": slot, "value": v })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            AxJson(json!({ "slot": slot, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn workload_values(AxJson(b): AxJson<Json>) -> Response {
    let (org, env, target, name) = (s(&b, "org"), s(&b, "env"), s(&b, "target"), s(&b, "name"));
    let names: Vec<String> = b["services"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    // Edit a workload: the picks are the whole workload; part two is its edit page.
    let edit = s(&b, "edit");
    if !edit.is_empty() {
        return edit_values(&org, &edit, &names, &b).await;
    }
    if !name_ok(&org) || !name_ok(&env) || !name_ok(&target) {
        return bad("pick an environment and a target");
    }
    if !wl_name_ok(&name) {
        return bad(
            "a workload name is lowercase letters, digits and `-`, with {org}, {prefix}, {env}, {target} or {nnnnn}",
        );
    }
    let instances = match instances_of(&b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if (names.is_empty() && instances.is_empty()) || !names.iter().all(|n| name_ok(n)) {
        return bad("pick at least one service");
    }
    let registry = match ikit::json(&["--org", &org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    match pages::workload_needs(&registry, &names, &instances) {
        Ok((_, needs)) if needs.len() > pages::MAX_WORKLOAD_NEEDS => bad(format!(
            "these services need {} values, more than this form takes ({}): create it with `ikit wl create` and `ikit svc add`",
            needs.len(),
            pages::MAX_WORKLOAD_NEEDS
        )),
        Ok(_) => AxJson(json!({
            "url": format!(
                "/workloads/new?org={org}&env={env}&target={target}&services={}&instances={}&name={}",
                names.join(","),
                pages::instances_query(&instances),
                wl_name_query(&name)
            )
        }))
        .into_response(),
        Err(e) => bad(e),
    }
}

// ───────────────────────────── edit a workload

/// Edit a workload (`/workloads/{wl}/edit`): part one has its services picked, part two
/// (`services` or `instances` given) the values of the picks with the ones set now.
async fn workload_edit_page(
    State(app): State<Shared>,
    AxPath(wl): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    if !name_ok(&wl) || !name_ok(&org) {
        return lost(&app, "There's no such workload to edit.").await;
    }
    let instances =
        instances_of(&json!({ "instances": q.get("instances").cloned().unwrap_or_default() }))
            .unwrap_or_default();
    let picks = match q.get("services") {
        Some(csv) => Some((names_of(&json!({ "services": csv })), instances)),
        None if !instances.is_empty() => Some((vec![], instances)),
        None => None,
    };
    let d = pages::workload_edit(&org, &wl, picks).await;
    if d.as_ref()
        .is_err_and(|e| format!("{e}").contains("not found"))
    {
        return lost(&app, &format!("There is no workload called {wl}.")).await;
    }
    page(&app, "workload-new", "workloads", &format!("Edit {wl}"), d).await
}

/// Part one of Edit a workload: checks the picks and answers with the address of part two.
async fn edit_values(org: &str, wl: &str, names: &[String], b: &Json) -> Response {
    if !name_ok(org) || !name_ok(wl) {
        return bad("no such workload");
    }
    let instances = match instances_of(b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if (names.is_empty() && instances.is_empty()) || !names.iter().all(|n| name_ok(n)) {
        return bad(
            "keep at least one service: to remove them all, destroy the workload from its Settings",
        );
    }
    let registry = match ikit::json(&["--org", org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    let rows = pages::current_services(org, wl).await;
    let provided = pages::linked_services(org, wl).await;
    match pages::edit_needs(&registry, names, &instances, &provided, &rows) {
        Ok((_, needs)) if needs.len() > pages::MAX_WORKLOAD_NEEDS => bad(format!(
            "these services need {} values, more than this form takes ({}): change them with `ikit svc set`",
            needs.len(),
            pages::MAX_WORKLOAD_NEEDS
        )),
        Ok(_) => AxJson(json!({
            "url": format!(
                "/workloads/{wl}/edit?org={org}&services={}&instances={}",
                names.join(","),
                pages::instances_query(&instances)
            )
        }))
        .into_response(),
        Err(e) => bad(e),
    }
}

/// One change Save makes to a workload's values: `svc set` of a plain value, a secret
/// (sent in IKIT_SECRET_*), or an unset.
#[derive(Debug, PartialEq)]
enum ValueChange {
    Plain(String, String, String),
    Secret(String, String, String),
    Unset(String, String),
}

/// What Save sends for the edit form's values (`b`, slot i holding needs[i]): the values
/// of services the workload doesn't run yet, for their `svc add` (service, key, value,
/// secret), and the changes to the ones it keeps: only what differs from what's set, a
/// secret left empty kept, a slot not sent left alone.
#[allow(clippy::type_complexity)]
fn edit_changes(
    needs: &[Json],
    b: &Json,
    present: &dyn Fn(&str) -> bool,
) -> Result<(Vec<(String, String, String, bool)>, Vec<ValueChange>), String> {
    let mut added_values: Vec<(String, String, String, bool)> = Vec::new();
    let mut changes: Vec<ValueChange> = Vec::new();
    for (i, n) in needs.iter().enumerate() {
        let slot = format!("v{i}");
        // A slot the form didn't send is left as it is: never read as empty.
        if b.get(&slot).is_none() {
            continue;
        }
        let v = s(b, &slot);
        let (svc, key) = (pages::st(&n["service"]), pages::st(&n["key"]));
        let secret = n["secret"] == true && !v.starts_with("template:");
        if !present(&svc) {
            if n["optional"] == true && (v.is_empty() || v == pages::st(&n["default"])) {
                continue;
            }
            if v.is_empty() && n["secret"] == true {
                return Err(format!("fill in {svc} · {key}"));
            }
            added_values.push((svc, key, v, secret));
            continue;
        }
        if n["secret"] == true && v.is_empty() {
            // Empty keeps a secret that's set; one that isn't is still asked for.
            if n["keep"] != true && n["optional"] != true && pages::st(&n["auto"]).is_empty() {
                return Err(format!("fill in {svc} · {key}"));
            }
            continue;
        }
        match n["current"].as_str() {
            Some(cur) if cur == v => {}
            Some(_) if v.is_empty() && n["optional"] == true => {
                changes.push(ValueChange::Unset(svc, key))
            }
            Some(_) if secret => changes.push(ValueChange::Secret(svc, key, v)),
            Some(_) => changes.push(ValueChange::Plain(svc, key, v)),
            None if n["secret"] == true && secret => changes.push(ValueChange::Secret(svc, key, v)),
            None if v.is_empty() || v == pages::st(&n["default"]) => {}
            None => changes.push(ValueChange::Plain(svc, key, v)),
        }
    }
    Ok((added_values, changes))
}

/// Saves Edit a workload: adds the picks it doesn't run yet (with their values, as Create
/// workload does), sets the values changed on the ones it keeps, removes the ones unpicked
/// (`svc rm`; their volumes stay), then deploys if asked. The plan is worked out again
/// here from what the workload runs now, never taken from the form.
async fn workload_edit(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl) = (s(&b, "org"), s(&b, "wl"));
    let deploy = b["deploy"] == true;
    let names = names_of(&b);
    let instances = match instances_of(&b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if !name_ok(&org) || !name_ok(&wl) {
        return bad("no such workload");
    }
    if (names.is_empty() && instances.is_empty()) || !names.iter().all(|n| name_ok(n)) {
        return bad("keep at least one service");
    }
    let wls = ikit::json(&["--org", &org, "wl", "list"])
        .await
        .unwrap_or(json!([]));
    let Some(this) = pages::arr(&wls)
        .into_iter()
        .find(|w| w["name"] == wl.as_str())
    else {
        return bad(format!("there is no workload {wl}"));
    };
    let (env, target) = (pages::st(&this["env"]), pages::st(&this["target"]));
    let registry = match ikit::json(&["--org", &org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    let rows = pages::current_services(&org, &wl).await;
    let provided = pages::linked_services(&org, &wl).await;
    let (chosen, needs) = match pages::edit_needs(&registry, &names, &instances, &provided, &rows) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if let Err(e) = slots_match(&b, &needs) {
        return bad(e);
    }
    let present = |svc: &str| {
        chosen
            .iter()
            .any(|c| c["name"] == svc && c["present"] == true)
    };
    let (added_values, changes) = match edit_changes(&needs, &b, &present) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    // What's added: by group (data, platform, app) as Create workload adds them, then each
    // named instance.
    let adding: Vec<&Json> = chosen.iter().filter(|c| c["present"] != true).collect();
    let groups: Vec<(&'static str, Vec<String>)> = ["data", "platform", "app"]
        .into_iter()
        .map(|g| {
            (
                g,
                adding
                    .iter()
                    .filter(|c| c["category"] == g && c["instance"] != true)
                    .map(|c| pages::st(&c["name"]))
                    .collect(),
            )
        })
        .filter(|(_, v): &(&str, Vec<String>)| !v.is_empty())
        .collect();
    let named: Vec<(pages::Instance, String)> = instances
        .iter()
        .filter(|i| !present(&i.name))
        .map(|i| {
            let cat = chosen
                .iter()
                .find(|c| c["instance"] == true && c["name"] == i.name.as_str())
                .map(|c| pages::st(&c["category"]))
                .unwrap_or_else(|| "app".into());
            (i.clone(), cat)
        })
        .collect();
    let removing = pages::edit_removing(&rows, &chosen);
    // Start order: the services whose list differs from what they start after now.
    let after = match pages::start_after(&pages::start_options(&registry, &chosen), &b["after"]) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    // (service, what it starts after now, what it should).
    let reorder: Vec<(String, Vec<String>, Vec<String>)> = chosen
        .iter()
        .map(|c| pages::st(&c["name"]))
        .filter_map(|n| {
            let now: Vec<String> = rows
                .iter()
                .find(|r| r["name"] == n.as_str())
                .map(|r| pages::arr(&r["depends_on"]).iter().map(pages::st).collect())
                .unwrap_or_default();
            let want = after.get(&n).cloned().unwrap_or_default();
            let sorted = |v: &[String]| {
                let mut v = v.to_vec();
                v.sort();
                v
            };
            (sorted(&now) != sorted(&want)).then_some((n, now, want))
        })
        .collect();
    let added_json: Vec<Json> = adding.iter().map(|c| (*c).clone()).collect();
    let (logins, apis, backends) = if added_json.is_empty() {
        (vec![], vec![], setup::Backends::default())
    } else {
        let targets = ikit::json(&["--org", &org, "target", "list"])
            .await
            .unwrap_or(json!([]));
        let access =
            pages::workload_access(&org, &env, &target, &targets, &registry, &added_json).await;
        match access_answers(&b, &access) {
            Ok(x) => x,
            Err(e) => return bad(e),
        }
    };
    if groups.is_empty()
        && named.is_empty()
        && changes.is_empty()
        && removing.is_empty()
        && reorder.is_empty()
        && !deploy
    {
        return bad("nothing changed");
    }
    let mut steps: Vec<String> = Vec::new();
    if !logins.is_empty() {
        steps.push("Registry login".into());
    }
    if !apis.is_empty() {
        steps.push("Buckets and queues".into());
    }
    steps.extend(groups.iter().map(|(g, _)| format!("Add {g} services")));
    steps.extend(named.iter().map(|(i, _)| format!("Add {}", i.name)));
    if !changes.is_empty() {
        steps.push("Set values".into());
    }
    if !removing.is_empty() {
        steps.push("Remove services".into());
    }
    if !reorder.is_empty() {
        steps.push("Start order".into());
    }
    if deploy {
        steps.extend(["Plan".into(), "Apply".into(), "Status".into()]);
    }
    let step_refs: Vec<&str> = steps.iter().map(String::as_str).collect();
    let id = app.jobs.start(
        request_key(&("wl-edit", &b)),
        &format!("Edit {wl}"),
        "workload",
        &step_refs,
        move |ctx| async move {
            ctx.about(&org, &wl);
            ctx.link("Open the workload", format!("/workloads/{wl}?org={org}"));
            for (_, _, v, secret) in &added_values {
                if *secret {
                    ctx.secret(v);
                }
            }
            for c in &changes {
                if let ValueChange::Secret(_, _, v) = c {
                    ctx.secret(v);
                }
            }
            if !logins.is_empty() {
                ctx.step("Registry login");
                for (host, user, token) in &logins {
                    setup::registry_login(&ctx, &org, host, user, token).await?;
                }
            }
            if !apis.is_empty() {
                ctx.step("Buckets and queues");
                setup::backends(&ctx, &org, &env, &apis, &backends).await?;
            }
            // `svc add` with the values of what it adds: plain in --set, secrets in env.
            let with_values = |mut args: Vec<String>, own: &[String]| {
                let mut envs = Vec::new();
                for (svc, key, v, secret) in &added_values {
                    if !own.contains(svc) {
                        continue;
                    }
                    if *secret {
                        envs.push((secret_var(svc, key), v.clone()));
                    } else {
                        args.push("--set".into());
                        args.push(format!("{svc}.{key}={v}"));
                    }
                }
                (args, envs)
            };
            for (g, svcs) in &groups {
                ctx.step(&format!("Add {g} services"));
                let mut args: Vec<String> = ["--org", &org, "--wl", &wl, "svc", "add"]
                    .iter()
                    .map(|x| x.to_string())
                    .collect();
                args.extend(svcs.iter().cloned());
                args.extend(["--group".into(), g.to_string(), "--with-deps".into()]);
                let (args, envs) = with_values(args, svcs);
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit_env(&refs, &envs).await?;
            }
            for (inst, cat) in &named {
                ctx.step(&format!("Add {}", inst.name));
                let args: Vec<String> = [
                    "--org",
                    org.as_str(),
                    "--wl",
                    wl.as_str(),
                    "svc",
                    "add",
                    inst.spec().as_str(),
                    "--name",
                    inst.name.as_str(),
                    "--group",
                    cat.as_str(),
                    "--with-deps",
                ]
                .iter()
                .map(|x| x.to_string())
                .collect();
                let (args, envs) = with_values(args, std::slice::from_ref(&inst.name));
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit_env(&refs, &envs).await?;
            }
            if !changes.is_empty() {
                ctx.step("Set values");
                for c in &changes {
                    let w = |svc: &str| -> Vec<String> {
                        ["--org", &org, "--wl", &wl, "svc", "set", svc]
                            .iter()
                            .map(|x| x.to_string())
                            .collect()
                    };
                    match c {
                        ValueChange::Plain(svc, key, v) => {
                            let mut a = w(svc);
                            a.push(format!("{key}={v}"));
                            let refs: Vec<&str> = a.iter().map(String::as_str).collect();
                            ctx.ikit(&refs).await?;
                        }
                        ValueChange::Secret(svc, key, v) => {
                            let mut a = w(svc);
                            a.extend(["--secret".into(), key.clone()]);
                            let refs: Vec<&str> = a.iter().map(String::as_str).collect();
                            ctx.ikit_env(&refs, &[(secret_var(svc, key), v.clone())])
                                .await?;
                        }
                        ValueChange::Unset(svc, key) => {
                            let mut a = w(svc);
                            a.extend(["--unset".into(), key.clone()]);
                            let refs: Vec<&str> = a.iter().map(String::as_str).collect();
                            ctx.ikit(&refs).await?;
                        }
                    }
                }
            }
            if !removing.is_empty() {
                ctx.step("Remove services");
                for n in &removing {
                    ctx.ikit(&["--org", &org, "--wl", &wl, "svc", "rm", n, "-y"])
                        .await?;
                    ctx.info(format!("removed {n} (its volumes stay)"));
                }
            }
            if !reorder.is_empty() {
                ctx.step("Start order");
                let depends = |svc: &str, deps: &[String]| {
                    let mut a: Vec<String> = ["--org", &org, "--wl", &wl, "svc", "depends", svc]
                        .iter()
                        .map(|x| x.to_string())
                        .collect();
                    if deps.is_empty() {
                        a.push("--reset".into());
                    }
                    a.extend(deps.iter().cloned());
                    a
                };
                // Drop what goes first, then add: every step in between is a part of the
                // old order or the new one, so none makes a loop (a swap, say).
                for (svc, now, want) in &reorder {
                    let kept: Vec<String> =
                        now.iter().filter(|d| want.contains(d)).cloned().collect();
                    if kept.len() != now.len() {
                        let a = depends(svc, &kept);
                        let refs: Vec<&str> = a.iter().map(String::as_str).collect();
                        ctx.ikit(&refs).await?;
                    }
                }
                for (svc, now, deps) in &reorder {
                    if deps.iter().any(|d| !now.contains(d)) {
                        let a = depends(svc, deps);
                        let refs: Vec<&str> = a.iter().map(String::as_str).collect();
                        ctx.ikit(&refs).await?;
                    }
                    ctx.info(if deps.is_empty() {
                        format!("{svc} starts after only what the registry says")
                    } else {
                        format!("{svc} starts after {}", deps.join(", "))
                    });
                }
            }
            if deploy {
                let w = ["--org", org.as_str(), "--wl", wl.as_str()];
                ctx.step("Plan");
                ctx.ikit(&[&w[..], &["plan"]].concat()).await?;
                ctx.step("Apply");
                ctx.ikit(&[&w[..], &["apply", "-y"]].concat()).await?;
                ctx.step("Status");
                ctx.ikit(&[&w[..], &["status"]].concat()).await?;
            }
            Ok(())
        },
    );
    started(id)
}

/// Saves part two of Create workload as a draft (drafts.rs): its values and how each is
/// generated, by service and key. Plain values go in the drafts file; secrets in the org's
/// encrypted secrets file (`ikit org secrets draft-put`). The body is the create form's,
/// with the `g0`… strategies.
async fn workload_draft_save(AxJson(b): AxJson<Json>) -> Response {
    let (org, env, target, csv, name) = (
        s(&b, "org"),
        s(&b, "env"),
        s(&b, "target"),
        s(&b, "services"),
        s(&b, "name"),
    );
    let names: Vec<String> = csv
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect();
    let instances = match instances_of(&b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if !name_ok(&org)
        || !name_ok(&env)
        || !name_ok(&target)
        || (names.is_empty() && instances.is_empty())
        || !names.iter().all(|n| name_ok(n))
        || !wl_name_ok(&name)
    {
        return bad("these picks can't be saved: start again from Create a workload");
    }
    let registry = match ikit::json(&["--org", &org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    let needs = match pages::workload_needs(&registry, &names, &instances) {
        Ok((_, needs)) => needs,
        Err(e) => return bad(e),
    };
    if let Err(e) = slots_match(&b, &needs) {
        return bad(e);
    }
    let (mut values, mut gens) = (serde_json::Map::new(), serde_json::Map::new());
    let mut secrets = serde_json::Map::new();
    for (i, n) in needs.iter().enumerate().take(pages::MAX_WORKLOAD_NEEDS) {
        let id = drafts::slot_id(&pages::st(&n["service"]), &pages::st(&n["key"]));
        let g = s(&b, &format!("g{i}"));
        if !g.is_empty() {
            gens.insert(id.clone(), json!(g));
        }
        let v = s(&b, &format!("v{i}"));
        if v.is_empty() {
            continue;
        }
        if n["secret"] == true {
            secrets.insert(id, json!(v));
        } else {
            values.insert(id, json!(v));
        }
    }
    let inst = pages::instances_query(&instances);
    let key = drafts::key(&org, &env, &target, &names, &inst, &name);
    let draft = json!({
        "key": key,
        "org": org,
        "env": env,
        "target": target,
        "name": name,
        "services": names,
        "instances": instances.iter().map(pages::Instance::token).collect::<Vec<_>>().join(","),
        "secrets": secrets.len(),
        "url": format!(
            "/workloads/new?org={org}&env={env}&target={target}&services={}&instances={inst}&name={}",
            names.join(","),
            wl_name_query(&name)
        ),
        "filled": values.len(),
        "asked": needs.len(),
        "values": values,
        "gens": gens,
    });
    // The secrets first: if they can't be kept, nothing is saved and the page says why.
    let before = drafts::find(&key)
        .map(|d| drafts::secret_count(&d))
        .unwrap_or(0);
    if !secrets.is_empty() || before > 0 {
        let args = drafts::secrets_args(&draft, "draft-put");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let env_vars = [(
            "IKIT_DRAFT_SECRETS".to_string(),
            Json::Object(secrets.clone()).to_string(),
        )];
        if let Err(e) = ikit::secret_call(&refs, &env_vars).await {
            return bad(format!("couldn't keep the draft's secrets: {e}"));
        }
    }
    match drafts::save(draft) {
        Ok(d) => AxJson(json!({
            "saved": d["saved"],
            "key": d["key"],
            "filled": d["filled"],
            "secrets": secrets.len(),
        }))
        .into_response(),
        Err(e) => bad(format!("couldn't save the draft: {e}")),
    }
}

/// A draft's secrets, for the form to fill in once it has loaded: `{ slots: { v3: … } }`,
/// by the slots of what the services ask now. A POST, so they are never in a page and a
/// read-only viewer can't fetch them.
async fn workload_draft_secrets(AxJson(b): AxJson<Json>) -> Response {
    let Some(draft) = drafts::find(&s(&b, "key")) else {
        return bad("that draft is gone");
    };
    if drafts::secret_count(&draft) == 0 {
        return AxJson(json!({ "slots": {} })).into_response();
    }
    let args = drafts::secrets_args(&draft, "draft-get");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let kept: Json = match ikit::secret_call(&refs, &[]).await {
        Ok(out) => serde_json::from_str(&out).unwrap_or(json!({})),
        Err(e) => return bad(format!("couldn't read the draft's secrets: {e}")),
    };
    let org = pages::st(&draft["org"]);
    let names: Vec<String> = pages::arr(&draft["services"])
        .iter()
        .map(pages::st)
        .collect();
    let instances = instances_of(&json!({ "instances": draft["instances"] })).unwrap_or_default();
    let registry = match ikit::json(&["--org", &org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    let needs = match pages::workload_needs(&registry, &names, &instances) {
        Ok((_, needs)) => needs,
        Err(e) => return bad(e),
    };
    let mut slots = serde_json::Map::new();
    for (i, n) in needs.iter().enumerate().take(pages::MAX_WORKLOAD_NEEDS) {
        let id = drafts::slot_id(&pages::st(&n["service"]), &pages::st(&n["key"]));
        if n["secret"] == true
            && let Some(v) = kept[&id].as_str()
        {
            slots.insert(format!("v{i}"), json!(v));
        }
    }
    AxJson(json!({ "slots": slots })).into_response()
}

/// Forgets a draft's secrets in the org's secrets file, if it kept any.
async fn forget_draft_secrets(draft: &Json) -> anyhow::Result<()> {
    if drafts::secret_count(draft) > 0 {
        let args = drafts::secrets_args(draft, "draft-rm");
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        ikit::secret_call(&refs, &[]).await?;
    }
    Ok(())
}

/// Forgets a draft of Create workload, and its secrets.
async fn workload_draft_delete(AxJson(b): AxJson<Json>) -> Response {
    if let Some(draft) = drafts::find(&s(&b, "key"))
        && let Err(e) = forget_draft_secrets(&draft).await
    {
        return bad(format!("couldn't forget the draft's secrets: {e}"));
    }
    match drafts::remove(&s(&b, "key")) {
        Ok(()) => AxJson(json!({ "ok": true })).into_response(),
        Err(e) => bad(format!("couldn't remove the draft: {e}")),
    }
}

/// Creates a workload, adds the picked services group by group (data, platform, app) with
/// the values asked for, then deploys it if asked.
/// Refuses a form whose value slots no longer line up with what the services need: slot i
/// holds needs[i], and a registry edit since the page loaded shifts them, which would put a
/// value (a secret, even) under another variable.
/// What the Access step answered for `access` (pages::workload_access): registry logins
/// (host, user, token), the APIs that need buckets or queues, and where they go.
#[allow(clippy::type_complexity)]
fn access_answers(
    b: &Json,
    access: &Json,
) -> Result<(Vec<(String, String, String)>, Vec<String>, setup::Backends), String> {
    let mut logins: Vec<(String, String, String)> = Vec::new();
    if b["public"] != true {
        let wanted = pages::arr(&access["registries"]);
        if wanted.len() > 3 {
            return Err(
                "more than three registries need a login: add them with `ikit registry login` first"
                    .into(),
            );
        }
        for (i, r) in wanted.iter().enumerate() {
            let host = pages::st(&r["host"]);
            let token = b["logins"][i]["token"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_string();
            if token.is_empty() {
                return Err(format!(
                    "enter the {host} token under Access, or say the images are public"
                ));
            }
            let user = pages::st(&b["logins"][i]["user"]);
            logins.push((host, user, token));
        }
    }
    let apis: Vec<String> = pages::arr(&access["apis"]).iter().map(pages::st).collect();
    let backends: setup::Backends =
        serde_json::from_value(b["backends"].clone()).unwrap_or_default();
    if !apis.is_empty()
        && let Some(p) = backends.problem(&apis)
    {
        return Err(format!("{p} under Access"));
    }
    Ok((logins, apis, backends))
}

fn slots_match(b: &Json, needs: &[Json]) -> Result<(), String> {
    let sent = s(b, "asked");
    if sent.is_empty() || sent == pages::asked_sig(needs) {
        return Ok(());
    }
    Err("the values these services need changed since this page loaded (the registry was edited): reload the page and fill them in again".into())
}

async fn workload_create(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, env, target, csv, name) = (
        s(&b, "org"),
        s(&b, "env"),
        s(&b, "target"),
        s(&b, "services"),
        s(&b, "name"),
    );
    let deploy = b["deploy"] == true;
    let names: Vec<String> = csv
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect();
    let instances = match instances_of(&b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if !name_ok(&org)
        || !name_ok(&env)
        || !name_ok(&target)
        || (names.is_empty() && instances.is_empty())
        || !names.iter().all(|n| name_ok(n))
    {
        return bad("pick an environment, a target and at least one service");
    }
    if !wl_name_ok(&name) {
        return bad(
            "a workload name is lowercase letters, digits and `-`, with {org}, {prefix}, {env}, {target} or {nnnnn}",
        );
    }
    let registry = match ikit::json(&["--org", &org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    let (chosen, needs) = match pages::workload_needs(&registry, &names, &instances) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    // Each named instance with its category (the group it goes in).
    let named: Vec<(pages::Instance, String)> = instances
        .iter()
        .map(|i| {
            let cat = chosen
                .iter()
                .find(|c| c["instance"] == true && c["name"] == i.name.as_str())
                .map(|c| pages::st(&c["category"]))
                .unwrap_or_else(|| "app".into());
            (i.clone(), cat)
        })
        .collect();
    // Slot i holds the value of needs[i].
    if let Err(e) = slots_match(&b, &needs) {
        return bad(e);
    }
    // With several postgres, db slot i is the one dbApps[i] uses; only changes are run.
    // Start order: what each pick starts after, over what the registry says.
    let after = match pages::start_after(&pages::start_options(&registry, &chosen), &b["after"]) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    let (db_apps, db_options) = pages::db_picks(&registry, &chosen);
    let db_sent = s(&b, "dbAsked");
    if !db_sent.is_empty() && db_sent != pages::db_sig(&db_apps) {
        return bad(
            "the services that read a database changed since this page loaded: reload the page",
        );
    }
    let mut db_uses: Vec<(String, String)> = Vec::new();
    for (i, a) in db_apps.iter().enumerate() {
        let (svc, pick) = (pages::st(&a["service"]), s(&b, &format!("db{i}")));
        if pick.is_empty() || pick == pages::st(&a["default"]) {
            continue;
        }
        if !db_options.iter().any(|o| o["value"] == pick.as_str()) {
            return bad(format!("{pick} isn't a postgres in this workload ({svc})"));
        }
        db_uses.push((svc, pick));
    }
    let mut values: Vec<(String, String, String, bool)> = Vec::new();
    for (i, n) in needs.iter().enumerate() {
        let v = s(&b, &format!("v{i}"));
        let (svc, key) = (pages::st(&n["service"]), pages::st(&n["key"]));
        // An optional value is set only when it's changed from the image's default (empty:
        // the default, or what ikit builds or generates).
        if n["optional"] == true && (v.is_empty() || v == pages::st(&n["default"])) {
            continue;
        }
        // An empty plain value is a choice (`BASE_PATH=` at a domain root); a secret isn't.
        if v.is_empty() && n["secret"] == true {
            return bad(format!("fill in {svc} · {key}"));
        }
        // A link names no secret: it goes in `--set` like a plain value.
        let secret = n["secret"] == true && !v.starts_with("template:");
        values.push((svc, key, v, secret));
    }
    let groups: Vec<(&'static str, Vec<String>)> = ["data", "platform", "app"]
        .into_iter()
        .map(|g| {
            (
                g,
                chosen
                    .iter()
                    .filter(|c| c["category"] == g && c["instance"] != true)
                    .map(|c| pages::st(&c["name"]))
                    .collect(),
            )
        })
        .filter(|(_, v): &(&str, Vec<String>)| !v.is_empty())
        .collect();
    // What deploying them still needs, worked out again here (not taken from the form):
    // registry logins and where the env's buckets and queues go.
    let targets = ikit::json(&["--org", &org, "target", "list"])
        .await
        .unwrap_or(json!([]));
    let access = pages::workload_access(&org, &env, &target, &targets, &registry, &chosen).await;
    let (logins, apis, backends) = match access_answers(&b, &access) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    // How browsers reach it: this machine (default), an address of the network, or not now.
    let open_mode = match s(&b, "openMode").as_str() {
        "" => "machine".to_string(),
        m => m.to_string(),
    };
    let open_bind = s(&b, "openBind");
    if open_mode == "network" && open_bind.parse::<std::net::IpAddr>().is_err() {
        return bad("give the address of your network to open it on, under Access");
    }
    let open = deploy && open_mode != "none" && !pages::arr(&access["public"]).is_empty();
    // A database URL given one of the picked postgres, on a service without its own database
    // user: `ikit registry wire --include` gives it one (DB_NAME, DB_USER, a generated
    // DB_PASSWORD) first, so create-service-dbs makes its database. Keyed by registry name.
    let mut wires: Vec<(String, Vec<String>)> = Vec::new();
    for (svc, key, v, _) in &values {
        if !pages::is_db_url(key) || !v.starts_with("template:postgresql://{{env.DB_USER}}") {
            continue;
        }
        let Some(c) = chosen.iter().find(|c| pages::st(&c["name"]) == *svc) else {
            continue;
        };
        if pages::has_db_user(&registry, c) {
            continue;
        }
        let reg = if c["instance"] == true {
            pages::st(&c["service"])
        } else {
            svc.clone()
        };
        match wires.iter_mut().find(|(r, _)| *r == reg) {
            Some((_, keys)) if !keys.contains(key) => keys.push(key.clone()),
            Some(_) => {}
            None => wires.push((reg, vec![key.clone()])),
        }
    }
    // A database URL sharing another pick's database: that one has to have its own (or get
    // one above), on the same postgres.
    for (svc, key, v, _) in &values {
        let Some((owner, pg)) = pages::shared_postgres_parts(v) else {
            continue;
        };
        let Some(c) = chosen.iter().find(|c| pages::st(&c["name"]) == owner) else {
            return bad(format!(
                "{svc} · {key} shares {owner}'s database, which isn't in this workload"
            ));
        };
        let owner_pick = values.iter().find_map(|(s2, k2, v2, _)| {
            (*s2 == owner
                && pages::is_db_url(k2)
                && v2.starts_with("template:postgresql://{{env.DB_USER}}"))
            .then_some(v2.as_str())
        });
        match owner_pick {
            Some(v2) if v2 != pages::postgres_url(&pg) => {
                return bad(format!(
                    "{svc} · {key} shares {owner}'s database on {pg}, but {owner}'s database is on another postgres: pick the same one"
                ));
            }
            Some(_) => {}
            None if pages::has_db_user(&registry, c) => {}
            None => {
                return bad(format!(
                    "{svc} · {key} shares {owner}'s database, but {owner} has none yet: give its database URL its own database (More → Database)"
                ));
            }
        }
    }
    let mut steps: Vec<String> = Vec::new();
    if !wires.is_empty() {
        steps.push("Database users".into());
    }
    if !logins.is_empty() {
        steps.push("Registry login".into());
    }
    if !apis.is_empty() {
        steps.push("Buckets and queues".into());
    }
    steps.push("Create workload".into());
    steps.extend(groups.iter().map(|(g, _)| format!("Add {g} services")));
    steps.extend(named.iter().map(|(i, _)| format!("Add {}", i.name)));
    if !db_uses.is_empty() {
        steps.push("Databases".into());
    }
    if !after.is_empty() {
        steps.push("Start order".into());
    }
    if open {
        steps.push("Open".into());
    }
    if deploy {
        steps.extend(["Plan".into(), "Apply".into(), "Status".into()]);
    }
    let step_refs: Vec<&str> = steps.iter().map(String::as_str).collect();
    // Its draft is forgotten once the workload exists: sent again, it would make another.
    let draft = drafts::key(
        &org,
        &env,
        &target,
        &names,
        &pages::instances_query(&instances),
        &name,
    );
    let key = request_key(&("wl-create", &b));
    let id = app.jobs.start(
        key,
        &format!("Create a {env} workload in {org}"),
        "workload",
        &step_refs,
        move |ctx| async move {
            for (_, _, v, secret) in &values {
                if *secret {
                    ctx.secret(v);
                }
            }
            if !wires.is_empty() {
                ctx.step("Database users");
                for (reg, keys) in &wires {
                    let mut a = vec!["--org", org.as_str(), "registry", "wire", reg.as_str()];
                    for k in keys {
                        a.extend(["--include", k.as_str()]);
                    }
                    a.push("--yes");
                    ctx.ikit(&a).await?;
                    ctx.info(format!(
                        "{reg} has its own database user now: create-service-dbs makes its database"
                    ));
                }
            }
            if !logins.is_empty() {
                ctx.step("Registry login");
                for (host, user, token) in &logins {
                    setup::registry_login(&ctx, &org, host, user, token).await?;
                }
            }
            if !apis.is_empty() {
                ctx.step("Buckets and queues");
                setup::backends(&ctx, &org, &env, &apis, &backends).await?;
            }
            ctx.step("Create workload");
            let mut create = vec![
                "--org", &org, "wl", "create", "--env", &env, "--target", &target,
            ];
            if !name.is_empty() {
                create.extend(["--name", &name]);
            }
            let made = ctx.ikit_json(&create).await?;
            let wl = made["name"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| anyhow::anyhow!("wl create gave no name"))?;
            ctx.info(format!("created {wl}"));
            if let Some(d) = drafts::find(&draft) {
                if drafts::secret_count(&d) > 0 {
                    let args = drafts::secrets_args(&d, "draft-rm");
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    if let Err(e) = ctx.ikit(&refs).await {
                        ctx.info(format!("its draft's secrets are still kept: {e}"));
                    }
                }
                if let Err(e) = drafts::remove(&draft) {
                    ctx.info(format!("its draft is still saved: {e}"));
                }
            }
            ctx.meta_push("created", json!({ "org": org, "wl": wl }));
            ctx.about(&org, &wl);
            // Linked now, so a later step that fails still leads to it.
            ctx.link("Open the workload", format!("/workloads/{wl}?org={org}"));
            for (g, svcs) in &groups {
                ctx.step(&format!("Add {g} services"));
                let mut args: Vec<String> = [
                    "--org",
                    org.as_str(),
                    "--wl",
                    wl.as_str(),
                    "sg",
                    "add",
                    g,
                    "--services",
                ]
                .iter()
                .map(|x| x.to_string())
                .collect();
                args.push(svcs.join(","));
                args.push("--with-deps".into());
                let mut envs = Vec::new();
                for (svc, key, v, secret) in &values {
                    if !svcs.contains(svc) {
                        continue;
                    }
                    if *secret {
                        envs.push((secret_var(svc, key), v.clone()));
                    } else {
                        args.push("--set".into());
                        args.push(format!("{svc}.{key}={v}"));
                    }
                }
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit_env(&refs, &envs).await?;
            }
            // Named instances: `svc add SERVICE@VERSION --name NAME`, one by one.
            for (inst, cat) in &named {
                ctx.step(&format!("Add {}", inst.name));
                let spec = inst.spec();
                let mut args: Vec<String> = [
                    "--org",
                    org.as_str(),
                    "--wl",
                    wl.as_str(),
                    "svc",
                    "add",
                    spec.as_str(),
                    "--name",
                    inst.name.as_str(),
                    "--group",
                    cat.as_str(),
                    "--with-deps",
                ]
                .iter()
                .map(|x| x.to_string())
                .collect();
                let mut envs = Vec::new();
                for (svc, key, v, secret) in &values {
                    if *svc != inst.name {
                        continue;
                    }
                    if *secret {
                        envs.push((secret_var(svc, key), v.clone()));
                    } else {
                        args.push("--set".into());
                        args.push(format!("{svc}.{key}={v}"));
                    }
                }
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit_env(&refs, &envs).await?;
            }
            if !db_uses.is_empty() {
                ctx.step("Databases");
                for (svc, pg) in &db_uses {
                    ctx.ikit(&["--org", &org, "--wl", &wl, "svc", "db", svc, pg])
                        .await?;
                    ctx.info(format!("{svc} uses {pg}"));
                }
            }
            if !after.is_empty() {
                ctx.step("Start order");
                for (svc, deps) in &after {
                    let mut a = vec!["--org", org.as_str(), "--wl", wl.as_str(), "svc", "depends"];
                    a.push(svc);
                    a.extend(deps.iter().map(String::as_str));
                    ctx.ikit(&a).await?;
                    ctx.info(format!("{svc} starts after {}", deps.join(", ")));
                }
            }
            // Its services are all in: reuse the set elsewhere (qa, prod) as a stack.
            ctx.link(
                "Save as a stack…",
                format!("/stacks/save?org={org}&wl={wl}"),
            );
            if open {
                ctx.step("Open");
                let bind = format!("--bind={open_bind}");
                let mut a = vec!["--org", org.as_str(), "--wl", wl.as_str(), "open"];
                if open_mode == "network" {
                    a.push(&bind);
                }
                let opened = ctx.ikit_json(&a).await?;
                for p in opened.as_array().into_iter().flatten() {
                    if let Some(url) = p["url"].as_str() {
                        ctx.info(format!("{}: {url}", pages::st(&p["service"])));
                    }
                }
                if let Some(url) = opened
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find_map(|p| p["url"].as_str())
                {
                    ctx.link("Open it ↗", url.to_string());
                }
            }
            if deploy {
                let w = ["--org", org.as_str(), "--wl", wl.as_str()];
                ctx.step("Plan");
                ctx.ikit(&[&w[..], &["plan"]].concat()).await?;
                ctx.step("Apply");
                ctx.ikit(&[&w[..], &["apply", "-y"]].concat()).await?;
                ctx.step("Status");
                ctx.ikit(&[&w[..], &["status"]].concat()).await?;
            }
            Ok(())
        },
    );
    started(id)
}

async fn secret_new(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let d = pages::secret_new(
        q.get("org").map(String::as_str),
        q.get("wl").map(String::as_str),
    )
    .await;
    page(&app, "secret-new", "workloads", "Set a secret or value", d).await
}

/// Sets, generates or unsets one env value of a workload's service (`ikit svc set`).
/// It takes effect on the next deploy, which can follow at once (`apply`).
async fn secret_set(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, pick, key, value, mode) = (
        s(&b, "org"),
        s(&b, "pick"),
        s(&b, "key"),
        s(&b, "value"),
        s(&b, "mode"),
    );
    let apply = b["apply"] == true;
    let Some((wl, svc)) = pick
        .split_once('/')
        .map(|(a, b)| (a.to_string(), b.to_string()))
    else {
        return bad("pick a service");
    };
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&svc) || !key_ok(&key) {
        return bad("pick a service and a variable");
    }
    let secret = b["secret"] == true;
    if mode == "set" && value.is_empty() {
        return bad("enter the value, or choose Unset");
    }
    let what = match mode.as_str() {
        "generate" => format!("Generate {svc} {key}"),
        "unset" => format!("Unset {svc} {key}"),
        _ => format!("Set {svc} {key}"),
    };
    let mut steps = vec!["Set"];
    if apply {
        steps.extend(["Apply", "Status"]);
    }
    let id = app.jobs.start(
        request_key(&("secret", &b)),
        &what,
        "workload",
        &steps,
        move |ctx| async move {
            ctx.about(&org, &wl);
            let w = [
                "--org",
                org.as_str(),
                "--wl",
                wl.as_str(),
                "svc",
                "set",
                svc.as_str(),
            ];
            ctx.step("Set");
            match mode.as_str() {
                "generate" => ctx.ikit(&[&w[..], &["--generate", &key]].concat()).await?,
                "unset" => ctx.ikit(&[&w[..], &["--unset", &key]].concat()).await?,
                _ if secret => {
                    ctx.secret(&value);
                    ctx.ikit_env(
                        &[&w[..], &["--secret", &key]].concat(),
                        &[(secret_var(&svc, &key), value.clone())],
                    )
                    .await?
                }
                _ => {
                    ctx.ikit(&[&w[..], &[format!("{key}={value}").as_str()]].concat())
                        .await?
                }
            };
            if apply {
                let w = ["--org", org.as_str(), "--wl", wl.as_str()];
                ctx.step("Apply");
                ctx.ikit(&[&w[..], &["apply", "-y"]].concat()).await?;
                ctx.step("Status");
                ctx.ikit(&[&w[..], &["status"]].concat()).await?;
            }
            ctx.link("Open the workload", format!("/workloads/{wl}?org={org}"));
            Ok(())
        },
    );
    started(id)
}

// ───────────────────────────── add and edit services

/// "" (keep the default) or a group.
fn group_ok(g: &str) -> bool {
    ["", "app", "platform", "data"].contains(&g)
}

/// A version constraint as ikit takes them: `latest`, `16`, `^1.4`, `~1.4`, `1.4.2`, …
fn constraint_ok(c: &str) -> bool {
    !c.is_empty()
        && c.len() <= 64
        && !c.starts_with('-')
        && c.chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ".^~*<>=, -+".contains(ch))
}

/// The named instances a form picked (`instances`), checked: names and services as
/// service names, versions as constraints, names not repeated.
fn instances_of(b: &Json) -> Result<Vec<pages::Instance>, String> {
    let list = pages::parse_instances(&b["instances"]);
    if list.len() > 20 {
        return Err("add at most 20 named instances at once".into());
    }
    for (n, i) in list.iter().enumerate() {
        if !name_ok(&i.service) {
            return Err("pick the service of each named instance".into());
        }
        if !name_ok(&i.name) {
            return Err(format!(
                "name the {} instance with lowercase letters, digits and dashes, e.g. core1",
                i.service
            ));
        }
        if !constraint_ok(&i.version) {
            return Err(format!("pick a version for {}", i.name));
        }
        if list[..n].iter().any(|o| o.name == i.name) {
            return Err(format!("two instances are named {}", i.name));
        }
    }
    Ok(list)
}

fn names_of(b: &Json) -> Vec<String> {
    match &b["services"] {
        Json::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        Json::String(csv) => csv
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect(),
        _ => vec![],
    }
}

async fn service_new(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let instances =
        instances_of(&json!({ "instances": q.get("instances").cloned().unwrap_or_default() }))
            .unwrap_or_default();
    let group = q.get("group").map(String::as_str).unwrap_or("");
    let picks = match q.get("services") {
        _ if !group_ok(group) => None,
        Some(s) => Some((s.as_str(), group, instances)),
        None if !instances.is_empty() => Some(("", group, instances)),
        None => None,
    };
    let d = pages::service_new(
        q.get("org").map(String::as_str),
        q.get("wl").map(String::as_str),
        picks,
    )
    .await;
    page(&app, "service-new", "workloads", "Add services", d).await
}

/// Part one of Add services: checks the picks and answers with the address of part two,
/// which asks for the values they need.
async fn service_values(AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, group) = (s(&b, "org"), s(&b, "wl"), s(&b, "group"));
    let names = names_of(&b);
    if !name_ok(&org) || !name_ok(&wl) {
        return bad("pick a workload");
    }
    if !group_ok(&group) {
        return bad("pick app, platform or data");
    }
    let instances = match instances_of(&b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if (names.is_empty() && instances.is_empty()) || !names.iter().all(|n| name_ok(n)) {
        return bad("pick at least one service");
    }
    let registry = match ikit::json(&["--org", &org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    let present = pages::present_services(&org, &wl).await;
    let have = pages::present_names(&org, &wl).await;
    let provided = pages::linked_services(&org, &wl).await;
    match pages::resolve_instances(
        &registry, &names, &instances, &present, &have, &provided, &wl,
    ) {
        Ok((_, needs)) if needs.len() > pages::MAX_NEEDS => bad(format!(
            "these services need {} values, more than this form takes ({}): add them with `ikit svc add`",
            needs.len(),
            pages::MAX_NEEDS
        )),
        Ok(_) => AxJson(json!({
            "url": format!(
                "/services/new?org={org}&wl={wl}&services={}&instances={}&group={group}",
                names.join(","),
                pages::instances_query(&instances)
            )
        }))
        .into_response(),
        Err(e) => bad(e),
    }
}

/// Adds the picked services (`ikit svc add … --with-deps`) with the values asked for, then
/// deploys if asked.
async fn service_add(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, group) = (s(&b, "org"), s(&b, "wl"), s(&b, "group"));
    let deploy = b["deploy"] == true;
    let names = names_of(&b);
    let instances = match instances_of(&b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    if !name_ok(&org)
        || !name_ok(&wl)
        || !group_ok(&group)
        || (names.is_empty() && instances.is_empty())
        || !names.iter().all(|n| name_ok(n))
    {
        return bad("pick a workload and at least one service");
    }
    let registry = match ikit::json(&["--org", &org, "registry", "list"]).await {
        Ok(r) => r,
        Err(e) => return bad(e),
    };
    let present = pages::present_services(&org, &wl).await;
    let have = pages::present_names(&org, &wl).await;
    let provided = pages::linked_services(&org, &wl).await;
    let (chosen, needs) = match pages::resolve_instances(
        &registry, &names, &instances, &present, &have, &provided, &wl,
    ) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    // Slot bI holds the backend picked for stores[i], "" for the env's default.
    let env = pages::arr(
        &ikit::json(&["--org", &org, "wl", "list"])
            .await
            .unwrap_or_default(),
    )
    .into_iter()
    .find(|w| w["name"] == wl.as_str())
    .map(|w| pages::st(&w["env"]))
    .unwrap_or_default();
    let stores = pages::store_choices(
        &registry,
        &chosen,
        &pages::resource_backends(&org).await,
        &env,
    );
    let mut backends: Vec<(String, String)> = Vec::new();
    for (i, st) in stores.iter().take(pages::STORE_SLOTS).enumerate() {
        let v = s(&b, &format!("b{i}"));
        if v.is_empty() {
            continue;
        }
        if !pages::arr(&st["options"])
            .iter()
            .any(|o| o["value"] == v.as_str())
        {
            return bad(format!(
                "{}.{} can't go on {v}",
                pages::st(&st["service"]),
                pages::st(&st["need"])
            ));
        }
        backends.push((
            pages::st(&st["service"]),
            format!(
                "{}.{}={v}",
                pages::st(&st["service"]),
                pages::st(&st["need"])
            ),
        ));
    }
    // The commands: the picked services in one `svc add`, then each named instance in its
    // own (`--name`), each with its values (slot i holds needs[i]) and backends.
    let base = |extra: &[String]| -> Vec<String> {
        let mut a: Vec<String> = ["--org", &org, "--wl", &wl, "svc", "add"]
            .iter()
            .map(|x| x.to_string())
            .collect();
        a.extend(extra.iter().cloned());
        if !group.is_empty() {
            a.extend(["--group".into(), group.clone()]);
        }
        a.push("--with-deps".into());
        a
    };
    // (step label, args, names its values and backends belong to)
    let mut cmds: Vec<(String, Vec<String>, Vec<String>)> = Vec::new();
    if !names.is_empty() {
        let mine: Vec<String> = chosen
            .iter()
            .filter(|c| c["instance"] != true)
            .map(|c| pages::st(&c["name"]))
            .collect();
        cmds.push(("Add services".into(), base(&names), mine));
    }
    for i in &instances {
        let mut a = base(&[i.spec(), "--name".into(), i.name.clone()]);
        if group.is_empty() {
            // Without a picked group, the instance goes in its service's category.
            let cat = chosen
                .iter()
                .find(|c| c["instance"] == true && c["name"] == i.name.as_str())
                .map(|c| pages::st(&c["category"]))
                .unwrap_or_else(|| "app".into());
            a.splice(a.len() - 1..a.len() - 1, ["--group".to_string(), cat]);
        }
        cmds.push((format!("Add {}", i.name), a, vec![i.name.clone()]));
    }
    let mut envs: Vec<(String, String)> = Vec::new();
    let mut cmd_envs: Vec<Vec<(String, String)>> = vec![Vec::new(); cmds.len()];
    if let Err(e) = slots_match(&b, &needs) {
        return bad(e);
    }
    for (i, n) in needs.iter().enumerate() {
        let v = s(&b, &format!("v{i}"));
        let (svc, key) = (pages::st(&n["service"]), pages::st(&n["key"]));
        // An empty plain value is a choice (`BASE_PATH=` at a domain root); a secret isn't.
        if v.is_empty() && n["secret"] == true {
            return bad(format!("fill in {svc} · {key}"));
        }
        let Some(c) = cmds.iter().position(|(_, _, own)| own.contains(&svc)) else {
            continue;
        };
        if n["secret"] == true {
            envs.push((secret_var(&svc, &key), v.clone()));
            cmd_envs[c].push((secret_var(&svc, &key), v));
        } else {
            cmds[c]
                .1
                .extend(["--set".into(), format!("{svc}.{key}={v}")]);
        }
    }
    for (svc, flag) in backends {
        if let Some(c) = cmds.iter().position(|(_, _, own)| own.contains(&svc)) {
            cmds[c].1.extend(["--backend".into(), flag]);
        }
    }
    let mut step_names: Vec<String> = cmds.iter().map(|(l, _, _)| l.clone()).collect();
    if deploy {
        step_names.extend(["Plan".into(), "Apply".into(), "Status".into()]);
    }
    let steps: Vec<&str> = step_names.iter().map(String::as_str).collect();
    let what: Vec<String> = names
        .iter()
        .cloned()
        .chain(instances.iter().map(|i| i.name.clone()))
        .collect();
    let id = app.jobs.start(
        request_key(&("svc-add", &b)),
        &format!("Add {} to {wl}", what.join(", ")),
        "workload",
        &steps,
        move |ctx| async move {
            ctx.about(&org, &wl);
            for (_, v) in &envs {
                ctx.secret(v);
            }
            for ((label, args, _), envs) in cmds.iter().zip(&cmd_envs) {
                ctx.step(label);
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit_env(&refs, envs).await?;
            }
            if deploy {
                let w = ["--org", org.as_str(), "--wl", wl.as_str()];
                ctx.step("Plan");
                ctx.ikit(&[&w[..], &["plan"]].concat()).await?;
                ctx.step("Apply");
                ctx.ikit(&[&w[..], &["apply", "-y"]].concat()).await?;
                ctx.step("Status");
                ctx.ikit(&[&w[..], &["status"]].concat()).await?;
            }
            ctx.link("Open the workload", format!("/workloads/{wl}?org={org}"));
            Ok(())
        },
    );
    started(id)
}

async fn service_edit_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let g = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
    let (org, wl, name) = (g("org"), g("wl"), g("name"));
    if !name_ok(org) || !name_ok(wl) || !name_ok(name) {
        return lost(&app, "There's no such service to edit.").await;
    }
    let d = pages::service_edit(org, wl, name).await;
    page(
        &app,
        "service-edit",
        "workloads",
        &format!("Edit {name}"),
        d,
    )
    .await
}

/// Moves a service to another group and/or switches its version constraint
/// (`ikit svc edit`), then deploys if asked.
async fn service_edit(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, name, group, to) = (
        s(&b, "org"),
        s(&b, "wl"),
        s(&b, "name"),
        s(&b, "group"),
        s(&b, "to"),
    );
    let deploy = b["deploy"] == true;
    if !name_ok(&org) || !name_ok(&wl) || !name_ok(&name) {
        return bad("no such service");
    }
    if !group_ok(&group) {
        return bad("pick app, platform or data");
    }
    if !to.is_empty() && !constraint_ok(&to) {
        return bad("that isn't a version constraint (e.g. ^17, 17.2.0 or latest)");
    }
    // Replicas: "" leaves them, "default" goes back to the registry's, else 1..=100.
    let replicas = s(&b, "replicas");
    if !(replicas.is_empty()
        || replicas == "default"
        || replicas
            .parse::<u32>()
            .is_ok_and(|n| (1..=100).contains(&n)))
    {
        return bad("replicas is a number from 1 to 100");
    }
    let base: Vec<String> = ["--org", &org, "--wl", &wl, "svc"]
        .iter()
        .map(|x| x.to_string())
        .collect();
    let mut commands: Vec<Vec<String>> = Vec::new();
    if !group.is_empty() || !to.is_empty() {
        let mut args = [&base[..], &["edit".into(), name.clone()]].concat();
        if !group.is_empty() {
            args.extend(["--group".into(), group.clone()]);
        }
        if !to.is_empty() {
            args.extend(["--to".into(), to.clone()]);
        }
        commands.push(args);
    }
    // Database: "" leaves it, else the postgres instance it uses from now on.
    let db = s(&b, "db");
    if !db.is_empty() && !name_ok(&db) {
        return bad("pick a postgres of this workload");
    }
    if !db.is_empty() {
        commands.push([&base[..], &["db".into(), name.clone(), db.clone()]].concat());
    }
    if !replicas.is_empty() {
        let mut args = [&base[..], &["scale".into(), name.clone()]].concat();
        args.push(if replicas == "default" {
            "--reset".into()
        } else {
            replicas.clone()
        });
        commands.push(args);
    }
    if commands.is_empty() {
        return bad("change the group, the version, the replicas or the database");
    }
    let mut steps = vec!["Edit"];
    if deploy {
        steps.extend(["Apply", "Status"]);
    }
    let id = app.jobs.start(
        request_key(&("svc-edit", &b)),
        &format!("Edit {name} in {wl}"),
        "workload",
        &steps,
        move |ctx| async move {
            ctx.about(&org, &wl);
            ctx.step("Edit");
            for args in &commands {
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit(&refs).await?;
            }
            if deploy {
                let w = ["--org", org.as_str(), "--wl", wl.as_str()];
                ctx.step("Apply");
                ctx.ikit(&[&w[..], &["apply", "-y"]].concat()).await?;
                ctx.step("Status");
                ctx.ikit(&[&w[..], &["status"]].concat()).await?;
            }
            ctx.link("Open the workload", format!("/workloads/{wl}?org={org}"));
            Ok(())
        },
    );
    started(id)
}

// ───────────────────────────── registry: add and edit a service
//
// Free text goes as `--flag=value`, so a value starting with `-` is never read as a flag.

/// A version as ikit takes them: `1.4.2`, `16` (expanded to 16.0.0), `1.0.0-rc.1+build`.
fn version_ok(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.starts_with(|c: char| c.is_ascii_digit())
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
}

/// An image reference: `postgres:16`, `ghcr.io/acme/api:1.4.2`, `…@sha256:…`.
fn image_ok(i: &str) -> bool {
    !i.is_empty()
        && i.len() <= 255
        && !i.starts_with('-')
        && i.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/:@-".contains(c))
}

/// A line of text for a detail (description, owner, …): no control characters.
fn text_ok(t: &str) -> bool {
    t.len() <= 500 && !t.chars().any(char::is_control)
}

/// Items of a list field: comma or newline separated.
fn items(b: &Json, k: &str) -> Vec<String> {
    s(b, k)
        .split([',', '\n'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect()
}

/// `NAME` or `NAME=DEFAULT`.
fn env_ok(e: &str) -> bool {
    let (name, default) = e.split_once('=').unwrap_or((e, ""));
    key_ok(name) && text_ok(default)
}

/// `PORT[:NAME][/udp]`.
fn port_ok(p: &str) -> bool {
    let p = p.strip_suffix("/udp").unwrap_or(p);
    let (port, name) = p.split_once(':').unwrap_or((p, ""));
    port.parse::<u16>().is_ok_and(|n| n > 0) && (name.is_empty() || name_ok(name))
}

/// `NAME:/PATH`: a named volume mounted at an absolute path.
fn volume_ok(v: &str) -> bool {
    v.split_once(':').is_some_and(|(name, path)| {
        ikit_core::is_slug(name)
            && path.starts_with('/')
            && path.len() <= 255
            && !path
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == ':')
    })
}

/// `SERVICE[@CONSTRAINT]`.
fn dep_ok(d: &str) -> bool {
    match d.split_once('@') {
        Some((n, c)) => name_ok(n) && constraint_ok(c),
        None => name_ok(d),
    }
}

/// Checks every item of list field `k` with `ok`; the error names the first bad one.
fn checked(b: &Json, k: &str, ok: fn(&str) -> bool, what: &str) -> Result<Vec<String>, String> {
    let v = items(b, k);
    match v.iter().find(|x| !ok(x)) {
        Some(x) => Err(format!("`{x}` isn't {what}")),
        None => Ok(v),
    }
}

/// Spec flags of `registry add` and `registry version set` from the form's list fields.
fn spec_flags(b: &Json, args: &mut Vec<String>) -> Result<(), String> {
    for (field, flag, ok, what) in [
        (
            "ports",
            "--port",
            port_ok as fn(&str) -> bool,
            "a port (PORT[:NAME][/udp])",
        ),
        (
            "publicPorts",
            "--public-port",
            port_ok,
            "a port (PORT[:NAME])",
        ),
        ("env", "--env", env_ok, "an env var (NAME or NAME=DEFAULT)"),
        ("secretEnv", "--secret-env", key_ok, "an env var name"),
        ("volumes", "--volume", volume_ok, "a volume (NAME:/PATH)"),
        (
            "dependsOn",
            "--depends-on",
            dep_ok,
            "a dependency (SERVICE[@CONSTRAINT])",
        ),
    ] {
        for x in checked(b, field, ok, what)? {
            args.push(format!("{flag}={x}"));
        }
    }
    Ok(())
}

/// An icon: an https image URL (a catalog logo), or empty for none.
fn icon_ok(i: &str) -> bool {
    i.is_empty()
        || (i.starts_with("https://")
            && i.len() <= 2048
            && !i
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "\"'<>`".contains(c)))
}

/// Searches the public image catalog (`ikit registry search`) for the Add a service picker.
async fn catalog_api(Query(q): Query<HashMap<String, String>>) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, query, category) = (get("org"), get("q"), get("category"));
    if !name_ok(&org) {
        return bad("no such org");
    }
    if query.len() > 100 || query.chars().any(char::is_control) || query.starts_with('-') {
        return bad("search for a name, e.g. postgres");
    }
    let mut args = vec!["--org", org.as_str(), "registry", "search", "--limit", "24"];
    if !query.trim().is_empty() {
        args.push(query.trim());
    }
    if ["app", "platform", "data"].contains(&category.as_str()) && category != "app" {
        args.extend(["--category", category.as_str()]);
    }
    let list = ["--org", org.as_str(), "registry", "list"];
    let (found, registry) = tokio::join!(ikit::json(&args), ikit::json_or(&list, json!([])));
    match found {
        Ok(found) => {
            let existing: Vec<String> = registry
                .as_array()
                .map(|a| a.iter().map(|s| pages::st(&s["name"])).collect())
                .unwrap_or_default();
            AxJson(json!({ "items": pages::catalog_rows(&found, &existing) })).into_response()
        }
        Err(e) => bad(e),
    }
}

/// The Add a service page's ghcr.io packages (`ikit registry ghcr`), loaded after the page
/// because it asks GitHub.
async fn registry_ghcr_api(Query(q): Query<HashMap<String, String>>) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    if !name_ok(&org) {
        return bad("no such org");
    }
    AxJson(pages::ghcr_rows(&org).await).into_response()
}

/// The version tags of an image (`ikit registry tags`), as options whose value is
/// `<version> <image>`.
async fn catalog_tags_api(Query(q): Query<HashMap<String, String>>) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, image, name) = (get("org"), get("image"), get("name"));
    let repo = image.split('@').next().unwrap_or("");
    if !name_ok(&org) || !image_ok(repo) {
        return bad("give an image, e.g. postgres or ghcr.io/acme/api");
    }
    if !name.is_empty() && !name_ok(&name) {
        return bad("no such service");
    }
    // With `name`: leave out the versions that service already has, and mark newer ones.
    let (have, newest): (Vec<String>, Option<semver::Version>) = if name.is_empty() {
        (vec![], None)
    } else {
        let show = ["--org", org.as_str(), "registry", "show", name.as_str()];
        let e = ikit::json_or(&show, Json::Null).await;
        let have: Vec<String> = e["versions"]
            .as_array()
            .map(|a| a.iter().map(|v| pages::st(&v["version"])).collect())
            .unwrap_or_default();
        let newest = have.iter().filter_map(|v| v.parse().ok()).max();
        (have, newest)
    };
    let tags = match ikit::json(&["--org", &org, "registry", "tags", repo]).await {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    let mut newer = 0;
    let mut options: Vec<Json> = Vec::new();
    for t in tags.as_array().into_iter().flatten() {
        let (v, i) = (pages::st(&t["version"]), pages::st(&t["image"]));
        if have.contains(&v) {
            continue;
        }
        let is_newer = match (&newest, v.parse::<semver::Version>()) {
            (Some(n), Ok(x)) => x > *n,
            _ => false,
        };
        newer += usize::from(is_newer);
        let mark = if is_newer { "  · newer" } else { "" };
        options.push(json!({ "value": format!("{v} {i}"), "label": format!("{v}   ({i}){mark}"), "version": v }));
    }
    let first = options
        .first()
        .map(|o| o["value"].clone())
        .unwrap_or(json!(""));
    let count = options.len();
    // A blank choice standing for the newest, so a select bound to an empty key shows it
    // (pages send `first` for it).
    if let Some(o) = options.first().cloned() {
        let v = pages::st(&o["version"]);
        options.insert(
            0,
            json!({ "value": "", "label": format!("{v}   (newest)"), "version": v }),
        );
    }
    // `image`: what was asked, so a page can tell this answer from one for an earlier image.
    AxJson(json!({ "image": image, "options": options, "first": first, "count": count, "newer": newer }))
        .into_response()
}

/// Runs one `ikit registry …` command as a job, then links back to the service.
fn registry_job(
    app: &App,
    b: &Json,
    title: String,
    args: Vec<String>,
    org: String,
    name: String,
) -> Response {
    let id = app.jobs.start(
        request_key(&("registry", b)),
        &title,
        "registry",
        &["Save"],
        move |ctx| async move {
            ctx.step("Save");
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            ctx.ikit(&refs).await?;
            ctx.link(
                "Open the service",
                format!("/registry/edit?org={org}&name={name}"),
            );
            ctx.link("Back to Services", format!("/registry?org={org}"));
            Ok(())
        },
    );
    started(id)
}

async fn registry_new_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    // An image (and a name) to start from.
    let image = q
        .get("image")
        .map(String::as_str)
        .filter(|i| image_ok(i))
        .unwrap_or("");
    let name = q
        .get("name")
        .map(String::as_str)
        .filter(|n| name_ok(n))
        .unwrap_or("");
    let d = pages::registry_new(q.get("org").map(String::as_str), image, name).await;
    page(&app, "registry-new", "registry", "Add a service", d).await
}

/// Adds a service with its first version (`ikit registry add`).
async fn registry_create(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let org = s(&b, "org");
    if !name_ok(&org) {
        return bad("no such org");
    }
    let (name, args) = match registry_add_args(&org, &b) {
        Ok(x) => x,
        Err(e) => return bad(e),
    };
    registry_job(
        &app,
        &b,
        format!("Add {name} to the {org} registry"),
        args,
        org,
        name,
    )
}

/// Adds several services, each with its first version, one after another in one job
/// (`ikit registry add` each): the Add a service wizard with more than one image picked.
/// Every one is checked before any is added. Body: `{ org, items: [ … ] }`, each item as
/// `registry_create`'s body.
async fn registry_create_many(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let org = s(&b, "org");
    if !name_ok(&org) {
        return bad("no such org");
    }
    let list = b["items"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return bad("pick at least one image");
    }
    if list.len() > 50 {
        return bad("add at most 50 services at once");
    }
    let mut adds: Vec<(String, Vec<String>)> = Vec::new();
    for item in list.iter() {
        let label = match s(item, "name") {
            n if n.is_empty() => s(item, "repo"),
            n => n,
        };
        match registry_add_args(&org, item) {
            Ok((name, _)) if adds.iter().any(|(n, _)| *n == name) => {
                return bad(format!(
                    "{name} is picked twice: give each service its own name"
                ));
            }
            Ok(x) => adds.push(x),
            Err(e) => return bad(format!("{label}: {e}")),
        }
    }
    let steps: Vec<String> = adds.iter().map(|(n, _)| format!("Add {n}")).collect();
    let refs: Vec<&str> = steps.iter().map(String::as_str).collect();
    let title = match adds.as_slice() {
        [(name, _)] => format!("Add {name} to the {org} registry"),
        _ => format!("Add {} services to the {org} registry", adds.len()),
    };
    let id = app.jobs.start(
        request_key(&("registry-many", &b)),
        &title,
        "registry",
        &refs,
        move |ctx| async move {
            for (name, args) in &adds {
                ctx.step(&format!("Add {name}"));
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit(&refs).await?;
            }
            for (name, _) in &adds {
                ctx.link(
                    &format!("Open {name}"),
                    format!("/registry/edit?org={org}&name={name}"),
                );
            }
            ctx.link("Back to Services", format!("/registry?org={org}"));
            Ok(())
        },
    );
    started(id)
}

/// `ikit registry add`'s arguments for one service from the wizard's fields, and its name.
fn registry_add_args(org: &str, b: &Json) -> Result<(String, Vec<String>), String> {
    let (name, category, mut version, mut image, icon) = (
        s(b, "name"),
        s(b, "category"),
        s(b, "version"),
        s(b, "image"),
        s(b, "icon"),
    );
    // A tag picked from the list: `<version> <image>`.
    if let Some((v, i)) = s(b, "tag").split_once(' ') {
        (version, image) = (v.to_string(), i.to_string());
    }
    if !icon_ok(&icon) {
        return Err("the icon must be an https:// image address".into());
    }
    if !name_ok(&name) {
        return Err("name it with letters, digits and dashes, e.g. orders-api".into());
    }
    if !["app", "platform", "data"].contains(&category.as_str()) {
        return Err("pick a category".into());
    }
    if !version_ok(&version) {
        return Err("give a version such as 1.4.2".into());
    }
    if !image_ok(&image) {
        return Err("give an image such as ghcr.io/acme/orders-api:1.4.2".into());
    }
    let mut args: Vec<String> = ["--org", org, "registry", "add", &name]
        .iter()
        .map(|x| x.to_string())
        .collect();
    args.extend([
        format!("--category={category}"),
        format!("--version={version}"),
        format!("--image={image}"),
    ]);
    if !icon.is_empty() {
        args.push(format!("--icon={icon}"));
    }
    for (field, flag) in [
        ("displayName", "--display-name"),
        ("description", "--description"),
        ("owner", "--owner"),
        ("homepage", "--homepage"),
    ] {
        let v = s(b, field);
        if !text_ok(&v) {
            return Err(format!("{field} is too long or has line breaks"));
        }
        if !v.is_empty() {
            args.push(format!("{flag}={v}"));
        }
    }
    args.extend(
        checked(b, "tags", name_ok, "a tag")?
            .into_iter()
            .map(|t| format!("--tag={t}")),
    );
    spec_flags(b, &mut args)?;
    let declared = args
        .iter()
        .filter_map(|a| a.strip_prefix("--env=").or(a.strip_prefix("--secret-env=")))
        .map(|a| a.split('=').next().unwrap_or(a).to_string())
        .collect();
    let text = b["envFile"].as_str().unwrap_or("");
    args.extend(env::dotenv_add_flags(text, &declared).map_err(|e| format!(".env: {e}"))?);
    Ok((name, args))
}

async fn registry_edit_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let g = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
    let (org, name) = (g("org"), g("name"));
    if !name_ok(org) || !name_ok(name) {
        return lost(&app, "There's no such service in the registry.").await;
    }
    let d = pages::registry_edit(org, name).await;
    page(
        &app,
        "registry-edit",
        "registry",
        &format!("Edit {name}"),
        d,
    )
    .await
}

/// Changes a service's details (`ikit registry set`): only what differs from now.
async fn registry_update(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name) = (s(&b, "org"), s(&b, "name"));
    if !name_ok(&org) || !name_ok(&name) {
        return bad("no such service");
    }
    let now = match ikit::json(&["--org", &org, "registry", "show", &name]).await {
        Ok(e) => e,
        Err(e) => return bad(e),
    };
    let mut args: Vec<String> = ["--org", &org, "registry", "set", &name]
        .iter()
        .map(|x| x.to_string())
        .collect();
    for (field, key, flag) in [
        ("displayName", "display_name", "--display-name"),
        ("description", "description", "--description"),
        ("owner", "owner", "--owner"),
        ("homepage", "homepage", "--homepage"),
    ] {
        let v = s(&b, field);
        if !text_ok(&v) {
            return bad(format!("{field} is too long or has line breaks"));
        }
        if v != now[key].as_str().unwrap_or("") {
            args.push(format!("{flag}={v}"));
        }
    }
    let icon = s(&b, "icon");
    if !icon_ok(&icon) {
        return bad("the icon must be an https:// image address");
    }
    if icon != now["icon"].as_str().unwrap_or("") {
        args.push(format!("--icon={icon}"));
    }
    let category = s(&b, "category");
    if !["app", "platform", "data"].contains(&category.as_str()) {
        return bad("pick a category");
    }
    if now["category"] != category.as_str() {
        args.push(format!("--category={category}"));
    }
    let tags = match checked(&b, "tags", name_ok, "a tag") {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    let had: Vec<String> = now["tags"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    args.extend(
        tags.iter()
            .filter(|t| !had.contains(t))
            .map(|t| format!("--add-tag={t}")),
    );
    args.extend(
        had.iter()
            .filter(|t| !tags.contains(t))
            .map(|t| format!("--remove-tag={t}")),
    );
    if args.len() == 5 {
        return bad("nothing changed");
    }
    registry_job(
        &app,
        &b,
        format!("Edit {name} in the {org} registry"),
        args,
        org,
        name,
    )
}

/// Adds a version (`ikit registry version add`), its spec copied from `from` (default:
/// the newest version).
async fn registry_version_add(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name, version, image, from, notes) = (
        s(&b, "org"),
        s(&b, "name"),
        s(&b, "version"),
        s(&b, "image"),
        s(&b, "from"),
        s(&b, "notes"),
    );
    let (mut version, mut image) = (version, image);
    // A tag picked from the image's list: `<version> <image>`.
    if let Some((v, i)) = s(&b, "tag").split_once(' ') {
        (version, image) = (v.to_string(), i.to_string());
    }
    if !name_ok(&org) || !name_ok(&name) {
        return bad("no such service");
    }
    if !version_ok(&version) {
        return bad("give a version such as 1.4.3");
    }
    if !image_ok(&image) {
        return bad("give an image such as ghcr.io/acme/orders-api:1.4.3");
    }
    if !from.is_empty() && !version_ok(&from) {
        return bad("pick the version to copy the settings from");
    }
    if !text_ok(&notes) {
        return bad("the notes are too long or have line breaks");
    }
    let mut args: Vec<String> = ["--org", &org, "registry", "version", "add", &name, &version]
        .iter()
        .map(|x| x.to_string())
        .collect();
    args.push(format!("--image={image}"));
    if !from.is_empty() {
        args.push(format!("--from={from}"));
    }
    if !notes.is_empty() {
        args.push(format!("--notes={notes}"));
    }
    registry_job(&app, &b, format!("Add {name} {version}"), args, org, name)
}

/// Newer version tags of every service's image (`ikit registry sync`, without adding them):
/// `{ updates [{ name, current, newest, count }], note }`. Images on a moving tag (`latest`)
/// have no versions to compare and are left out.
async fn registry_updates_api(Query(q): Query<HashMap<String, String>>) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    if !name_ok(&org) {
        return bad("no such org");
    }
    let list = ikit::json_or(&["--org", &org, "registry", "list"], json!([])).await;
    let mut tasks = tokio::task::JoinSet::new();
    let mut skipped = 0;
    for s in pages::arr(&list) {
        let name = pages::st(&s["name"]);
        let newest = pages::arr(&s["versions"])
            .into_iter()
            .max_by_key(|v| v["id"].as_i64().unwrap_or(0))
            .unwrap_or(Json::Null);
        if ikit_core::registry::is_moving_tag(newest["image"].as_str().unwrap_or("")) {
            skipped += 1;
            continue;
        }
        let org = org.clone();
        tasks.spawn(async move {
            let r = ikit::json_or(&["--org", &org, "registry", "sync", &name], Json::Null).await;
            (name, pages::st(&newest["version"]), r)
        });
    }
    let mut updates = Vec::new();
    let mut failed = 0;
    while let Some(Ok((name, current, r))) = tasks.join_next().await {
        if r.is_null() {
            failed += 1;
            continue;
        }
        let newer = pages::arr(&r["new_versions"]);
        if let Some(first) = newer.first() {
            updates.push(json!({ "name": name, "current": current, "newest": first[0], "count": newer.len() }));
        }
    }
    updates.sort_by(|a, b| pages::st(&a["name"]).cmp(&pages::st(&b["name"])));
    let mut note = Vec::new();
    if skipped > 0 {
        note.push(format!(
            "{skipped} on :latest have no versions to compare (pin them instead)"
        ));
    }
    if failed > 0 {
        note.push(format!(
            "{failed} couldn't be checked (a private registry needs a login)"
        ));
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        AxJson(json!({ "updates": updates, "note": if note.is_empty() { "Open one to add its newer version.".to_string() } else { note.join("; ") + "." } })),
    )
        .into_response()
}

/// Adds every version of the image newer than the service's newest one (`ikit registry
/// sync --add`), each with the newest one's settings.
async fn registry_sync_add(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name) = (s(&b, "org"), s(&b, "name"));
    if !name_ok(&org) || !name_ok(&name) {
        return bad("no such service");
    }
    let args: Vec<String> = ["--org", &org, "registry", "sync", &name, "--add"]
        .iter()
        .map(|x| x.to_string())
        .collect();
    registry_job(
        &app,
        &b,
        format!("Add the newer versions of {name}"),
        args,
        org,
        name,
    )
}

/// Lets ikit set the values of a service it can supply itself (`ikit registry wire --yes`):
/// the service page's "Let ikit set these".
async fn registry_wire(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name) = (s(&b, "org"), s(&b, "name"));
    if !name_ok(&org) || !name_ok(&name) {
        return bad("no such service");
    }
    // `keep`: vars ruled out (ikit leaves them, also when wired again); `unkeep`: let go.
    let list = |k: &str| -> Result<Vec<String>, String> {
        let v: Vec<String> = pages::arr(&b[k]).iter().map(pages::st).collect();
        match v.iter().find(|x| !key_ok(x)) {
            Some(x) => Err(format!("`{x}` isn't an env var name")),
            None => Ok(v),
        }
    };
    let (keep, unkeep) = match (list("keep"), list("unkeep")) {
        (Ok(k), Ok(u)) => (k, u),
        (Err(e), _) | (_, Err(e)) => return bad(e),
    };
    let mut args: Vec<String> = ["--org", &org, "registry", "wire", &name, "--yes"]
        .iter()
        .map(|x| x.to_string())
        .collect();
    for k in &keep {
        args.extend(["--keep".into(), k.clone()]);
    }
    for k in &unkeep {
        args.extend(["--unkeep".into(), k.clone()]);
    }
    let title = match (keep.is_empty(), unkeep.is_empty()) {
        (true, true) => format!("Let ikit set {name}'s values"),
        (false, true) => format!("Let ikit set {name}'s values, but not {}", keep.join(", ")),
        _ => format!("Let ikit set {} on {name} again", unkeep.join(", ")),
    };
    registry_job(&app, &b, title, args, org, name)
}

/// Changes a version in place (`ikit registry version set --yes`): image, notes,
/// deprecation, env vars and ports. Workloads on it get the change on their next deploy.
async fn registry_version_set(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name, version, image, notes) = (
        s(&b, "org"),
        s(&b, "name"),
        s(&b, "version"),
        s(&b, "image"),
        s(&b, "notes"),
    );
    if !name_ok(&org) || !name_ok(&name) || !version_ok(&version) {
        return bad("pick a version");
    }
    let mut args: Vec<String> = [
        "--org", &org, "registry", "version", "set", &name, &version, "--yes",
    ]
    .iter()
    .map(|x| x.to_string())
    .collect();
    let base = args.len();
    if !image.is_empty() {
        if !image_ok(&image) {
            return bad("give an image such as ghcr.io/acme/orders-api:1.4.3");
        }
        args.push(format!("--image={image}"));
    }
    if !notes.is_empty() {
        if !text_ok(&notes) {
            return bad("the notes are too long or have line breaks");
        }
        args.push(format!("--notes={notes}"));
    }
    // A worker on its API's image needs its own command, e.g. `python /app/worker.py`.
    let command = s(&b, "command");
    if !command.is_empty() {
        if !text_ok(&command) {
            return bad("the command is too long or has line breaks");
        }
        args.push(format!("--command={command}"));
    }
    match &b["deprecated"] {
        Json::Bool(true) => args.push("--deprecate".into()),
        Json::Bool(false) => args.push("--undeprecate".into()),
        _ => {}
    }
    if let Err(e) = spec_flags(&b, &mut args) {
        return bad(e);
    }
    match checked(&b, "removeEnv", key_ok, "an env var name") {
        Ok(v) => args.extend(v.into_iter().map(|x| format!("--remove-env={x}"))),
        Err(e) => return bad(e),
    }
    if args.len() == base {
        return bad("nothing to change");
    }
    let title = match &b["deprecated"] {
        Json::Bool(true) => format!("Deprecate {name} {version}"),
        Json::Bool(false) => format!("Undeprecate {name} {version}"),
        _ => format!("Change {name} {version}"),
    };
    registry_job(&app, &b, title, args, org, name)
}

/// Pins a version to its image's current digest (`ikit registry version pin`), so deploys
/// use `image@sha256:…`. Run again to re-pin after the tag was re-pushed. The service's
/// other versions are unpinned: one pinned version per service.
async fn registry_version_pin(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, name, version) = (s(&b, "org"), s(&b, "name"), s(&b, "version"));
    if !name_ok(&org) || !name_ok(&name) || !version_ok(&version) {
        return bad("pick a version");
    }
    let args: Vec<String> = ["--org", &org, "registry", "version", "pin", &name, &version]
        .iter()
        .map(|x| x.to_string())
        .collect();
    let title = format!("Pin {name} {version}");
    registry_job(&app, &b, title, args, org, name)
}

/// Pins the latest version of each picked service to its image's current digest, in one
/// job (`ikit registry version pin` each): the Services page's bulk "Pin latest versions".
/// The latest is the newest added, as the page shows it. One that fails is logged and the
/// rest still run; the job fails at the end if any did. Body: `{ org, names: [ … ] }`.
async fn registry_pin_many(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let org = s(&b, "org");
    if !name_ok(&org) {
        return bad("no such org");
    }
    let names: Vec<String> = items(&b, "names");
    if names.is_empty() {
        return bad("select the services to pin");
    }
    if names.len() > 200 {
        return bad("pin at most 200 services at once");
    }
    if let Some(n) = names.iter().find(|n| !name_ok(n)) {
        return bad(format!("no such service: {n}"));
    }
    let mut steps: Vec<String> = vec!["Find the latest versions".into()];
    steps.extend(names.iter().map(|n| format!("Pin {n}")));
    let refs: Vec<&str> = steps.iter().map(String::as_str).collect();
    let title = match names.as_slice() {
        [n] => format!("Pin {n}'s latest version"),
        _ => format!("Pin the latest versions of {} services", names.len()),
    };
    let id = app.jobs.start(
        request_key(&("registry-pin-many", &b)),
        &title,
        "registry",
        &refs,
        move |ctx| async move {
            ctx.step("Find the latest versions");
            let list = ctx.ikit_json(&["--org", &org, "registry", "list"]).await?;
            let latest = |name: &str| -> Option<String> {
                list.as_array()?.iter().find(|s| s["name"] == name)?["versions"]
                    .as_array()?
                    .iter()
                    .max_by_key(|v| v["id"].as_i64().unwrap_or(0))?["version"]
                    .as_str()
                    .map(str::to_string)
            };
            let mut failed: Vec<String> = Vec::new();
            for name in &names {
                ctx.step(&format!("Pin {name}"));
                let Some(version) = latest(name) else {
                    ctx.warn(format!("{name}: not in the registry or has no versions"));
                    failed.push(name.clone());
                    continue;
                };
                let args = ["--org", &org, "registry", "version", "pin", name, &version];
                if let Err(e) = ctx.ikit(&args).await {
                    ctx.warn(format!("{name} {version}: {e}"));
                    failed.push(name.clone());
                }
            }
            ctx.link("Back to Services", format!("/registry?org={org}"));
            if failed.is_empty() {
                Ok(())
            } else {
                Err(anyhow::anyhow!(
                    "couldn't pin {} of {}: {}",
                    failed.len(),
                    names.len(),
                    failed.join(", ")
                ))
            }
        },
    );
    started(id)
}

// ───────────────────────────── delete

/// A route is `host` or `host/path`.
fn route_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
}

fn delete_args(kind: &str, org: &str, wl: &str, name: &str, version: &str) -> Option<Vec<String>> {
    let v = |x: &[&str]| Some(x.iter().map(|s| s.to_string()).collect());
    match kind {
        "org" => v(&["org", "rm", name, "--destroy", "-y"]),
        "target" => v(&["--org", org, "target", "detach", name, "-y"]),
        "registry" => v(&["--org", org, "registry", "rm", name, "-y"]),
        "version" => v(&[
            "--org", org, "registry", "version", "rm", name, version, "-y",
        ]),
        "service" => v(&["--org", org, "--wl", wl, "svc", "rm", name, "-y"]),
        "group" => v(&["--org", org, "--wl", wl, "sg", "rm", name, "-y"]),
        "route" => v(&["--org", org, "--wl", wl, "route", "rm", name]),
        "hook" => v(&["--org", org, "--wl", wl, "hook", "rm", name, "-y"]),
        "script" => v(&["--org", org, "script", "rm", name, "-y"]),
        // Refuses one that's deployed, or that has buckets or queues ikit created.
        "workload" => v(&["--org", org, "wl", "rm", name, "-y"]),
        _ => None,
    }
}

/// Checks what a delete names; the error says what's wrong.
fn delete_ok(
    kind: &str,
    org: &str,
    wl: &str,
    name: &str,
    version: &str,
) -> Result<(), &'static str> {
    if !pages::DELETE_KINDS.contains(&kind) {
        return Err("nothing to delete");
    }
    if !name_ok(org) && kind != "org" {
        return Err("no such org");
    }
    if ["service", "group", "route", "hook"].contains(&kind) && !name_ok(wl) {
        return Err("no such workload");
    }
    let named = if kind == "route" {
        route_ok(name)
    } else {
        name_ok(name)
    };
    if !named {
        return Err("no such thing to delete");
    }
    if kind == "version" && !name_ok(version) {
        return Err("no such version");
    }
    if kind == "group" && !["app", "platform", "data"].contains(&name) {
        return Err("no such group");
    }
    Ok(())
}

async fn delete_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let g = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
    let (kind, org, wl, name, version) = (g("kind"), g("org"), g("wl"), g("name"), g("version"));
    let org = if kind == "org" { name } else { org };
    if delete_ok(kind, org, wl, name, version).is_err() {
        return lost(&app, "There's nothing like that to delete.").await;
    }
    let d = pages::delete(kind, org, wl, name, version).await;
    let title = d
        .as_ref()
        .map(|d| pages::st(&d["heading"]))
        .unwrap_or_else(|_| "Delete".into());
    page(&app, "delete", "", &title, d).await
}

/// Deletes one thing (see `delete_args`) once its name is typed back.
async fn delete_api(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (kind, wl, name, version, confirm) = (
        s(&b, "kind"),
        s(&b, "wl"),
        s(&b, "name"),
        s(&b, "version"),
        s(&b, "confirm"),
    );
    let org = if kind == "org" {
        name.clone()
    } else {
        s(&b, "org")
    };
    if let Err(e) = delete_ok(&kind, &org, &wl, &name, &version) {
        return bad(e);
    }
    let word = if kind == "version" {
        format!("{name}@{version}")
    } else {
        name.clone()
    };
    if confirm != word {
        return bad(format!("type {word} to confirm"));
    }
    let Some(mut args) = delete_args(&kind, &org, &wl, &name, &version) else {
        return bad("nothing to delete");
    };
    if kind == "org" && b["emptyBuckets"].as_bool() == Some(true) {
        args.push("--empty-buckets".into());
    }
    let back = match kind.as_str() {
        "org" => "/orgs".to_string(),
        "target" => format!("/targets?org={org}"),
        "registry" | "version" => format!("/registry?org={org}"),
        "script" => "/".to_string(),
        "workload" => format!("/workloads?org={org}"),
        _ => format!("/workloads/{wl}?org={org}"),
    };
    let title = match kind.as_str() {
        "target" => format!("Detach target {name}"),
        "version" => format!("Delete {name} {version}"),
        "workload" => format!("Delete draft {name}"),
        "service" | "group" | "route" | "hook" => format!("Remove {kind} {name} from {wl}"),
        k => format!("Delete {k} {name}"),
    };
    let is_workload = kind == "workload";
    let id = app.jobs.start(
        request_key(&("delete", &b)),
        &title,
        if wl.is_empty() {
            kind.as_str()
        } else {
            "workload"
        },
        &["Delete"],
        move |ctx| async move {
            if !wl.is_empty() {
                ctx.about(&org, &wl);
            }
            if is_workload {
                ctx.about(&org, &name);
            }
            ctx.step("Delete");
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            ctx.ikit(&refs).await?;
            ctx.link("Back", back);
            Ok(())
        },
    );
    started(id)
}

/// The registry services a bulk delete names: each a valid name, once, at most
/// [`pages::MAX_BULK_DELETE`] of them. `None` if any isn't.
fn bulk_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for n in names.into_iter().map(str::trim).filter(|n| !n.is_empty()) {
        if !name_ok(n) {
            return None;
        }
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    (!out.is_empty() && out.len() <= pages::MAX_BULK_DELETE).then_some(out)
}

/// Confirms deleting the registry services picked on the Services page
/// (`?org=…&names=a,b`): only those no workload uses.
async fn delete_services_page(
    State(app): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let org = q.get("org").cloned().unwrap_or_default();
    let names = q.get("names").map(String::as_str).unwrap_or("");
    let Some(names) = bulk_names(names.split(',')).filter(|_| name_ok(&org)) else {
        return lost(&app, "There's nothing like that to delete.").await;
    };
    let d = pages::delete_services(&org, &names).await;
    let title = d
        .as_ref()
        .map(|d| pages::st(&d["heading"]))
        .unwrap_or_else(|_| "Delete services".into());
    page(&app, "delete-services", "registry", &title, d).await
}

/// Deletes several registry services (`ikit registry rm` each) once `delete N` is typed
/// back. What workloads use is checked again here and refused, not skipped.
async fn delete_services_api(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, confirm) = (s(&b, "org"), s(&b, "confirm"));
    let picked = b["names"]
        .as_array()
        .map(|a| a.iter().filter_map(Json::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    if !name_ok(&org) {
        return bad("no such org");
    }
    let Some(names) = bulk_names(picked) else {
        return bad("pick the services to delete");
    };
    let check = match pages::delete_services(&org, &names).await {
        Ok(c) => c,
        Err(e) => return bad(format!("{e:#}")),
    };
    let blocked: Vec<String> = pages::arr(&check["blocked"])
        .iter()
        .map(|b| pages::st(&b["text"]))
        .collect();
    if !blocked.is_empty() {
        return bad(format!(
            "only services no workload uses can be deleted: {}",
            blocked.join("; ")
        ));
    }
    let deletable: Vec<String> = pages::arr(&check["deletable"])
        .iter()
        .map(pages::st)
        .collect();
    if deletable.is_empty() {
        return bad("nothing left to delete");
    }
    let word = pages::st(&check["confirmWord"]);
    if confirm != word {
        return bad(format!("type {word} to confirm"));
    }
    let steps: Vec<String> = deletable.iter().map(|n| format!("Delete {n}")).collect();
    let step_refs: Vec<&str> = steps.iter().map(String::as_str).collect();
    let job_steps = steps.clone();
    let title = format!(
        "Delete {} registry service{}",
        deletable.len(),
        if deletable.len() == 1 { "" } else { "s" }
    );
    let id = app.jobs.start(
        request_key(&("delete-services", &b)),
        &title,
        "registry",
        &step_refs,
        move |ctx| async move {
            let mut failed = Vec::new();
            for (n, step) in deletable.iter().zip(&job_steps) {
                ctx.step(step);
                if let Err(e) = ctx.ikit(&["--org", &org, "registry", "rm", n, "-y"]).await {
                    ctx.warn(format!("{n}: {e:#}"));
                    failed.push(n.clone());
                }
            }
            ctx.link("Back to Services", format!("/registry?org={org}"));
            if failed.is_empty() {
                Ok(())
            } else {
                Err(anyhow::anyhow!("couldn't delete {}", failed.join(", ")))
            }
        },
    );
    started(id)
}

/// Undoes a failed launch: backs up their databases if asked, destroys the workloads it
/// created (with their volumes) and removes them, with or without their buckets and queues.
async fn job_cleanup(
    State(app): State<Shared>,
    AxPath(id): AxPath<u64>,
    body: Option<AxJson<environment::RemoveOpts>>,
) -> Response {
    let opts = body.map(|AxJson(o)| o).unwrap_or_default();
    if let Err(e) = opts.check() {
        return bad(e);
    }
    match clean_up(&app, id, opts) {
        Ok(new) => started(new),
        Err(e) => bad(e),
    }
}

fn clean_up(app: &App, id: u64, opts: environment::RemoveOpts) -> Result<u64> {
    let Some(job) = app.jobs.get(id) else {
        bail!("no such job")
    };
    if job.status != jobs::Status::Failed {
        bail!("only a failed job is cleaned up");
    }
    if job.meta.get("cleanedBy").is_some() {
        bail!("already cleaned up");
    }
    let created = environment::created(&job);
    if created.is_empty() {
        bail!("this job created no workloads");
    }
    let jobs = app.jobs.clone();
    let backup = !opts.storage.is_empty();
    let steps: Vec<String> = backup
        .then(|| "Back up".to_string())
        .into_iter()
        .chain(created.iter().rev().map(|(_, w)| format!("Remove {w}")))
        .collect();
    let step_refs: Vec<&str> = steps.iter().map(String::as_str).collect();
    Ok(app.jobs.start(
        request_key(&("cleanup", id)),
        &format!("Undo {}", job.title),
        "cleanup",
        &step_refs,
        move |ctx| async move {
            jobs.mark_cleaned(id, ctx.id());
            // Every backup before any destroy: one that can't be taken leaves them all as
            // they were.
            if backup {
                ctx.step("Back up");
                for (org, wl) in created.iter().rev() {
                    if let Err(e) = environment::backup(&ctx, org, wl, &opts.storage).await {
                        jobs.unmark_cleaned(id);
                        return Err(e);
                    }
                }
            }
            for (org, wl) in created.iter().rev() {
                ctx.step(&format!("Remove {wl}"));
                if let Err(e) = environment::remove(&ctx, org, wl, opts.resources).await {
                    jobs.unmark_cleaned(id);
                    return Err(e);
                }
            }
            ctx.link("Workloads", "/workloads");
            Ok(())
        },
    ))
}

async fn secret_reveal(Query(q): Query<HashMap<String, String>>) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let (org, wl, svc, key) = (get("org"), get("wl"), get("svc"), get("key"));
    if ![&org, &wl, &svc].iter().all(|x| name_ok(x))
        || key.is_empty()
        || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return bad("no such secret");
    }
    let args: Vec<String> = [
        "--org", &org, "--wl", &wl, "svc", "secret", "show", &svc, &key, "--yes",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match ikit::stream(&args, &[], |_, _| {}).await {
        Ok(o) if o.ok => (
            [(header::CACHE_CONTROL, "no-store")],
            AxJson(json!({ "value": o.stdout.trim() })),
        )
            .into_response(),
        Ok(o) => bad(ikit::last_lines(&o.stderr, 2)),
        Err(e) => bad(e),
    }
}

/// A dry run of a script hook, for the workload's Hooks tab. POST: it runs the script's
/// read-only side on the target, which a read-only link may not start.
async fn hook_dry_run(AxJson(b): AxJson<Json>) -> Response {
    let get = |k: &str| b[k].as_str().unwrap_or_default().to_owned();
    match scripts::dry_run(&get("org"), &get("wl"), &get("script")).await {
        Ok(v) => AxJson(v).into_response(),
        Err(e) => bad(e),
    }
}

/// Saves a SQL file into a SQL hook that keeps its files (`ikit hook add --store`, or `hook
/// files --add` when the hook exists), then plans. The SQL goes through a private temp file,
/// never the arguments or the log.
async fn hook_sql_save(State(app): State<Shared>, AxJson(b): AxJson<Json>) -> Response {
    let (org, wl, hook, service) = (s(&b, "org"), s(&b, "wl"), s(&b, "hook"), s(&b, "service"));
    let (database, phase, file) = (s(&b, "database"), s(&b, "phase"), s(&b, "file"));
    let sql = b["sql"].as_str().unwrap_or("").to_string();
    if !name_ok(&org) || !name_ok(&wl) {
        return bad("no such workload");
    }
    if !ikit_core::is_slug(&hook) {
        return bad("the hook's name: lowercase letters, digits and -, e.g. initdb");
    }
    if !ikit_core::hook::is_script_name(&file) {
        return bad(
            "the file's name ends in .sql and uses letters, digits, ., _ and -, e.g. 001-extensions.sql",
        );
    }
    if sql.trim().is_empty() || sql.len() > 1024 * 1024 {
        return bad("give the SQL (at most 1 MiB)");
    }
    if !database.is_empty()
        && !database
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return bad("the database's name: letters, digits, _ and -");
    }
    if !["post-data", "post-apply"].contains(&phase.as_str()) {
        return bad("pick when it runs");
    }
    let hooks = ikit::json_or(&["--org", &org, "--wl", &wl, "hook", "list"], json!([])).await;
    let existing = pages::arr(&hooks)
        .into_iter()
        .find(|h| pages::st(&h["name"]) == hook);
    if let Some(h) = &existing
        && pages::arr(&h["files"]).is_empty()
    {
        return bad(format!(
            "{wl} already has a hook named {hook} that doesn't keep its files; pick another name"
        ));
    }
    if existing.is_none() && !name_ok(&service) {
        return bad("pick the database service");
    }
    let title = format!("Save {file} in hook {hook} of {wl}");
    let id = app.jobs.start(
        request_key(&("hook-sql", &org, &wl, &hook, &file, &sql)),
        &title,
        "workload",
        &["Save", "Plan"],
        move |ctx| async move {
            ctx.about(&org, &wl);
            ctx.step("Save");
            let dir = tempfile::tempdir()?;
            let path = dir.path().join(&file);
            std::fs::write(&path, &sql)?;
            let path = path.to_string_lossy().to_string();
            let mut a: Vec<&str> = vec!["--org", &org, "--wl", &wl, "hook"];
            if existing.is_some() {
                a.extend(["files", &hook, "--add", &path]);
            } else {
                a.extend([
                    "add",
                    &hook,
                    "--source",
                    &path,
                    "--store",
                    "--service",
                    &service,
                    "--phase",
                    &phase,
                ]);
                if !database.is_empty() {
                    a.extend(["--database", &database]);
                }
            }
            ctx.ikit(&a).await?;
            drop(dir);
            ctx.step("Plan");
            ctx.ikit(&["--org", &org, "--wl", &wl, "plan"]).await?;
            ctx.link(
                "Review and deploy",
                format!("/workloads/{wl}?org={org}&openTab=hooks"),
            );
            Ok(())
        },
    );
    started(id)
}

async fn css() -> impl IntoResponse {
    let css = render::Files::from_env()
        .read("console.css")
        .unwrap_or_default();
    (
        [
            (header::CONTENT_TYPE, "text/css"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        css,
    )
}

async fn version_api() -> AxJson<Json> {
    AxJson(version::current().await)
}

async fn favicon() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="7" fill="#171717"/><path d="m16 7 9 5-9 5-9-5zM7 17l9 5 9-5" fill="none" stroke="#ffffff" stroke-width="2.5" stroke-linecap="round"/></svg>"##,
    )
}

/// The console's typefaces from ui/fonts: Geist and Geist Mono (OFL), and Product Sans where someone put its files there
/// (a personal-use licence, so git-ignored and never in a release; console.css falls back
/// to the fonts after it). Served from here so pages load nothing from elsewhere. Only
/// plain `name.woff2` / `name.ttf` names.
async fn font(AxPath(file): AxPath<String>) -> Response {
    let kind = match file.rsplit_once('.') {
        Some((name, ext))
            if !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
        {
            match ext {
                "woff2" => "font/woff2",
                "ttf" => "font/ttf",
                _ => return StatusCode::NOT_FOUND.into_response(),
            }
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    match render::Files::from_env().read_bytes(&format!("fonts/{file}")) {
        Some(bytes) => (
            [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "public, max-age=86400"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn irender_asset(State(app): State<Shared>, AxPath(file): AxPath<String>) -> Response {
    app.ui.asset(&file)
}

fn router(app: Shared, shared: bool) -> Router {
    Router::new()
        .route("/", get(dashboard))
        .route("/orgs", get(orgs))
        .route("/targets", get(targets))
        .route("/registry", get(registry))
        .route("/workloads", get(workloads))
        .route("/environments", get(environments))
        .route("/environments/new", get(environment_new))
        .route("/api/environments/add", post(environment_add))
        .route("/workloads/new", get(workload_new))
        .route("/workloads/{name}", get(workload))
        .route("/workloads/{name}/plan", get(plan_page))
        .route("/workloads/{name}/edit", get(workload_edit_page))
        .route("/services/security", get(service_security_page))
        .route("/environments/security", get(env_security_page))
        .route("/api/hardening", post(hardening_action))
        .route("/secrets/new", get(secret_new))
        .route("/orgs/edit", get(org_edit_page))
        .route("/api/orgs/edit", post(org_update))
        .route("/api/orgs/backup-storage", post(org_backup_storage))
        .route("/api/orgs/remote", post(org_remote))
        .route("/orgs/secrets", get(org_secrets_page))
        .route("/api/orgs/secrets/init", post(org_secrets_init))
        .route("/api/orgs/secrets/grant", post(org_secrets_grant))
        .route("/api/orgs/secrets/revoke", post(org_secrets_revoke))
        .route("/api/orgs/secrets/forget", post(org_secrets_forget))
        .route("/api/identity/keypair", post(identity_keypair))
        .route("/registry/new", get(registry_new_page))
        .route("/registry/edit", get(registry_edit_page))
        .route("/api/values/generate", post(value_generate))
        .route("/api/registry", post(registry_create))
        .route("/api/registry/many", post(registry_create_many))
        .route("/api/catalog", get(catalog_api))
        .route("/api/catalog/tags", get(catalog_tags_api))
        .route("/api/registry/ghcr", get(registry_ghcr_api))
        .route("/api/registry/edit", post(registry_update))
        .route("/api/registry/versions", post(registry_version_add))
        .route("/api/registry/sync", post(registry_sync_add))
        .route("/api/registry/wire", post(registry_wire))
        .route("/api/registry/updates", get(registry_updates_api))
        .route("/api/registry/version", post(registry_version_set))
        .route("/api/registry/env", post(env::registry_env_save))
        .route("/api/registry/env/remove", post(env::registry_env_remove))
        .route("/api/registry/env/preview", post(env::registry_env_preview))
        .route("/api/registry/env/import", post(env::registry_env_import))
        .route("/api/registry/env/export", get(env::registry_env_export))
        .route("/services/env", get(env::service_env_page))
        .route("/api/services/env", post(env::service_env_set))
        .route("/api/services/env/preview", post(env::service_env_preview))
        .route("/api/services/env/import", post(env::service_env_import))
        .route("/api/services/env/export", get(env::service_env_export))
        .route(
            "/api/services/env/restore/preview",
            post(env::service_env_restore_preview),
        )
        .route("/api/services/env/restore", post(env::service_env_restore))
        .route("/registry/env-compare", get(env::env_compare_page))
        .route("/api/registry/pin", post(registry_version_pin))
        .route("/api/registry/pin-many", post(registry_pin_many))
        .route("/services/new", get(service_new))
        .route("/services/edit", get(service_edit_page))
        .route("/api/services", post(service_add))
        .route("/api/services/values", post(service_values))
        .route("/api/services/edit", post(service_edit))
        .route("/delete", get(delete_page))
        .route("/api/delete", post(delete_api))
        .route("/delete/services", get(delete_services_page))
        .route("/api/delete/services", post(delete_services_api))
        .route("/api/workloads", post(workload_create))
        .route("/api/workloads/values", post(workload_values))
        .route("/api/workloads/edit", post(workload_edit))
        .route("/api/workloads/draft", post(workload_draft_save))
        .route("/api/workloads/draft/delete", post(workload_draft_delete))
        .route("/api/workloads/draft/secrets", post(workload_draft_secrets))
        .route("/api/secrets", post(secret_set))
        .route("/new", get(new_page))
        .route("/stacks", get(stacks_page))
        .route("/api/expose/check", get(expose_check_api))
        .route("/api/expose", post(expose_api))
        .route("/api/routes/status", get(routes_status_api))
        .route("/credentials", get(credentials_page))
        .route("/api/credentials/rotate", post(credentials_rotate))
        .route("/targets/ports", get(ports_page))
        .route("/targets/roles", get(host_roles_page))
        .route("/api/targets/roles", post(host_roles_api))
        .route("/api/targets/ports/reserve", post(ports_reserve))
        .route("/environments/promote", get(promote_page))
        .route("/api/promote", post(promote_api))
        .route("/stacks/save", get(stack_save_page))
        .route("/api/stacks/save", post(stack_save))
        .route("/stacks/{id}", get(stack_page))
        .route("/stacks/{id}/view", get(stack_view_page))
        .route("/api/stacks/delete", post(stack_delete))
        .route("/api/stacks/check", post(stack_check))
        .route("/api/stacks/launch", post(stack_launch))
        .route("/connect/{wl}", get(connect_page))
        .route("/logs/{wl}/{svc}", get(logs_page))
        .route("/api/overview", get(overview_api))
        .route("/api/ask", post(ask_api))
        .route("/api/ready", get(ready_api))
        .route("/api/environments", post(environment_create))
        .route("/api/servers", post(server_add))
        .route("/api/connect", post(connect_api))
        .route("/api/logs/{wl}/{svc}", get(logs_api))
        .route("/api/jobs/{id}/stop", post(job_stop))
        .route("/api/jobs/{id}/retry", post(job_retry))
        .route("/runbooks", get(runbooks_page))
        .route("/runbooks/{name}", get(runbook_page))
        .route("/api/runbooks", post(runbook_api))
        .route("/timeline", get(timeline_page))
        .route("/access", get(access_page))
        .route("/api/access", post(access_create))
        .route("/api/access/revoke", post(access_revoke))
        .route("/alerts", get(alerts_page))
        .route("/api/alerts", post(alerts_api))
        .route("/ops", get(ops_page))
        .route("/ops/logs", get(ops_logs_page))
        .route("/api/ops", post(ops_api))
        .route("/manage", get(manage_index))
        .route("/manage/{id}", get(manage_page))
        .route("/api/manage", post(manage_api))
        .route(
            "/scripts",
            get(|| async { axum::response::Redirect::to("/manage/scripts") }),
        )
        .route(
            "/backups",
            get(|| async { axum::response::Redirect::to("/manage/backups") }),
        )
        .route("/scripts/edit", get(script_edit_page))
        .route("/api/scripts", post(script_save))
        .route("/console.css", get(css))
        .route("/_samples/{name}", get(sample_page))
        .route("/launch", get(launch_page))
        .route("/jobs", get(jobs_page))
        .route("/jobs/{id}", get(job_page))
        .route("/api/version", get(version_api))
        .route("/favicon.svg", get(favicon))
        .route("/fonts/{file}", get(font))
        .route("/irender/{file}", get(irender_asset))
        .route("/api/jobs/{id}", get(job_api))
        .route("/api/secret", get(secret_reveal))
        .route("/api/hooks/dry-run", post(hook_dry_run))
        .route("/api/hooks/sql", post(hook_sql_save))
        .route("/api/orgs", post(org_create))
        .route("/api/orgs/use", post(org_use))
        .route("/api/targets", post(target_attach))
        .route("/api/targets/test", post(target_test))
        .route("/api/targets/edge", post(target_edge))
        .route("/api/registry/import", post(registry_import))
        .route("/api/workloads/action", post(workload_action))
        .route("/api/ports", post(ports_action))
        .route("/api/workloads/first-login", post(first_login_save))
        .route("/api/jobs/{id}/cleanup", post(job_cleanup))
        .route("/orgs/new", get(org_new))
        .route("/targets/new", get(target_new))
        .route("/registry/import", get(registry_import_page))
        .route("/activity", get(jobs_page))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state((app.clone(), shared), guard))
        .with_state(app)
}

/// The token: IKIT_CONSOLE_TOKEN, else the one kept in `~/.ikit-console/token` (made on
/// first start, owner-only), so a signed-in browser stays signed in across restarts.
fn load_token() -> Result<Option<String>> {
    if std::env::var("IKIT_CONSOLE_AUTH").is_ok_and(|v| v == "off") {
        return Ok(None);
    }
    if let Ok(t) = std::env::var("IKIT_CONSOLE_TOKEN") {
        if t.len() < 16 {
            bail!("IKIT_CONSOLE_TOKEN must be at least 16 characters");
        }
        return Ok(Some(t));
    }
    let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
        .join(".ikit-console");
    let file = dir.join("token");
    if let Ok(t) = std::fs::read_to_string(&file) {
        let t = t.trim().to_string();
        if t.len() >= 16 {
            return Ok(Some(t));
        }
    }
    std::fs::create_dir_all(&dir)?;
    let t = new_token()?;
    std::fs::write(&file, &t)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(Some(t))
}

/// First Ctrl-C (or SIGTERM): stop starting jobs, let the running ones finish, then stop.
/// A second one stops at once (a running ikit call is then cut off).
async fn shutdown(jobs: Jobs) {
    let signal = || async {
        let ctrl_c = tokio::signal::ctrl_c();
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {} }
    };
    signal().await;
    jobs.drain();
    let running = jobs.running();
    if running == 0 {
        return;
    }
    tracing::warn!(
        "stopping: waiting for {running} running job(s) to finish (Ctrl-C again to stop now)"
    );
    let wait = async {
        while jobs.running() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    };
    tokio::select! {
        _ = wait => tracing::info!("jobs finished"),
        _ = signal() => tracing::warn!("stopping now; running jobs are cut off"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ikit_console=info".into()),
        )
        .init();
    let ui = render::Ui::load()?;
    if std::env::args().nth(1).as_deref() == Some("check") {
        let ok = ui.check();
        std::process::exit(if ok { 0 } else { 1 });
    }
    let addr: std::net::SocketAddr = std::env::var("IKIT_CONSOLE_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:7700".into())
        .parse()?;
    if !addr.ip().is_loopback() {
        bail!(
            "IKIT_CONSOLE_ADDR must be a loopback address: the console runs ikit with your credentials"
        );
    }
    let token = load_token()?;
    let share = access::share_addr()?;
    if share.is_some() && token.is_none() {
        bail!("IKIT_CONSOLE_SHARE_ADDR needs sign-in on (unset IKIT_CONSOLE_AUTH=off)");
    }
    let jobs = Jobs::load();
    let watch = watch::Watch::load();
    watch.spawn();
    {
        // A job that ended changed something: look again.
        let (jobs, watch) = (jobs.clone(), watch.clone());
        tokio::spawn(async move {
            loop {
                jobs.ended.notified().await;
                watch.refresh();
            }
        });
    }
    let alert_log = alerts::Log::default();
    alerts::spawn(watch.clone(), alert_log.clone());
    let app = Arc::new(App {
        jobs: jobs.clone(),
        ui,
        port: addr.port(),
        token: token.clone(),
        alerts: alert_log,
        share,
        watch,
        news: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(
        "ikit: {}, home: {}",
        ikit::bin(),
        ikit::home().unwrap_or_else(|| "~/.ikit".into())
    );
    match &token {
        Some(t) => println!(
            "\n  ikit console: http://{addr}/?token={t}\n  (open this link once; it signs the browser in)\n"
        ),
        None => {
            println!("\n  ikit console: http://{addr}/  (sign-in off: IKIT_CONSOLE_AUTH=off)\n")
        }
    }
    if let Some(a) = share {
        let l = tokio::net::TcpListener::bind(a).await?;
        println!("  read-only links also work at http://{a}/ (make them on Access)\n");
        let r = router(app.clone(), true);
        tokio::spawn(async move {
            if let Err(e) = axum::serve(l, r).await {
                tracing::error!("share listener: {e}");
            }
        });
    }
    axum::serve(listener, router(app, false))
        .with_graceful_shutdown(shutdown(jobs))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{slug_name, slug_ok};

    mod edit_changes {
        use super::super::{ValueChange, edit_changes};
        use serde_json::{Value as Json, json};

        fn need(svc: &str, key: &str, extra: Json) -> Json {
            let mut n = json!({ "service": svc, "key": key, "secret": false, "optional": false, "default": "", "auto": "" });
            for (k, v) in extra.as_object().unwrap() {
                n[k] = v.clone();
            }
            n
        }
        fn kept(s: &str) -> bool {
            s == "app"
        }

        #[test]
        fn unchanged_values_and_links_change_nothing() {
            let needs = [
                need("app", "WEB", json!({ "current": "https://a" })),
                need(
                    "app",
                    "HAWK_URL",
                    json!({ "current": "template:{{service:hawk.internal_url}}" }),
                ),
                need(
                    "app",
                    "LEVEL",
                    json!({ "optional": true, "default": "info", "current": null }),
                ),
                need(
                    "app",
                    "TOKEN",
                    json!({ "secret": true, "keep": true, "optional": true, "current": null }),
                ),
            ];
            let b = json!({ "v0": "https://a", "v1": "template:{{service:hawk.internal_url}}", "v2": "info", "v3": "" });
            let (added, changes) = edit_changes(&needs, &b, &kept).unwrap();
            assert!(added.is_empty());
            assert!(changes.is_empty(), "{changes:?}");
        }

        #[test]
        fn only_changes_are_sent() {
            let needs = [
                need("app", "WEB", json!({ "current": "https://a" })),
                need(
                    "app",
                    "LEVEL",
                    json!({ "optional": true, "default": "info", "current": "debug" }),
                ),
                need(
                    "app",
                    "TOKEN",
                    json!({ "secret": true, "keep": true, "optional": true, "current": null }),
                ),
                need(
                    "app",
                    "MODE",
                    json!({ "optional": true, "default": "x", "current": null }),
                ),
            ];
            let b = json!({ "v0": "https://b", "v1": "", "v2": "s3cret", "v3": "y" });
            let (_, changes) = edit_changes(&needs, &b, &kept).unwrap();
            assert_eq!(
                changes,
                vec![
                    ValueChange::Plain("app".into(), "WEB".into(), "https://b".into()),
                    ValueChange::Unset("app".into(), "LEVEL".into()),
                    ValueChange::Secret("app".into(), "TOKEN".into(), "s3cret".into()),
                    ValueChange::Plain("app".into(), "MODE".into(), "y".into()),
                ]
            );
        }

        #[test]
        fn a_slot_not_sent_is_left_alone() {
            let needs = [need("app", "WEB", json!({ "current": "https://a" }))];
            let (_, changes) = edit_changes(&needs, &json!({}), &kept).unwrap();
            assert!(changes.is_empty());
        }

        #[test]
        fn a_new_service_needs_its_secrets() {
            let needs = [need("new", "KEY", json!({ "secret": true }))];
            assert!(edit_changes(&needs, &json!({ "v0": "" }), &kept).is_err());
            let (added, changes) = edit_changes(&needs, &json!({ "v0": "k" }), &kept).unwrap();
            assert_eq!(added, vec![("new".into(), "KEY".into(), "k".into(), true)]);
            assert!(changes.is_empty());
        }
    }

    #[test]
    fn spaces_become_dashes() {
        assert_eq!(slug_name("  My Server  2 "), "my-server-2");
        assert_eq!(slug_name("acme"), "acme");
        assert!(slug_ok(&slug_name("Test Dec 2")));
        assert!(!slug_ok(&slug_name("my_server")));
    }

    #[test]
    fn org_names_are_slugs_like_ikit_takes() {
        for ok in ["acme", "acme-2", "9lives", "wl-acme"] {
            assert!(slug_ok(ok), "{ok}");
        }
        for bad in [
            "acme_corp",
            "Acme",
            "acme corp",
            "acme.io",
            "-acme",
            "acme-",
            "",
        ] {
            assert!(!slug_ok(bad), "{bad}");
        }
    }
}
