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
    /// Run (or preview) the step sequence for a plan. The plan is always
    /// re-validated against live discovery first; an unsafe plan is refused.
    Execute {
        /// Path to a plan JSON file produced by `plan`
        #[arg(long)]
        plan: PathBuf,
        /// Log every step's exact command/content instead of running it.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Actually run the migration for real. Requires --confirm-device.
        #[arg(long, requires = "confirm_device")]
        yes: bool,
        /// Must exactly match the plan's destination disk path, e.g.
        /// /dev/nvme0n1 — a deliberate typed confirmation, not just a flag.
        #[arg(long)]
        confirm_device: Option<String>,
        /// Where to write the persistent NDJSON log (also printed to stdout)
        #[arg(long)]
        log: Option<PathBuf>,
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
        Command::Execute {
            plan,
            dry_run,
            yes,
            confirm_device,
            log,
        } => {
            if !dry_run && !yes {
                anyhow::bail!("pass either --dry-run (preview only) or --yes (run for real)");
            }

            let plan_json = fs::read_to_string(&plan)
                .with_context(|| format!("failed to read plan from {}", plan.display()))?;
            let plan: MigrationPlan =
                serde_json::from_str(&plan_json).context("failed to parse plan JSON")?;

            if yes {
                let confirm_device = confirm_device.expect("clap enforces --confirm-device with --yes");
                if confirm_device != plan.destination_disk_path {
                    anyhow::bail!(
                        "--confirm-device {confirm_device:?} does not match the plan's destination disk {:?} — refusing to execute",
                        plan.destination_disk_path
                    );
                }
            }

            let report = mover_core::discovery::discover()?;
            let validation = validate_plan(&report, &plan, DEFAULT_CAPACITY_HEADROOM_RATIO)
                .context("destination disk from the plan was not found on this system")?;
            if !validation.is_safe_to_execute() {
                anyhow::bail!(
                    "refusing to execute: plan failed validation ({})",
                    serde_json::to_string(&validation)?
                );
            }

            let log_path = log.unwrap_or_else(|| {
                PathBuf::from(format!(
                    "mover-migration-{}.log",
                    chrono::Utc::now().format("%Y%m%d-%H%M%S")
                ))
            });
            let mut logger = mover_core::logging::Logger::to_stdout_and_file(&log_path)?;

            let steps = mover_core::steps::build_steps(&plan)?;
            if dry_run {
                mover_core::steps::dry_run::dry_run(&steps, &mut logger)?;
            } else {
                mover_core::steps::real_run::real_run(&steps, &mut logger)?;
            }
        }
    }
    Ok(())
}
