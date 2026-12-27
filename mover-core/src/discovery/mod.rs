mod btrfs;
mod lsblk;
pub mod sizing;

use anyhow::Result;

use crate::model::DiscoveryReport;

/// Runs `lsblk`/`findmnt` and assembles a full `DiscoveryReport` of the
/// system's storage topology. Entirely read-only, no elevated privileges
/// required.
pub fn discover() -> Result<DiscoveryReport> {
    let disks = lsblk::parse_lsblk_json(&lsblk::run_lsblk()?)?;
    let btrfs_subvolumes = btrfs::parse_btrfs_subvolumes(&btrfs::run_findmnt_btrfs()?)?;
    Ok(DiscoveryReport {
        disks,
        btrfs_subvolumes,
    })
}
