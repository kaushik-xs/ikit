//! Screens: `ui/layout.yaml` (the console frame: sidebar, header) around
//! `ui/screens/<name>.yaml`. The screen's root becomes the layout's `page` fragment, and
//! its state and fragments are merged into the layout's. The files are built into the binary; with
//! `IKIT_CONSOLE_UI` they are read from that folder on every request instead, so editing a
//! screen shows on the next reload.

use anyhow::{Context, Result, anyhow};
use axum::{
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};
use include_dir::{Dir, include_dir};
use irender_core::{Document, Format, expr::Template};
use irender_html::Engine;
use serde_json::{Value as Json, json};
use std::path::PathBuf;
use std::sync::Arc;

static EMBEDDED: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/ui");

/// A bar across the top while the next page loads: every page is built from ikit calls on
/// the server, so a click can take a moment. It starts when the page is being left (a link,
/// a form's navigate action, the org switch) and goes when a page is shown again (also
/// from the back-forward cache).
const LOADER: &str = r#"<div id="k-load" aria-hidden="true"></div><script>(()=>{const b=document.getElementById('k-load');const go=()=>b.classList.add('on');const stop=()=>b.classList.remove('on');addEventListener('beforeunload',go);addEventListener('pagehide',stop);addEventListener('pageshow',stop);document.addEventListener('click',e=>{const a=e.target.closest&&e.target.closest('a[href]');if(!a||e.defaultPrevented||e.button||e.metaKey||e.ctrlKey||e.shiftKey||a.target==='_blank'||a.hasAttribute('download'))return;const u=new URL(a.href,location.href);if(u.origin!==location.origin||(u.pathname===location.pathname&&u.search===location.search&&u.hash))return;go()},true)})()</script>"#;

/// Before the page paints: the sidebar folded if it was left folded (no flash).
const SIDE_EARLY: &str = r#"<script>try{if(localStorage.getItem('k-side')==='mini')document.documentElement.classList.add('k-mini')}catch(e){}</script>"#;

/// The sidebar: the fold button (and `[` from the keyboard) and tooltips. A tooltip is a
/// fixed element placed beside the item, so the scrolling sidebar can't clip it; the
/// items' `title`s move into it so the browser's own doesn't show as well.
const SIDE: &str = r#"<div id="k-tip" role="tooltip"></div><script>(()=>{const h=document.documentElement,tip=document.getElementById('k-tip');const fold=()=>{const m=h.classList.toggle('k-mini');try{localStorage.setItem('k-side',m?'mini':'full')}catch(e){}document.querySelectorAll('[data-k-fold]').forEach(b=>{b.setAttribute('aria-label',m?'Expand the menu':'Collapse the menu');b.setAttribute('aria-expanded',String(!m))})};const sync=()=>{const m=h.classList.contains('k-mini');document.querySelectorAll('[data-k-fold]').forEach(b=>{b.setAttribute('aria-label',m?'Expand the menu':'Collapse the menu');b.setAttribute('aria-expanded',String(!m))});document.querySelectorAll('.k-side [title]').forEach(e=>{if(!e.dataset.tip)e.dataset.tip=e.getAttribute('title');e.removeAttribute('title')})};document.addEventListener('DOMContentLoaded',sync);if(document.readyState!=='loading')sync();document.addEventListener('click',e=>{if(!e.target.closest)return;const off=e.target.closest('.k-side a[aria-disabled="true"]');if(off){e.preventDefault();show(off);return}if(e.target.closest('[data-k-fold]')){e.preventDefault();fold();hide()}});document.addEventListener('keydown',e=>{if(e.key!=='['||e.metaKey||e.ctrlKey||e.altKey)return;const t=e.target;if(t&&(t.isContentEditable||/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName)))return;fold()});const hide=()=>tip.classList.remove('on');const show=el=>{const t=el.dataset.tip;if(!t)return;tip.textContent=t;const r=el.getBoundingClientRect();tip.style.left=(r.right+10)+'px';tip.style.top='0px';const th=tip.offsetHeight;tip.style.top=Math.max(6,Math.min(innerHeight-th-6,r.top+r.height/2-th/2))+'px';tip.classList.add('on')};const at=e=>e.target.closest&&e.target.closest('.k-side [data-tip]');document.addEventListener('mouseover',e=>{const el=at(e);el?show(el):hide()});document.addEventListener('focusin',e=>{const el=at(e);el?show(el):hide()});document.addEventListener('focusout',hide);document.addEventListener('scroll',hide,true)})()</script>"#;

