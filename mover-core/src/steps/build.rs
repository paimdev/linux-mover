use anyhow::Result;

use crate::plan::MigrationPlan;
use crate::steps::disk_paths::partition_device_path;
use crate::steps::model::{FstabEntryPreview, Step};

const SCRATCH_ROOT: &str = "/mnt/linux-mover";
const ROOT_SUBVOL_PATH: &str = "/@";
const NEW_FS_UUID_PLACEHOLDER: &str = "<new-fs-uuid>";

fn scratch_top_level() -> String {
    format!("{SCRATCH_ROOT}/new")
}

fn scratch_subvol_mount(subvol_path: &str) -> String {
    format!("{SCRATCH_ROOT}{subvol_path}")
}

/// Builds the full ordered step list for a plan: partition the destination,
/// format it, create the selected subvolumes, copy each one's data in from
/// its live source mountpoint, write the destination's fstab, and install
/// the bootloader. Assumes the root subvolume (`/@`) is always selected —
/// a plan without it can't produce a bootable system.
pub fn build_steps(plan: &MigrationPlan) -> Result<Vec<Step>> {
    anyhow::ensure!(
        plan.selected_subvolumes.iter().any(|s| s.subvol_path == ROOT_SUBVOL_PATH),
        "plan must include the root subvolume ({ROOT_SUBVOL_PATH}) to produce a bootable system"
    );

    let disk = &plan.destination_disk_path;
    let esp_partition = partition_device_path(disk, 1);
    let root_partition = partition_device_path(disk, 2);
    let root_scratch_mount = scratch_subvol_mount(ROOT_SUBVOL_PATH);

    let mut steps = vec![
        Step::CreatePartitionTable { disk: disk.clone() },
        Step::CreatePartition {
            disk: disk.clone(),
            index: 1,
            label: "MOVERESP".to_string(),
            fs_hint: "fat32".to_string(),
            size_bytes: Some(plan.esp_size_bytes),
        },
        Step::CreatePartition {
            disk: disk.clone(),
            index: 2,
            label: "moverroot".to_string(),
            fs_hint: "btrfs".to_string(),
            size_bytes: None,
        },
        Step::FormatVfat {
            partition: esp_partition.clone(),
            label: "MOVERESP".to_string(),
        },
        Step::FormatBtrfs {
            partition: root_partition.clone(),
            label: "moverroot".to_string(),
        },
        Step::Mount {
            device: root_partition.clone(),
            mountpoint: scratch_top_level(),
            options: None,
        },
    ];

    for subvol in &plan.selected_subvolumes {
        steps.push(Step::CreateSubvolume {
            mountpoint: scratch_top_level(),
            subvol_path: subvol.subvol_path.clone(),
        });
    }
    steps.push(Step::Unmount {
        mountpoint: scratch_top_level(),
    });

    for subvol in &plan.selected_subvolumes {
        let mountpoint = scratch_subvol_mount(&subvol.subvol_path);
        steps.push(Step::Mount {
            device: root_partition.clone(),
            mountpoint: mountpoint.clone(),
            options: Some(format!("subvol={}", subvol.subvol_path)),
        });
        steps.push(Step::CopySubvolumeData {
            source_dir: subvol.mountpoint.clone(),
            dest_dir: mountpoint.clone(),
        });
        steps.push(Step::Unmount { mountpoint });
    }

    // Root must be mounted again (plus the new ESP, for the bootloader step)
    // before fstab is written and the bootloader is installed inside it.
    steps.push(Step::Mount {
        device: root_partition.clone(),
        mountpoint: root_scratch_mount.clone(),
        options: Some(format!("subvol={ROOT_SUBVOL_PATH}")),
    });

    let entries = plan
        .selected_subvolumes
        .iter()
        .map(|s| FstabEntryPreview {
            mountpoint: s.mountpoint.clone(),
            subvol_path: s.subvol_path.clone(),
            uuid_placeholder: NEW_FS_UUID_PLACEHOLDER.to_string(),
            mount_options: s
                .mount_options
                .iter()
                .filter(|o| !o.starts_with("subvol") && *o != "rw")
                .cloned()
                .collect(),
        })
        .collect();
    steps.push(Step::WriteFstab {
        fstab_path: format!("{root_scratch_mount}/etc/fstab"),
        entries,
    });

    let esp_mountpoint = format!("{root_scratch_mount}/boot");
    steps.push(Step::Mount {
        device: esp_partition,
        mountpoint: esp_mountpoint.clone(),
        options: None,
    });
    steps.push(Step::InstallBootloader {
        chroot_path: root_scratch_mount.clone(),
    });
    steps.push(Step::Unmount {
        mountpoint: esp_mountpoint,
    });
    steps.push(Step::Unmount {
        mountpoint: root_scratch_mount,
    });

    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::SelectedSubvolume;

    fn plan_with(subvols: Vec<&str>) -> MigrationPlan {
        MigrationPlan {
            destination_disk_path: "/dev/nvme0n1".to_string(),
            esp_size_bytes: 4_000_000_000,
            selected_subvolumes: subvols
                .into_iter()
                .map(|p| SelectedSubvolume {
                    subvol_path: p.to_string(),
                    mountpoint: if p == "/@" { "/".to_string() } else { format!("/mnt{p}") },
                    mount_options: vec!["rw".to_string(), "noatime".to_string(), "compress=zstd:3".to_string()],
                    estimated_bytes: 1000,
                })
                .collect(),
        }
    }

    #[test]
    fn rejects_plan_without_root_subvolume() {
        let plan = plan_with(vec!["/@log"]);
        assert!(build_steps(&plan).is_err());
    }

    #[test]
    fn builds_steps_in_the_expected_order_for_a_single_subvolume() {
        let plan = plan_with(vec!["/@"]);
        let steps = build_steps(&plan).unwrap();
        let phases: Vec<&str> = steps.iter().map(Step::phase).collect();
        assert_eq!(
            phases,
            vec![
                "partition", "partition", "partition", "format", "format", "mount", // top-level mount
                "subvolume", "mount", // unmount top-level
                "mount", "copy", "mount", // mount @, copy, unmount @
                "mount", // remount root for fstab/bootloader
                "fstab", "mount", "bootloader", "mount", "mount",
            ]
        );
    }

    #[test]
    fn uses_nvme_partition_naming_for_destination_disk() {
        let plan = plan_with(vec!["/@"]);
        let steps = build_steps(&plan).unwrap();
        let has_p1 = steps.iter().any(|s| matches!(s, Step::FormatVfat { partition, .. } if partition == "/dev/nvme0n1p1"));
        let has_p2 = steps.iter().any(|s| matches!(s, Step::FormatBtrfs { partition, .. } if partition == "/dev/nvme0n1p2"));
        assert!(has_p1 && has_p2);
    }

    #[test]
    fn fstab_entry_mount_options_drop_rw_and_subvol_but_keep_the_rest() {
        let plan = plan_with(vec!["/@"]);
        let steps = build_steps(&plan).unwrap();
        let fstab = steps
            .iter()
            .find_map(|s| match s {
                Step::WriteFstab { entries, .. } => Some(entries.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(fstab.len(), 1);
        assert_eq!(fstab[0].mount_options, vec!["noatime".to_string(), "compress=zstd:3".to_string()]);
    }

    #[test]
    fn copies_each_selected_subvolume_from_its_live_mountpoint() {
        let plan = plan_with(vec!["/@", "/@log"]);
        let steps = build_steps(&plan).unwrap();
        let copies: Vec<(&str, &str)> = steps
            .iter()
            .filter_map(|s| match s {
                Step::CopySubvolumeData { source_dir, dest_dir } => Some((source_dir.as_str(), dest_dir.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(copies.len(), 2);
        assert!(copies.contains(&("/", "/mnt/linux-mover/@")));
        assert!(copies.contains(&("/mnt/@log", "/mnt/linux-mover/@log")));
    }
}
