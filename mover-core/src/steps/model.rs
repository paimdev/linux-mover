use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FstabEntryPreview {
    pub mountpoint: String,
    pub subvol_path: String,
    pub uuid_placeholder: String,
    pub mount_options: Vec<String>,
}

/// One concrete unit of work in a migration, in execution order. Each step
/// knows how to render itself as a human-readable command/content preview
/// (`Step::commands`) for dry-run review; real execution is implemented
/// separately (M5) against this same data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Step {
    CreatePartitionTable {
        disk: String,
    },
    /// `size_bytes: None` means "use the rest of the disk".
    CreatePartition {
        disk: String,
        index: u32,
        label: String,
        fs_hint: String,
        size_bytes: Option<u64>,
    },
    FormatVfat {
        partition: String,
        label: String,
    },
    FormatBtrfs {
        partition: String,
        label: String,
    },
    Mount {
        device: String,
        mountpoint: String,
        options: Option<String>,
    },
    CreateSubvolume {
        mountpoint: String,
        subvol_path: String,
    },
    Unmount {
        mountpoint: String,
    },
    CopySubvolumeData {
        source_dir: String,
        dest_dir: String,
    },
    WriteFstab {
        fstab_path: String,
        entries: Vec<FstabEntryPreview>,
    },
    InstallBootloader {
        chroot_path: String,
    },
}

impl Step {
    pub fn phase(&self) -> &'static str {
        match self {
            Step::CreatePartitionTable { .. } | Step::CreatePartition { .. } => "partition",
            Step::FormatVfat { .. } | Step::FormatBtrfs { .. } => "format",
            Step::Mount { .. } | Step::Unmount { .. } => "mount",
            Step::CreateSubvolume { .. } => "subvolume",
            Step::CopySubvolumeData { .. } => "copy",
            Step::WriteFstab { .. } => "fstab",
            Step::InstallBootloader { .. } => "bootloader",
        }
    }

    pub fn description(&self) -> String {
        match self {
            Step::CreatePartitionTable { disk } => format!("Create a fresh GPT partition table on {disk}"),
            Step::CreatePartition { disk, index, label, .. } => {
                format!("Create partition {index} ({label}) on {disk}")
            }
            Step::FormatVfat { partition, label } => format!("Format {partition} as vfat (label {label})"),
            Step::FormatBtrfs { partition, label } => format!("Format {partition} as btrfs (label {label})"),
            Step::Mount { device, mountpoint, .. } => format!("Mount {device} at {mountpoint}"),
            Step::Unmount { mountpoint } => format!("Unmount {mountpoint}"),
            Step::CreateSubvolume { subvol_path, .. } => format!("Create subvolume {subvol_path}"),
            Step::CopySubvolumeData { source_dir, dest_dir } => {
                format!("Copy data from {source_dir} to {dest_dir}")
            }
            Step::WriteFstab { fstab_path, .. } => format!("Write fstab at {fstab_path}"),
            Step::InstallBootloader { chroot_path } => {
                format!("Install bootloader (chroot into {chroot_path})")
            }
        }
    }

    /// Human-readable preview of exactly what this step would run or write.
    /// For process-launching steps these are shell command lines; for
    /// file-writing steps (fstab) these are the lines that would be written.
    pub fn commands(&self) -> Vec<String> {
        match self {
            Step::CreatePartitionTable { disk } => vec![format!("parted -s {disk} mklabel gpt")],
            Step::CreatePartition {
                disk,
                index,
                label,
                fs_hint,
                size_bytes,
            } => {
                let end = match size_bytes {
                    Some(bytes) => format!("{}B", bytes + part_start_offset_bytes(*index)),
                    None => "100%".to_string(),
                };
                let start = format!("{}B", part_start_offset_bytes(*index));
                vec![format!("parted -s {disk} mkpart {label} {fs_hint} {start} {end}")]
            }
            Step::FormatVfat { partition, label } => {
                vec![format!("mkfs.vfat -F32 -n {label} {partition}")]
            }
            Step::FormatBtrfs { partition, label } => {
                vec![format!("mkfs.btrfs -f -L {label} {partition}")]
            }
            Step::Mount {
                device,
                mountpoint,
                options,
            } => match options {
                Some(opts) => vec![format!("mount -o {opts} {device} {mountpoint}")],
                None => vec![format!("mount {device} {mountpoint}")],
            },
            Step::Unmount { mountpoint } => vec![format!("umount {mountpoint}")],
            Step::CreateSubvolume { mountpoint, subvol_path } => {
                vec![format!("btrfs subvolume create {mountpoint}{subvol_path}")]
            }
            Step::CopySubvolumeData { source_dir, dest_dir } => {
                vec![format!(
                    "rsync -aHAXS --numeric-ids {}/ {}/",
                    source_dir.trim_end_matches('/'),
                    dest_dir.trim_end_matches('/')
                )]
            }
            Step::WriteFstab { entries, .. } => entries
                .iter()
                .map(|e| {
                    format!(
                        "UUID={} {} btrfs subvol={},{} 0 0",
                        e.uuid_placeholder,
                        e.mountpoint,
                        e.subvol_path,
                        e.mount_options.join(",")
                    )
                })
                .collect(),
            Step::InstallBootloader { chroot_path } => vec![
                format!("# write new root UUID/subvol into {chroot_path}/etc/kernel/cmdline"),
                format!("arch-chroot {chroot_path} mkinitcpio -P"),
                format!("arch-chroot {chroot_path} limine-install"),
            ],
        }
    }
}

