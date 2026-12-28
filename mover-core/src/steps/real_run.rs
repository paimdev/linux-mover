use std::fs;
use std::process::Command;

use anyhow::{Context, Result};

use crate::logging::{LogEvent, Logger};
use crate::steps::model::{
    FstabEntryPreview, FstabFsType, Step, LIMINE_ADD_KERNEL_ENTRIES_SCRIPT, MKINITCPIO_GENERATE_SCRIPT,
};

/// State threaded through a real run: the destination's new filesystem UUIDs
/// are only known after `FormatBtrfs`/`FormatVfat` actually run, but
/// `WriteFstab` and `InstallBootloader` need them — the plan only carries
/// placeholders since it's built before either filesystem exists.
#[derive(Default)]
struct ExecutionState {
    new_fs_uuid: Option<String>,
    esp_fs_uuid: Option<String>,
}

/// Executes every step for real, in order, bailing out (and logging an
/// error) on the first failure. Each step is only attempted after the
/// previous one fully succeeded — there is no partial-step rollback; a
/// failed run leaves whatever was already done in place for inspection.
pub fn real_run(steps: &[Step], logger: &mut Logger) -> Result<()> {
    let total = steps.len();
    let mut state = ExecutionState::default();
    for (i, step) in steps.iter().enumerate() {
        let index = i + 1;
        if let Err(err) = execute_one(step, &mut state) {
            let event = LogEvent::for_step(
                step.phase(),
                index,
                total,
                format!("FAILED: {}: {err}", step.description()),
                step.commands(),
                false,
            );
            logger.log(&event).ok();
            return Err(err.context(format!(
                "step {index}/{total} failed: {}",
                step.description()
            )));
        }
        let event = LogEvent::for_step(step.phase(), index, total, step.description(), step.commands(), false);
        logger.log(&event)?;
    }
    Ok(())
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("failed to execute {program}"))?;
    if !output.status.success() {
        anyhow::bail!(
            "{program} {} exited with {}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn blkid_uuid(partition: &str) -> Result<String> {
    let output = Command::new("blkid")
        .args(["-s", "UUID", "-o", "value", partition])
        .output()
        .context("failed to execute blkid")?;
    if !output.status.success() {
        anyhow::bail!("blkid could not read a UUID for {partition}");
    }
    Ok(String::from_utf8(output.stdout)
        .context("blkid output was not valid UTF-8")?
        .trim()
        .to_string())
}

/// Normally a no-op (on a real root subvolume copy, `/etc` already exists),
/// but defensive rather than assumed — the copy step is just an rsync of
/// whatever the source had.
fn create_parent_dir(path: &str) -> Result<()> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        fs::create_dir_all(parent).with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    Ok(())
}