/// Where pages link iRender's scripts, styles and theme (`Ui::asset`).
pub const ASSETS: &str = "/irender/";

/// The UI files: built in, or a folder.
#[derive(Clone)]
pub struct Files(Option<PathBuf>);

impl Files {
    /// `IKIT_CONSOLE_UI`, else the built-in files.
    pub fn from_env() -> Files {
        Files(
            std::env::var_os("IKIT_CONSOLE_UI")
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
        )
    }

    pub fn read(&self, path: &str) -> Result<String> {
        match &self.0 {
            Some(dir) => std::fs::read_to_string(dir.join(path))
                .with_context(|| format!("reading {}", dir.join(path).display())),
            None => EMBEDDED
                .get_file(path)
                .and_then(|f| f.contents_utf8())
                .map(String::from)
                .ok_or_else(|| anyhow!("ui/{path} is not built in")),
        }
    }

    /// A binary file, such as a font.
    pub fn read_bytes(&self, path: &str) -> Option<Vec<u8>> {
        match &self.0 {
            Some(dir) => std::fs::read(dir.join(path)).ok(),
            None => EMBEDDED.get_file(path).map(|f| f.contents().to_vec()),
        }
    }

    /// Names of the screens, sorted.
    fn screens(&self) -> Vec<String> {
        let stem = |p: &std::path::Path| p.file_stem().map(|s| s.to_string_lossy().to_string());
        let mut names: Vec<String> = match &self.0 {
            Some(dir) => std::fs::read_dir(dir.join("screens"))
                .map(|d| d.filter_map(|e| stem(&e.ok()?.path())).collect())
                .unwrap_or_default(),
            None => EMBEDDED
                .get_dir("screens")
                .map(|d| d.files().filter_map(|f| stem(f.path())).collect())
                .unwrap_or_default(),
        };
        names.sort();
        names
    }
}

pub struct Ui {
    pub files: Files,
    engine: Arc<Engine>,
}

fn parse(files: &Files, path: &str) -> Result<Document> {
    irender_core::parse(&files.read(path)?, Format::Yaml).map_err(|d| anyhow!("ui/{path}: {d}"))
}

/// Values in `state` written as `"{{ path }}"` start from this request's data (the kit
/// keeps state values as written otherwise).
fn seed_state(ir: &mut irender_core::Ir, data: &Json) {
    let lookup = |path: &[String]| {
        // `dv[3]`: a list's item by its index.
        path.iter()
            .try_fold(data, |v, k| match v {
                Json::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
                _ => v.get(k),
            })
            .cloned()
            .unwrap_or(Json::Null)
    };
    for v in ir.state.values_mut() {
        if let Some(src) = v.as_str().filter(|s| Template::is_template(s))
            && let Ok(t) = Template::parse(src)
        {
            *v = t.eval(&lookup);
        }
    }
}

