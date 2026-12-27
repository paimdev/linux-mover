use std::fs;
use std::process::Command;

use anyhow::{Context, Result};

use crate::logging::{LogEvent, Logger};
use crate::steps::model::{FstabEntryPreview, Step};

/// State threaded through a real run: the destination's new filesystem UUID
/// is only known after `FormatBtrfs` actually runs, but `WriteFstab` and
/// `InstallBootloader` both need it — the plan only carries a placeholder
/// since it's built before the filesystem exists.
#[derive(Default)]
struct ExecutionState {
    new_fs_uuid: Option<String>,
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

fn render_fstab(entries: &[FstabEntryPreview], uuid: &str) -> String {
    entries
        .iter()
        .map(|e| {
            format!(
                "UUID={uuid} {} btrfs subvol={},{} 0 0\n",
                e.mountpoint,
                e.subvol_path,
                e.mount_options.join(",")
            )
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
        Step::FormatVfat { partition, label } => run("mkfs.vfat", &["-F32", "-n", label, partition]),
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
            fs::write(fstab_path, render_fstab(entries, uuid))
                .with_context(|| format!("failed to write {fstab_path}"))
        }
        Step::InstallBootloader {
            chroot_path,
            root_subvol_path,
        } => {
            let uuid = state
                .new_fs_uuid
                .as_deref()
                .context("no destination filesystem UUID known yet — FormatBtrfs must run before InstallBootloader")?;
            let cmdline_path = format!("{chroot_path}/etc/kernel/cmdline");
            let cmdline = format!("root=UUID={uuid} rootflags=subvol={root_subvol_path} rw\n");
            create_parent_dir(&cmdline_path)?;
            fs::write(&cmdline_path, cmdline).with_context(|| format!("failed to write {cmdline_path}"))?;
            run("arch-chroot", &[chroot_path.as_str(), "mkinitcpio", "-P"])?;
            run("arch-chroot", &[chroot_path.as_str(), "limine-install"])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_fstab_substitutes_the_real_uuid_for_every_entry() {
        let entries = vec![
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
        ];
        let content = render_fstab(&entries, "real-uuid-1234");
        assert!(content.contains("UUID=real-uuid-1234 / btrfs subvol=/@,noatime,compress=zstd 0 0"));
        assert!(content.contains("UUID=real-uuid-1234 /var/log btrfs subvol=/@log,noatime 0 0"));
        assert!(!content.contains("<new-fs-uuid>"));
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
