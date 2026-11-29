//! metro package format (D23 P1).
//!
//! This crate owns the *format* only: `metro.toml`, the canonical tar body and
//! the signature footer container. It does not verify signatures, trust keys,
//! install packages or run addons — those are P2/P3. The writer takes a
//! caller-supplied [`SignatureBlock`], and [`PackageReader`] validates the
//! footer structure but treats the signature bytes as opaque.
//!
//! Format:
//!
//! ```text
//! [canonical ustar tar][footer]
//! footer = version u8 | alg u8 | key_id [8] | sig_len u16 (BE) | signature [64]
//! ```
//!
//! `sig_len` must be 64 (`Ed25519`), so the footer is always 76 bytes.
//! Reading never extracts; [`Package::extract`] only writes into a new or
//! empty directory, so a failed extraction cannot modify an existing install.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

pub mod manifest;
pub mod tar;

pub use manifest::{Manifest, MANIFEST_VERSION};

pub const MANIFEST_NAME: &str = "metro.toml";
pub const FOOTER_VERSION: u8 = 1;
pub const SIG_ALG_ED25519: u8 = 1;
pub const SIGNATURE_LEN: usize = 64;
pub const FOOTER_LEN: usize = 1 + 1 + 8 + 2 + SIGNATURE_LEN;
/// Domain separation prefix for package signatures (used by P2).
pub const SIGNING_DOMAIN: &[u8] = b"metro-package-v1\0";

pub const DEFAULT_MAX_ENTRIES: usize = 10_000;
pub const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_MAX_PATH_BYTES: usize = 255;
pub const DEFAULT_MAX_MANIFEST_BYTES: usize = 1024 * 1024;
pub const DEFAULT_MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_entries: usize,
    pub max_file_size: u64,
    pub max_total_size: u64,
    pub max_path_bytes: usize,
    pub max_manifest_bytes: usize,
    pub max_archive_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_file_size: DEFAULT_MAX_FILE_BYTES,
            max_total_size: DEFAULT_MAX_TOTAL_BYTES,
            max_path_bytes: DEFAULT_MAX_PATH_BYTES,
            max_manifest_bytes: DEFAULT_MAX_MANIFEST_BYTES,
            max_archive_bytes: DEFAULT_MAX_ARCHIVE_BYTES,
        }
    }
}

#[derive(Debug)]
pub enum PackageError {
    Io(std::io::Error),
    Manifest(String),
    Unsupported(String),
    Path(String),
    Tar(String),
    Footer(String),
    Limit(String),
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "io error: {error}"),
            Self::Manifest(message) => write!(formatter, "manifest: {message}"),
            Self::Unsupported(message) => write!(formatter, "unsupported: {message}"),
            Self::Path(message) => write!(formatter, "package path: {message}"),
            Self::Tar(message) => write!(formatter, "package tar: {message}"),
            Self::Footer(message) => write!(formatter, "package footer: {message}"),
            Self::Limit(message) => write!(formatter, "package limit: {message}"),
        }
    }
}

impl std::error::Error for PackageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for PackageError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Footer payload. The signature itself is opaque in P1; P2 verifies it.
///
/// Wire layout (76 bytes): `version u8`, `alg u8`, `key_id [8]`,
/// `sig_len u16` big-endian, `signature [64]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureBlock {
    pub key_id: [u8; 8],
    pub signature: [u8; SIGNATURE_LEN],
}

impl SignatureBlock {
    pub fn new(key_id: [u8; 8], signature: [u8; SIGNATURE_LEN]) -> Self {
        Self { key_id, signature }
    }
}

pub fn encode_footer(signature: &SignatureBlock) -> [u8; FOOTER_LEN] {
    let mut footer = [0u8; FOOTER_LEN];
    footer[0] = FOOTER_VERSION;
    footer[1] = SIG_ALG_ED25519;
    footer[2..10].copy_from_slice(&signature.key_id);
    footer[10..12].copy_from_slice(&(SIGNATURE_LEN as u16).to_be_bytes());
    footer[12..].copy_from_slice(&signature.signature);
    footer
}

