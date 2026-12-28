/// Computes a partition's device path for a given disk and 1-based index,
/// matching kernel naming conventions: disks whose name ends in a digit
/// (`nvme0n1`, `mmcblk0`) get a `p` separator before the partition number;
/// others (`sda`, `vda`) don't.
pub fn partition_device_path(disk_path: &str, index: u32) -> String {
    if disk_path.chars().last().is_some_and(|c| c.is_ascii_digit()) {
        format!("{disk_path}p{index}")
    } else {
        format!("{disk_path}{index}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvme_disks_get_a_p_separator() {
        assert_eq!(partition_device_path("/dev/nvme0n1", 1), "/dev/nvme0n1p1");
        assert_eq!(partition_device_path("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
    }

    #[test]
    fn sata_disks_do_not_get_a_separator() {
        assert_eq!(partition_device_path("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition_device_path("/dev/sdb", 2), "/dev/sdb2");
    }

    #[test]
    fn mmc_disks_get_a_p_separator() {
        assert_eq!(partition_device_path("/dev/mmcblk0", 1), "/dev/mmcblk0p1");
    }
}
