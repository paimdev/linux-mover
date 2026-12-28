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

/// A subvolume that shares a filesystem with the migrated root but wasn't
/// selected to move. It stays on its original disk — but the destination
/// still needs an fstab entry pointing back to it, or anything relying on
/// it (most importantly `/home`, which a login session needs to exist
/// *somewhere* to work at all) silently ends up missing after migration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassthroughSubvolume {
    pub subvol_path: String,
    pub mountpoint: String,
    pub source_device: String,
    pub filesystem_uuid: String,
    pub mount_options: Vec<String>,
}

/// A fully-specified migration: which subvolumes move, and where to.
/// Anything in `passthrough_subvolumes` stays on its current disk, mounted
/// there via its own fstab entry; there is no third "untouched and
/// unmounted" category — every candidate subvolume ends up in one list or
/// the other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigrationPlan {
    pub destination_disk_path: String,
    /// Size of the new EFI System Partition to create on the destination,
    /// carried forward from the source's current `/boot` partition size.
    pub esp_size_bytes: u64,
    pub selected_subvolumes: Vec<SelectedSubvolume>,
    pub passthrough_subvolumes: Vec<PassthroughSubvolume>,
}

impl MigrationPlan {
    pub fn total_selected_bytes(&self) -> u64 {
        self.selected_subvolumes
            .iter()
            .map(|s| s.estimated_bytes)
            .sum()
    }
}