impl Ui {
    pub fn load() -> Result<Ui> {
        let files = Files::from_env();
        files
            .read("layout.yaml")
            .context("the UI folder has no layout.yaml (check IKIT_CONSOLE_UI)")?;
        // Pages link the runtime, the kits' scripts and CSS and the theme as files under
        // /irender/ (`asset`), which the browser caches, instead of carrying them each time.
        let mut engine = Engine {
            assets: Some(ASSETS.into()),
            ..Engine::new()
        };
        irender_ui_kit::register(&mut engine.registry);
        irender_icon_kit::register(&mut engine.registry);
        // `ui-live-data` (the job page's polling) is in the chart kit.
        irender_chart_kit::register(&mut engine.registry);
        // Every page has the layout's theme, so it can be a file too.
        let mut layout = parse(&files, "layout.yaml")?;
        irender_ui_kit::apply_theme(&mut layout);
        let theme =
            irender_core::Theme::resolve(&layout.theme, &mut irender_core::Diagnostics::default());
        engine.registry.theme("theme", &theme);
        Ok(Ui {
            files,
            engine: Arc::new(engine),
        })
    }

    fn document(&self, screen: &str) -> Result<Document> {
        let mut layout = parse(&self.files, "layout.yaml")?;
        let page = parse(&self.files, &format!("screens/{screen}.yaml"))?;
        for (k, v) in page.state {
            layout.state.insert(k, v);
        }
        for (k, v) in page.fragments {
            layout.fragments.insert(k, v);
        }
        layout.fragments.insert("page".into(), page.root);
        irender_ui_kit::apply_theme(&mut layout);
        Ok(layout)
    }

    fn html(&self, screen: &str, nav: &str, title: &str, mut data: Json) -> Result<String> {
        // The shown org's color, as a style after the theme (`orgColor`, checked here).
        let org_style = data["orgColor"]
            .as_str()
            .and_then(org_theme)
            .map(|css| format!("<style id=\"k-org-theme\">{css}</style>"))
            .unwrap_or_default();
        let doc = self.document(screen)?;
        let mut ir = self
            .engine
            .resolve(&doc)
            .map_err(|d| anyhow!("ui/screens/{screen}.yaml: {d}"))?;
        if let Json::Object(m) = &mut data {
            m.insert("nav".into(), json!(nav));
            m.insert("title".into(), json!(title));
            m.entry("loadError").or_insert(Json::Null);
            m.insert(
                "I".into(),
                self.files
                    .read("icons.json")
                    .ok()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or(Json::Null),
            );
            m.insert(
                "ikitHome".into(),
                json!(crate::ikit::home().unwrap_or_else(|| "~/.ikit".into())),
            );
        }
        seed_state(&mut ir, &data);
        let page = self
            .engine
            .render(&ir, &data)
            .map_err(|e| anyhow!("rendering {screen}: {e}"))?;
        let html = page.document(&format!("{title} · ikit console"));
        let html = html.replacen("<head>", &format!("<head><link rel=\"icon\" href=\"/favicon.svg\" type=\"image/svg+xml\"><link rel=\"stylesheet\" href=\"/console.css\">{org_style}"), 1);
        let html = html.replacen("<head>", &format!("<head>{SIDE_EARLY}"), 1);
        Ok(html
            .replacen("<body>", &format!("<body>{LOADER}"), 1)
            .replacen("</body>", &format!("{SIDE}</body>"), 1))
    }

