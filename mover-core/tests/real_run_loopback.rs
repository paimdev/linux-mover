//! Exercises the real (non-dry-run) step executor end-to-end against a
//! disposable loopback device — never a real disk — so the riskiest logic
//! (partitioning, formatting, subvolume creation/copy, and especially the
//! dynamic new-filesystem-UUID capture that feeds fstab generation) gets a
//! genuine integration test before it's ever pointed at real hardware.
//!
//! Requires root and real mount/mkfs/losetup privileges, so this is marked
//! `#[ignore]` — it's not meant to run in a normal `cargo test`. Run it
//! explicitly with:
//!   sudo -E $(which cargo) test -p mover-core --test real_run_loopback -- --ignored --nocapture
//!
//! The bootloader install step is expected to fail here: `arch-chroot` into
//! a fake root with no real OS inside it can't run `mkinitcpio`/
//! `limine-install`. That's intentional — this test only verifies
//! everything up through fstab generation; the bootloader chroot sequence
//! gets its first real test on actual hardware in M7.

use std::fs;
use std::process::Command;

use mover_core::logging::Logger;
use mover_core::plan::{MigrationPlan, SelectedSubvolume};
use mover_core::steps::{build_steps, real_run::real_run};

/// The step engine mounts at a fixed scratch root (not inside the test's own
/// tempdir), so a run that panics or errors out partway through — exactly
/// what this test deliberately provokes at the bootloader step — can leave
/// real mounts on the real system. Unmounting them is not optional cleanup;
/// without it, a stray mount survives the test process and the loop device
/// backing it can't even be detached (EBUSY).
fn cleanup_scratch_mounts() {
    for mountpoint in [
        "/mnt/linux-mover/@/boot",
        "/mnt/linux-mover/@",
        "/mnt/linux-mover/@log",
        "/mnt/linux-mover/new",
    ] {
        let _ = Command::new("umount").arg(mountpoint).status();
    }
}

struct LoopDevice {
    path: String,
}

impl Drop for LoopDevice {
    fn drop(&mut self) {
        cleanup_scratch_mounts();
        let _ = Command::new("losetup").args(["-d", &self.path]).status();
    }
}

fn run(program: &str, args: &[&str]) {
    let status = Command::new(program)
        .args(args)
        .status()
        .unwrap_or_else(|e| panic!("failed to execute {program}: {e}"));
    assert!(status.success(), "{program} {args:?} failed: {status}");
}

