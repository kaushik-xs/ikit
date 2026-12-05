//! Jobs: everything that changes something runs as a job in the background, one ikit call
//! after another, with its steps and log kept for the job's page (`/jobs/<id>`), which polls
//! `/api/jobs/<id>`.

use crate::ikit;
use anyhow::{Result, anyhow};
use serde::Serialize;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Serialize, serde::Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Pending => "Pending",
            Status::Running => "Running",
            Status::Succeeded => "Succeeded",
            Status::Failed => "Failed",
            Status::Skipped => "Skipped",
        }
    }
}

#[derive(Clone, Serialize, serde::Deserialize)]
pub struct Step {
    pub label: String,
    pub status: Status,
}

#[derive(Clone, Serialize, serde::Deserialize)]
pub struct Line {
    pub time: String,
    pub level: String,
    pub text: String,
}

#[derive(Clone, Serialize, serde::Deserialize)]
pub struct Link {
    pub label: String,
    pub href: String,
}

#[derive(Clone, Serialize, serde::Deserialize)]
pub struct Job {
    pub id: u64,
    pub title: String,
    pub kind: String,
    pub status: Status,
    pub started: String,
    pub finished: Option<String>,
    pub error: Option<String>,
    pub steps: Vec<Step>,
    pub lines: Vec<Line>,
    /// Results worth a click: the UI, a workload's page, …
    pub links: Vec<Link>,
    /// Facts to show at the top once known: workload names, URLs, …
    pub facts: BTreeMap<String, String>,
    /// Machine-readable results, e.g. `created: [{ org, wl }]` for clean-up.
    #[serde(default)]
    pub meta: serde_json::Map<String, Json>,
    /// Workload this job acted on, for its Activity tab: `{ org, wl }`.
    #[serde(default)]
    pub target: Option<Json>,
    /// The request that started it (a hash), to recognise double clicks. Not kept.
    #[serde(skip)]
    pub key: Option<u64>,
    /// Asked to stop: it stops before its next ikit call (never in the middle of one).
    #[serde(skip)]
    pub stopping: bool,
}

impl Job {
    /// The job as its page and `/api/jobs/<id>` show it.
    pub fn view(&self) -> Json {
        let done = self
            .steps
            .iter()
            .filter(|s| matches!(s.status, Status::Succeeded | Status::Skipped))
            .count();
        let total = self.steps.len().max(1);
        let mut v = serde_json::to_value(self).unwrap_or(Json::Null);
        v["statusLabel"] = json!(self.status.label());
        v["stopping"] = json!(self.stopping && self.status == Status::Running);
        v["done"] = json!(matches!(self.status, Status::Succeeded | Status::Failed));
        v["progress"] = json!(if self.status == Status::Succeeded {
            100
        } else {
            done * 100 / total
        });
        v["stepsDone"] = json!(done);
        v["factList"] = json!(
            self.facts
                .iter()
                .map(|(k, v)| json!({ "label": k, "value": v }))
                .collect::<Vec<_>>()
        );
        let created = self
            .meta
            .get("created")
            .and_then(Json::as_array)
            .map_or(0, Vec::len);
        v["canCleanUp"] = json!(
            self.status == Status::Failed && created > 0 && self.meta.get("cleanedBy").is_none()
        );
        v["createdCount"] = json!(created);
        v["cleanedBy"] = self.meta.get("cleanedBy").cloned().unwrap_or(Json::Null);
        v
    }
}

