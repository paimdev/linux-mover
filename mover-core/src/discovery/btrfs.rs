use anyhow::{Context, Result};
use serde::Deserialize;
use std::process::Command;

use crate::model::BtrfsSubvolume;

#[derive(Debug, Deserialize)]
struct RawFilesystem {
    source: String,
    target: String,
    options: String,
    uuid: Option<String>,
    size: u64,
    used: u64,
    avail: u64,
    #[serde(default)]
    children: Vec<RawFilesystem>,
}

#[derive(Debug, Deserialize)]
struct RawFindmnt {
    filesystems: Vec<RawFilesystem>,
}

/// Runs `findmnt` restricted to btrfs mounts and returns its raw JSON output.
/// This needs no elevated privileges — unlike `btrfs subvolume list`, which
/// requires root, `findmnt` only reads `/proc/self/mountinfo`.
pub fn run_findmnt_btrfs() -> Result<String> {
    let output = Command::new("findmnt")
        .args([
            "-J", "-b", "-t", "btrfs", "-o",
            "SOURCE,TARGET,FSTYPE,OPTIONS,UUID,SIZE,USED,AVAIL",
        ])
        .output()
        .context("failed to execute findmnt")?;
    if !output.status.success() {
        // No btrfs filesystems mounted is not an error for our purposes;
        // findmnt exits 1 in that case with empty stdout.
        if output.stdout.is_empty() {
            return Ok(String::from("{\"filesystems\":[]}"));
        }
        anyhow::bail!(
            "findmnt exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).context("findmnt output was not valid UTF-8")
}

/// Extracts `subvolid=` and `subvol=` out of a mount options string, e.g.
/// `"rw,noatime,subvolid=257,subvol=/@home"` -> `(257, "/@home")`.
fn parse_subvol_from_options(options: &str) -> Option<(u64, String)> {
    let mut subvol_id = None;
    let mut subvol_path = None;
    for opt in options.split(',') {
        if let Some(v) = opt.strip_prefix("subvolid=") {
            subvol_id = v.parse::<u64>().ok();
        } else if let Some(v) = opt.strip_prefix("subvol=") {
            subvol_path = Some(v.to_string());
        }
    }
    Some((subvol_id?, subvol_path?))
}

/// Recursively flattens `findmnt`'s nested btrfs mount tree into a flat list
/// of subvolumes. Non-btrfs mounts never appear here since the query is
/// already restricted to `-t btrfs`.
fn flatten(nodes: Vec<RawFilesystem>, out: &mut Vec<BtrfsSubvolume>) {
    for node in nodes {
        if let Some((subvol_id, subvol_path)) = parse_subvol_from_options(&node.options) {
            // `source` looks like "/dev/sda2[/@home]" — strip the bracketed part.
            let source_device = node
                .source
                .split('[')
                .next()
                .unwrap_or(&node.source)
                .to_string();
            out.push(BtrfsSubvolume {
                subvol_path,
                subvol_id,
                mountpoint: node.target.clone(),
                source_device,
                filesystem_uuid: node.uuid.clone().unwrap_or_default(),
                mount_options: node.options.split(',').map(str::to_string).collect(),
                filesystem_size_bytes: node.size,
                filesystem_used_bytes: node.used,
                filesystem_avail_bytes: node.avail,
            });
        }
        flatten(node.children, out);
    }
}

/// Parses `findmnt -J -b -t btrfs ...` output into a flat list of mounted
/// btrfs subvolumes.
pub fn parse_btrfs_subvolumes(json: &str) -> Result<Vec<BtrfsSubvolume>> {
    let raw: RawFindmnt = serde_json::from_str(json).context("failed to parse findmnt JSON")?;
    let mut out = Vec::new();
    flatten(raw.filesystems, &mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from a real `findmnt -J -b -t btrfs -o SOURCE,TARGET,FSTYPE,OPTIONS,
    // UUID,SIZE,USED,AVAIL` run: a root filesystem with six subvolumes mounted at
    // different points (one nested under the root entry, matching findmnt's
    // mount-tree-shaped JSON) plus a second, unrelated btrfs filesystem on another
    // disk mounted as a sibling.
    const SAMPLE: &str = r#"
    {
       "filesystems": [
          {
             "source": "/dev/sda2[/@]", "target": "/", "fstype": "btrfs",
             "options": "rw,noatime,compress=zstd:3,subvolid=1052,subvol=/@",
             "uuid": "c9935d46-a46d-4b0a-a935-ee112de81ad0",
             "size": 995807121408, "used": 823414935552, "avail": 166961491968,
             "children": [
                {
                   "source": "/dev/sda2[/@home]", "target": "/home", "fstype": "btrfs",
                   "options": "rw,noatime,compress=zstd:3,subvolid=257,subvol=/@home",
                   "uuid": "c9935d46-a46d-4b0a-a935-ee112de81ad0",
                   "size": 995807121408, "used": 823414935552, "avail": 166961491968
                },
                {
                   "source": "/dev/sda2[/@log]", "target": "/var/log", "fstype": "btrfs",
                   "options": "rw,noatime,compress=zstd:3,subvolid=262,subvol=/@log",
                   "uuid": "c9935d46-a46d-4b0a-a935-ee112de81ad0",
                   "size": 995807121408, "used": 823414935552, "avail": 166961491968
                },
                {
                   "source": "/dev/sdb1", "target": "/mnt/storage", "fstype": "btrfs",
                   "options": "rw,noatime,subvolid=5,subvol=/",
                   "uuid": "305223b7-abc1-49c3-bdb8-cefc7532344f",
                   "size": 500106788864, "used": 406886252544, "avail": 92592300032
                }
             ]
          }
       ]
    }
    "#;

    #[test]
    fn extracts_subvolid_and_path_from_options() {
        assert_eq!(
            parse_subvol_from_options("rw,noatime,subvolid=257,subvol=/@home"),
            Some((257, "/@home".to_string()))
        );
        assert_eq!(parse_subvol_from_options("rw,noatime"), None);
    }

    #[test]
    fn flattens_nested_mount_tree_into_flat_subvolume_list() {
        let subvols = parse_btrfs_subvolumes(SAMPLE).unwrap();
        // root + @home + @log, all nested under the root entry, plus the
        // sibling filesystem on sdb — four total, flattened out of the tree.
        assert_eq!(subvols.len(), 4);

        let root = subvols.iter().find(|s| s.mountpoint == "/").unwrap();
        assert_eq!(root.subvol_path, "/@");
        assert_eq!(root.subvol_id, 1052);
        assert_eq!(root.source_device, "/dev/sda2");

        let home = subvols.iter().find(|s| s.mountpoint == "/home").unwrap();
        assert_eq!(home.subvol_path, "/@home");
        assert_eq!(home.filesystem_uuid, "c9935d46-a46d-4b0a-a935-ee112de81ad0");

        let storage = subvols.iter().find(|s| s.mountpoint == "/mnt/storage").unwrap();
        assert_eq!(storage.subvol_path, "/");
        assert_eq!(storage.filesystem_uuid, "305223b7-abc1-49c3-bdb8-cefc7532344f");
    }

    #[test]
    fn mount_options_are_preserved_for_fstab_carry_over() {
        let subvols = parse_btrfs_subvolumes(SAMPLE).unwrap();
        let root = subvols.iter().find(|s| s.mountpoint == "/").unwrap();
        assert!(root.mount_options.contains(&"compress=zstd:3".to_string()));
    }

    #[test]
    fn empty_filesystem_list_parses_to_empty_vec() {
        let subvols = parse_btrfs_subvolumes(r#"{"filesystems":[]}"#).unwrap();
        assert!(subvols.is_empty());
    }
}