    pub async fn page(&self, screen: &str, nav: &str, title: &str, data: Json) -> Response {
        let (me, screen, nav, title) = (
            Ui {
                files: self.files.clone(),
                engine: self.engine.clone(),
            },
            screen.to_string(),
            nav.to_string(),
            title.to_string(),
        );
        let out = tokio::task::spawn_blocking(move || me.html(&screen, &nav, &title, data)).await;
        match out {
            Ok(Ok(html)) => Html(html).into_response(),
            Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    }

    /// A file pages link under [`ASSETS`]. Its name has a hash of its content, so it is
    /// cached for good.
    pub fn asset(&self, file: &str) -> Response {
        match self.engine.asset(file) {
            Some(a) => (
                [
                    (axum::http::header::CONTENT_TYPE, a.content_type()),
                    (
                        axum::http::header::CACHE_CONTROL,
                        "public, max-age=31536000, immutable",
                    ),
                ],
                a.text().to_string(),
            )
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    /// Renders every screen with `ui/samples/<screen>.json` (or no data); prints problems.
    pub fn check(&self) -> bool {
        let mut ok = true;
        let names = self.files.screens();
        for name in &names {
            let data = self
                .files
                .read(&format!("samples/{name}.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_else(|| json!({}));
            match self.html(name, name, name, data) {
                Ok(html) => println!("ok    {name} ({} KB)", html.len() / 1024),
                Err(e) => {
                    ok = false;
                    println!("FAIL  {name}\n{e:#}\n");
                }
            }
            if let Ok(doc) = self.document(name)
                && let Ok(ir) = self.engine.resolve(&doc)
            {
                for w in ir.warnings.iter() {
                    println!("warn  {name}: {w}");
                }
            }
        }
        println!(
            "{} screens{}",
            names.len(),
            if ok { ", all ok" } else { "" }
        );
        ok
    }
}

/// `#rrggbb` as (r, g, b).
fn rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let ok =
        hex.len() == 7 && hex.starts_with('#') && hex[1..].chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some((p(1)?, p(3)?, p(5)?))
}

/// The theme of an org with `color` (`#rrggbb`): the focus ring and links only; actions
/// stay black / white (signed off 2026-12-05). Mixed toward the text color so a pale org
/// color still reads on white and a dark one on black. `:root:root` outranks the theme's
/// own `:root` rules in every mode. `None` for anything that isn't a hex color, so nothing
/// else can get into the page.
pub fn org_theme(color: &str) -> Option<String> {
    rgb(color)?;
    let link = format!("color-mix(in srgb,{color} 75%,var(--k-fg))");
    Some(format!(
        ":root:root{{--color-ring:{color};--k-accent:{link};--k-accent-2:{link}}}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_themes_come_only_from_hex_colors() {
        let css = org_theme("#22c55e").unwrap();
        assert!(css.starts_with(":root:root{--color-ring:#22c55e;"), "{css}");
        assert!(!css.contains("--color-primary"), "actions stay monochrome");
        for bad in ["red", "#12345", "#12345g", "#123456;}body{x:y", ""] {
            assert_eq!(org_theme(bad), None, "{bad}");
        }
    }

    #[test]
    fn create_workload_previews_the_name_and_lists_its_variables() {
        let ui = Ui::load().unwrap();
        let mut data: Json =
            serde_json::from_str(&ui.files.read("samples/workload-new.json").unwrap()).unwrap();
        data["chosen"] = Json::Null;
        let html = ui.html("workload-new", "workloads", "x", data).unwrap();
        // firstName `api-{env}-{nnnnn}` with env dev, whose next number is 3.
        assert!(html.contains("api-dev-00003"), "no preview");
        assert!(html.contains("it can be higher"), "no hint for {{nnnnn}}");
        for var in ["{org}", "{prefix}", "{env}", "{target}", "{nnnnn}"] {
            assert!(html.contains(var), "{var} not listed");
        }
        assert!(html.contains("A draft to finish"), "drafts not listed");
    }

    #[test]
    fn create_workload_values_can_be_searched_and_saved_as_a_draft() {
        let ui = Ui::load().unwrap();
        let mut data: Json =
            serde_json::from_str(&ui.files.read("samples/workload-new.json").unwrap()).unwrap();
        data["dv"][1] = json!("from-the-draft");
        let html = ui.html("workload-new", "workloads", "x", data).unwrap();
        assert!(html.contains("Search keys"), "no key search");
        assert!(html.contains("Save draft"), "no Save draft");
        assert!(
            html.contains("Picked up the draft saved"),
            "no restored notice"
        );
        assert!(html.contains("from-the-draft"), "draft value not filled in");
        assert!(html.contains("% filled in"), "no progress");
        assert!(
            html.contains("POSTGRES_PASSWORD"),
            "values ikit sets not shown"
        );
    }
}
