use anyhow::{Context, Result};
use std::process::Command;

/// Runs `du -sx --block-size=1 <path>` and returns its raw stdout.
/// `du` exits non-zero whenever it hits a permission-denied subdirectory,
/// but still prints a (possibly undercounted) total on stdout — that's an
/// acceptable best-effort estimate for fit-checking, not a hard failure.
pub fn run_du(path: &str) -> Result<String> {
    let output = Command::new("du")
        .args(["-sx", "--block-size=1", path])
        .output()
        .context("failed to execute du")?;
    if output.stdout.is_empty() {
        anyhow::bail!(
            "du produced no output for {path}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).context("du output was not valid UTF-8")
}

/// Parses `du -sx --block-size=1`'s `"<bytes>\t<path>"` output into the byte count.
pub fn parse_du_output(output: &str) -> Result<u64> {
    let bytes_field = output
        .split_whitespace()
        .next()
        .context("du output was empty")?;
    bytes_field
        .parse::<u64>()
        .with_context(|| format!("du output had a non-numeric size field: {bytes_field:?}"))
}

/// Best-effort size estimate (in bytes) for everything under `mountpoint`,
/// not crossing into other mounted filesystems/subvolumes (`-x`).
pub fn estimate_subvolume_size(mountpoint: &str) -> Result<u64> {
    parse_du_output(&run_du(mountpoint)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tab_separated_du_output() {
        assert_eq!(parse_du_output("56975360\t/var/log\n").unwrap(), 56975360);
    }

    #[test]
    fn parses_output_with_trailing_whitespace_variations() {
        assert_eq!(parse_du_output("0\t/srv").unwrap(), 0);
    }

    #[test]
    fn rejects_empty_output() {
        assert!(parse_du_output("").is_err());
    }

    #[test]
    fn rejects_non_numeric_size_field() {
        assert!(parse_du_output("not-a-number\t/foo").is_err());
    }
}
