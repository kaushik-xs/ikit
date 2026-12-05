//! `ikit cred`: every credential the org keeps, where each is used, and rotation.

use clap::Subcommand;

use crate::Ctx;
use crate::output::{Output, print_json, table};

#[derive(Debug, Subcommand)]
pub enum CredCmd {
    /// List every credential the org keeps (service secrets, registry logins, provider
    /// profiles, MCP tokens) with where each is used. Values are never shown.
    List {
        /// Only these kinds: service-secret, registry-login, profile or mcp-token.
        #[arg(long)]
        kind: Option<String>,
    },
    /// Show one credential and what reads it.
    Where { id: String },
    /// Give a credential a new value: generated (`--generate`, for secrets ikit generates)
    /// or read from a prompt or IKIT_SECRET_VALUE. Names the workloads to redeploy; nothing is
    /// redeployed by itself.
    Rotate {
        id: String,
        #[arg(long)]
        generate: bool,
    },
}

pub async fn run(ctx: &Ctx, cmd: CredCmd) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    match cmd {
        CredCmd::List { kind } => {
            let mut list = app.cred_list().await?;
            if let Some(k) = &kind {
                list.retain(|c| &c.kind == k);
            }
            if ctx.output == Output::Json {
                return print_json(&list);
            }
            if list.is_empty() {
                println!("No credentials yet.");
                return Ok(());
            }
            let mut t = table(&["ID", "KIND", "SCOPE", "USED BY", "ROTATE"]);
            for c in &list {
                t.add_row(vec![
                    c.id.clone(),
                    c.kind.clone(),
                    c.scope.clone(),
                    c.used_by.join(", "),
                    c.rotate.clone(),
                ]);
            }
            println!("{t}");
        }
        CredCmd::Where { id } => {
            let c = app.cred_show(&id).await?;
            if ctx.output == Output::Json {
                return print_json(&c);
            }
            println!("{} ({}, {})", c.name, c.kind, c.scope);
            for u in &c.used_by {
                println!("  used by {u}");
            }
            if !c.how.is_empty() {
                println!("  change it with: {}", c.how);
            }
        }
        CredCmd::Rotate { id, generate } => {
            let value = if generate {
                None
            } else {
                match std::env::var("IKIT_SECRET_VALUE") {
                    Ok(v) => Some(v),
                    Err(_) if ctx.interactive => Some(
                        inquire::Password::new(&format!("New value for {id}:"))
                            .with_display_mode(inquire::PasswordDisplayMode::Masked)
                            .without_confirmation()
                            .prompt()?,
                    ),
                    Err(_) => {
                        anyhow::bail!("give the new value in IKIT_SECRET_VALUE, or --generate")
                    }
                }
            };
            let r = app.cred_rotate(&id, value, generate).await?;
            if ctx.output == Output::Json {
                return print_json(&r);
            }
            println!("Rotated {id}: {}.", r.note);
            if !r.redeploy.is_empty() {
                println!(
                    "Redeploy for it to take effect: {}",
                    r.redeploy
                        .iter()
                        .map(|w| format!("ikit apply --wl {w}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                );
            }
        }
    }
    Ok(())
}
