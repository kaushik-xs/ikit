use clap::Subcommand;

use crate::Ctx;
use crate::output::{Output, print_json, table};

#[derive(Debug, Subcommand)]
pub enum StackCmd {
    /// List the stacks saved in the org (`ikit wl save-stack`). Launch one with
    /// `ikit up <name>`.
    #[command(alias = "ls")]
    List,
    /// Copy a stack folder (saved with `--dir`, or before stacks lived in the org) into the
    /// org's stacks, under its recipe's name.
    Import {
        dir: std::path::PathBuf,
        /// Replace a stack of that name the org already has.
        #[arg(long)]
        replace: bool,
    },
    /// Delete a stack saved in the org. Workloads launched from it are not touched.
    #[command(alias = "remove")]
    Rm {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn run(ctx: &Ctx, cmd: StackCmd) -> anyhow::Result<()> {
    let app = ctx.app().await?;
    match cmd {
        StackCmd::List => {
            let all = app.stacks()?;
            if ctx.output == Output::Json {
                return print_json(&all);
            }
            if all.is_empty() {
                println!("No stacks yet. Save a workload as one with `ikit wl save-stack <name>`.");
                return Ok(());
            }
            let mut t = table(&["NAME", "ROLES", "SERVICES", "DESCRIPTION"]);
            for s in &all {
                t.add_row(vec![
                    s.name.clone(),
                    s.roles.join(", "),
                    s.services.join(", "),
                    s.description.clone(),
                ]);
            }
            println!("{t}");
        }
        StackCmd::Import { dir, replace } => {
            let s = app.import_stack(&dir, replace)?;
            if ctx.output == Output::Json {
                return print_json(&s);
            }
            println!(
                "Imported {} into the org's stacks. Launch it with `ikit up {}`.",
                s.name, s.name
            );
        }
        StackCmd::Rm { name, yes } => {
            if !ctx.confirm(&format!("Delete the stack {name}?"), yes)? {
                return Ok(());
            }
            app.remove_stack(&name)?;
            if ctx.output == Output::Json {
                return print_json(&serde_json::json!({ "removed": name }));
            }
            println!("Deleted the stack {name}.");
        }
    }
    Ok(())
}
