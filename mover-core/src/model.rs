use serde::{Deserialize, Serialize};

/// A physical block device (e.g. `/dev/sda`, `/dev/nvme0n1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub model: Option<String>,
    pub transport: Option<String>,
    pub partitions: Vec<Partition>,
}

/// A partition on a `Disk`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Partition {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub fstype: Option<String>,
    pub label: Option<String>,
    pub uuid: Option<String>,
    pub partuuid: Option<String>,
    /// All active mountpoints for this partition (a btrfs partition with several
    /// subvolumes mounted separately shows up here once per mountpoint).
    pub mountpoints: Vec<String>,
}

/// A single mounted btrfs subvolume, as seen from the live system (not every
/// subvolume that exists on disk — only ones currently mounted somewhere).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BtrfsSubvolume {
    /// e.g. `/@home`
    pub subvol_path: String,
    pub subvol_id: u64,
    /// Where this subvolume is mounted, e.g. `/home`.
    pub mountpoint: String,
    /// Backing block device, e.g. `/dev/sda2`.
    pub source_device: String,
    /// UUID of the btrfs filesystem this subvolume belongs to.
    pub filesystem_uuid: String,
    pub mount_options: Vec<String>,
    pub filesystem_size_bytes: u64,
    pub filesystem_used_bytes: u64,
    pub filesystem_avail_bytes: u64,
}

/// Full snapshot of the system's storage topology.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DiscoveryReport {
    pub disks: Vec<Disk>,
    pub btrfs_subvolumes: Vec<BtrfsSubvolume>,
}
