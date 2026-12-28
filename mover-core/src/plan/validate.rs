use serde::{Deserialize, Serialize};

use crate::model::DiscoveryReport;
use crate::plan::model::MigrationPlan;

/// Below this fraction of destination capacity, btrfs starts risking
/// "no space left" errors from chunk-allocation fragmentation even though
/// nominal free space remains — so fit is checked against a soft ceiling,
/// not raw byte-for-byte capacity.
pub const DEFAULT_CAPACITY_HEADROOM_RATIO: f64 = 0.85;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitReport {
    pub total_selected_bytes: u64,
    pub destination_capacity_bytes: u64,
    pub usable_capacity_bytes: u64,
    pub fits: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProtectedDiskViolation {
    pub disk_path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub fit: FitReport,
    pub protected_disk_violation: Option<ProtectedDiskViolation>,
}

impl ValidationReport {
    pub fn is_safe_to_execute(&self) -> bool {
        self.fit.fits && self.protected_disk_violation.is_none()
    }
}

/// Checks whether the plan's selected subvolumes fit within the destination
/// disk's capacity, under a soft headroom ceiling.
pub fn check_fit(plan: &MigrationPlan, destination_capacity_bytes: u64, headroom_ratio: f64) -> FitReport {
    let total_selected_bytes = plan.total_selected_bytes();
    let usable_capacity_bytes = (destination_capacity_bytes as f64 * headroom_ratio) as u64;
    FitReport {
        total_selected_bytes,
        destination_capacity_bytes,
        usable_capacity_bytes,
        fits: total_selected_bytes <= usable_capacity_bytes,
    }
}

/// Refuses to target any disk that currently backs the live `/` or `/boot`
/// mountpoint — the hard safety invariant that stops this tool from ever
/// being pointed at its own boot disk.
pub fn check_destination_not_protected(
    report: &DiscoveryReport,
    destination_disk_path: &str,
) -> Option<ProtectedDiskViolation> {
    for disk in &report.disks {
        if disk.path != destination_disk_path {
            continue;
        }
        for partition in &disk.partitions {
            for guarded in ["/", "/boot"] {
                if partition.mountpoints.iter().any(|m| m == guarded) {
                    return Some(ProtectedDiskViolation {
                        disk_path: disk.path.clone(),
                        reason: format!(
                            "{} on {} is mounted at {guarded}, which is the live system's boot filesystem",
                            partition.path, disk.path
                        ),
                    });
                }
            }
        }
    }
    None
}

/// Runs the full set of safety checks for a plan against a (presumably
/// freshly re-gathered) discovery snapshot.
pub fn validate_plan(
    report: &DiscoveryReport,
    plan: &MigrationPlan,
    headroom_ratio: f64,
) -> Option<ValidationReport> {
    let destination_disk = report
        .disks
        .iter()
        .find(|d| d.path == plan.destination_disk_path)?;
    let fit = check_fit(plan, destination_disk.size_bytes, headroom_ratio);
    let protected_disk_violation = check_destination_not_protected(report, &plan.destination_disk_path);
    Some(ValidationReport {
        fit,
        protected_disk_violation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Disk, Partition};
    use crate::plan::model::SelectedSubvolume;

    fn selected(bytes: u64) -> SelectedSubvolume {
        SelectedSubvolume {
            subvol_path: "/@".to_string(),
            mountpoint: "/".to_string(),
            mount_options: vec![],
            estimated_bytes: bytes,
        }
    }

    fn disk(path: &str, size_bytes: u64, mountpoints: Vec<&str>) -> Disk {
        Disk {
            name: path.trim_start_matches("/dev/").to_string(),
            path: path.to_string(),
            size_bytes,
            model: None,
            transport: None,
            partitions: vec![Partition {
                name: format!("{}1", path.trim_start_matches("/dev/")),
                path: format!("{path}1"),
                size_bytes,
                fstype: Some("btrfs".to_string()),
                label: None,
                uuid: None,
                partuuid: None,
                mountpoints: mountpoints.into_iter().map(str::to_string).collect(),
            }],
        }
    }

    #[test]
    fn fits_within_headroom_ceiling() {
        let plan = MigrationPlan {
            destination_disk_path: "/dev/nvme0n1".to_string(),
            esp_size_bytes: 4_000_000_000,
            passthrough_subvolumes: vec![],
            selected_subvolumes: vec![selected(400)],
        };
        let report = check_fit(&plan, 1000, 0.85);
        assert_eq!(report.usable_capacity_bytes, 850);
        assert!(report.fits);
    }

    #[test]
    fn rejects_selection_over_the_headroom_ceiling_even_if_under_raw_capacity() {
        let plan = MigrationPlan {
            destination_disk_path: "/dev/nvme0n1".to_string(),
            esp_size_bytes: 4_000_000_000,
            passthrough_subvolumes: vec![],
            selected_subvolumes: vec![selected(900)], // under 1000 raw, over 850 ceiling
        };
        let report = check_fit(&plan, 1000, 0.85);
        assert!(!report.fits);
    }

    #[test]
    fn flags_destination_disk_backing_live_root() {
        let report = DiscoveryReport {
            disks: vec![disk("/dev/sda", 1000, vec!["/"])],
            btrfs_subvolumes: vec![],
        };
        let violation = check_destination_not_protected(&report, "/dev/sda").unwrap();
        assert!(violation.reason.contains('/'));
    }

    #[test]
    fn flags_destination_disk_backing_live_boot() {
        let report = DiscoveryReport {
            disks: vec![disk("/dev/sda", 1000, vec!["/boot"])],
            btrfs_subvolumes: vec![],
        };
        assert!(check_destination_not_protected(&report, "/dev/sda").is_some());
    }

    #[test]
    fn allows_destination_disk_with_no_protected_mountpoints() {
        let report = DiscoveryReport {
            disks: vec![
                disk("/dev/sda", 1000, vec!["/"]),
                disk("/dev/nvme0n1", 500, vec![]),
            ],
            btrfs_subvolumes: vec![],
        };
        assert!(check_destination_not_protected(&report, "/dev/nvme0n1").is_none());
    }

    #[test]
    fn validate_plan_combines_fit_and_protected_disk_checks() {
        let report = DiscoveryReport {
            disks: vec![disk("/dev/nvme0n1", 1000, vec![])],
            btrfs_subvolumes: vec![],
        };
        let plan = MigrationPlan {
            destination_disk_path: "/dev/nvme0n1".to_string(),
            esp_size_bytes: 4_000_000_000,
            passthrough_subvolumes: vec![],
            selected_subvolumes: vec![selected(400)],
        };
        let validation = validate_plan(&report, &plan, 0.85).unwrap();
        assert!(validation.is_safe_to_execute());
    }

    #[test]
    fn validate_plan_is_none_when_destination_disk_is_gone() {
        let report = DiscoveryReport {
            disks: vec![disk("/dev/sda", 1000, vec!["/"])],
            btrfs_subvolumes: vec![],
        };
        let plan = MigrationPlan {
            destination_disk_path: "/dev/nvme0n1".to_string(),
            esp_size_bytes: 4_000_000_000,
            passthrough_subvolumes: vec![],
            selected_subvolumes: vec![selected(400)],
        };
        assert!(validate_plan(&report, &plan, 0.85).is_none());
    }
}