/// The console's jobs, newest last, kept in a file (`~/.ikit-console/jobs.json`, or
/// `IKIT_CONSOLE_JOBS`) so they outlive a restart. The last 200 are kept.
#[derive(Clone, Default)]
pub struct Jobs {
    inner: Arc<Mutex<Vec<Job>>>,
    file: Option<std::path::PathBuf>,
    /// Set on the first Ctrl-C: running jobs finish, new ones are refused.
    draining: Arc<std::sync::atomic::AtomicBool>,
    /// Told each time a job ends.
    pub ended: Arc<tokio::sync::Notify>,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Started less than 5 seconds ago.
fn just_now(started: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(started)
        .is_ok_and(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds() < 5)
}

impl Jobs {
    /// Loads the jobs file. A job that was running when the console stopped is failed.
    pub fn load() -> Jobs {
        let file = std::env::var("IKIT_CONSOLE_JOBS")
            .map(std::path::PathBuf::from)
            .ok()
            .or_else(|| {
                std::env::var("HOME").ok().map(|h| {
                    std::path::PathBuf::from(h)
                        .join(".ikit-console")
                        .join("jobs.json")
                })
            });
        let mut jobs: Vec<Job> = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for j in jobs.iter_mut().filter(|j| j.status == Status::Running) {
            j.status = Status::Failed;
            j.error = Some("interrupted: the console stopped while it ran".into());
            for s in j.steps.iter_mut().filter(|s| s.status == Status::Running) {
                s.status = Status::Failed;
            }
        }
        Jobs {
            inner: Arc::new(Mutex::new(jobs)),
            file,
            draining: Default::default(),
            ended: Default::default(),
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let jobs = {
            let mut all = self.inner.lock().unwrap();
            let excess = all.len().saturating_sub(200);
            all.drain(..excess);
            all.clone()
        };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Owner-only: logs can name hosts and workloads.
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec(&jobs).unwrap_or_default()).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, file);
        }
    }

    pub fn running(&self) -> usize {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .filter(|j| j.status == Status::Running)
            .count()
    }

    pub fn drain(&self) {
        self.draining
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Asks a running job to stop before its next ikit call.
    pub fn stop(&self, id: u64) {
        self.with(id, |j| j.stopping = j.status == Status::Running);
    }

    /// Records on job `id` that job `by` cleaned up after it.
    pub fn mark_cleaned(&self, id: u64, by: u64) {
        self.with(id, |j| {
            j.meta.insert("cleanedBy".into(), json!(by));
        });
        self.save();
    }

    /// The clean-up failed: it can be asked for again.
    pub fn unmark_cleaned(&self, id: u64) {
        self.with(id, |j| {
            j.meta.remove("cleanedBy");
        });
        self.save();
    }

    pub fn get(&self, id: u64) -> Option<Job> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }

    pub fn list(&self) -> Vec<Job> {
        let mut jobs = self.inner.lock().unwrap().clone();
        jobs.reverse();
        jobs
    }

    /// Starts `work` as a job with these steps (more can be added as it goes) and returns
    /// its id at once. A request with the same `key` as a job that is still running, or that
    /// started in the last few seconds, is a double click: it gets that job's id.
    pub fn start<F, Fut>(&self, key: u64, title: &str, kind: &str, steps: &[&str], work: F) -> u64
    where
        F: FnOnce(Ctx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let id = {
            let mut jobs = self.inner.lock().unwrap();
            if let Some(j) = jobs.iter().rev().find(|j| {
                j.key == Some(key) && (j.status == Status::Running || just_now(&j.started))
            }) {
                return j.id;
            }
            let id = jobs.last().map_or(1, |j| j.id + 1);
            jobs.push(Job {
                key: Some(key),
                stopping: false,
                id,
                title: title.into(),
                kind: kind.into(),
                status: Status::Running,
                started: now(),
                finished: None,
                error: None,
                steps: steps
                    .iter()
                    .map(|s| Step {
                        label: s.to_string(),
                        status: Status::Pending,
                    })
                    .collect(),
                lines: Vec::new(),
                links: Vec::new(),
                facts: BTreeMap::new(),
                meta: Default::default(),
                target: None,
            });
            id
        };
        let ctx = Ctx {
            jobs: self.clone(),
            id,
            secrets: Arc::new(Mutex::new(Vec::new())),
        };
        tokio::spawn(async move {
            let result = work(ctx.clone()).await;
            ctx.finish(result);
        });
        id
    }

    fn with(&self, id: u64, f: impl FnOnce(&mut Job)) {
        if let Some(job) = self.inner.lock().unwrap().iter_mut().find(|j| j.id == id) {
            f(job);
        }
    }
}

