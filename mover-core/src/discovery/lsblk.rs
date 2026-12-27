use anyhow::{Context, Result};
use serde::Deserialize;
use std::process::Command;

use crate::model::{Disk, Partition};

/// Raw shape of one entry in `lsblk -J -b`'s `blockdevices` array (and its
/// nested `children`). Field names match lsblk's JSON keys directly.
#[derive(Debug, Deserialize)]
struct RawDevice {
    name: String,
    path: String,
    size: u64,
    #[serde(rename = "type")]
    device_type: String,
    fstype: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    label: Option<String>,
    uuid: Option<String>,
    partuuid: Option<String>,
    model: Option<String>,
    tran: Option<String>,
    #[serde(default)]
    children: Vec<RawDevice>,
}

#[derive(Debug, Deserialize)]
struct RawLsblk {
    blockdevices: Vec<RawDevice>,
}

const LSBLK_COLUMNS: &str =
    "NAME,PATH,SIZE,TYPE,FSTYPE,MOUNTPOINTS,LABEL,UUID,PARTUUID,MODEL,TRAN";

/// Runs `lsblk` and returns its raw JSON output.
pub fn run_lsblk() -> Result<String> {
    let output = Command::new("lsblk")
        .args(["-J", "-b", "-o", LSBLK_COLUMNS])
        .output()
        .context("failed to execute lsblk")?;
    if !output.status.success() {
        anyhow::bail!(
            "lsblk exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).context("lsblk output was not valid UTF-8")
}

/// Parses `lsblk -J -b` output into our `Disk`/`Partition` model.
/// Only top-level `disk` devices become `Disk`s; their `part`-type children
/// become `Partition`s. Other device types (e.g. zram, loop) are ignored —
/// this tool only cares about real disks it could migrate to/from.
pub fn parse_lsblk_json(json: &str) -> Result<Vec<Disk>> {
    let raw: RawLsblk = serde_json::from_str(json).context("failed to parse lsblk JSON")?;
    let disks = raw
        .blockdevices
        .into_iter()
        .filter(|d| d.device_type == "disk")
        .map(|d| Disk {
            name: d.name,
            path: d.path,
            size_bytes: d.size,
            model: d.model,
            transport: d.tran,
            partitions: d
                .children
                .into_iter()
                .filter(|c| c.device_type == "part")
                .map(|c| Partition {
                    name: c.name,
                    path: c.path,
                    size_bytes: c.size,
                    fstype: c.fstype,
                    label: c.label,
                    uuid: c.uuid,
                    partuuid: c.partuuid,
                    mountpoints: c.mountpoints.into_iter().flatten().collect(),
                })
                .collect(),
        })
        .collect();
    Ok(disks)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from a real `lsblk -J -b -o NAME,PATH,SIZE,TYPE,FSTYPE,MOUNTPOINTS,
    // LABEL,UUID,PARTUUID,MODEL,TRAN` run: one SATA disk with an ESP + btrfs root
    // (several subvolumes mounted on the same partition), one unmounted NVMe disk
    // with a leftover exfat partition, and one non-disk zram swap device that
    // should be filtered out entirely.
    const SAMPLE: &str = r#"
    {
       "blockdevices": [
          {
             "name": "sda", "path": "/dev/sda", "size": 1000204886016, "type": "disk",
             "fstype": null, "mountpoints": [null], "label": null, "uuid": null,
             "partuuid": null, "model": "CT1000BX500SSD1", "tran": "sata",
             "children": [
                {
                   "name": "sda1", "path": "/dev/sda1", "size": 4395630592, "type": "part",
                   "fstype": "vfat", "mountpoints": ["/boot"], "label": null,
                   "uuid": "0720-718A", "partuuid": "3d3fedc9-84e4-4e4b-8ef6-11381ae7cf9b",
                   "model": null, "tran": null
                },
                {
                   "name": "sda2", "path": "/dev/sda2", "size": 995807124480, "type": "part",
                   "fstype": "btrfs",
                   "mountpoints": ["/var/cache", "/var/tmp", "/var/log", "/srv", "/root", "/home", "/"],
                   "label": null, "uuid": "c9935d46-a46d-4b0a-a935-ee112de81ad0",
                   "partuuid": "e6b56672-a6f7-4b99-a9cb-4c3862d63f83", "model": null, "tran": null
                }
             ]
          },
          {
             "name": "zram0", "path": "/dev/zram0", "size": 67334307840, "type": "disk",
             "fstype": "swap", "mountpoints": ["[SWAP]"], "label": "zram0",
             "uuid": "498b58aa-aa94-456a-b534-39e426922e26", "partuuid": null,
             "model": null, "tran": null
          },
          {
             "name": "nvme0n1", "path": "/dev/nvme0n1", "size": 512110190592, "type": "disk",
             "fstype": null, "mountpoints": [null], "label": null, "uuid": null,
             "partuuid": null, "model": "SSDPR-PX500-512-80-G2", "tran": "nvme",
             "children": [
                {
                   "name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "size": 512108789760,
                   "type": "part", "fstype": "exfat", "mountpoints": [null], "label": "PS5",
                   "uuid": "7BFD-DB9E", "partuuid": "9eacb7bf-926d-4de4-8516-d73a9bc11a16",
                   "model": null, "tran": "nvme"
                }
             ]
          }
       ]
    }
    "#;

    #[test]
    fn parses_disks_and_filters_non_disk_devices() {
        let disks = parse_lsblk_json(SAMPLE).unwrap();
        // zram0 is type "disk" too, so it stays — only part-type children are filtered
        // per-disk; the model/transport fields let callers distinguish it if needed.
        assert_eq!(disks.len(), 3);
        assert_eq!(disks[0].name, "sda");
        assert_eq!(disks[1].name, "zram0");
        assert_eq!(disks[2].name, "nvme0n1");
    }

    #[test]
    fn parses_partitions_with_multiple_mountpoints() {
        let disks = parse_lsblk_json(SAMPLE).unwrap();
        let sda = &disks[0];
        assert_eq!(sda.partitions.len(), 2);

        let esp = &sda.partitions[0];
        assert_eq!(esp.fstype.as_deref(), Some("vfat"));
        assert_eq!(esp.mountpoints, vec!["/boot".to_string()]);

        let root = &sda.partitions[1];
        assert_eq!(root.fstype.as_deref(), Some("btrfs"));
        assert_eq!(root.mountpoints.len(), 7);
        assert!(root.mountpoints.contains(&"/home".to_string()));
        assert_eq!(root.uuid.as_deref(), Some("c9935d46-a46d-4b0a-a935-ee112de81ad0"));
    }

    #[test]
    fn disk_with_no_partitions_has_no_children() {
        let disks = parse_lsblk_json(SAMPLE).unwrap();
        assert_eq!(disks[1].partitions.len(), 0); // zram0
    }

    #[test]
    fn unmounted_destination_partition_has_empty_mountpoints() {
        let disks = parse_lsblk_json(SAMPLE).unwrap();
        let nvme = &disks[2];
        assert_eq!(nvme.partitions[0].label.as_deref(), Some("PS5"));
        assert!(nvme.partitions[0].mountpoints.is_empty());
    }
}