/// Bytes covered by a package signature (P2 computes and verifies it):
/// `SIGNING_DOMAIN || footer_version || sig_alg || key_id || BLAKE3(tar)`.
/// `sig_len` and the signature itself are not covered. P1 exposes the layout
/// so P2 cannot drift from the documented format.
pub fn signing_message(tar_digest: &[u8; 32], signature: &SignatureBlock) -> Vec<u8> {
    let mut message = Vec::with_capacity(SIGNING_DOMAIN.len() + 2 + 8 + 32);
    message.extend_from_slice(SIGNING_DOMAIN);
    message.push(FOOTER_VERSION);
    message.push(SIG_ALG_ED25519);
    message.extend_from_slice(&signature.key_id);
    message.extend_from_slice(tar_digest);
    message
}

pub fn decode_footer(bytes: &[u8]) -> Result<SignatureBlock, PackageError> {
    if bytes.len() != FOOTER_LEN {
        return Err(PackageError::Footer(format!(
            "footer is {} bytes (want {FOOTER_LEN})",
            bytes.len()
        )));
    }
    if bytes[0] != FOOTER_VERSION {
        return Err(PackageError::Unsupported(format!(
            "package footer version {} is not supported (want {FOOTER_VERSION})",
            bytes[0]
        )));
    }
    if bytes[1] != SIG_ALG_ED25519 {
        return Err(PackageError::Unsupported(format!(
            "signature algorithm {} is not supported (want {SIG_ALG_ED25519})",
            bytes[1]
        )));
    }
    let sig_len = u16::from_be_bytes([bytes[10], bytes[11]]) as usize;
    if sig_len != SIGNATURE_LEN {
        return Err(PackageError::Footer(format!(
            "signature length {sig_len} is not {SIGNATURE_LEN}"
        )));
    }
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&bytes[2..10]);
    let mut signature = [0u8; SIGNATURE_LEN];
    signature.copy_from_slice(&bytes[12..]);
    Ok(SignatureBlock { key_id, signature })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageFile {
    /// Package-relative path with `/` separators.
    pub path: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub manifest: Manifest,
    /// All archive files including `metro.toml`, sorted by path.
    pub files: Vec<PackageFile>,
    pub signature: SignatureBlock,
}

impl Package {
    /// Unpack into a new or empty directory. Existing content is never
    /// replaced; `create_new` also refuses files that appeared since the
    /// emptiness check.
    pub fn extract(&self, target: &Path) -> Result<(), PackageError> {
        prepare_target(target)?;
        for file in &self.files {
            let mut destination = target.to_path_buf();
            for component in file.path.split('/') {
                destination.push(component);
            }
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut handle = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)?;
            handle.write_all(&file.data)?;
            handle.sync_all()?;
        }
        Ok(())
    }
}

