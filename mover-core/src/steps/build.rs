use anyhow::Result;

use crate::plan::MigrationPlan;
use crate::steps::disk_paths::partition_device_path;
use crate::steps::model::{FstabEntryPreview, FstabFsType, Step};

const SCRATCH_ROOT: &str = "/mnt/linux-mover";
const ROOT_SUBVOL_PATH: &str = "/@";
const NEW_FS_UUID_PLACEHOLDER: &str = "<new-fs-uuid>";
const ESP_UUID_PLACEHOLDER: &str = "<esp-fs-uuid>";
const MIB: u64 = 1024 * 1024;
/// First partition starts 1MiB in, matching the convention most
/// partitioning tools (and their defaults) use for alignment.
const FIRST_PARTITION_START_MIB: u64 = 1;

fn bytes_to_mib_ceil(bytes: u64) -> u64 {
    bytes.div_ceil(MIB)
}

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

    // Partition 2 must start exactly where partition 1 ends — sequential by
    // construction, not independently derivable from either step alone.
    // Whole-MiB boundaries (not raw bytes) avoid an off-by-one-sector trap:
    // `parted`'s byte-offset END argument is inclusive, so chaining exact
    // byte boundaries between partitions makes the next partition's start
    // land mid-sector; whole MiB values are the convention that sidesteps it.
    let esp_start_mib = FIRST_PARTITION_START_MIB;
    let esp_end_mib = esp_start_mib + bytes_to_mib_ceil(plan.esp_size_bytes);
    let root_start_mib = esp_end_mib;

    let mut steps = vec![
        Step::CreatePartitionTable { disk: disk.clone() },
        Step::CreatePartition {
            disk: disk.clone(),
            index: 1,
            label: "MOVERESP".to_string(),
            fs_hint: "fat32".to_string(),
            start_mib: esp_start_mib,
            end_mib: Some(esp_end_mib),
        },
        Step::CreatePartition {
            disk: disk.clone(),
            index: 2,
            label: "moverroot".to_string(),
            fs_hint: "btrfs".to_string(),
            start_mib: root_start_mib,
            end_mib: None,
        },
        Step::SettlePartitionTable { disk: disk.clone() },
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

    let mut entries: Vec<FstabEntryPreview> = plan
        .selected_subvolumes
        .iter()
        .map(|s| FstabEntryPreview {
            mountpoint: s.mountpoint.clone(),
            fs_type: FstabFsType::Btrfs {
                subvol_path: s.subvol_path.clone(),
            },
            uuid_placeholder: NEW_FS_UUID_PLACEHOLDER.to_string(),
            mount_options: s
                .mount_options
                .iter()
                .filter(|o| !o.starts_with("subvol") && *o != "rw")
                .cloned()
                .collect(),
        })
        .collect();
    // Anything left on its original disk still needs to actually be mounted
    // there — most importantly /home: without an entry for it, nothing
    // after migration ever points at it, so a login session has no home
    // directory and fails outright (confirmed by a real migration run).
    entries.extend(plan.passthrough_subvolumes.iter().map(|s| FstabEntryPreview {
        mountpoint: s.mountpoint.clone(),
        fs_type: FstabFsType::BtrfsPassthrough {
            subvol_path: s.subvol_path.clone(),
        },
        uuid_placeholder: s.filesystem_uuid.clone(),
        mount_options: s
            .mount_options
            .iter()
            .filter(|o| !o.starts_with("subvol") && *o != "rw")
            .cloned()
            .collect(),
    }));
    // Without this, the destination's fstab never mounts the EFI System
    // Partition at /boot — it stays an empty directory on the root
    // subvolume, so later bootloader/kernel updates silently write to the
    // wrong place instead of the real ESP (caught by the ESP actually going
    // unmounted-forever after a real migration run).
    entries.push(FstabEntryPreview {
        mountpoint: "/boot".to_string(),
        fs_type: FstabFsType::Vfat,
        uuid_placeholder: ESP_UUID_PLACEHOLDER.to_string(),
        mount_options: vec!["umask=0077".to_string()],
    });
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
        root_subvol_path: ROOT_SUBVOL_PATH.to_string(),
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
            passthrough_subvolumes: vec![],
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
                "partition", "partition", "partition", "partition", "format", "format", "mount", // top-level mount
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
    fn root_partition_starts_exactly_where_the_esp_partition_ends() {
        let plan = plan_with(vec!["/@"]);
        let steps = build_steps(&plan).unwrap();
        let partitions: Vec<(u64, Option<u64>)> = steps
            .iter()
            .filter_map(|s| match s {
                Step::CreatePartition { start_mib, end_mib, .. } => Some((*start_mib, *end_mib)),
                _ => None,
            })
            .collect();
        assert_eq!(partitions.len(), 2);
        let (esp_start, esp_end) = partitions[0];
        let (root_start, root_end) = partitions[1];
        assert_eq!(esp_start, 1); // 1MiB alignment
        assert_eq!(esp_end, Some(esp_start + bytes_to_mib_ceil(plan.esp_size_bytes)));
        // The exact bug a loopback integration test caught: root previously
        // started at a fixed byte offset derived independently of where the
        // ESP partition actually ended, which parted rejected outright with
        // an off-by-one-sector error (parted's END argument is inclusive).
        assert_eq!(root_start, esp_end.unwrap());
        assert_eq!(root_end, None); // "rest of the disk"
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
        let root_entry = fstab.iter().find(|e| e.mountpoint == "/").unwrap();
        assert_eq!(root_entry.mount_options, vec!["noatime".to_string(), "compress=zstd:3".to_string()]);
    }

    #[test]
    fn fstab_includes_a_passthrough_entry_for_subvolumes_left_on_their_original_disk() {
        let mut plan = plan_with(vec!["/@"]);
        plan.passthrough_subvolumes = vec![crate::plan::PassthroughSubvolume {
            subvol_path: "/@home".to_string(),
            mountpoint: "/home".to_string(),
            source_device: "/dev/sda2".to_string(),
            filesystem_uuid: "old-disk-uuid".to_string(),
            mount_options: vec!["rw".to_string(), "noatime".to_string(), "compress=zstd".to_string()],
        }];
        let steps = build_steps(&plan).unwrap();
        let fstab = steps
            .iter()
            .find_map(|s| match s {
                Step::WriteFstab { entries, .. } => Some(entries.clone()),
                _ => None,
            })
            .unwrap();
        let home_entry = fstab
            .iter()
            .find(|e| e.mountpoint == "/home")
            .expect("fstab must include a passthrough entry for /home");
        assert_eq!(home_entry.uuid_placeholder, "old-disk-uuid");
        assert_eq!(home_entry.mount_options, vec!["noatime".to_string(), "compress=zstd".to_string()]);
        assert_eq!(
            home_entry.fs_type,
            FstabFsType::BtrfsPassthrough {
                subvol_path: "/@home".to_string()
            }
        );
    }

    #[test]
    fn fstab_always_includes_an_esp_entry_mounted_at_boot() {
        let plan = plan_with(vec!["/@"]);
        let steps = build_steps(&plan).unwrap();
        let fstab = steps
            .iter()
            .find_map(|s| match s {
                Step::WriteFstab { entries, .. } => Some(entries.clone()),
                _ => None,
            })
            .unwrap();
        let esp_entry = fstab
            .iter()
            .find(|e| e.mountpoint == "/boot")
            .expect("fstab must mount the ESP at /boot — otherwise bootloader updates silently miss it");
        assert_eq!(esp_entry.fs_type, FstabFsType::Vfat);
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
