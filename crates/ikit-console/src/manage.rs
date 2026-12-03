//! Manage: the `ikit` commands that have no page of their own, as sections described in
//! `ui/tools.yaml`. A section lists rows with
//! `ikit … -o json`; its actions build an argument list from a template and the answers
//! to their inputs, and run as jobs. Arguments are a list (no shell), user values never
//! stand alone where they could read as a flag, and secrets go in environment variables.

use crate::jobs::Jobs;
use crate::{ikit, pages, render};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Deserialize)]
struct Catalog {
    sections: Vec<Section>,
}

#[derive(Deserialize, Clone)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub group: String,
    /// `home` (no org), `org`, or `wl` (an org's workload).
    pub scope: String,
    #[serde(default)]
    pub hint: String,
    pub list: Vec<String>,
    pub rows: String,
    pub key: String,
    pub columns: Vec<[String; 2]>,
    #[serde(default)]
    pub actions: Vec<Action>,
}

#[derive(Deserialize, Clone)]
pub struct Action {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub row: bool,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub steps: Vec<StepDef>,
    #[serde(default)]
    pub inputs: Vec<Input>,
    pub confirm: Option<String>,
    /// `row` or `wl`: that name must be typed back.
    pub typed: Option<String>,
    #[serde(default)]
    pub danger: bool,
    pub href: Option<String>,
    pub title: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct StepDef {
    pub label: String,
    pub args: Vec<String>,
    /// Skipped when this switch is on.
    pub unless: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct Input {
    pub name: String,
    pub label: String,
    #[serde(default = "text_kind")]
    pub kind: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub options: Vec<Choice>,
    pub source: Option<String>,
    pub default: Option<Json>,
    pub env: Option<String>,
    pub ext: Option<String>,
    /// Required once this other input (a switch, or any field) is set.
    pub needed_with: Option<String>,
    /// For a select with a `source`: what its blank choice says when the source has nothing.
    pub empty: Option<String>,
}

fn text_kind() -> String {
    "text".into()
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
pub enum Choice {
    Plain(String),
    Labelled { value: String, label: String },
}

/// Inputs on one form: kept in the page's state as `in0`…, so one dialog serves them all.
pub const MAX_INPUTS: usize = 10;

fn catalog() -> Result<Vec<Section>> {
    let text = render::Files::from_env().read("tools.yaml")?;
    let c: Catalog = serde_yaml_ng::from_str(&text).context("ui/tools.yaml")?;
    for s in &c.sections {
        for a in &s.actions {
            if a.inputs.len() > MAX_INPUTS {
                bail!(
                    "ui/tools.yaml: {}.{} has more than {MAX_INPUTS} inputs",
                    s.id,
                    a.id
                );
            }
            for i in &a.inputs {
                if let Some(o) = &i.needed_with
                    && !a.inputs.iter().any(|x| &x.name == o)
                {
                    bail!(
                        "ui/tools.yaml: {}.{}: {} is needed_with {o}, which isn't an input",
                        s.id,
                        a.id,
                        i.name
                    );
                }
            }
        }
    }
    Ok(c.sections)
}

pub fn section(id: &str) -> Result<Section> {
    catalog()?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| anyhow!("not found: no section {id}"))
}

/// The value at a dotted path; `a[].b` maps over a list.
fn lookup(v: &Json, path: &str) -> Json {
    if path.is_empty() {
        return v.clone();
    }
    let (head, rest) = path.split_once('.').unwrap_or((path, ""));
    if let Some(name) = head.strip_suffix("[]") {
        return match v.get(name) {
            Some(Json::Array(items)) => {
                Json::Array(items.iter().map(|i| lookup(i, rest)).collect())
            }
            _ => Json::Null,
        };
    }
    match v.get(head) {
        Some(next) => lookup(next, rest),
        None => Json::Null,
    }
}

/// A cell's text.
fn text(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => s.clone(),
        Json::Bool(b) => if *b { "yes" } else { "no" }.into(),
        Json::Number(n) => n.to_string(),
        Json::Array(a) => a
            .iter()
            .map(text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Json::Object(m) if m.contains_key("name") => text(&m["name"]),
        Json::Object(m) => m
            .iter()
            .map(|(k, v)| format!("{k}={}", text(v)))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Long cells are cut, so the table (and its ⋯ menu) fits; Show has the whole value.
fn clip(s: &str, n: usize) -> String {
    match s.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

fn array(v: Json) -> Vec<Json> {
    match v {
        Json::Array(a) => a,
        Json::Null => vec![],
        other => vec![other],
    }
}

/// The list command's answer as rows (objects).
fn rows(kind: &str, v: Json) -> Vec<Json> {
    match kind {
        // A list of names: each as `{ name }`.
        "strings" => array(v)
            .into_iter()
            .map(|n| json!({ "name": n }))
            .collect(),
        "groups" => match v {
            Json::Object(m) => m
                .into_iter()
                .map(|(group, services)| json!({ "group": group, "services": services }))
                .collect(),
            other => array(other),
        },
        "routes" => {
            let mut out: Vec<Json> = array(v.get("routes").cloned().unwrap_or(Json::Null))
                .into_iter()
                .map(|mut r| {
                    r["_key"] = json!(format!("{}{}", text(&r["host"]), text(&r["path"])));
                    r
                })
                .collect();
            for r in array(v.get("redirects").cloned().unwrap_or(Json::Null)) {
                out.push(json!({
                    "_key": r["host"], "host": r["host"],
                    "service": format!("→ {}", text(&r["to"])), "tls": r["tls"],
                }));
            }
            out
        }
        // `res list -o json` is flat (the resource's own fields, plus `bound_to` and `used_by`).
        "resources" => array(v)
            .into_iter()
            .map(|mut r| {
                r["_key"] = json!(format!("{}.{}", text(&r["service"]), text(&r["name"])));
                // As the CLI's table: the resource's backend, else the env's binding.
                r["_backend"] = json!(match (text(&r["backend"]), text(&r["bound_to"])) {
                    (b, _) if !b.is_empty() => b,
                    (_, b) if !b.is_empty() => format!("{b} (env binding)"),
                    _ => "none bound".to_owned(),
                });
                // One put on another backend since: still there, no longer what the address means.
                if !r["replaced_by"].is_null() {
                    r["status"] = json!(format!("{}, replaced", text(&r["status"])));
                }
                r
            })
            .collect(),
        "links" => {
            let mut out = Vec::new();
            for w in array(v.get("links_to").cloned().unwrap_or(Json::Null)) {
                out.push(json!({ "workload": w, "direction": "Reaches it" }));
            }
            for w in array(v.get("linked_from").cloned().unwrap_or(Json::Null)) {
                out.push(json!({ "workload": w, "direction": "Reached from it" }));
            }
            out
        }
        k => match k.strip_prefix("field:") {
            Some(f) => array(v.get(f).cloned().unwrap_or(Json::Null)),
            None => array(v),
        },
    }
}

/// Options for a `select` input with a `source`, as `{ value, label }`.
async fn source(name: &str, org: &str, wl: &str) -> Vec<Json> {
    let o = ["--org", org];
    let w = ["--org", org, "--wl", wl];
    // `profiles:<kind>`: only that kind's profiles, e.g. `profiles:aws`.
    if let Some(kind) = name.strip_prefix("profiles:") {
        return array(ikit::json_or(&[&o[..], &["profile", "list"]].concat(), json!([])).await)
            .iter()
            .filter(|p| text(&p["kind"]) == kind)
            .map(|p| json!({ "value": p["name"], "label": p["name"] }))
            .collect();
    }
    let (args, field): (Vec<&str>, &str) = match name {
        "workloads" => ([&o[..], &["wl", "list"]].concat(), "name"),
        "targets" => ([&o[..], &["target", "list"]].concat(), "name"),
        "storages" => ([&o[..], &["storage", "list"]].concat(), "name"),
        "profiles" => ([&o[..], &["profile", "list"]].concat(), "name"),
        "scripts" => ([&o[..], &["script", "list"]].concat(), "name"),
        "networks" => ([&o[..], &["net", "zt", "list"]].concat(), "name"),
        "registry" => ([&o[..], &["registry", "list"]].concat(), "name"),
        "services" if !wl.is_empty() => ([&w[..], &["svc", "list"]].concat(), "name"),
        "hooks" if !wl.is_empty() => ([&w[..], &["hook", "list"]].concat(), "name"),
        "groups" if !wl.is_empty() => {
            let v = ikit::json_or(&[&w[..], &["sg", "list"]].concat(), json!({})).await;
            return v
                .as_object()
                .map(|m| {
                    m.keys()
                        .map(|k| json!({ "value": k, "label": k }))
                        .collect()
                })
                .unwrap_or_default();
        }
        "envs" => {
            let v = ikit::json_or(&["org", "show", org], Json::Null).await;
            return array(v["envs"].clone())
                .iter()
                .map(|e| json!({ "value": e, "label": e }))
                .collect();
        }
        "backends" => {
            let v = ikit::json_or(&[&o[..], &["res", "backend", "list"]].concat(), json!({})).await;
            return array(v["backends"].clone())
                .iter()
                .map(|b| json!({ "value": b["name"], "label": format!("{} ({})", text(&b["name"]), text(&b["api"])) }))
                .collect();
        }
        _ => return vec![],
    };
    array(ikit::json_or(&args, json!([])).await)
        .iter()
        .map(|r| {
            let v = text(&r[field]);
            json!({ "value": v, "label": v })
        })
        .collect()
}

/// The blank choice ahead of a sourced select's options: for an optional one, or to say
/// (with `empty`) that the source has nothing yet.
fn blank_choice(i: &Input, found: &[Json]) -> Option<Json> {
    if i.required && !found.is_empty() {
        return None;
    }
    let label = match &i.empty {
        Some(e) if found.is_empty() => format!("— {e}"),
        _ => "—".into(),
    };
    Some(json!({ "value": "", "label": label }))
}

/// The page's data: the section, its rows, its actions and the forms they need.
pub async fn page(id: &str, wanted_org: Option<&str>, wanted_wl: Option<&str>) -> Result<Json> {
    let all = catalog()?;
    let sec = all
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or_else(|| anyhow!("not found: no section {id}"))?;
    let nav: Vec<Json> = all
        .iter()
        .map(|s| json!({ "id": s.id, "title": s.title, "group": s.group, "on": s.id == sec.id }))
        .collect();
    let orgs = pages::orgs_list().await?;
    let org = if sec.scope == "home" {
        pages::pick_org(&orgs, wanted_org).unwrap_or_default()
    } else {
        pages::pick_org(&orgs, wanted_org)
            .ok_or_else(|| anyhow!("no org yet: create one on the Orgs page"))?
    };
    let wls: Vec<String> = if sec.scope == "wl" {
        array(ikit::json_or(&["--org", &org, "wl", "list"], json!([])).await)
            .iter()
            .map(|w| text(&w["name"]))
            .collect()
    } else {
        vec![]
    };
    let wl = match wanted_wl {
        Some(w) if wls.iter().any(|x| x == w) => w.to_string(),
        _ => wls.first().cloned().unwrap_or_default(),
    };
    let mut base: Vec<String> = Vec::new();
    if sec.scope != "home" {
        base.extend(["--org".into(), org.clone()]);
    }
    if sec.scope == "wl" {
        base.extend(["--wl".into(), wl.clone()]);
    }
    let (list, list_error) = if sec.scope == "wl" && wl.is_empty() {
        (vec![], String::new())
    } else {
        let mut args: Vec<&str> = base.iter().map(String::as_str).collect();
        args.extend(sec.list.iter().map(String::as_str));
        match ikit::json(&args).await {
            Ok(v) => (rows(&sec.rows, v), String::new()),
            Err(e) => (vec![], format!("{e:#}")),
        }
    };
    let cols = sec.columns.len().min(7);
    let table: Vec<Json> = list
        .iter()
        .map(|r| {
            let mut m = Map::new();
            m.insert("_key".into(), json!(text(&lookup(r, &sec.key))));
            for (i, [_, path]) in sec.columns.iter().take(cols).enumerate() {
                m.insert(format!("c{i}"), json!(clip(&text(&lookup(r, path)), 90)));
            }
            // Fields row actions read ({row.kind}, …), sent back when one runs.
            m.insert("_row".into(), r.clone());
            Json::Object(m)
        })
        .collect();
    // Option lists, each read once.
    let mut sources: HashMap<String, Vec<Json>> = HashMap::new();
    for a in &sec.actions {
        for i in &a.inputs {
            if let Some(s) = &i.source
                && !sources.contains_key(s)
            {
                sources.insert(s.clone(), source(s, &org, &wl).await);
            }
        }
    }
    let view = |a: &Action| -> Json {
        let inputs: Vec<Json> = a
            .inputs
            .iter()
            .map(|i| {
                let mut options: Vec<Json> = i
                    .options
                    .iter()
                    .map(|c| match c {
                        Choice::Plain(v) if v.is_empty() => json!({ "value": "", "label": "—" }),
                        Choice::Plain(v) => json!({ "value": v, "label": v }),
                        Choice::Labelled { value, label } => {
                            json!({ "value": value, "label": label })
                        }
                    })
                    .collect();
                if let Some(s) = &i.source {
                    let found = sources.get(s).cloned().unwrap_or_default();
                    options.extend(blank_choice(i, &found));
                    options.extend(found);
                }
                let default = match (&i.default, i.kind.as_str()) {
                    (Some(d), _) => d.clone(),
                    (None, "switch") => json!(false),
                    (None, "select") if i.required => options
                        .first()
                        .map(|o| o["value"].clone())
                        .unwrap_or(json!("")),
                    _ => json!(""),
                };
                json!({
                    "name": i.name, "label": i.label, "kind": i.kind, "required": i.required,
                    "placeholder": i.placeholder, "help": i.help, "options": options,
                    "default": default,
                })
            })
            .collect();
        let mut defaults: Vec<Json> = inputs.iter().map(|i| i["default"].clone()).collect();
        defaults.resize(MAX_INPUTS, json!(""));
        json!({
            "id": a.id, "label": a.label, "danger": a.danger, "count": inputs.len(), "inputs": inputs,
            "defaults": defaults,
            "confirm": a.confirm.clone().unwrap_or_default(),
            "typed": a.typed.clone().unwrap_or_default(),
            // `{row}` is filled in by the page, per row.
            "href": a.href.clone().unwrap_or_default().replace("{org}", &org).replace("{wl}", &wl).replace("{row}", "__ROW__"),
            // No form: it runs as soon as it's picked.
            "direct": a.inputs.is_empty() && a.confirm.is_none() && a.typed.is_none() && a.href.is_none(),
        })
    };
    let row_actions: Vec<Json> = sec.actions.iter().filter(|a| a.row).map(view).collect();
    let page_actions: Vec<Json> = sec.actions.iter().filter(|a| !a.row).map(view).collect();
    let columns: Vec<Json> = sec
        .columns
        .iter()
        .take(cols)
        .enumerate()
        .map(|(i, [label, _])| json!({ "field": format!("c{i}"), "label": label }))
        .collect();
    let mut colv = vec![json!(""); 7];
    for (i, [label, _]) in sec.columns.iter().take(cols).enumerate() {
        colv[i] = json!(label);
    }
    Ok(json!({
        "org": org,
        "orgOptions": pages::org_options(&orgs),
        "wl": wl,
        "wlOptions": wls.iter().map(|w| json!({ "value": w, "label": w })).collect::<Vec<_>>(),
        "crumbs": [
            { "label": "Manage", "href": "/manage" },
            { "label": sec.group },
            { "label": sec.title },
        ],
        "section": { "id": sec.id, "title": sec.title, "hint": sec.hint, "scope": sec.scope, "group": sec.group },
        "sections": nav,
        "columns": columns,
        "colCount": cols,
        "cols": colv,
        "rows": table,
        "rowActions": row_actions,
        "pageActions": page_actions,
        "listError": list_error,
        "needWl": sec.scope == "wl" && wl.is_empty(),
    }))
}

/// Search entries: one per section, with its actions' names as keywords.
pub fn nav() -> Json {
    let all = catalog().unwrap_or_default();
    json!(all
        .iter()
        .map(|s| json!({
            "title": format!("{} · {}", s.group, s.title),
            "href": format!("/manage/{}", s.id),
            "keywords": s.actions.iter().map(|a| a.label.trim_end_matches('…').to_lowercase()).collect::<Vec<_>>().join(" "),
        }))
        .collect::<Vec<_>>())
}

/// The Manage index: every section, by group.
pub async fn index() -> Result<Json> {
    let all = catalog()?;
    let mut groups: Vec<(String, Vec<Json>)> = Vec::new();
    for s in &all {
        let item = json!({
            "id": s.id, "title": s.title, "hint": s.hint,
            "scope": match s.scope.as_str() { "wl" => "Per workload", "home" => "Every org", _ => "Per org" },
            "count": s.actions.len(),
        });
        match groups.iter_mut().find(|(g, _)| *g == s.group) {
            Some((_, items)) => items.push(item),
            None => groups.push((s.group.clone(), vec![item])),
        }
    }
    let org = pages::current_org().await;
    Ok(json!({
        "org": org,
        "groups": groups.into_iter().map(|(g, items)| json!({ "title": g, "items": items })).collect::<Vec<_>>(),
    }))
}

/// A request to run one action.
#[derive(Deserialize, serde::Serialize)]
pub struct Run {
    pub section: String,
    pub action: String,
    #[serde(default)]
    pub org: String,
    #[serde(default)]
    pub wl: String,
    /// The row's key and fields, for row actions.
    #[serde(default)]
    pub row: Json,
    /// Answers, in the order of the action's inputs.
    #[serde(default)]
    pub values: Vec<Json>,
    #[serde(default)]
    pub typed: String,
}

/// An answer: text, a list of items, or a switch.
#[derive(Clone, Debug)]
enum Val {
    One(String),
    Many(Vec<String>),
    Flag(bool),
}

impl Val {
    fn empty(&self) -> bool {
        match self {
            Val::One(s) => s.is_empty(),
            Val::Many(v) => v.is_empty(),
            Val::Flag(b) => !b,
        }
    }
    fn one(&self) -> String {
        match self {
            Val::One(s) => s.clone(),
            Val::Many(v) => v.join(","),
            Val::Flag(b) => b.to_string(),
        }
    }
    fn many(&self) -> Vec<String> {
        match self {
            Val::One(s) if s.is_empty() => vec![],
            Val::One(s) => vec![s.clone()],
            Val::Many(v) => v.clone(),
            Val::Flag(_) => vec![],
        }
    }
}

/// What the templates read: the row, the org and workload, the answers.
struct Vals {
    org: String,
    wl: String,
    key: String,
    row: Json,
    input: HashMap<String, Val>,
}

impl Vals {
    /// `row`, `row.a.b`, `org`, `wl` or an input. The bool: whether a person typed it.
    fn get(&self, name: &str) -> (Val, bool) {
        match name {
            "row" => (Val::One(self.key.clone()), false),
            "org" => (Val::One(self.org.clone()), false),
            "wl" => (Val::One(self.wl.clone()), false),
            n if n.starts_with("row.") => {
                let v = lookup(&self.row, &n[4..]);
                match v {
                    Json::Array(a) => (Val::Many(a.iter().map(text).collect()), false),
                    other => (Val::One(text(&other)), false),
                }
            }
            n => (
                self.input
                    .get(n)
                    .cloned()
                    .unwrap_or(Val::One(String::new())),
                true,
            ),
        }
    }

    /// `{name}`s in a text replaced (confirm questions, titles, env var names).
    fn fill(&self, t: &str) -> String {
        let mut out = String::new();
        let mut rest = t;
        while let Some(i) = rest.find('{') {
            out.push_str(&rest[..i]);
            let Some(j) = rest[i..].find('}') else {
                out.push_str(&rest[i..]);
                return out;
            };
            out.push_str(&self.get(&rest[i + 1..i + j]).0.one());
            rest = &rest[i + j + 1..];
        }
        out.push_str(rest);
        out
    }
}

/// A refusal about one of the form's inputs, so the dialog can show it on that field.
#[derive(Debug)]
pub struct FieldError {
    /// The input's name in tools.yaml.
    pub name: String,
    /// Its place on the form (`in0`…), filled in by [`start`].
    pub index: Option<usize>,
    pub msg: String,
}

impl std::fmt::Display for FieldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for FieldError {}

/// Ties an error to input `name`.
fn on_field(name: &str, e: impl std::fmt::Display) -> anyhow::Error {
    FieldError {
        name: name.to_string(),
        index: None,
        msg: e.to_string(),
    }
    .into()
}

fn no_dash(v: &str, what: &str) -> Result<()> {
    if v.starts_with('-') {
        bail!("{what} can't start with '-'");
    }
    if v.chars().any(|c| c.is_control() && c != '\t') {
        bail!("{what} has a control character");
    }
    Ok(())
}

/// Builds one argument list from a template (see `ui/tools.yaml`).
fn build(template: &[String], v: &Vals, labels: &HashMap<String, String>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut after_dashes = false;
    let label = |n: &str| labels.get(n).cloned().unwrap_or_else(|| n.to_string());
    for t in template {
        if t == "--" {
            after_dashes = true;
            out.push(t.clone());
            continue;
        }
        if let Some((flag, name)) = t.split_once("?{") {
            let name = name.trim_end_matches('}');
            if !v.get(name).0.empty() {
                out.push(flag.to_string());
            }
        } else if let Some((flag, name)) = t.split_once("*={") {
            let name = name.trim_end_matches('}');
            for item in v.get(name).0.many() {
                no_control(&item, &label(name)).map_err(|e| on_field(name, e))?;
                out.push(format!("{flag}={item}"));
            }
        } else if let Some((flag, name)) = t.split_once("={") {
            let name = name.trim_end_matches('}');
            let (val, _) = v.get(name);
            let s = val.one();
            if !s.is_empty() {
                no_control(&s, &label(name)).map_err(|e| on_field(name, e))?;
                out.push(format!("{flag}={s}"));
            }
        } else if let Some(inner) = t.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            let (name, mode) = match inner.as_bytes().last() {
                Some(b'*') => (&inner[..inner.len() - 1], '*'),
                Some(b'?') => (&inner[..inner.len() - 1], '?'),
                _ => (inner, '='),
            };
            let (val, typed) = v.get(name);
            let items = if mode == '*' {
                val.many()
            } else {
                vec![val.one()]
            };
            for s in items {
                if s.is_empty() {
                    if mode == '=' {
                        return Err(on_field(name, format!("{} is needed", label(name))));
                    }
                    continue;
                }
                if typed && !after_dashes {
                    no_dash(&s, &label(name))
                } else {
                    no_control(&s, &label(name))
                }
                .map_err(|e| on_field(name, e))?;
                out.push(s);
            }
        } else if t.contains('{') {
            bail!("ui/tools.yaml: can't read the argument {t}");
        } else {
            out.push(t.clone());
        }
    }
    // A trailing `--` with nothing after it is noise.
    if out.last().is_some_and(|a| a == "--") {
        out.pop();
    }
    // `--wl=x` before the subcommand reads better (and logs right) as two arguments.
    let mut split = Vec::new();
    for a in out {
        match a.strip_prefix("--wl=") {
            Some(w) if !w.is_empty() => {
                split.push("--wl".to_string());
                split.push(w.to_string());
            }
            _ => split.push(a),
        }
    }
    Ok(split)
}

fn no_control(v: &str, what: &str) -> Result<()> {
    if v.chars().any(|c| c.is_control() && c != '\t') {
        bail!("{what} has a control character");
    }
    Ok(())
}

fn lines(s: &str) -> Vec<String> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn env_name(t: &str) -> String {
    t.to_ascii_uppercase().replace(['-', '.'], "_")
}

/// Private files for `textfile` answers, removed when the job ends.
fn scratch_dir(job: u64) -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
        .join(".ikit-console/tmp")
        .join(format!("job-{job}"));
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let parent = dir.parent().expect("has a parent");
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

pub fn write_private(path: &std::path::Path, body: &str) -> Result<()> {
    std::fs::write(path, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Inputs needed only together with another one (`needed_with`): refused before the job
/// starts rather than by ikit once it runs.
fn check_needed_with(inputs: &[Input], input: &HashMap<String, Val>) -> Result<()> {
    for i in inputs {
        let Some(other) = &i.needed_with else {
            continue;
        };
        let set = |n: &str| input.get(n).is_some_and(|v| !v.empty());
        if set(other) && !set(&i.name) {
            let with = inputs
                .iter()
                .find(|x| &x.name == other)
                .map_or(other.as_str(), |x| &x.label);
            return Err(on_field(
                &i.name,
                format!("{} is needed with {with}", i.label),
            ));
        }
    }
    Ok(())
}

/// Checks a request and starts its job; the job's id. A refusal about one input comes back
/// as a [`FieldError`] with its place on the form.
pub fn start(jobs: &Jobs, key: u64, req: Run) -> Result<u64> {
    let (section_id, action_id) = (req.section.clone(), req.action.clone());
    start_checked(jobs, key, req).map_err(|e| place_field(e, &section_id, &action_id))
}

/// Fills in a [`FieldError`]'s place on the form of `section`'s `action`.
fn place_field(e: anyhow::Error, section_id: &str, action_id: &str) -> anyhow::Error {
    match e.downcast::<FieldError>() {
        Ok(mut f) => {
            f.index = section(section_id).ok().and_then(|s| {
                s.actions
                    .iter()
                    .find(|a| a.id == action_id)
                    .and_then(|a| a.inputs.iter().position(|i| i.name == f.name))
            });
            f.into()
        }
        Err(e) => e,
    }
}

fn start_checked(jobs: &Jobs, key: u64, req: Run) -> Result<u64> {
    let sec = section(&req.section)?;
    let act = sec
        .actions
        .iter()
        .find(|a| a.id == req.action)
        .cloned()
        .ok_or_else(|| anyhow!("no action {} in {}", req.action, sec.title))?;
    if act.href.is_some() {
        bail!("{} is a link", act.label);
    }
    if sec.scope != "home" && !name_ok(&req.org) {
        bail!("pick an org");
    }
    if sec.scope == "wl" && !name_ok(&req.wl) {
        bail!("pick a workload");
    }
    let row_key = match &req.row {
        Json::Object(m) => text(m.get("_key").unwrap_or(&Json::Null)),
        _ => String::new(),
    };
    if act.row {
        if row_key.is_empty() {
            bail!("pick a row");
        }
        // Row keys come from ikit's own lists, but the request could say anything.
        no_dash(&row_key, "the row")?;
    }
    let row = req.row.get("_row").cloned().unwrap_or(Json::Null);
    // Answers, by input name.
    let mut input = HashMap::new();
    let mut labels = HashMap::new();
    let mut env: Vec<(String, String)> = Vec::new();
    let mut files: Vec<(String, String, String)> = Vec::new(); // (name, ext, body)
    let mut masked: Vec<String> = Vec::new();
    for (n, i) in act.inputs.iter().enumerate() {
        labels.insert(i.name.clone(), i.label.clone());
        let raw = req.values.get(n).cloned().unwrap_or(Json::Null);
        let s = match &raw {
            Json::String(s) => s.clone(),
            Json::Null => String::new(),
            other => other.to_string(),
        };
        let val = match i.kind.as_str() {
            "switch" => Val::Flag(raw == json!(true) || s == "true"),
            "lines" => Val::Many(lines(&s)),
            "secrets" => {
                let mut keys = Vec::new();
                for l in lines(&s) {
                    let (k, value) = l.split_once('=').ok_or_else(|| {
                        on_field(&i.name, format!("{}: each line is KEY=value", i.label))
                    })?;
                    let k = k.trim();
                    if !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || k.is_empty() {
                        return Err(on_field(
                            &i.name,
                            format!("{}: {k} isn't a field name", i.label),
                        ));
                    }
                    masked.push(value.to_string());
                    keys.push(k.to_string());
                    env.push((k.to_string(), value.to_string()));
                }
                Val::Many(keys)
            }
            "password" | "textfile" => Val::One(s.clone()),
            _ => Val::One(s.trim().to_string()),
        };
        if i.required && val.empty() {
            return Err(on_field(&i.name, format!("{} is needed", i.label)));
        }
        if i.kind == "number" && !val.empty() && val.one().parse::<i64>().is_err() {
            return Err(on_field(&i.name, format!("{} must be a number", i.label)));
        }
        if i.kind == "select" && !val.empty() && i.source.is_none() && !i.options.is_empty() {
            let ok = i.options.iter().any(|c| match c {
                Choice::Plain(v) => *v == val.one(),
                Choice::Labelled { value, .. } => *value == val.one(),
            });
            if !ok {
                return Err(on_field(
                    &i.name,
                    format!("{}: not one of the choices", i.label),
                ));
            }
        }
        if i.kind == "textfile" && !val.empty() {
            files.push((
                i.name.clone(),
                i.ext.clone().unwrap_or_else(|| "txt".into()),
                s,
            ));
            // The argument is the file's path, filled in once the job has a folder.
            input.insert(i.name.clone(), Val::One(String::new()));
            continue;
        }
        input.insert(i.name.clone(), val);
    }
    check_needed_with(&act.inputs, &input)?;
    let mut v = Vals {
        org: req.org.clone(),
        wl: req.wl.clone(),
        key: row_key.clone(),
        row,
        input,
    };
    // Secrets: `password` inputs to their env var; `secrets` lines to theirs.
    let mut secret_env: Vec<(String, String)> = Vec::new();
    for i in &act.inputs {
        let Some(t) = &i.env else { continue };
        match i.kind.as_str() {
            "password" => {
                let value = req
                    .values
                    .get(
                        act.inputs
                            .iter()
                            .position(|x| x.name == i.name)
                            .unwrap_or(0),
                    )
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_string();
                if !value.is_empty() {
                    masked.push(value.clone());
                    secret_env.push((env_name(&v.fill(t)), value));
                }
            }
            "secrets" => {
                for (k, value) in &env {
                    secret_env.push((env_name(&t.replace("{KEY}", k)), value.clone()));
                }
            }
            _ => {}
        }
    }
    if let Some(t) = &act.typed {
        let want = if t == "wl" {
            v.wl.clone()
        } else {
            row_key.clone()
        };
        if req.typed.trim() != want {
            bail!("type {want} to confirm");
        }
    }
    // Every step's arguments, checked now so a bad answer fails before anything runs.
    let steps: Vec<StepDef> = if act.steps.is_empty() {
        vec![StepDef {
            label: act.label.trim_end_matches('…').to_string(),
            args: act.args.clone(),
            unless: None,
        }]
    } else {
        act.steps.clone()
    };
    let placeholder = "/ikit-console/file";
    for (name, _, _) in &files {
        v.input.insert(name.clone(), Val::One(placeholder.into()));
    }
    for s in &steps {
        build(&s.args, &v, &labels)?;
    }
    let mut prefix: Vec<String> = Vec::new();
    if sec.scope != "home" {
        prefix.extend(["--org".into(), req.org.clone()]);
    }
    if sec.scope == "wl" {
        prefix.extend(["--wl".into(), req.wl.clone()]);
    }
    let title = match &act.title {
        Some(t) => v.fill(t),
        None if act.row => format!("{}: {}", act.label.trim_end_matches('…'), row_key),
        None => act.label.trim_end_matches('…').to_string(),
    };
    let title = if sec.scope == "wl" {
        format!("{title} ({})", req.wl)
    } else {
        title
    };
    let labels_owned: Vec<String> = steps
        .iter()
        .filter(|s| !s.unless.as_ref().is_some_and(|u| !v.get(u).0.empty()))
        .map(|s| s.label.clone())
        .collect();
    let step_refs: Vec<&str> = labels_owned.iter().map(String::as_str).collect();
    let org = req.org.clone();
    let wl = req.wl.clone();
    let scope = sec.scope.clone();
    let back = format!(
        "/manage/{}?org={}{}",
        sec.id,
        org,
        if scope == "wl" {
            format!("&wl={wl}")
        } else {
            String::new()
        }
    );
    let back_label = sec.title.clone();
    // Its log will show a secret (a revealed value, a new token): read-only links don't see it.
    let sensitive = steps.iter().any(|st| {
        st.args
            .windows(2)
            .any(|w| (w[0] == "secret" && w[1] == "show") || (w[0] == "token" && w[1] == "create"))
    });
    let id = jobs.start(key, &title, "manage", &step_refs, move |ctx| async move {
        if !org.is_empty() {
            ctx.about(&org, &wl);
        }
        if sensitive {
            ctx.meta_push("sensitive", json!(true));
        }
        for m in &masked {
            ctx.secret(m);
        }
        // Answers that are files.
        let dir = if files.is_empty() {
            None
        } else {
            Some(scratch_dir(ctx.id())?)
        };
        if let Some(dir) = &dir {
            for (name, ext, body) in &files {
                let path = dir.join(format!("{name}.{ext}"));
                write_private(&path, body)?;
                v.input
                    .insert(name.clone(), Val::One(path.to_string_lossy().into_owned()));
            }
        }
        let result = async {
            for s in &steps {
                if s.unless.as_ref().is_some_and(|u| !v.get(u).0.empty()) {
                    continue;
                }
                ctx.step(&s.label);
                let mut args = prefix.clone();
                args.extend(build(&s.args, &v, &labels)?);
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                ctx.ikit_env(&refs, &secret_env).await?;
            }
            anyhow::Ok(())
        }
        .await;
        if let Some(dir) = &dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        ctx.link(&format!("Back to {back_label}"), back);
        result
    });
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vals(pairs: &[(&str, Val)]) -> Vals {
        Vals {
            org: "acme".into(),
            wl: "wl-acme-dev-001".into(),
            key: "postgres".into(),
            row: json!({ "kind": "aws", "fix_args": ["apply", "--force"] }),
            input: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        }
    }

    fn b(t: &[&str], v: &Vals) -> Result<Vec<String>> {
        build(
            &t.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            v,
            &HashMap::new(),
        )
    }

    #[test]
    fn builds_flags_positionals_and_lists() {
        let v = vals(&[
            ("keep", Val::One("7".into())),
            ("storage", Val::One(String::new())),
            ("dry", Val::Flag(true)),
            (
                "params",
                Val::Many(vec!["A=1".into(), "B=@service.x".into()]),
            ),
        ]);
        let out = b(
            &[
                "backup",
                "prune",
                "{row}",
                "--keep={keep}",
                "--storage={storage}",
                "--dry-run?{dry}",
                "--param*={params}",
                "-y",
            ],
            &v,
        )
        .unwrap();
        assert_eq!(
            out,
            [
                "backup",
                "prune",
                "postgres",
                "--keep=7",
                "--dry-run",
                "--param=A=1",
                "--param=B=@service.x",
                "-y"
            ]
        );
    }

    #[test]
    fn refuses_typed_values_that_read_as_flags() {
        let v = vals(&[("name", Val::One("--force".into()))]);
        assert!(b(&["storage", "rm", "{name}"], &v).is_err());
        // As a flag's value it's one argument, so it can't become a flag.
        assert_eq!(b(&["--host={name}"], &v).unwrap(), ["--host=--force"]);
        // After `--` it's the script's own argument.
        assert_eq!(
            b(&["run", "--", "{name}"], &v).unwrap(),
            ["run", "--", "--force"]
        );
    }

    #[test]
    fn required_optional_and_row_fields() {
        let v = vals(&[]);
        assert!(b(&["svc", "show", "{name}"], &v).is_err());
        assert_eq!(b(&["edge", "{kind?}"], &v).unwrap(), ["edge"]);
        assert_eq!(
            b(&["profile", "show", "{row.kind}", "{row}"], &v).unwrap(),
            ["profile", "show", "aws", "postgres"]
        );
        assert_eq!(b(&["{row.fix_args*}"], &v).unwrap(), ["apply", "--force"]);
        assert_eq!(
            b(&["--wl={wl}", "x"], &v).unwrap(),
            ["--wl", "wl-acme-dev-001", "x"]
        );
        assert_eq!(
            v.fill("Remove {row} from {wl}?"),
            "Remove postgres from wl-acme-dev-001?"
        );
    }

    #[test]
    fn the_catalog_reads() {
        let all = catalog().unwrap();
        assert!(all.len() > 15);
        for s in &all {
            for a in &s.actions {
                assert!(
                    !(a.args.is_empty() && a.steps.is_empty() && a.href.is_none()),
                    "{}.{}",
                    s.id,
                    a.id
                );
            }
        }
    }

    #[test]
    fn resources_rows_read_the_flat_cli_output() {
        // `ikit res list -o json`: ResourceInfo flattens the resource next to bound_to/used_by.
        let out = json!([
            { "service": "simulation-service", "name": "jobs", "api": "sqs", "backend": "aws-sqs",
              "external_id": "wl-acme-dev-001-simulation-service-jobs", "status": "ready",
              "used_by": ["simulation-worker"] },
            { "service": "core", "name": "assets", "api": "s3", "bound_to": "aws-s3",
              "status": "pending" },
            { "service": "web", "name": "assets", "api": "s3", "status": "pending" },
        ]);
        let r = rows("resources", out);
        let col = |i: usize, path: &str| text(&lookup(&r[i], path));
        assert_eq!(col(0, "_key"), "simulation-service.jobs");
        assert_eq!(col(0, "api"), "sqs");
        assert_eq!(
            col(0, "external_id"),
            "wl-acme-dev-001-simulation-service-jobs"
        );
        assert_eq!(col(0, "_backend"), "aws-sqs");
        assert_eq!(col(0, "status"), "ready");
        assert_eq!(col(0, "used_by"), "simulation-worker");
        assert_eq!(col(1, "_key"), "core.assets");
        assert_eq!(col(1, "_backend"), "aws-s3 (env binding)");
        assert_eq!(col(2, "_backend"), "none bound");
    }

    #[test]
    fn an_input_needed_with_a_switch() {
        let inputs: Vec<Input> = serde_yaml_ng::from_str(
            "- { name: keys, label: Per-service keys, kind: switch }\n- { name: boundary, label: Boundary, needed_with: keys }",
        )
        .unwrap();
        let with = |keys: bool, boundary: &str| {
            HashMap::from([
                ("keys".to_string(), Val::Flag(keys)),
                ("boundary".to_string(), Val::One(boundary.into())),
            ])
        };
        let err = check_needed_with(&inputs, &with(true, "")).unwrap_err();
        assert_eq!(err.to_string(), "Boundary is needed with Per-service keys");
        assert!(check_needed_with(&inputs, &with(true, "arn:aws:iam::1:policy/b")).is_ok());
        assert!(check_needed_with(&inputs, &with(false, "")).is_ok());
    }

    #[test]
    fn a_sourced_select_says_when_it_has_nothing() {
        let i: Input = serde_yaml_ng::from_str(
            "{ name: profile, label: P, kind: select, source: \"profiles:aws\", empty: \"none yet\" }",
        )
        .unwrap();
        let aws = [json!({ "value": "aws", "label": "aws" })];
        assert_eq!(blank_choice(&i, &[]).unwrap()["label"], "— none yet");
        assert_eq!(blank_choice(&i, &aws).unwrap()["label"], "—");
        let req = Input {
            required: true,
            ..i
        };
        assert!(blank_choice(&req, &aws).is_none());
        assert_eq!(blank_choice(&req, &[]).unwrap()["label"], "— none yet");
    }

    #[test]
    fn backends_columns_read_their_options() {
        // `ikit res backend list -o json` keeps region and endpoint under `options`.
        let out = json!({ "backends": [
            { "name": "aws-s3", "api": "s3", "provider": "aws", "profile": "aws",
              "options": { "region": "ap-south-1", "per_service_keys": true } },
            { "name": "minio", "api": "s3", "provider": "aws",
              "options": { "endpoint": "http://minio.lan:9000", "region": "us-east-1" } },
        ], "bindings": [] });
        let sec = section("backends").unwrap();
        let r = rows(&sec.rows, out);
        let col = |i: usize, title: &str| {
            let path = &sec.columns.iter().find(|c| c[0] == title).unwrap()[1];
            text(&lookup(&r[i], path))
        };
        assert_eq!(col(0, "Region"), "ap-south-1");
        assert_eq!(col(0, "Endpoint"), "");
        assert_eq!(col(1, "Endpoint"), "http://minio.lan:9000");
        assert_eq!(col(1, "Region"), "us-east-1");
    }

    #[test]
    fn a_refusal_names_its_field() {
        let e = place_field(
            on_field("boundary", "Boundary is needed"),
            "backends",
            "add",
        );
        let f = e.downcast_ref::<FieldError>().unwrap();
        let add = section("backends")
            .unwrap()
            .actions
            .into_iter()
            .find(|a| a.id == "add")
            .unwrap();
        assert_eq!(
            f.index,
            add.inputs.iter().position(|i| i.name == "boundary")
        );
        assert!(f.index.is_some());
        // build() ties an empty positional to its input.
        let err = b(&["svc", "show", "{name}"], &vals(&[])).unwrap_err();
        assert_eq!(err.downcast_ref::<FieldError>().unwrap().name, "name");
        // Anything else stays as it was.
        let e = place_field(anyhow!("pick a workload"), "backends", "add");
        assert!(e.downcast_ref::<FieldError>().is_none());
    }
}
