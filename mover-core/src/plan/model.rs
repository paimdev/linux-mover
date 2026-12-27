use serde::{Deserialize, Serialize};

/// One btrfs subvolume selected to migrate to the destination disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectedSubvolume {
    /// e.g. `/@home`
    pub subvol_path: String,
    /// Where it's currently mounted, e.g. `/home`.
    pub mountpoint: String,
    /// Carried forward verbatim onto the destination's fstab entry.
    pub mount_options: Vec<String>,
    /// Best-effort `du`-based size estimate in bytes, captured at plan-build time.
    pub estimated_bytes: u64,
}

/// A fully-specified migration: which subvolumes move, and where to.
/// Anything not listed in `selected_subvolumes` stays on its current disk —
/// this plan format has no notion of "the rest", only of what moves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigrationPlan {
    pub destination_disk_path: String,
    /// Size of the new EFI System Partition to create on the destination,
    /// carried forward from the source's current `/boot` partition size.
    pub esp_size_bytes: u64,
    pub selected_subvolumes: Vec<SelectedSubvolume>,
}

impl MigrationPlan {
    pub fn total_selected_bytes(&self) -> u64 {
        self.selected_subvolumes
            .iter()
            .map(|s| s.estimated_bytes)
            .sum()
    }
}