/// 1MiB-aligned start offset for partition `index`, matching the
/// `parted ... 1MiB <end>` convention used for the first partition; this is
/// a placeholder spacing scheme refined once real execution (M5) needs to
/// read back actual free-space offsets from the disk instead of assuming them.
fn part_start_offset_bytes(index: u32) -> u64 {
    1024 * 1024 * index as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_partition_table_renders_parted_mklabel() {
        let step = Step::CreatePartitionTable {
            disk: "/dev/nvme0n1".to_string(),
        };
        assert_eq!(step.phase(), "partition");
        assert_eq!(step.commands(), vec!["parted -s /dev/nvme0n1 mklabel gpt"]);
    }

    #[test]
    fn mount_with_options_renders_dash_o_flag() {
        let step = Step::Mount {
            device: "/dev/nvme0n1p2".to_string(),
            mountpoint: "/mnt/linux-mover/@home".to_string(),
            options: Some("subvol=/@home".to_string()),
        };
        assert_eq!(
            step.commands(),
            vec!["mount -o subvol=/@home /dev/nvme0n1p2 /mnt/linux-mover/@home"]
        );
    }

    #[test]
    fn mount_without_options_has_no_dash_o_flag() {
        let step = Step::Mount {
            device: "/dev/nvme0n1p2".to_string(),
            mountpoint: "/mnt/linux-mover/new".to_string(),
            options: None,
        };
        assert_eq!(step.commands(), vec!["mount /dev/nvme0n1p2 /mnt/linux-mover/new"]);
    }

    #[test]
    fn copy_from_root_does_not_render_a_double_slash() {
        let step = Step::CopySubvolumeData {
            source_dir: "/".to_string(),
            dest_dir: "/mnt/linux-mover/@".to_string(),
        };
        assert_eq!(
            step.commands(),
            vec!["rsync -aHAXS --numeric-ids / /mnt/linux-mover/@/"]
        );
    }

    #[test]
    fn write_fstab_renders_one_line_per_entry() {
        let step = Step::WriteFstab {
            fstab_path: "/mnt/linux-mover/@/etc/fstab".to_string(),
            entries: vec![
                FstabEntryPreview {
                    mountpoint: "/".to_string(),
                    subvol_path: "/@".to_string(),
                    uuid_placeholder: "<new-fs-uuid>".to_string(),
                    mount_options: vec!["noatime".to_string(), "compress=zstd".to_string()],
                },
                FstabEntryPreview {
                    mountpoint: "/var/log".to_string(),
                    subvol_path: "/@log".to_string(),
                    uuid_placeholder: "<new-fs-uuid>".to_string(),
                    mount_options: vec!["noatime".to_string()],
                },
            ],
        };
        let commands = step.commands();
        assert_eq!(commands.len(), 2);
        assert!(commands[0].contains("subvol=/@,noatime,compress=zstd"));
        assert!(commands[1].contains("subvol=/@log,noatime"));
    }

    #[test]
    fn install_bootloader_renders_chroot_sequence() {
        let step = Step::InstallBootloader {
            chroot_path: "/mnt/linux-mover/@".to_string(),
        };
        let commands = step.commands();
        assert!(commands.iter().any(|c| c.contains("mkinitcpio -P")));
        assert!(commands.iter().any(|c| c.contains("limine-install")));
    }
}