/// Replaces a `KERNEL_CMDLINE[default]` line in `/etc/default/limine`'s
/// content with `new_cmdline`, leaving every other line untouched. If no
/// such line exists, the content is returned unchanged — `/etc/kernel/
/// cmdline` is already authoritative in that case, nothing to override.
///
/// This file is copied verbatim from the source system, which can hardcode
/// a stale cmdline (with the *old* disk's UUID) that silently overrides the
/// freshly-written `/etc/kernel/cmdline` — confirmed by a real migration
/// where the generated boot entry kept booting the old UUID until this was
/// found and patched by hand.
fn patch_kernel_cmdline_default(content: &str, new_cmdline: &str) -> String {
    let patched = content
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("KERNEL_CMDLINE[default]") {
                format!("KERNEL_CMDLINE[default]+=\"{new_cmdline}\"")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{patched}\n")
}

fn render_fstab(entries: &[FstabEntryPreview], root_uuid: &str, esp_uuid: Option<&str>) -> Result<String> {
    entries
        .iter()
        .map(|e| match &e.fs_type {
            FstabFsType::Btrfs { subvol_path } => Ok(format!(
                "UUID={root_uuid} {} btrfs subvol={subvol_path},{} 0 0\n",
                e.mountpoint,
                e.mount_options.join(",")
            )),
            FstabFsType::Vfat => {
                let uuid = esp_uuid.context("no ESP filesystem UUID known yet — FormatVfat must run before WriteFstab")?;
                Ok(format!(
                    "UUID={uuid} {} vfat {} 0 2\n",
                    e.mountpoint,
                    e.mount_options.join(",")
                ))
            }
            // Already a concrete, real UUID set at plan-build time (the
            // source disk's own, existing filesystem) - never a runtime
            // placeholder, so no lookup against execution state is needed.
            FstabFsType::BtrfsPassthrough { subvol_path } => Ok(format!(
                "UUID={} {} btrfs subvol={subvol_path},{} 0 0\n",
                e.uuid_placeholder,
                e.mountpoint,
                e.mount_options.join(",")
            )),
        })
        .collect()
}

fn execute_one(step: &Step, state: &mut ExecutionState) -> Result<()> {
    match step {
        Step::CreatePartitionTable { disk } => run("parted", &["-s", disk, "mklabel", "gpt"]),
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
            run("parted", &["-s", disk, "mkpart", label, fs_hint, &start, &end])
        }
        Step::SettlePartitionTable { disk } => {
            run("partprobe", &[disk.as_str()])?;
            run("udevadm", &["settle"])
        }
        Step::FormatVfat { partition, label } => {
            run("mkfs.vfat", &["-F32", "-n", label, partition])?;
            state.esp_fs_uuid = Some(blkid_uuid(partition)?);
            Ok(())
        }
        Step::FormatBtrfs { partition, label } => {
            run("mkfs.btrfs", &["-f", "-L", label, partition])?;
            state.new_fs_uuid = Some(blkid_uuid(partition)?);
            Ok(())
        }
        Step::Mount {
            device,
            mountpoint,
            options,
        } => {
            fs::create_dir_all(mountpoint)
                .with_context(|| format!("failed to create mountpoint directory {mountpoint}"))?;
            match options {
                Some(opts) => run("mount", &["-o", opts, device, mountpoint]),
                None => run("mount", &[device, mountpoint]),
            }
        }
        Step::CreateSubvolume { mountpoint, subvol_path } => {
            let path = format!("{mountpoint}{subvol_path}");
            run("btrfs", &["subvolume", "create", &path])
        }
        Step::Unmount { mountpoint } => run("umount", &[mountpoint.as_str()]),
        Step::CopySubvolumeData { source_dir, dest_dir } => {
            let src = format!("{}/", source_dir.trim_end_matches('/'));
            let dst = format!("{}/", dest_dir.trim_end_matches('/'));
            // -x (one-file-system): see the matching comment in
            // steps/model.rs — without it this recurses into every nested
            // subvolume reachable under the source path.
            run("rsync", &["-aHAXSx", "--numeric-ids", &src, &dst])
        }
        Step::WriteFstab { fstab_path, entries } => {
            let uuid = state
                .new_fs_uuid
                .as_deref()
                .context("no destination filesystem UUID known yet — FormatBtrfs must run before WriteFstab")?;
            create_parent_dir(fstab_path)?;
            let content = render_fstab(entries, uuid, state.esp_fs_uuid.as_deref())?;
            fs::write(fstab_path, content).with_context(|| format!("failed to write {fstab_path}"))
        }
        Step::InstallBootloader {
            chroot_path,
            root_subvol_path,
        } => {
            let uuid = state
                .new_fs_uuid
                .as_deref()
                .context("no destination filesystem UUID known yet — FormatBtrfs must run before InstallBootloader")?;
            let cmdline = format!("root=UUID={uuid} rootflags=subvol={root_subvol_path} rw");
            let cmdline_path = format!("{chroot_path}/etc/kernel/cmdline");
            create_parent_dir(&cmdline_path)?;
            fs::write(&cmdline_path, format!("{cmdline}\n"))
                .with_context(|| format!("failed to write {cmdline_path}"))?;

            let limine_default_path = format!("{chroot_path}/etc/default/limine");
            if std::path::Path::new(&limine_default_path).exists() {
                let content = fs::read_to_string(&limine_default_path)
                    .with_context(|| format!("failed to read {limine_default_path}"))?;
                let patched = patch_kernel_cmdline_default(&content, &cmdline);
                fs::write(&limine_default_path, patched)
                    .with_context(|| format!("failed to write {limine_default_path}"))?;
            }

            run(
                "arch-chroot",
                &[chroot_path.as_str(), "bash", "-c", MKINITCPIO_GENERATE_SCRIPT],
            )?;
            run(
                "arch-chroot",
                &[chroot_path.as_str(), "bash", "-c", LIMINE_ADD_KERNEL_ENTRIES_SCRIPT],
            )?;
            run("arch-chroot", &[chroot_path.as_str(), "limine-install"])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_kernel_cmdline_default_replaces_an_existing_line() {
        // Regression test: on a real run, this file was copied verbatim
        // from the source and kept overriding /etc/kernel/cmdline with the
        // *old* disk's UUID even after that file was correctly updated.
        let content = "ESP_PATH=\"/boot\"\nKERNEL_CMDLINE[default]+=\"quiet rw root=UUID=old-uuid\"\nBOOT_ORDER=\"*, *lts\"\n";
        let patched = patch_kernel_cmdline_default(content, "root=UUID=new-uuid rootflags=subvol=/@ rw");
        assert!(patched.contains("KERNEL_CMDLINE[default]+=\"root=UUID=new-uuid rootflags=subvol=/@ rw\""));
        assert!(!patched.contains("old-uuid"));
        assert!(patched.contains("ESP_PATH=\"/boot\""));
        assert!(patched.contains("BOOT_ORDER=\"*, *lts\""));
    }

    #[test]
    fn patch_kernel_cmdline_default_is_a_no_op_without_a_matching_line() {
        let content = "ESP_PATH=\"/boot\"\nBOOT_ORDER=\"*, *lts\"\n";
        let patched = patch_kernel_cmdline_default(content, "root=UUID=new-uuid rw");
        assert!(!patched.contains("new-uuid"));
        assert!(patched.contains("ESP_PATH=\"/boot\""));
        assert!(patched.contains("BOOT_ORDER=\"*, *lts\""));
    }

    #[test]
    fn render_fstab_substitutes_the_real_uuid_for_every_entry() {
        let entries = vec![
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
        ];
        let content = render_fstab(&entries, "real-uuid-1234", Some("esp-uuid-5678")).unwrap();
        assert!(content.contains("UUID=real-uuid-1234 / btrfs subvol=/@,noatime,compress=zstd 0 0"));
        assert!(content.contains("UUID=real-uuid-1234 /var/log btrfs subvol=/@log,noatime 0 0"));
        assert!(content.contains("UUID=esp-uuid-5678 /boot vfat umask=0077 0 2"));
        assert!(!content.contains("<new-fs-uuid>"));
        assert!(!content.contains("<esp-fs-uuid>"));
    }

    #[test]
    fn render_fstab_errors_on_a_vfat_entry_without_an_esp_uuid() {
        let entries = vec![FstabEntryPreview {
            mountpoint: "/boot".to_string(),
            fs_type: FstabFsType::Vfat,
            uuid_placeholder: "<esp-fs-uuid>".to_string(),
            mount_options: vec!["umask=0077".to_string()],
        }];
        assert!(render_fstab(&entries, "real-uuid-1234", None).is_err());
    }

    #[test]
    fn write_fstab_without_a_prior_format_btrfs_step_errors_instead_of_writing_a_placeholder() {
        let mut state = ExecutionState::default();
        let step = Step::WriteFstab {
            fstab_path: "/tmp/should-not-be-created-by-this-test.fstab".to_string(),
            entries: vec![],
        };
        let result = execute_one(&step, &mut state);
        assert!(result.is_err());
    }

    #[test]
    fn install_bootloader_without_a_prior_format_btrfs_step_errors() {
        let mut state = ExecutionState::default();
        let step = Step::InstallBootloader {
            chroot_path: "/tmp/should-not-be-touched-by-this-test".to_string(),
            root_subvol_path: "/@".to_string(),
        };
        assert!(execute_one(&step, &mut state).is_err());
    }
}
