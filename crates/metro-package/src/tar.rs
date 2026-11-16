//! Canonical ustar subset for `.mpkg` (D23 P1).
//!
//! The writer and reader define exactly one representation:
//!
//! - one ustar header per regular file (`typeflag = '0'`); directories are
//!   implicit and are never stored as entries;
//! - path = `prefix + "/" + name` in UTF-8, split at the last `/` that fits
//!   `prefix <= 155` and `name <= 100`;
//! - mode `0644`, uid/gid `0`, mtime `0`, empty uname/gname, empty
//!   linkname/devmajor/devminor, magic `ustar\0`, version `00`;
//! - entries sorted by path bytes, strictly increasing (duplicates rejected);
//! - each body padded with zeros to a 512-byte boundary;
//! - exactly two zero blocks at the end and nothing after them.
//!
//! The reader reserialises every parsed header and compares it byte for byte,
//! so any other tar dialect (GNU/PAX, directory or link entries, different
//! numeric formatting) is rejected as non-canonical.

use std::collections::BTreeMap;

use crate::manifest::validate_relative_path;
use crate::{Limits, PackageError};

pub const BLOCK_SIZE: usize = 512;
const END_MARKER_BLOCKS: usize = 2;
const NAME_LEN: usize = 100;
const PREFIX_LEN: usize = 155;

const MODE_FIELD: &[u8; 8] = b"0000644\0";
const ZERO8_FIELD: &[u8; 8] = b"0000000\0";
const MTIME_FIELD: &[u8; 12] = b"00000000000\0";
const USTAR_MAGIC: &[u8; 6] = b"ustar\0";
const USTAR_VERSION: &[u8; 2] = b"00";

/// Write a canonical tar from `path -> bytes`.
pub fn write_tar(
    files: &BTreeMap<String, Vec<u8>>,
    limits: &Limits,
) -> Result<Vec<u8>, PackageError> {
    if files.len() > limits.max_entries {
        return Err(PackageError::Limit(format!(
            "package has {} entries (limit {})",
            files.len(),
            limits.max_entries
        )));
    }
    let mut total: u64 = 0;
    let mut out = Vec::new();
    for (path, data) in files {
        validate_relative_path(path)?;
        let size = data.len() as u64;
        if size > limits.max_file_size {
            return Err(PackageError::Limit(format!(
                "{path} is {size} bytes (limit {})",
                limits.max_file_size
            )));
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| PackageError::Limit("package size overflow".to_owned()))?;
        if total > limits.max_total_size {
            return Err(PackageError::Limit(format!(
                "unpacked package is larger than {} bytes",
                limits.max_total_size
            )));
        }
        let header = encode_header(path, size)?;
        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let padding = (BLOCK_SIZE - data.len() % BLOCK_SIZE) % BLOCK_SIZE;
        out.resize(out.len() + padding, 0);
    }
    out.resize(out.len() + BLOCK_SIZE * END_MARKER_BLOCKS, 0);
    if out.len() as u64 > limits.max_archive_bytes {
        return Err(PackageError::Limit(format!(
            "package is larger than {} bytes",
            limits.max_archive_bytes
        )));
    }
    Ok(out)
}

