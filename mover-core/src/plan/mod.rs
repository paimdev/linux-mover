mod build;
mod model;
mod validate;

use std::collections::HashMap;

use anyhow::Result;

pub use build::build_plan;
pub use model::{MigrationPlan, PassthroughSubvolume, SelectedSubvolume};
pub use validate::{
    check_destination_not_protected, check_fit, validate_plan, FitReport, ProtectedDiskViolation,
    ValidationReport, DEFAULT_CAPACITY_HEADROOM_RATIO,
};

use crate::discovery::sizing::estimate_subvolume_size;
use crate::model::DiscoveryReport;

/// Builds a `MigrationPlan` for the given selected subvolumes, estimating
/// each one's size via `du`. This is the IO-performing counterpart to the
/// pure `build_plan` — use `build_plan` directly in tests.
pub fn plan_migration(
    report: &DiscoveryReport,
    selected_paths: &[String],
    destination_disk_path: &str,
) -> Result<MigrationPlan> {
    let mut sizes = HashMap::new();
    for path in selected_paths {
        if let Some(subvol) = report.btrfs_subvolumes.iter().find(|s| &s.subvol_path == path) {
            let bytes = estimate_subvolume_size(&subvol.mountpoint)?;
            sizes.insert(subvol.mountpoint.clone(), bytes);
        }
    }
    build_plan(report, selected_paths, destination_disk_path, &sizes)
}