#[test]
#[ignore = "requires root and real losetup/mkfs/mount privileges"]
fn real_run_partitions_formats_and_copies_onto_a_loopback_disk() {
    cleanup_scratch_mounts(); // in case a previous run of this test was interrupted

    let tempdir = tempfile::tempdir().unwrap();
    let root = tempdir.path();

    // A disposable 768MiB sparse file standing in for a real disk.
    let backing_file = root.join("fake-disk.img");
    let file = fs::File::create(&backing_file).unwrap();
    file.set_len(768 * 1024 * 1024).unwrap();
    drop(file);

    let output = Command::new("losetup")
        .args(["--find", "--show", "-P", backing_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success(), "losetup failed: {output:?}");
    let loop_device = LoopDevice {
        path: String::from_utf8(output.stdout).unwrap().trim().to_string(),
    };

    // Fake "source" directories standing in for live subvolume mountpoints —
    // real directories with marker files, not the actual system's /, so this
    // test can't possibly touch real data.
    let fake_root_source = root.join("fake-root-source");
    let fake_log_source = root.join("fake-log-source");
    fs::create_dir_all(&fake_root_source).unwrap();
    fs::create_dir_all(&fake_log_source).unwrap();
    fs::write(fake_root_source.join("root-marker.txt"), "hello from fake root\n").unwrap();
    fs::write(fake_log_source.join("log-marker.txt"), "hello from fake log\n").unwrap();

    let plan = MigrationPlan {
        destination_disk_path: loop_device.path.clone(),
        esp_size_bytes: 64 * 1024 * 1024,
        passthrough_subvolumes: vec![],
        selected_subvolumes: vec![
            SelectedSubvolume {
                subvol_path: "/@".to_string(),
                mountpoint: fake_root_source.to_str().unwrap().to_string(),
                mount_options: vec!["noatime".to_string(), "compress=zstd".to_string()],
                estimated_bytes: 4096,
            },
            SelectedSubvolume {
                subvol_path: "/@log".to_string(),
                mountpoint: fake_log_source.to_str().unwrap().to_string(),
                mount_options: vec!["noatime".to_string()],
                estimated_bytes: 4096,
            },
        ],
    };

    let steps = build_steps(&plan).expect("plan includes root subvolume");
    let log_path = root.join("migration.log");
    let mut logger = Logger::to_stdout_and_file(&log_path).unwrap();

    let result = real_run(&steps, &mut logger);

    // Everything up through fstab generation should have succeeded; only the
    // bootloader chroot sequence is expected to fail in this fake root.
    let err = result.expect_err("bootloader install is expected to fail against a fake root");
    let err_text = format!("{err:#}");
    assert!(
        err_text.contains("arch-chroot") || err_text.contains("mkinitcpio") || err_text.contains("bootloader"),
        "expected the failure to be in the bootloader step, got: {err_text}"
    );

    // Independently verify real on-disk state rather than trusting the
    // executor's own success/failure signal.
    let root_partition = format!("{}p2", loop_device.path);
    let verify_mount = root.join("verify-mount");
    fs::create_dir_all(&verify_mount).unwrap();
    run(
        "mount",
        &["-o", "subvol=/@", &root_partition, verify_mount.to_str().unwrap()],
    );

    let copied_marker = fs::read_to_string(verify_mount.join("root-marker.txt"))
        .expect("root-marker.txt should have been copied onto the destination");
    assert_eq!(copied_marker, "hello from fake root\n");

    let fstab = fs::read_to_string(verify_mount.join("etc/fstab")).expect("fstab should have been written");
    assert!(!fstab.contains("<new-fs-uuid>"), "fstab still has the placeholder, real UUID wasn't substituted:\n{fstab}");
    assert!(fstab.contains("subvol=/@,noatime,compress=zstd"), "fstab missing root entry:\n{fstab}");
    assert!(fstab.contains("subvol=/@log,noatime"), "fstab missing /@log entry:\n{fstab}");

    // Real blkid-reported UUID should appear consistently on every fstab line.
    let blkid_output = Command::new("blkid")
        .args(["-s", "UUID", "-o", "value", &root_partition])
        .output()
        .unwrap();
    let real_uuid = String::from_utf8(blkid_output.stdout).unwrap().trim().to_string();
    assert!(fstab.contains(&real_uuid), "fstab doesn't contain the real blkid UUID {real_uuid}:\n{fstab}");

    // The ESP must be in fstab too, with its own (different) filesystem
    // UUID — otherwise /boot stays an empty directory on the live system
    // instead of the real EFI System Partition.
    let esp_partition = format!("{}p1", loop_device.path);
    let esp_blkid_output = Command::new("blkid")
        .args(["-s", "UUID", "-o", "value", &esp_partition])
        .output()
        .unwrap();
    let esp_uuid = String::from_utf8(esp_blkid_output.stdout).unwrap().trim().to_string();
    assert!(
        fstab.contains(&format!("UUID={esp_uuid} /boot vfat")),
        "fstab missing the ESP /boot entry with its own UUID {esp_uuid}:\n{fstab}"
    );

    run("umount", &[verify_mount.to_str().unwrap()]);

    let log_mount = root.join("verify-log-mount");
    fs::create_dir_all(&log_mount).unwrap();
    run(
        "mount",
        &["-o", "subvol=/@log", &root_partition, log_mount.to_str().unwrap()],
    );
    let copied_log_marker =
        fs::read_to_string(log_mount.join("log-marker.txt")).expect("log-marker.txt should have been copied");
    assert_eq!(copied_log_marker, "hello from fake log\n");
    run("umount", &[log_mount.to_str().unwrap()]);
}
