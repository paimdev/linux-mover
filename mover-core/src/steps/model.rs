use serde::{Deserialize, Serialize};

/// CachyOS doesn't use static `/etc/mkinitcpio.d/*.preset` files — they're
/// generated on demand by this same hook script pacman would normally
/// trigger on a real kernel install/upgrade. A bare `mkinitcpio -P` inside a
/// fresh chroot finds no presets to act on and fails outright (confirmed by
/// a real migration run: "No presets found in /etc/mkinitcpio.d").
pub(crate) const MKINITCPIO_GENERATE_SCRIPT: &str = r#"for d in /usr/lib/modules/*/; do
  if [ -f "${d}pkgbase" ]; then
    echo "${d}vmlinuz"
  fi
done | /usr/share/libalpm/scripts/mkinitcpio install"#;

/// Successfully building an initramfs doesn't by itself register a Limine
/// boot entry inside a chroot the way it does during a live pacman
/// transaction — confirmed by a real run where mkinitcpio succeeded but
/// /boot/limine.conf was never created. Add one explicitly per kernel found.
pub(crate) const LIMINE_ADD_KERNEL_ENTRIES_SCRIPT: &str = r#"for d in /usr/lib/modules/*/; do
  f="${d}pkgbase"
  [ -f "$f" ] || continue
  pkgbase=$(cat "$f")
  vmlinuz="/boot/vmlinuz-${pkgbase}"
  initramfs="/boot/initramfs-${pkgbase}.img"
  if [ -f "$vmlinuz" ] && [ -f "$initramfs" ]; then
    limine-entry-tool --add-kernel "$pkgbase" "$vmlinuz" "$initramfs" --comment "$pkgbase" || true
  fi
done"#;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FstabFsType {
    Btrfs { subvol_path: String },
    Vfat,
    /// A subvolume that stays on its original disk (e.g. `/home`, left on
    /// the source drive by choice). Unlike `Btrfs`, its filesystem UUID is
    /// already concretely known at plan-build time — it's the *source*
    /// disk's existing UUID, not a new one only discoverable after
    /// formatting — so it's carried directly in `uuid_placeholder` rather
    /// than resolved from execution state.
    BtrfsPassthrough { subvol_path: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FstabEntryPreview {
    pub mountpoint: String,
    pub fs_type: FstabFsType,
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
                .map(|e| match &e.fs_type {
                    FstabFsType::Btrfs { subvol_path } | FstabFsType::BtrfsPassthrough { subvol_path } => format!(
                        "UUID={} {} btrfs subvol={},{} 0 0",
                        e.uuid_placeholder,
                        e.mountpoint,
                        subvol_path,
                        e.mount_options.join(",")
                    ),
                    FstabFsType::Vfat => format!(
                        "UUID={} {} vfat {} 0 2",
                        e.uuid_placeholder,
                        e.mountpoint,
                        e.mount_options.join(",")
                    ),
                })
                .collect(),
            Step::InstallBootloader {
                chroot_path,
                root_subvol_path,
            } => vec![
                format!(
                    "echo 'root=UUID=<new-fs-uuid> rootflags=subvol={root_subvol_path} rw' > {chroot_path}/etc/kernel/cmdline"
                ),
                format!(
                    "# if {chroot_path}/etc/default/limine exists, patch its KERNEL_CMDLINE[default] to match \
                     (it silently overrides /etc/kernel/cmdline with whatever UUID the source system had otherwise)"
                ),
                format!("arch-chroot {chroot_path} bash -c '{MKINITCPIO_GENERATE_SCRIPT}'"),
                format!("arch-chroot {chroot_path} bash -c '{LIMINE_ADD_KERNEL_ENTRIES_SCRIPT}'"),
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
                    fs_type: FstabFsType::Btrfs {
                        subvol_path: "/@".to_string(),
                    },
                    uuid_placeholder: "<new-fs-uuid>".to_string(),
                    mount_options: vec!["noatime".to_string(), "compress=zstd".to_string()],
                },
                FstabEntryPreview {
                    mountpoint: "/var/log".to_string(),
                    fs_type: FstabFsType::Btrfs {
                        subvol_path: "/@log".to_string(),
                    },
                    uuid_placeholder: "<new-fs-uuid>".to_string(),
                    mount_options: vec!["noatime".to_string()],
                },
                FstabEntryPreview {
                    mountpoint: "/boot".to_string(),
                    fs_type: FstabFsType::Vfat,
                    uuid_placeholder: "<esp-fs-uuid>".to_string(),
                    mount_options: vec!["umask=0077".to_string()],
                },
            ],
        };
        let commands = step.commands();
        assert_eq!(commands.len(), 3);
        assert!(commands[0].contains("subvol=/@,noatime,compress=zstd"));
        assert!(commands[1].contains("subvol=/@log,noatime"));
        assert!(commands[2].contains("UUID=<esp-fs-uuid> /boot vfat umask=0077 0 2"));
    }

    #[test]
    fn install_bootloader_renders_chroot_sequence() {
        let step = Step::InstallBootloader {
            chroot_path: "/mnt/linux-mover/@".to_string(),
            root_subvol_path: "/@".to_string(),
        };
        let commands = step.commands();
        // Not a bare `mkinitcpio -P`: CachyOS has no static presets for it
        // to act on, so this must drive the same per-kernel install script
        // a real pacman kernel upgrade would trigger.
        assert!(commands.iter().any(|c| c.contains("mkinitcpio") && c.contains("install")));
        assert!(commands.iter().any(|c| c.contains("limine-entry-tool") && c.contains("--add-kernel")));
        assert!(commands.iter().any(|c| c.contains("limine-install")));
        assert!(commands.iter().any(|c| c.contains("rootflags=subvol=/@")));
        assert!(commands.iter().any(|c| c.contains("etc/default/limine")));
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
