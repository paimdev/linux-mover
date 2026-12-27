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
    /// Boundaries are whole mebibytes, not raw bytes: `parted`'s byte-offset
    /// `END` argument is inclusive, which makes chaining exact byte
    /// boundaries between partitions off-by-one-sector-prone. Whole-MiB
    /// boundaries are the standard, unambiguous convention (the same one the
    /// Arch wiki's own partitioning examples use) — partition 2's
    /// `start_mib` must equal partition 1's `end_mib`.
    /// `end_mib: None` means "use the rest of the disk" (parted's `100%`).
    CreatePartition {
        disk: String,
        index: u32,
        label: String,
        fs_hint: String,
        start_mib: u64,
        end_mib: Option<u64>,
    },
    /// Tells the kernel to re-read the partition table so the new partition
    /// device nodes actually appear before anything tries to use them.
    SettlePartitionTable {
        disk: String,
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
        /// e.g. `/@` — used to build the `rootflags=subvol=...` kernel
        /// cmdline entry.
        root_subvol_path: String,
    },
}

impl Step {
    pub fn phase(&self) -> &'static str {
        match self {
            Step::CreatePartitionTable { .. } | Step::CreatePartition { .. } | Step::SettlePartitionTable { .. } => {
                "partition"
            }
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
            Step::SettlePartitionTable { disk } => {
                format!("Wait for the kernel to notice {disk}'s new partition table")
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
            Step::InstallBootloader { chroot_path, .. } => {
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
                label,
                fs_hint,
                start_mib,
                end_mib,
                ..
            } => {
                let start = format!("{start_mib}MiB");
                let end = match end_mib {
                    Some(mib) => format!("{mib}MiB"),
                    None => "100%".to_string(),
                };
                vec![format!("parted -s {disk} mkpart {label} {fs_hint} {start} {end}")]
            }
            Step::SettlePartitionTable { disk } => {
                vec![format!("partprobe {disk}"), "udevadm settle".to_string()]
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
                // -x (one-file-system) is load-bearing, not optional: copying
                // from "/" without it recurses into every nested btrfs
                // subvolume reachable underneath (snapper's .snapshots, the
                // scratch mount this very copy writes to, /home, etc.),
                // producing a bloated/incorrect copy instead of just @'s
                // own content. Confirmed by a real migration run that wrote
                // 150GB+ of old .snapshots data before this flag was added.
                vec![format!(
                    "rsync -aHAXSx --numeric-ids {}/ {}/",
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
            Step::InstallBootloader {
                chroot_path,
                root_subvol_path,
            } => vec![
                format!(
                    "echo 'root=UUID=<new-fs-uuid> rootflags=subvol={root_subvol_path} rw' > {chroot_path}/etc/kernel/cmdline"
                ),
                format!("arch-chroot {chroot_path} mkinitcpio -P"),
                format!("arch-chroot {chroot_path} limine-install"),
            ],
        }
    }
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
            vec!["rsync -aHAXSx --numeric-ids / /mnt/linux-mover/@/"]
        );
    }

    #[test]
    fn copy_command_always_includes_one_file_system_flag() {
        // Regression test for a real migration run that copied 150GB+ of
        // unwanted data (snapper's .snapshots subvolumes) because this flag
        // was missing: without it, copying from "/" crosses into every
        // nested btrfs subvolume reachable underneath instead of stopping
        // at the one being copied.
        let step = Step::CopySubvolumeData {
            source_dir: "/".to_string(),
            dest_dir: "/mnt/linux-mover/@".to_string(),
        };
        assert!(step.commands()[0].contains("-aHAXSx"));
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
            root_subvol_path: "/@".to_string(),
        };
        let commands = step.commands();
        assert!(commands.iter().any(|c| c.contains("mkinitcpio -P")));
        assert!(commands.iter().any(|c| c.contains("limine-install")));
        assert!(commands.iter().any(|c| c.contains("rootflags=subvol=/@")));
    }

    #[test]
    fn settle_partition_table_renders_partprobe_and_udevadm() {
        let step = Step::SettlePartitionTable {
            disk: "/dev/nvme0n1".to_string(),
        };
        assert_eq!(step.phase(), "partition");
        assert_eq!(step.commands(), vec!["partprobe /dev/nvme0n1", "udevadm settle"]);
    }
}
