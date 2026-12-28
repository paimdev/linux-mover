use std::collections::HashMap;

use mover_core::model::DiscoveryReport;
use mover_core::plan::{MigrationPlan, ValidationReport, DEFAULT_CAPACITY_HEADROOM_RATIO};
use serde::Serialize;

mod execute;
use execute::execute_migration_plan;

/// Read-only: lists disks/partitions/mounted btrfs subvolumes. No privilege
/// escalation needed or used anywhere in this module — every command here
/// is discovery/planning/preview only. Real destructive execution (M5/M6)
/// is a separate, privilege-escalated path through mover-cli.
#[tauri::command]
fn discover_system() -> Result<DiscoveryReport, String> {
    mover_core::discovery::discover().map_err(|e| e.to_string())
}

/// Builds a plan from sizes the frontend already fetched via
/// `estimate_subvolume_sizes` — never re-runs `du`. The subvolume picker
/// step already pays that cost once; redoing it here would double the wait
/// for no reason.
#[tauri::command]
fn build_migration_plan(destination: String, subvolumes: Vec<String>, sizes: HashMap<String, u64>) -> Result<MigrationPlan, String> {
    let report = mover_core::discovery::discover().map_err(|e| e.to_string())?;
    mover_core::plan::build_plan(&report, &subvolumes, &destination, &sizes).map_err(|e| e.to_string())
}

#[tauri::command]
fn validate_migration_plan(plan: MigrationPlan) -> Result<ValidationReport, String> {
    let report = mover_core::discovery::discover().map_err(|e| e.to_string())?;
    mover_core::plan::validate_plan(&report, &plan, DEFAULT_CAPACITY_HEADROOM_RATIO)
        .ok_or_else(|| format!("destination disk {} was not found on this system", plan.destination_disk_path))
}

/// Best-effort `du`-based size per requested mountpoint, used to drive the
/// subvolume picker's live fit meter before a plan is actually built. Each
/// mountpoint is scanned concurrently — `du` over a large tree (e.g. a
/// 600GB+ /home) can take several seconds, and running N of them serially
/// means paying the sum of all of them instead of just the slowest one.
#[tauri::command]
fn estimate_subvolume_sizes(mountpoints: Vec<String>) -> Result<HashMap<String, u64>, String> {
    std::thread::scope(|scope| {
        mountpoints
            .into_iter()
            .map(|mountpoint| {
                scope.spawn(move || {
                    mover_core::discovery::sizing::estimate_subvolume_size(&mountpoint)
                        .map(|bytes| (mountpoint, bytes))
                        .map_err(|e| e.to_string())
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap_or_else(|_| Err("size estimation thread panicked".to_string())))
            .collect()
    })
}

#[derive(Serialize)]
struct StepPreview {
    phase: String,
    description: String,
    commands: Vec<String>,
}

#[tauri::command]
fn preview_migration_steps(plan: MigrationPlan) -> Result<Vec<StepPreview>, String> {
    let steps = mover_core::steps::build_steps(&plan).map_err(|e| e.to_string())?;
    Ok(steps
        .iter()
        .map(|s| StepPreview {
            phase: s.phase().to_string(),
            description: s.description(),
            commands: s.commands(),
        })
        .collect())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            discover_system,
            build_migration_plan,
            validate_migration_plan,
            preview_migration_steps,
            estimate_subvolume_sizes,
            execute_migration_plan,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
