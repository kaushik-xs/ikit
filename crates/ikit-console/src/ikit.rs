//! Running the `ikit` CLI on this machine.
//!
//! Every call passes its arguments as a list (never through a shell) and adds `--no-input`,
//! so ikit fails instead of prompting. Secrets go in environment variables (ikit reads
//! `IKIT_SECRET_*`, `IKIT_REGISTRY_PASSWORD`), never in arguments, so they don't show in
//! `ps` or in the job log.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

/// The ikit binary: `IKIT_BIN`, else `ikit` on the PATH.
pub fn bin() -> String {
    std::env::var("IKIT_BIN").unwrap_or_else(|_| "ikit".into())
}

/// The ikit home the console works on: `IKIT_HOME` when set (passed on to every call),
/// else ikit's own default.
pub fn home() -> Option<String> {
    std::env::var("IKIT_HOME").ok().filter(|h| !h.is_empty())
}

/// Who ikit records as acting (env history, runs): `console:<user>`, unless the console
/// itself was started with `IKIT_ACTOR`.
pub fn actor() -> String {
    match std::env::var("IKIT_ACTOR") {
        Ok(a) if !a.trim().is_empty() => a,
        _ => {
            let user = std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "unknown".into());
            format!("console:{user}")
        }
    }
}

fn command(args: &[String], env: &[(String, String)]) -> Command {
    let mut cmd = Command::new(bin());
    cmd.arg("--no-input").args(args).env("IKIT_ACTOR", actor());
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    cmd
}

/// How long a read's answer is reused. ikit reads can take most of a second (an org with
/// remote state checks it), and a page asks several; the watcher and each page ask the
/// same ones again within seconds. Any change made through the console clears it
/// ([`stream`]), so what someone just did shows at once.
const FRESH: Duration = Duration::from_secs(8);

type Cache = Mutex<HashMap<Vec<String>, (Instant, Json)>>;

fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Bumped by [`invalidate`], so a read that started before a change doesn't put its
/// older answer back in the cache after it.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Forgets every cached read: something may have changed.
pub fn invalidate() {
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    GENERATION.fetch_add(1, Ordering::SeqCst);
    c.clear();
}

/// Runs a read-only command with `-o json` and parses its answer. Used to render pages.
/// Answers are reused for a few seconds ([`FRESH`]).
pub async fn json(args: &[&str]) -> Result<Json> {
    let mut all: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    all.extend(["-o".into(), "json".into()]);
    if let Some((at, v)) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(&all)
        && at.elapsed() < FRESH
    {
        return Ok(v.clone());
    }
    let generation = GENERATION.load(Ordering::SeqCst);
    let v = run_json(args, &all).await?;
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if GENERATION.load(Ordering::SeqCst) == generation {
        c.insert(all, (Instant::now(), v.clone()));
    }
    Ok(v)
}

async fn run_json(args: &[&str], all: &[String]) -> Result<Json> {
    let out = command(all, &[])
        .output()
        .await
        .with_context(|| format!("running {}", bin()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("ikit {}: {}", args.join(" "), last_lines(&err, 3));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text).map_err(|e| anyhow!("ikit {}: not JSON ({e})", args.join(" ")))
}

/// Runs a read-only command with `-o json`, uncached, keeping its answer on the exits ikit
/// uses to say something rather than to fail: 2 (e.g. drift) and 3 (another run holds the
/// lock). Returns the JSON and the exit code.
pub async fn json_exit(args: &[&str]) -> Result<(Json, i32)> {
    let mut all: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    all.extend(["-o".into(), "json".into()]);
    let out = command(&all, &[])
        .output()
        .await
        .with_context(|| format!("running {}", bin()))?;
    let code = out.status.code().unwrap_or(1);
    if !matches!(code, 0 | 2 | 3) {
        bail!(
            "ikit {}: {}",
            args.join(" "),
            last_lines(&String::from_utf8_lossy(&out.stderr), 3)
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let v = serde_json::from_str(&text)
        .map_err(|e| anyhow!("ikit {}: not JSON ({e})", args.join(" ")))?;
    Ok((v, code))
}

/// Like [`json`], but an error becomes `fallback` (for pages that should still show).
pub async fn json_or(args: &[&str], fallback: Json) -> Json {
    match json(args).await {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!("{e}");
            fallback
        }
    }
}

/// Runs a command that reads or writes secrets, uncached and unlogged, with `env` (the
/// secrets) in its environment. Returns its stdout.
pub async fn secret_call(args: &[&str], env: &[(String, String)]) -> Result<String> {
    let all: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let out = stream(&all, env, |_, _| {}).await?;
    if !out.ok {
        bail!("{}", last_lines(&out.stderr, 3));
    }
    Ok(out.stdout)
}

/// The last `n` non-empty lines of `text`, for error messages.
pub fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(n)..].join(" / ")
}

/// One finished call: its exit, stdout and stderr.
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs a command, handing each output line to `line` as it arrives (`true` for stderr).
/// It may change things, so the cached reads are dropped when it ends.
pub async fn stream(
    args: &[String],
    env: &[(String, String)],
    mut line: impl FnMut(bool, &str) + Send,
) -> Result<Output> {
    let mut child = command(args, env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", bin()))?;
    let mut out = BufReader::new(child.stdout.take().expect("piped")).lines();
    let mut err = BufReader::new(child.stderr.take().expect("piped")).lines();
    let (mut stdout, mut stderr) = (String::new(), String::new());
    let (mut out_done, mut err_done) = (false, false);
    while !(out_done && err_done) {
        tokio::select! {
            l = out.next_line(), if !out_done => match l? {
                Some(l) => { line(false, &l); stdout.push_str(&l); stdout.push('\n'); }
                None => out_done = true,
            },
            l = err.next_line(), if !err_done => match l? {
                Some(l) => { line(true, &l); stderr.push_str(&l); stderr.push('\n'); }
                None => err_done = true,
            },
        }
    }
    let status = child.wait().await?;
    // Jobs and switches run through here and may have changed what reads say.
    invalidate();
    Ok(Output {
        ok: status.success(),
        stdout,
        stderr,
    })
}
