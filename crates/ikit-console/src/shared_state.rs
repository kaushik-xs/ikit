//! An org's shared state from its Edit page: share it (`ikit org remote set`, in a storage
//! picked or made here), and for a shared org pull, push, restore a generation, clear a
//! stale lock and stop sharing. Each is a job running the matching `ikit org` command.

use anyhow::Result;

use crate::backup_storage::{self, NewBackupStorage};
use crate::jobs::Ctx;

/// What a request asks for, checked before a job starts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Op {
    /// Push the org to `storage`, or to a storage made from the form first.
    Share {
        storage: String,
        new: Option<Box<NewBackupStorage>>,
    },
    Pull {
        discard: bool,
    },
    Push,
    Restore {
        generation: u64,
        with_secrets: bool,
    },
    Unlock,
    Stop,
}

fn slug_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl Op {
    /// From the request body: `op` and its fields.
    pub fn from_body(b: &serde_json::Value) -> std::result::Result<Self, &'static str> {
        let s = |k: &str| b[k].as_str().unwrap_or_default().trim().to_string();
        let yes = |k: &str| b[k] == true || b[k] == "true";
        Ok(match s("op").as_str() {
            "share" => {
                let new = NewBackupStorage::from_form(b);
                if new.wanted() {
                    new.check()?;
                    Op::Share {
                        storage: new.name.trim().to_string(),
                        new: Some(Box::new(new)),
                    }
                } else {
                    let storage = s("storage");
                    if !slug_ok(&storage) {
                        return Err("pick the storage to keep the org's state in");
                    }
                    Op::Share { storage, new: None }
                }
            }
            "pull" => Op::Pull {
                discard: yes("discard"),
            },
            "push" => Op::Push,
            "restore" => Op::Restore {
                generation: b["generation"]
                    .as_u64()
                    .or_else(|| s("generation").parse().ok())
                    .filter(|g| *g > 0)
                    .ok_or("pick a generation to restore")?,
                with_secrets: yes("withSecrets"),
            },
            "unlock" => Op::Unlock,
            "stop" => Op::Stop,
            _ => return Err("unknown action"),
        })
    }

    pub fn title(&self, org: &str) -> String {
        match self {
            Op::Share { .. } => format!("Share org {org}"),
            Op::Pull { discard: true } => format!("Pull org {org}, dropping local changes"),
            Op::Pull { .. } => format!("Pull org {org}"),
            Op::Push => format!("Push org {org}"),
            Op::Restore { generation, .. } => {
                format!("Restore org {org} to generation {generation}")
            }
            Op::Unlock => format!("Unlock org {org}"),
            Op::Stop => format!("Stop sharing org {org}"),
        }
    }

    pub fn steps(&self) -> Vec<&'static str> {
        match self {
            Op::Share { new: Some(_), .. } => vec!["Add storage", "Push the org"],
            Op::Share { .. } => vec!["Push the org"],
            Op::Pull { .. } => vec!["Pull"],
            Op::Push => vec!["Push"],
            Op::Restore { .. } => vec!["Restore"],
            Op::Unlock => vec!["Unlock"],
            Op::Stop => vec!["Stop sharing"],
        }
    }
}

/// Runs `op` for `org` as the job's [`Op::steps`].
pub async fn run(ctx: &Ctx, org: &str, op: &Op) -> Result<()> {
    let steps = op.steps();
    let o = ["--org", org, "org"];
    fn run<'a>(o: &[&'a str], extra: &[&'a str]) -> Vec<&'a str> {
        [o, extra].concat()
    }
    match op {
        Op::Share { storage, new } => {
            let made = match new {
                Some(n) => {
                    ctx.step(steps[0]);
                    Some(backup_storage::create(ctx, org, n).await?)
                }
                None => None,
            };
            ctx.step(steps[steps.len() - 1]);
            let pushed = ctx
                .ikit(&run(&o, &["remote", "set", "--storage", storage]))
                .await;
            if pushed.is_err()
                && let Some(made) = &made
            {
                backup_storage::undo(ctx, org, made).await;
            }
            pushed?;
        }
        Op::Pull { discard } => {
            ctx.step(steps[0]);
            let mut a = run(&o, &["pull"]);
            if *discard {
                a.push("--discard");
            }
            ctx.ikit(&a).await?;
        }
        Op::Push => {
            ctx.step(steps[0]);
            ctx.ikit(&run(&o, &["push"])).await?;
        }
        Op::Restore {
            generation,
            with_secrets,
        } => {
            ctx.step(steps[0]);
            let g = generation.to_string();
            let mut a = run(&o, &["restore", &g, "--yes"]);
            if *with_secrets {
                a.push("--with-secrets");
            }
            ctx.ikit(&a).await?;
        }
        Op::Unlock => {
            ctx.step(steps[0]);
            ctx.ikit(&run(&o, &["unlock", "--force", "--yes"])).await?;
        }
        Op::Stop => {
            ctx.step(steps[0]);
            ctx.ikit(&run(&o, &["remote", "rm", "--yes"])).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_requests() {
        assert_eq!(
            Op::from_body(&json!({ "op": "share", "storage": "nas" })),
            Ok(Op::Share {
                storage: "nas".into(),
                new: None
            })
        );
        assert!(Op::from_body(&json!({ "op": "share", "storage": "--root=/" })).is_err());
        let new = Op::from_body(
            &json!({ "op": "share", "bsKind": "folder", "bsName": "state", "bsRoot": "/mnt/nas" }),
        )
        .unwrap();
        assert_eq!(new.steps(), ["Add storage", "Push the org"]);
        assert_eq!(
            Op::from_body(&json!({ "op": "pull", "discard": true })),
            Ok(Op::Pull { discard: true })
        );
        assert_eq!(
            Op::from_body(&json!({ "op": "restore", "generation": "7" })),
            Ok(Op::Restore {
                generation: 7,
                with_secrets: false
            })
        );
        assert!(Op::from_body(&json!({ "op": "restore", "generation": 0 })).is_err());
        assert!(Op::from_body(&json!({ "op": "rm -rf" })).is_err());
    }
}