/// A running job's handle: log, steps, facts and ikit calls.
#[derive(Clone)]
pub struct Ctx {
    jobs: Jobs,
    id: u64,
    /// Values masked wherever they'd show in the log.
    secrets: Arc<Mutex<Vec<String>>>,
}

impl Ctx {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Masks `value` in everything logged from now on.
    pub fn secret(&self, value: &str) {
        if value.len() >= 4 {
            self.secrets.lock().unwrap().push(value.to_string());
        }
    }

    fn mask(&self, text: &str) -> String {
        let mut out = text.to_string();
        for s in self.secrets.lock().unwrap().iter() {
            out = out.replace(s.as_str(), "••••••");
        }
        out
    }

    pub fn log(&self, level: &'static str, text: impl AsRef<str>) {
        let text = compact_row(&self.mask(text.as_ref()));
        self.jobs.with(self.id, |j| {
            j.lines.push(Line {
                time: now(),
                level: level.to_string(),
                text,
            });
            if j.lines.len() > 5000 {
                j.lines.drain(..1000);
            }
        });
    }

    pub fn info(&self, text: impl AsRef<str>) {
        self.log("info", text);
    }

    pub fn warn(&self, text: impl AsRef<str>) {
        self.log("warn", text);
    }

    pub fn fact(&self, key: &str, value: impl Into<String>) {
        let value = value.into();
        self.jobs.with(self.id, |j| {
            j.facts.insert(key.into(), value);
        });
    }

    /// Appends `value` to the list `key` in the job's meta.
    pub fn meta_push(&self, key: &str, value: Json) {
        self.jobs.with(self.id, |j| {
            let list = j.meta.entry(key.to_string()).or_insert_with(|| json!([]));
            if let Some(a) = list.as_array_mut() {
                a.push(value);
            }
        });
    }

    /// The workload this job acts on, shown in that workload's Activity tab.
    pub fn about(&self, org: &str, wl: &str) {
        self.jobs.with(self.id, |j| {
            j.target = Some(json!({ "org": org, "wl": wl }))
        });
    }

    pub fn link(&self, label: &str, href: impl Into<String>) {
        let href = href.into();
        self.jobs.with(self.id, |j| {
            j.links.push(Link {
                label: label.into(),
                href,
            })
        });
    }

    /// Marks the step `label` (added if it isn't listed) as running; the one before it, if
    /// still running, as done.
    pub fn step(&self, label: &str) {
        self.jobs.with(self.id, |j| {
            for s in j.steps.iter_mut().filter(|s| s.status == Status::Running) {
                s.status = Status::Succeeded;
            }
            match j.steps.iter_mut().find(|s| s.label == label) {
                Some(s) => s.status = Status::Running,
                None => j.steps.push(Step {
                    label: label.into(),
                    status: Status::Running,
                }),
            }
        });
        self.log("info", format!("━━ {label}"));
    }

    pub fn skip(&self, label: &str, why: &str) {
        self.jobs.with(self.id, |j| {
            if let Some(s) = j.steps.iter_mut().find(|s| s.label == label) {
                s.status = Status::Skipped;
            }
        });
        self.log("info", format!("━━ {label}: skipped ({why})"));
    }

    fn finish(&self, result: Result<()>) {
        if let Err(e) = &result {
            self.log("error", format!("{e:#}"));
        }
        self.jobs.with(self.id, |j| {
            let ok = result.is_ok();
            for s in j.steps.iter_mut() {
                if s.status == Status::Running {
                    s.status = if ok {
                        Status::Succeeded
                    } else {
                        Status::Failed
                    };
                }
            }
            j.status = if ok {
                Status::Succeeded
            } else {
                Status::Failed
            };
            j.error = result.err().map(|e| format!("{e:#}"));
            j.finished = Some(now());
        });
        self.jobs.save();
        self.jobs.ended.notify_waiters();
    }

