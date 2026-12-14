//! `ikit doctor` and `ikit ask`.

use serde_json::{Value, json};

use crate::Ctx;
use crate::cmd::env::Ikit;
use crate::output::{Output, print_json, table};

pub async fn run(ctx: &Ctx, all_orgs: bool) -> anyhow::Result<()> {
    let problems: Vec<Value> = if all_orgs {
        all_problems(ctx).await?
    } else {
        let list = ctx.app().await?.doctor().await?;
        list.iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?
    };
    if ctx.output == Output::Json {
        print_json(&problems)?;
    } else if problems.is_empty() {
        println!("Nothing needs you.");
    } else {
        let mut t = table(&["", "WHAT", "WHY", "FIX"]);
        for p in &problems {
            t.add_row(vec![
                text(p, "severity"),
                text(p, "title"),
                text(p, "detail"),
                format!("{}: {}", text(p, "fix"), command(p)),
            ]);
        }
        println!("{t}");
    }
    if !problems.is_empty() {
        std::process::exit(2);
    }
    Ok(())
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

fn command(p: &Value) -> String {
    let args: Vec<&str> = p["fix_args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    format!("ikit {}", args.join(" "))
}

/// What `ikit --org <org> <args>` lists, for every org at once (each syncs on its own). An
/// org that can't be read is warned about, not fatal.
async fn every_org(ctx: &Ctx, args: &'static [&'static str]) -> anyhow::Result<Vec<Value>> {
    let mut jobs = tokio::task::JoinSet::new();
    for (n, org) in ikit_app::org_list(&ctx.paths)
        .await?
        .into_iter()
        .enumerate()
    {
        let ik = Ikit::new(ctx, &org.name)?;
        jobs.spawn(async move { (n, org.name, ik.json(args).await) });
    }
    let mut done = Vec::new();
    while let Some(r) = jobs.join_next().await {
        let (n, org, list) = r?;
        match list {
            Ok(Value::Array(a)) => done.push((n, a)),
            Ok(_) => {}
            Err(e) => crate::warn(format!("{org}: {e:#}")),
        }
    }
    done.sort_by_key(|(n, _)| *n);
    Ok(done.into_iter().flat_map(|(_, a)| a).collect())
}

async fn all_problems(ctx: &Ctx) -> anyhow::Result<Vec<Value>> {
    let mut out = every_org(ctx, &["doctor"]).await?;
    out.sort_by_key(|p| text(p, "severity") != "error");
    Ok(out)
}

pub async fn ask(ctx: &Ctx, question: &str) -> anyhow::Result<()> {
    let (envs, problems) = tokio::join!(every_org(ctx, &["env", "list"]), all_problems(ctx));
    let (envs, problems) = (envs?, problems?);
    let (title, lines) = answer(question, &problems, &envs);
    if ctx.output == Output::Json {
        return print_json(&json!({ "answer": title, "lines": lines }));
    }
    println!("{title}");
    for l in lines {
        println!("  {l}");
    }
    Ok(())
}

fn answer(question: &str, problems: &[Value], envs: &[Value]) -> (String, Vec<String>) {
    let q = question.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| q.contains(w));
    let problem = |p: &Value| {
        format!(
            "{}. {} Fix: {}",
            text(p, "title"),
            text(p, "detail"),
            command(p)
        )
    };
    let env_line = |e: &Value| {
        let mut s = format!("{}: {}", text(e, "name"), text(e, "state"));
        if !text(e, "url").is_empty() {
            s.push_str(&format!(", {}", text(e, "url")));
        }
        s
    };
    // `dev-00007` (`dev-007` before) or the whole name.
    let named = envs.iter().find(|e| {
        ["app", "platform", "name"].iter().any(|k| {
            let n = text(e, k);
            let short = n
                .parse::<ikit_core::WorkloadName>()
                .ok()
                .map(|w| format!("{}-{}", w.env, n.rsplit('-').next().unwrap_or_default()));
            !n.is_empty() && (q.contains(&n) || short.is_some_and(|s| q.contains(&s)))
        })
    });
    if let Some(e) = named {
        let mine: Vec<String> = problems
            .iter()
            .filter(|p| {
                let w = text(p, "workload");
                !w.is_empty() && [text(e, "app"), text(e, "platform")].contains(&w)
            })
            .map(problem)
            .collect();
        return (env_line(e), mine);
    }
    if has(&["open", "url", "link", "login", "where", "port"]) {
        let lines: Vec<String> = envs
            .iter()
            .filter(|e| !text(e, "url").is_empty())
            .map(env_line)
            .collect();
        let title = if lines.is_empty() {
            "No environment is published on a local port."
        } else {
            "Open them at:"
        };
        return (title.into(), lines);
    }
    if has(&[
        "broken", "wrong", "problem", "fail", "error", "issue", "fix", "health", "status",
    ]) {
        if problems.is_empty() {
            return ("Nothing needs you.".into(), vec![]);
        }
        let n = problems.len();
        let title = if n == 1 {
            "1 thing needs you:".into()
        } else {
            format!("{n} things need you:")
        };
        return (title, problems.iter().map(problem).collect());
    }
    if has(&["env", "running", "list", "what do"]) {
        return ("Environments:".into(), envs.iter().map(env_line).collect());
    }
    (
        "I answer from what ikit knows: what is broken, how to open an environment, what is running, or one by name (e.g. dev-00007).".into(),
        vec![],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        let envs = [
            json!({ "name": "dev 00007", "app": "dev-wl-o-00007", "platform": "", "state": "last deploy failed", "url": "http://localhost:10000" }),
        ];
        let p = [
            json!({ "title": "dev-wl-o-00007: the last deploy failed", "detail": "Why.", "workload": "dev-wl-o-00007", "fix": "deploy again", "fix_args": ["--wl", "dev-wl-o-00007", "apply"] }),
        ];
        assert_eq!(answer("What is broken?", &p, &envs).0, "1 thing needs you:");
        assert_eq!(answer("what is broken", &[], &envs).0, "Nothing needs you.");
        // A target's problem names no workload: not this environment's.
        let target =
            json!({ "title": "box isn't answering", "detail": "", "fix": "", "fix_args": [] });
        let (_, lines) = answer("dev-00007", &[target], &envs);
        assert!(lines.is_empty(), "{lines:?}");
        let (title, lines) = answer("why did dev-00007 fail", &p, &envs);
        assert!(
            title.contains("last deploy failed")
                && lines[0].contains("ikit --wl dev-wl-o-00007 apply")
        );
        assert!(answer("how do I open them", &p, &envs).1[0].contains("10000"));
        assert!(answer("hm", &p, &envs).1.is_empty());
    }
}