/// Read a canonical tar. Only the writer's representation is accepted.
pub fn read_tar(bytes: &[u8], limits: &Limits) -> Result<BTreeMap<String, Vec<u8>>, PackageError> {
    if bytes.len() < BLOCK_SIZE * END_MARKER_BLOCKS {
        return Err(PackageError::Tar(
            "tar is shorter than its end marker".to_owned(),
        ));
    }
    let mut files = BTreeMap::new();
    let mut offset = 0usize;
    let mut total: u64 = 0;
    let mut previous: Option<String> = None;
    loop {
        if offset + BLOCK_SIZE > bytes.len() {
            return Err(PackageError::Tar("truncated tar header".to_owned()));
        }
        let block = &bytes[offset..offset + BLOCK_SIZE];
        if block.iter().all(|byte| *byte == 0) {
            if offset + BLOCK_SIZE * END_MARKER_BLOCKS != bytes.len()
                || !bytes[offset + BLOCK_SIZE..].iter().all(|byte| *byte == 0)
            {
                return Err(PackageError::Tar(
                    "tar must end with exactly two zero blocks".to_owned(),
                ));
            }
            break;
        }
        let header: &[u8; BLOCK_SIZE] = block
            .try_into()
            .map_err(|_| PackageError::Tar("invalid tar header".to_owned()))?;
        let path = decode_header(header)?;
        validate_relative_path(&path)?;
        if path.len() > limits.max_path_bytes {
            return Err(PackageError::Limit(format!(
                "path is {} bytes (limit {})",
                path.len(),
                limits.max_path_bytes
            )));
        }
        if let Some(previous) = &previous {
            if path == *previous {
                return Err(PackageError::Path(format!("duplicate tar entry: {path}")));
            }
            if path < *previous {
                return Err(PackageError::Tar(format!(
                    "tar entries are not sorted: {previous} then {path}"
                )));
            }
        }
        if files.len() >= limits.max_entries {
            return Err(PackageError::Limit(format!(
                "more than {} entries",
                limits.max_entries
            )));
        }
        offset += BLOCK_SIZE;
        let size = parse_size_field(&header[124..136])?;
        if size > limits.max_file_size {
            return Err(PackageError::Limit(format!(
                "{path} is {size} bytes (limit {})",
                limits.max_file_size
            )));
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| PackageError::Limit("package size overflow".to_owned()))?;
        if total > limits.max_total_size {
            return Err(PackageError::Limit(format!(
                "unpacked package is larger than {} bytes",
                limits.max_total_size
            )));
        }
        let size = usize::try_from(size)
            .map_err(|_| PackageError::Limit("file size does not fit usize".to_owned()))?;
        let padding = (BLOCK_SIZE - size % BLOCK_SIZE) % BLOCK_SIZE;
        let end = offset
            .checked_add(size)
            .and_then(|value| value.checked_add(padding))
            .ok_or_else(|| PackageError::Limit("tar offset overflow".to_owned()))?;
        if end > bytes.len() {
            return Err(PackageError::Tar("truncated tar body".to_owned()));
        }
        if !bytes[offset + size..end].iter().all(|byte| *byte == 0) {
            return Err(PackageError::Tar(format!("non-zero padding after {path}")));
        }
        files.insert(path.clone(), bytes[offset..offset + size].to_vec());
        previous = Some(path);
        offset = end;
    }
    Ok(files)
}

pub(crate) fn encode_header(path: &str, size: u64) -> Result<[u8; BLOCK_SIZE], PackageError> {
    validate_relative_path(path)?;
    if size > 0o77777777777 {
        return Err(PackageError::Limit(format!(
            "{path} is too large for a ustar header"
        )));
    }
    let (prefix, name) = split_path(path)?;
    let mut header = [0u8; BLOCK_SIZE];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(MODE_FIELD);
    header[108..116].copy_from_slice(ZERO8_FIELD);
    header[116..124].copy_from_slice(ZERO8_FIELD);
    let size_field = format!("{size:011o}\0");
    header[124..136].copy_from_slice(size_field.as_bytes());
    header[136..148].copy_from_slice(MTIME_FIELD);
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..263].copy_from_slice(USTAR_MAGIC);
    header[263..265].copy_from_slice(USTAR_VERSION);
    if !prefix.is_empty() {
        header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    }
    let checksum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    let checksum_field = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(checksum_field.as_bytes());
    Ok(header)
}

fn split_path(path: &str) -> Result<(&str, &str), PackageError> {
    if path.len() <= NAME_LEN {
        return Ok(("", path));
    }
    let mut split = None;
    for (index, byte) in path.bytes().enumerate() {
        if byte == b'/' {
            let prefix_len = index;
            let name_len = path.len() - index - 1;
            if prefix_len > 0 && prefix_len <= PREFIX_LEN && name_len > 0 && name_len <= NAME_LEN {
                // The last split that fits is canonical.
                split = Some(index);
            }
        }
    }
    let index = split.ok_or_else(|| {
        PackageError::Path(format!("path cannot be split into a ustar header: {path}"))
    })?;
    Ok((&path[..index], &path[index + 1..]))
}