    /// Runs `ikit <args>`, logging the command and its output, and returns its stdout.
    /// Fails with ikit's last error lines when it exits non-zero.
    pub async fn ikit(&self, args: &[&str]) -> Result<String> {
        self.ikit_env(args, &[]).await
    }

    /// [`Ctx::ikit`] with environment variables (secrets). Only their names are logged.
    pub async fn ikit_env(&self, args: &[&str], env: &[(String, String)]) -> Result<String> {
        self.run(args, env, true).await
    }

    /// Runs `ikit <args> -o json` without logging its output, and parses it.
    pub async fn ikit_json(&self, args: &[&str]) -> Result<Json> {
        let mut all = args.to_vec();
        all.extend(["-o", "json"]);
        let out = self.run(&all, &[], false).await?;
        serde_json::from_str(&out).map_err(|e| anyhow!("ikit {}: not JSON ({e})", args.join(" ")))
    }

    /// Runs `ikit <args>` without logging its output (it holds a secret).
    pub async fn ikit_quiet(&self, args: &[&str]) -> Result<String> {
        self.run(args, &[], false).await
    }

    async fn run(&self, args: &[&str], env: &[(String, String)], show: bool) -> Result<String> {
        if self.jobs.get(self.id).is_some_and(|j| j.stopping) {
            return Err(anyhow!("stopped by you"));
        }
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        let shown = if names.is_empty() {
            String::new()
        } else {
            format!("{}=•••• ", names.join("=•••• "))
        };
        self.log(
            "debug",
            format!(
                "$ {shown}ikit {}",
                args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
            ),
        );
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let me = self.clone();
        let out = ikit::stream(&args, env, move |is_err, line| {
            if line.trim().is_empty() || is_table_filler(line) {
                return;
            }
            if is_err {
                let level = if line.starts_with("Error") || line.starts_with("error") {
                    "error"
                } else if line.starts_with("warning") {
                    "warn"
                } else {
                    "info"
                };
                me.log(level, line);
            } else if show {
                me.log("info", line);
            }
        })
        .await?;
        if !out.ok {
            // Some commands say why on stdout (a table of checks, say) and nothing on stderr.
            // Only output that may be shown: quiet calls' stdout can hold a secret.
            let why = match ikit::last_lines(&out.stderr, 3) {
                e if e.trim().is_empty() && show => ikit::last_lines(&out.stdout, 3),
                e => e,
            };
            // Name the subcommand, not the global flags before it (`--org x target test`).
            let mut it = args.iter().map(String::as_str);
            let mut what = Vec::new();
            while let Some(a) = it.next() {
                if a.starts_with('-') {
                    it.next();
                } else {
                    what.push(a);
                    if what.len() == 2 {
                        break;
                    }
                }
            }
            return Err(anyhow!(
                "ikit {} failed: {}",
                what.join(" "),
                self.mask(why.trim())
            ));
        }
        Ok(out.stdout)
    }
}

/// A table's border, or a row whose cells are all empty (ikit's tables wrap long cells onto
/// such rows): left out of the log, which keeps the rows that say something.
fn is_table_filler(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t.chars().all(|c| "┌┐└┘├┤┬┴┼─═╞╡╪│┆╭╮╰╯━ ".contains(c))
}

/// A table row with its padding collapsed (`│ sockudo ┆ platform ┆ …`), so it fits the log.
fn compact_row(line: &str) -> String {
    if !line.trim_start().starts_with('│') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut spaces = 0;
    for c in line.trim_end().chars() {
        if c == ' ' {
            spaces += 1;
            continue;
        }
        if spaces > 0 {
            out.push_str(if spaces > 1 { "  " } else { " " });
            spaces = 0;
        }
        out.push(c);
    }
    out
}

fn quote(a: &str) -> String {
    if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "\"'$`\\".contains(c)) {
        format!("'{}'", a.replace('\'', "'\\''"))
    } else {
        a.to_string()
    }
}
