//! Storage: the disk image behind a USB stick, and how big it is.

use crate::{Error, Result};
use std::path::PathBuf;

/// A blank or `--from` stick's size unless `--size` says otherwise (or the files need more).
pub const DEFAULT_DISK_BYTES: u64 = 64 << 20;
pub const MIN_DISK_BYTES: u64 = 1 << 20;
/// Images are sparse files, so only what is written takes space; this caps the FAT tables a
/// format writes.
pub const MAX_DISK_BYTES: u64 = 128 << 30;

/// The medium of a storage device: an image file of 512-byte blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSpec {
    pub path: PathBuf,
    pub read_only: bool,
}

/// Parse a size: bytes, or a number with K, M, G or T (binary: 64M is 64 MiB).
pub fn parse_bytes(input: &str) -> Result<u64> {
    let s = input.trim().to_ascii_uppercase();
    let s = s
        .strip_suffix("IB")
        .or_else(|| s.strip_suffix('B'))
        .unwrap_or(&s);
    let (digits, shift) = match s.chars().last() {
        Some('K') => (&s[..s.len() - 1], 10),
        Some('M') => (&s[..s.len() - 1], 20),
        Some('G') => (&s[..s.len() - 1], 30),
        Some('T') => (&s[..s.len() - 1], 40),
        _ => (s, 0),
    };
    let bad = || {
        Error::invalid(format!(
            "size '{input}' is not a number of bytes, or a number with K, M, G or T"
        ))
    };
    let n: f64 = digits.trim().parse().map_err(|_| bad())?;
    if !n.is_finite() || n <= 0.0 {
        return Err(bad());
    }
    Ok((n * (1u64 << shift) as f64) as u64)
}

/// Check a disk size against the limits, rounded down to whole 512-byte blocks.
pub fn disk_bytes(bytes: u64) -> Result<u64> {
    if !(MIN_DISK_BYTES..=MAX_DISK_BYTES).contains(&bytes) {
        return Err(Error::invalid(format!(
            "a disk must be {} MiB to {} GiB, not {bytes} bytes",
            MIN_DISK_BYTES >> 20,
            MAX_DISK_BYTES >> 30
        )));
    }
    Ok(bytes / 512 * 512)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_bytes("64M").unwrap(), 64 << 20);
        assert_eq!(parse_bytes("1.5g").unwrap(), 3 << 29);
        assert_eq!(parse_bytes("2GiB").unwrap(), 2 << 30);
        assert_eq!(parse_bytes("4096").unwrap(), 4096);
        assert!(parse_bytes("lots").is_err() && parse_bytes("-1M").is_err());
        assert!(disk_bytes(4096).is_err());
        assert_eq!(disk_bytes((1 << 20) + 100).unwrap(), 1 << 20);
    }
}