fn decode_header(header: &[u8; BLOCK_SIZE]) -> Result<String, PackageError> {
    let stored = parse_checksum_field(&header[148..156])?;
    let mut sum: u32 = 0;
    for (index, byte) in header.iter().enumerate() {
        sum += if (148..156).contains(&index) {
            u32::from(b' ')
        } else {
            u32::from(*byte)
        };
    }
    if u64::from(sum) != stored {
        return Err(PackageError::Tar("tar checksum mismatch".to_owned()));
    }
    let name = field_string(&header[..NAME_LEN], "name")?;
    let prefix = field_string(&header[345..500], "prefix")?;
    let path = if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    };
    let size = parse_size_field(&header[124..136])?;
    let expected = encode_header(&path, size)?;
    if expected != *header {
        return Err(PackageError::Tar(format!(
            "non-canonical tar header for {path}"
        )));
    }
    Ok(path)
}

fn field_string(field: &[u8], name: &str) -> Result<String, PackageError> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    if !field[end..].iter().all(|byte| *byte == 0) {
        return Err(PackageError::Tar(format!(
            "tar {name} field has bytes after its terminator"
        )));
    }
    let text = std::str::from_utf8(&field[..end])
        .map_err(|_| PackageError::Tar(format!("tar {name} field is not UTF-8")))?;
    Ok(text.to_owned())
}

fn parse_size_field(field: &[u8]) -> Result<u64, PackageError> {
    if field.len() != 12 || field[11] != 0 {
        return Err(PackageError::Tar("invalid tar size field".to_owned()));
    }
    parse_octal(&field[..11], "size")
}

fn parse_checksum_field(field: &[u8]) -> Result<u64, PackageError> {
    if field.len() != 8 || field[6] != 0 || field[7] != b' ' {
        return Err(PackageError::Tar("invalid tar checksum field".to_owned()));
    }
    parse_octal(&field[..6], "checksum")
}

