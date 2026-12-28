use std::collections::HashMap;

use anyhow::{Context, Result};

use crate::model::DiscoveryReport;
use crate::plan::model::{MigrationPlan, PassthroughSubvolume, SelectedSubvolume};

/// Builds a `MigrationPlan` from already-known subvolume sizes (keyed by
/// mountpoint). Pure and unit-testable — the actual `du` calls to produce
/// `sizes` happen in `plan_migration`, not here.
pub fn build_plan(
    report: &DiscoveryReport,
    selected_paths: &[String],
    destination_disk_path: &str,
    sizes: &HashMap<String, u64>,
) -> Result<MigrationPlan> {
    let esp_size_bytes = report
        .disks
        .iter()
        .flat_map(|d| &d.partitions)
        .find(|p| p.mountpoints.iter().any(|m| m == "/boot"))
        .map(|p| p.size_bytes)
        .context("no partition mounted at /boot was found to size the new ESP from")?;

    let mut selected_subvolumes = Vec::with_capacity(selected_paths.len());
    for path in selected_paths {
        let subvol = report
            .btrfs_subvolumes
            .iter()
            .find(|s| &s.subvol_path == path)
            .with_context(|| format!("no mounted btrfs subvolume found matching {path:?}"))?;
        let estimated_bytes = *sizes
            .get(&subvol.mountpoint)
            .with_context(|| format!("no size estimate available for {:?}", subvol.mountpoint))?;
        selected_subvolumes.push(SelectedSubvolume {
            subvol_path: subvol.subvol_path.clone(),
            mountpoint: subvol.mountpoint.clone(),
            mount_options: subvol.mount_options.clone(),
            estimated_bytes,
        });
    }
    // Anything sharing the root's filesystem that wasn't selected still
    // needs to end up mounted *somewhere* on the destination system (most
    // importantly /home: without it, nothing copied from the source's /etc
    // ever points there, and a login session has no home directory to use
    // at all). It stays on its original disk, so it gets a passthrough
    // fstab entry back to where it already lives instead of being migrated.
    let root_subvol = report
        .btrfs_subvolumes
        .iter()
        .find(|s| s.mountpoint == "/")
        .context("no subvolume mounted at / was found")?;
    let passthrough_subvolumes = report
        .btrfs_subvolumes
        .iter()
        .filter(|s| s.filesystem_uuid == root_subvol.filesystem_uuid)
        .filter(|s| !selected_paths.iter().any(|p| p == &s.subvol_path))
        .map(|s| PassthroughSubvolume {
            subvol_path: s.subvol_path.clone(),
            mountpoint: s.mountpoint.clone(),
            source_device: s.source_device.clone(),
            filesystem_uuid: s.filesystem_uuid.clone(),
            mount_options: s.mount_options.clone(),
        })
        .collect();

    Ok(MigrationPlan {
        destination_disk_path: destination_disk_path.to_string(),
        esp_size_bytes,
        selected_subvolumes,
        passthrough_subvolumes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BtrfsSubvolume, Disk, Partition};

    fn subvol(subvol_path: &str, mountpoint: &str) -> BtrfsSubvolume {
        subvol_on_fs(subvol_path, mountpoint, "uuid-1")
    }

    fn subvol_on_fs(subvol_path: &str, mountpoint: &str, filesystem_uuid: &str) -> BtrfsSubvolume {
        BtrfsSubvolume {
            subvol_path: subvol_path.to_string(),
            subvol_id: 1,
            mountpoint: mountpoint.to_string(),
            source_device: "/dev/sda2".to_string(),
            filesystem_uuid: filesystem_uuid.to_string(),
            mount_options: vec!["compress=zstd:3".to_string()],
            filesystem_size_bytes: 1000,
            filesystem_used_bytes: 500,
            filesystem_avail_bytes: 500,
        }
    }

    fn report_with_boot(btrfs_subvolumes: Vec<BtrfsSubvolume>) -> DiscoveryReport {
        DiscoveryReport {
            disks: vec![Disk {
                name: "sda".to_string(),
                path: "/dev/sda".to_string(),
                size_bytes: 1_000_000_000_000,
                model: None,
                transport: None,
                partitions: vec![Partition {
                    name: "sda1".to_string(),
                    path: "/dev/sda1".to_string(),
                    size_bytes: 4_000_000_000,
                    fstype: Some("vfat".to_string()),
                    label: None,
                    uuid: None,
                    partuuid: None,
                    mountpoints: vec!["/boot".to_string()],
                }],
            }],
            btrfs_subvolumes,
        }
    }

    #[test]
    fn builds_plan_from_selected_paths_and_sizes() {
        let report = report_with_boot(vec![subvol("/@", "/"), subvol("/@home", "/home")]);
        let sizes = HashMap::from([("/".to_string(), 90u64)]);
        let plan = build_plan(&report, &["/@".to_string()], "/dev/nvme0n1", &sizes).unwrap();

        assert_eq!(plan.destination_disk_path, "/dev/nvme0n1");
        assert_eq!(plan.esp_size_bytes, 4_000_000_000);
        assert_eq!(plan.selected_subvolumes.len(), 1);
        assert_eq!(plan.selected_subvolumes[0].estimated_bytes, 90);
        assert_eq!(
            plan.selected_subvolumes[0].mount_options,
            vec!["compress=zstd:3".to_string()]
        );
        assert_eq!(plan.passthrough_subvolumes.len(), 1);
        assert_eq!(plan.passthrough_subvolumes[0].subvol_path, "/@home");
        assert_eq!(plan.passthrough_subvolumes[0].mountpoint, "/home");
    }

    #[test]
    fn passthrough_excludes_subvolumes_on_a_different_filesystem() {
        let report = report_with_boot(vec![
            subvol("/@", "/"),
            subvol_on_fs("/", "/mnt/storage", "unrelated-disk-uuid"),
        ]);
        let sizes = HashMap::from([("/".to_string(), 90u64)]);
        let plan = build_plan(&report, &["/@".to_string()], "/dev/nvme0n1", &sizes).unwrap();
        assert!(plan.passthrough_subvolumes.is_empty());
    }

    #[test]
    fn errors_when_selected_path_is_not_a_mounted_subvolume() {
        let report = report_with_boot(vec![subvol("/@", "/")]);
        let result = build_plan(&report, &["/@nonexistent".to_string()], "/dev/nvme0n1", &HashMap::new());
        assert!(result.is_err());
    }

    #[test]
    fn errors_when_size_estimate_is_missing() {
        let report = report_with_boot(vec![subvol("/@", "/")]);
        let result = build_plan(&report, &["/@".to_string()], "/dev/nvme0n1", &HashMap::new());
        assert!(result.is_err());
    }

    #[test]
    fn errors_when_no_boot_partition_is_found() {
        let report = DiscoveryReport {
            disks: vec![],
            btrfs_subvolumes: vec![subvol("/@", "/")],
        };
        let sizes = HashMap::from([("/".to_string(), 90u64)]);
        let result = build_plan(&report, &["/@".to_string()], "/dev/nvme0n1", &sizes);
        assert!(result.is_err());
    }
}
