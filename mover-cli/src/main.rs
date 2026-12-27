use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use mover_core::plan::{validate_plan, MigrationPlan, DEFAULT_CAPACITY_HEADROOM_RATIO};

#[derive(Parser)]
#[command(name = "mover-cli", about = "Standalone CLI for the Linux install migration tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the current disk/btrfs topology as JSON. Read-only, no root required.
    Discover,
    /// Build a migration plan for the given subvolumes and destination disk.
    Plan {
        /// Disk to migrate to, e.g. /dev/nvme0n1
        #[arg(long)]
        destination: String,
        /// Comma-separated subvolume paths to migrate, e.g. /@,/@root,/@srv,/@cache,/@log
        #[arg(long, value_delimiter = ',')]
        subvolumes: Vec<String>,
        /// Where to write the plan JSON (stdout if omitted)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Re-check a previously built plan against live discovery: protected-disk
    /// guard and destination capacity fit. Exits non-zero if unsafe to execute.
    Validate {
        /// Path to a plan JSON file produced by `plan`
        #[arg(long)]
        plan: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Discover => {
            let report = mover_core::discovery::discover()?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Command::Plan {
            destination,
            subvolumes,
            out,
        } => {
            let report = mover_core::discovery::discover()?;
            let plan = mover_core::plan::plan_migration(&report, &subvolumes, &destination)?;
            let json = serde_json::to_string_pretty(&plan)?;
            match out {
                Some(path) => fs::write(&path, json)
                    .with_context(|| format!("failed to write plan to {}", path.display()))?,
                None => println!("{json}"),
            }
        }
        Command::Validate { plan } => {
            let plan_json = fs::read_to_string(&plan)
                .with_context(|| format!("failed to read plan from {}", plan.display()))?;
            let plan: MigrationPlan =
                serde_json::from_str(&plan_json).context("failed to parse plan JSON")?;
            let report = mover_core::discovery::discover()?;
            let validation = validate_plan(&report, &plan, DEFAULT_CAPACITY_HEADROOM_RATIO)
                .context("destination disk from the plan was not found on this system")?;
            println!("{}", serde_json::to_string_pretty(&validation)?);
            if !validation.is_safe_to_execute() {
                anyhow::bail!("plan failed validation");
            }
        }
    }
    Ok(())
}