fn parse_octal(field: &[u8], name: &str) -> Result<u64, PackageError> {
    let mut value: u64 = 0;
    for byte in field {
        if !(b'0'..=b'7').contains(byte) {
            return Err(PackageError::Tar(format!("invalid octal {name} field")));
        }
        value = value
            .checked_mul(8)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or_else(|| PackageError::Tar(format!("octal {name} overflow")))?;
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits::default()
    }

    fn raw_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (path, data) in entries {
            let header = encode_header(path, data.len() as u64).unwrap();
            out.extend_from_slice(&header);
            out.extend_from_slice(data);
            out.resize(
                out.len() + (BLOCK_SIZE - data.len() % BLOCK_SIZE) % BLOCK_SIZE,
                0,
            );
        }
        out.resize(out.len() + BLOCK_SIZE * 2, 0);
        out
    }

    fn fix_checksum(header: &mut [u8; BLOCK_SIZE]) {
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    #[test]
    fn round_trips_and_sorts_paths() {
        let mut files = BTreeMap::new();
        files.insert("b.txt".to_owned(), b"bee".to_vec());
        files.insert("a/c.txt".to_owned(), b"see".to_vec());
        let bytes = write_tar(&files, &limits()).unwrap();
        assert_eq!(bytes.len() % BLOCK_SIZE, 0);
        assert_eq!(read_tar(&bytes, &limits()).unwrap(), files);
    }

    #[test]
    fn long_paths_use_a_ustar_prefix() {
        let path = format!("{}/{}", "d".repeat(140), "f".repeat(90));
        let mut files = BTreeMap::new();
        files.insert(path, b"x".to_vec());
        let bytes = write_tar(&files, &limits()).unwrap();
        assert_eq!(read_tar(&bytes, &limits()).unwrap(), files);
    }

    #[test]
    fn rejects_non_canonical_headers() {
        for mutate in [
            |header: &mut [u8; BLOCK_SIZE]| header[156] = b'2', // symlink
            |header: &mut [u8; BLOCK_SIZE]| header[156] = b'5', // directory
            |header: &mut [u8; BLOCK_SIZE]| header[100] = b'7', // mode
            |header: &mut [u8; BLOCK_SIZE]| header[136] = b'1', // mtime
            |header: &mut [u8; BLOCK_SIZE]| header[263] = b'1', // version
            |header: &mut [u8; BLOCK_SIZE]| header[157] = b'x', // linkname
        ] {
            let mut header = encode_header("a.txt", 0).unwrap();
            mutate(&mut header);
            fix_checksum(&mut header);
            let mut bytes = header.to_vec();
            bytes.resize(BLOCK_SIZE * 2, 0);
            assert!(read_tar(&bytes, &limits()).is_err());
        }
    }

    #[test]
    fn rejects_bad_checksum_padding_and_end_marker() {
        let mut bytes = raw_tar(&[("a.txt", b"abc")]);
        // checksum
        let mut broken = bytes.clone();
        broken[148..156].copy_from_slice(b"000000\0 ");
        assert!(matches!(
            read_tar(&broken, &limits()),
            Err(PackageError::Tar(_))
        ));
        // padding after "abc" is block bytes 515..; flip one
        broken = bytes.clone();
        broken[BLOCK_SIZE + 3] = 1;
        assert!(read_tar(&broken, &limits()).is_err());
        // only one end block
        broken = bytes.clone();
        broken.truncate(bytes.len() - BLOCK_SIZE);
        assert!(read_tar(&broken, &limits()).is_err());
        // extra block after the end marker
        broken = bytes.clone();
        broken.resize(bytes.len() + BLOCK_SIZE, 0);
        assert!(read_tar(&broken, &limits()).is_err());
        // data after the end marker
        bytes.truncate(bytes.len() - BLOCK_SIZE);
        bytes.extend_from_slice(&[1u8; BLOCK_SIZE]);
        assert!(read_tar(&bytes, &limits()).is_err());
    }

    #[test]
    fn rejects_unsorted_and_duplicate_entries() {
        let duplicate = raw_tar(&[("a.txt", b"1"), ("a.txt", b"2")]);
        assert!(matches!(
            read_tar(&duplicate, &limits()),
            Err(PackageError::Path(_))
        ));
        let unsorted = raw_tar(&[("b.txt", b"1"), ("a.txt", b"2")]);
        assert!(matches!(
            read_tar(&unsorted, &limits()),
            Err(PackageError::Tar(_))
        ));
    }

    fn raw_tar_with_path(path: &str) -> Vec<u8> {
        let mut header = encode_header("x", 0).unwrap();
        header[..NAME_LEN].fill(0);
        header[..path.len()].copy_from_slice(path.as_bytes());
        fix_checksum(&mut header);
        let mut bytes = header.to_vec();
        bytes.resize(BLOCK_SIZE * 2, 0);
        bytes
    }

    #[test]
    fn rejects_path_traversal_and_invalid_utf8() {
        for path in ["../x", "/abs", "a/../b", "a\\b", "C:/x"] {
            let bytes = raw_tar_with_path(path);
            assert!(read_tar(&bytes, &limits()).is_err(), "{path}");
        }
        let mut header = encode_header("a.txt", 0).unwrap();
        header[0] = 0xff;
        fix_checksum(&mut header);
        let mut bytes = header.to_vec();
        bytes.resize(BLOCK_SIZE * 2, 0);
        assert!(read_tar(&bytes, &limits()).is_err());
    }

    #[test]
    fn enforces_limits() {
        let mut files = BTreeMap::new();
        files.insert("a".to_owned(), vec![0u8; 4]);
        let bytes = write_tar(&files, &limits()).unwrap();
        let single = Limits {
            max_file_size: 3,
            ..Limits::default()
        };
        assert!(read_tar(&bytes, &single).is_err());

        let mut two = BTreeMap::new();
        two.insert("a".to_owned(), vec![0u8; 3]);
        two.insert("b".to_owned(), vec![0u8; 3]);
        let bytes = write_tar(&two, &limits()).unwrap();
        let total = Limits {
            max_total_size: 5,
            ..Limits::default()
        };
        assert!(read_tar(&bytes, &total).is_err());

        let entries = Limits {
            max_entries: 1,
            ..Limits::default()
        };
        assert!(read_tar(&bytes, &entries).is_err());

        let path_limit = Limits {
            max_path_bytes: 1,
            ..Limits::default()
        };
        let one = BTreeMap::from([("long".to_owned(), Vec::new())]);
        let bytes = write_tar(&one, &limits()).unwrap();
        assert!(read_tar(&bytes, &path_limit).is_err());
    }

    #[test]
    fn accepts_an_empty_tar() {
        let bytes = raw_tar(&[]);
        assert!(read_tar(&bytes, &limits()).unwrap().is_empty());
    }
}