fn prepare_target(target: &Path) -> Result<(), PackageError> {
    match fs::symlink_metadata(target) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(PackageError::Path(format!(
                    "extraction target is not a directory: {}",
                    target.display()
                )));
            }
            if fs::read_dir(target)?.next().is_some() {
                return Err(PackageError::Path(format!(
                    "extraction target is not empty: {}",
                    target.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(target)?;
        }
        Err(error) => return Err(PackageError::Io(error)),
    }
    Ok(())
}

/// Split a `.mpkg` into its canonical tar and footer. The length and
/// block alignment are checked here so callers (P2) can hash exactly the
/// signed tar bytes.
pub fn tar_slice(bytes: &[u8]) -> Result<&[u8], PackageError> {
    if bytes.len() < tar::BLOCK_SIZE * 2 + FOOTER_LEN {
        return Err(PackageError::Footer(
            "package is too short for a tar end marker and footer".to_owned(),
        ));
    }
    let tar_len = bytes.len() - FOOTER_LEN;
    if tar_len % tar::BLOCK_SIZE != 0 {
        return Err(PackageError::Footer(
            "package tar is not block-aligned with its footer".to_owned(),
        ));
    }
    Ok(&bytes[..tar_len])
}

/// Builds a `.mpkg`. Files are added in any order; output is canonical.
#[derive(Clone, Debug)]
pub struct PackageWriter {
    manifest: Manifest,
    files: BTreeMap<String, Vec<u8>>,
    limits: Limits,
}

impl PackageWriter {
    pub fn new(manifest: Manifest) -> Result<Self, PackageError> {
        Self::with_limits(manifest, Limits::default())
    }

    pub fn with_limits(manifest: Manifest, limits: Limits) -> Result<Self, PackageError> {
        manifest.validate()?;
        Ok(Self {
            manifest,
            files: BTreeMap::new(),
            limits,
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn add_file(
        &mut self,
        path: impl Into<String>,
        data: impl Into<Vec<u8>>,
    ) -> Result<(), PackageError> {
        let path = path.into();
        manifest::validate_relative_path(&path)?;
        if path == MANIFEST_NAME {
            return Err(PackageError::Path(
                "metro.toml is generated from the manifest".to_owned(),
            ));
        }
        if self.files.contains_key(&path) {
            return Err(PackageError::Path(format!(
                "duplicate package file: {path}"
            )));
        }
        let data = data.into();
        if data.len() as u64 > self.limits.max_file_size {
            return Err(PackageError::Limit(format!(
                "{path} is {} bytes (limit {})",
                data.len(),
                self.limits.max_file_size
            )));
        }
        self.files.insert(path, data);
        Ok(())
    }

    /// Serialise only the canonical tar body (without the signature footer).
    /// P2 uses this to rebuild an installed tree and compare its digest with
    /// the archive that was signed.
    pub fn tar(&self) -> Result<Vec<u8>, PackageError> {
        self.manifest.validate()?;
        let manifest = self.manifest.to_toml()?;
        if manifest.len() > self.limits.max_manifest_bytes {
            return Err(PackageError::Limit(format!(
                "manifest is {} bytes (limit {})",
                manifest.len(),
                self.limits.max_manifest_bytes
            )));
        }
        let mut files = self.files.clone();
        files.insert(MANIFEST_NAME.to_owned(), manifest.into_bytes());
        if let Some(addon) = &self.manifest.addon {
            for (platform, path) in &addon.entry {
                if !files.contains_key(path) {
                    return Err(PackageError::Manifest(format!(
                        "addon entry for {platform} is missing from the package: {path}"
                    )));
                }
            }
        }
        tar::write_tar(&files, &self.limits)
    }

    /// Serialise the package. The signature bytes are the caller's; P1 does
    /// not sign and does not claim the result is trusted.
    pub fn write(&self, signature: SignatureBlock) -> Result<Vec<u8>, PackageError> {
        let mut bytes = self.tar()?;
        bytes.extend_from_slice(&encode_footer(&signature));
        if bytes.len() as u64 > self.limits.max_archive_bytes {
            return Err(PackageError::Limit(format!(
                "package is {} bytes (limit {})",
                bytes.len(),
                self.limits.max_archive_bytes
            )));
        }
        Ok(bytes)
    }
}

/// Parses and validates an `.mpkg`. No extraction happens here.
pub struct PackageReader;

impl PackageReader {
    pub fn read(bytes: &[u8]) -> Result<Package, PackageError> {
        Self::read_with_limits(bytes, &Limits::default())
    }

    pub fn read_with_limits(bytes: &[u8], limits: &Limits) -> Result<Package, PackageError> {
        if bytes.len() as u64 > limits.max_archive_bytes {
            return Err(PackageError::Limit(format!(
                "package is {} bytes (limit {})",
                bytes.len(),
                limits.max_archive_bytes
            )));
        }
        let tar_bytes = tar_slice(bytes)?;
        let signature = decode_footer(&bytes[tar_bytes.len()..])?;
        let files = tar::read_tar(tar_bytes, limits)?;
        let manifest_bytes = files.get(MANIFEST_NAME).ok_or_else(|| {
            PackageError::Manifest(format!("{MANIFEST_NAME} is missing from the package"))
        })?;
        if manifest_bytes.len() > limits.max_manifest_bytes {
            return Err(PackageError::Limit(format!(
                "manifest is {} bytes (limit {})",
                manifest_bytes.len(),
                limits.max_manifest_bytes
            )));
        }
        let text = std::str::from_utf8(manifest_bytes)
            .map_err(|_| PackageError::Manifest("manifest is not UTF-8".to_owned()))?;
        let manifest = Manifest::parse(text)?;
        if let Some(addon) = &manifest.addon {
            for (platform, path) in &addon.entry {
                if !files.contains_key(path) {
                    return Err(PackageError::Manifest(format!(
                        "addon entry for {platform} is missing from the archive: {path}"
                    )));
                }
            }
        }
        Ok(Package {
            manifest,
            files: files
                .into_iter()
                .map(|(path, data)| PackageFile { path, data })
                .collect(),
            signature,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const MANIFEST: &str = "manifest = 1\n[package]\nname = \"demo\"\nversion = \"1.2.3\"\n[package.compat]\nmetro = \">=0.3.0,<2.0.0\"\n";

    fn manifest() -> Manifest {
        Manifest::parse(MANIFEST).unwrap()
    }

    fn signature() -> SignatureBlock {
        SignatureBlock::new([7u8; 8], [9u8; SIGNATURE_LEN])
    }

    fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = PackageWriter::new(manifest()).unwrap();
        for (path, data) in files {
            writer.add_file(*path, *data).unwrap();
        }
        writer.write(signature()).unwrap()
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "metro-package-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn raw_package(manifest: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut map = BTreeMap::new();
        map.insert(MANIFEST_NAME.to_owned(), manifest.as_bytes().to_vec());
        for (path, data) in files {
            map.insert((*path).to_owned(), data.to_vec());
        }
        let mut bytes = tar::write_tar(&map, &Limits::default()).unwrap();
        bytes.extend_from_slice(&encode_footer(&signature()));
        bytes
    }

    #[test]
    fn identical_input_is_byte_for_byte_identical() {
        let first = build(&[("a.txt", b"one"), ("docs/b.txt", b"two")]);
        let second = {
            let mut writer = PackageWriter::new(manifest()).unwrap();
            writer.add_file("docs/b.txt", b"two").unwrap();
            writer.add_file("a.txt", b"one").unwrap();
            writer.write(signature()).unwrap()
        };
        assert_eq!(first, second);

        let package = PackageReader::read(&first).unwrap();
        let mut writer = PackageWriter::new(package.manifest.clone()).unwrap();
        for file in &package.files {
            if file.path == MANIFEST_NAME {
                continue;
            }
            writer
                .add_file(file.path.clone(), file.data.clone())
                .unwrap();
        }
        assert_eq!(writer.write(signature()).unwrap(), first);
    }

    #[test]
    fn round_trips_nested_and_utf8_paths() {
        let bytes = build(&[
            ("docs/設計.md", "内容\n".as_bytes()),
            ("bin/tool", b"\x7fELF"),
        ]);
        let package = PackageReader::read(&bytes).unwrap();
        assert_eq!(package.manifest.package.name, "demo");
        let paths: Vec<&str> = package
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(paths, ["bin/tool", "docs/設計.md", "metro.toml"]);
        assert_eq!(package.files[1].data, "内容\n".as_bytes());
    }

    #[test]
    fn writer_rejects_unsafe_paths() {
        let mut writer = PackageWriter::new(manifest()).unwrap();
        for path in [
            "",
            "/abs",
            "../x",
            "a/../b",
            "a\\b",
            ".metro/x",
            "metro.toml",
        ] {
            assert!(writer.add_file(path, Vec::new()).is_err(), "{path}");
        }
        writer.add_file("ok.txt", b"x").unwrap();
        assert!(writer.add_file("ok.txt", b"y").is_err());
    }

    #[test]
    fn reader_rejects_traversal_even_with_a_valid_checksum() {
        let mut header = tar::encode_header("x", 0).unwrap();
        header[..100].fill(0);
        header[..9].copy_from_slice(b"../escape");
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut bytes = header.to_vec();
        bytes.resize(tar::BLOCK_SIZE * 2 + FOOTER_LEN, 0);
        bytes[tar::BLOCK_SIZE * 2..].copy_from_slice(&encode_footer(&signature()));
        assert!(matches!(
            PackageReader::read(&bytes),
            Err(PackageError::Path(_))
        ));
    }

    #[test]
    fn reader_rejects_manifest_problems() {
        let unknown = raw_package(
            "manifest = 3\n[package]\nname = \"demo\"\nversion = \"1.0.0\"\n",
            &[],
        );
        assert!(matches!(
            PackageReader::read(&unknown),
            Err(PackageError::Unsupported(_))
        ));
        let duplicate = raw_package(
            "manifest = 1\n[package]\nname = \"demo\"\nname = \"other\"\nversion = \"1.0.0\"\n",
            &[],
        );
        assert!(matches!(
            PackageReader::read(&duplicate),
            Err(PackageError::Manifest(_))
        ));
        let bad_semver = raw_package(
            "manifest = 1\n[package]\nname = \"demo\"\nversion = \"one\"\n",
            &[],
        );
        assert!(matches!(
            PackageReader::read(&bad_semver),
            Err(PackageError::Manifest(_))
        ));
        let missing = raw_package(
            "manifest = 1\n[package]\nname = \"demo\"\nversion = \"1.0.0\"\n[addon]\napi = 1\n[addon.entry]\nlinux-x86_64 = \"bin/demo\"\n",
            &[],
        );
        assert!(matches!(
            PackageReader::read(&missing),
            Err(PackageError::Manifest(_))
        ));
        let no_manifest = {
            let mut bytes = tar::write_tar(&BTreeMap::new(), &Limits::default()).unwrap();
            bytes.extend_from_slice(&encode_footer(&signature()));
            bytes
        };
        assert!(matches!(
            PackageReader::read(&no_manifest),
            Err(PackageError::Manifest(_))
        ));
    }

    #[test]
    fn reader_rejects_bad_footers() {
        let valid = build(&[("a.txt", b"one")]);
        let tar_len = valid.len() - FOOTER_LEN;

        let mut short = valid.clone();
        short.truncate(valid.len() - 1);
        assert!(matches!(
            PackageReader::read(&short),
            Err(PackageError::Footer(_) | PackageError::Unsupported(_))
        ));

        let mut version = valid.clone();
        version[tar_len] = 2;
        assert!(matches!(
            PackageReader::read(&version),
            Err(PackageError::Unsupported(_))
        ));

        let mut alg = valid.clone();
        alg[tar_len + 1] = 2;
        assert!(matches!(
            PackageReader::read(&alg),
            Err(PackageError::Unsupported(_))
        ));

        let mut sig_len = valid.clone();
        sig_len[tar_len + 10..tar_len + 12].copy_from_slice(&32u16.to_be_bytes());
        assert!(matches!(
            PackageReader::read(&sig_len),
            Err(PackageError::Footer(_))
        ));
    }

    #[test]
    fn reader_enforces_limits() {
        let bytes = build(&[("a.txt", b"1234"), ("b.txt", b"5678")]);
        let single = Limits {
            max_file_size: 3,
            ..Limits::default()
        };
        assert!(matches!(
            PackageReader::read_with_limits(&bytes, &single),
            Err(PackageError::Limit(_))
        ));
        let total = Limits {
            max_total_size: 8,
            ..Limits::default()
        };
        assert!(matches!(
            PackageReader::read_with_limits(&bytes, &total),
            Err(PackageError::Limit(_))
        ));
        let archive = Limits {
            max_archive_bytes: 100,
            ..Limits::default()
        };
        assert!(matches!(
            PackageReader::read_with_limits(&bytes, &archive),
            Err(PackageError::Limit(_))
        ));
        let manifest_limit = Limits {
            max_manifest_bytes: 10,
            ..Limits::default()
        };
        assert!(matches!(
            PackageReader::read_with_limits(&bytes, &manifest_limit),
            Err(PackageError::Limit(_))
        ));
    }

    #[test]
    fn extraction_requires_a_new_or_empty_directory() {
        let package =
            PackageReader::read(&build(&[("a.txt", b"one"), ("docs/b.txt", b"two")])).unwrap();

        let dir = TestDir::new();
        let target = dir.path().join("install");
        package.extract(&target).unwrap();
        assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"one");
        assert_eq!(fs::read(target.join("docs/b.txt")).unwrap(), b"two");

        let error = package.extract(&target).unwrap_err();
        assert!(format!("{error}").contains("not empty"));
        assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"one");

        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert!(package.extract(&file).is_err());
    }

    #[test]
    fn failed_extraction_does_not_touch_an_existing_install() {
        let package = PackageReader::read(&build(&[("a.txt", b"new")])).unwrap();
        let dir = TestDir::new();
        let existing = dir.path().join("existing");
        fs::create_dir_all(&existing).unwrap();
        fs::write(existing.join("a.txt"), b"old").unwrap();
        assert!(package.extract(&existing).is_err());
        assert_eq!(fs::read(existing.join("a.txt")).unwrap(), b"old");
    }

    #[test]
    fn signing_message_layout_is_frozen() {
        let digest = [0x11u8; 32];
        let message = signing_message(&digest, &signature());
        assert_eq!(&message[..SIGNING_DOMAIN.len()], SIGNING_DOMAIN);
        assert_eq!(message[SIGNING_DOMAIN.len()], FOOTER_VERSION);
        assert_eq!(message[SIGNING_DOMAIN.len() + 1], SIG_ALG_ED25519);
        assert_eq!(
            &message[SIGNING_DOMAIN.len() + 2..SIGNING_DOMAIN.len() + 10],
            &[7u8; 8]
        );
        assert_eq!(&message[SIGNING_DOMAIN.len() + 10..], &digest);
        assert_eq!(message.len(), SIGNING_DOMAIN.len() + 2 + 8 + 32);
    }

    #[test]
    fn corrupted_inputs_never_panic() {
        let valid = build(&[("a.txt", b"hello"), ("dir/b.bin", &[0x55u8; 700])]);
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..4000 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let mut bytes = valid.clone();
            let index = (state as usize) % bytes.len();
            bytes[index] ^= 1 << ((state >> 17) % 8);
            if state & 1 == 0 {
                bytes.truncate(index.max(1));
            }
            let _ = PackageReader::read(&bytes);
        }
        let _ = PackageReader::read(&[]);
        let _ = PackageReader::read(&[0u8; FOOTER_LEN]);

        for text in [
            "",
            "manifest =",
            "manifest = 1\n[package]",
            "[",
            "manifest = 1\n[package]\nname = \"\u{0}\"\nversion = \"1.0.0\"\n",
        ] {
            let _ = Manifest::parse(text);
        }
        for length in 0..=FOOTER_LEN + 4 {
            let _ = decode_footer(&vec![0xff; length]);
        }
    }

    #[test]
    fn duplicate_entries_and_unsorted_entries_are_rejected() {
        let mut unsorted = Vec::new();
        for (path, data) in [("b.txt", b"1".as_slice()), ("a.txt", b"2")] {
            let header = tar::encode_header(path, data.len() as u64).unwrap();
            unsorted.extend_from_slice(&header);
            unsorted.extend_from_slice(data);
            unsorted.resize(
                unsorted.len() + (tar::BLOCK_SIZE - data.len() % tar::BLOCK_SIZE) % tar::BLOCK_SIZE,
                0,
            );
        }
        unsorted.resize(unsorted.len() + tar::BLOCK_SIZE * 2, 0);
        unsorted.extend_from_slice(&encode_footer(&signature()));
        assert!(matches!(
            PackageReader::read(&unsorted),
            Err(PackageError::Tar(_))
        ));

        let mut duplicate = Vec::new();
        for (path, data) in [
            ("a.txt", b"1".as_slice()),
            ("a.txt", b"2".as_slice()),
            (MANIFEST_NAME, MANIFEST.as_bytes()),
        ] {
            let header = tar::encode_header(path, data.len() as u64).unwrap();
            duplicate.extend_from_slice(&header);
            duplicate.extend_from_slice(data);
            duplicate.resize(
                duplicate.len()
                    + (tar::BLOCK_SIZE - data.len() % tar::BLOCK_SIZE) % tar::BLOCK_SIZE,
                0,
            );
        }
        duplicate.resize(duplicate.len() + tar::BLOCK_SIZE * 2, 0);
        duplicate.extend_from_slice(&encode_footer(&signature()));
        assert!(matches!(
            PackageReader::read(&duplicate),
            Err(PackageError::Path(_))
        ));
    }
}
