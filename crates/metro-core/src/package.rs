//! Package verification, install registry and atomic install (D23 P2).
//!
//! P1 owns the format. This module adds the trust decision, the install
//! registry, dependency checks and the staging → publish → registry protocol.
//! It never executes package contents; addons are P3.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metro_package::manifest::{validate_name, validate_relative_path};
use metro_package::{
    decode_footer, signing_message, tar_slice, Limits, Manifest, Package, PackageReader,
    PackageWriter, SignatureBlock, MANIFEST_NAME, SIGNATURE_LEN,
};
use metro_storage::{atomic_write, WriterLock};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::signing::{KeyRecord, KeyStore};

/// Version reported to package compatibility checks. Packages are rejected
/// when `package.compat.metro` does not include this version.
pub const METRO_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const PACKAGES_DIR: &str = "packages";
pub const REGISTRY_FILE: &str = "packages/installed.toml";
pub const STAGING_DIR: &str = "packages/.staging";
pub const PACKAGE_LOCK_FILE: &str = "locks/packages.lock";
pub const REGISTRY_VERSION: u32 = 1;

const ROLLBACK_DIR: &str = "rollback";
const ROLLBACK_MARKER: &str = "rollback.toml";

fn package_error(error: impl std::fmt::Display) -> CoreError {
    CoreError::Package(error.to_string())
}

fn key_id_hex(id: &[u8; 8]) -> String {
    let mut text = String::with_capacity(16);
    for byte in id {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn parse_hex<const N: usize>(value: &str, what: &str) -> Result<[u8; N], CoreError> {
    if value.len() != N * 2 {
        return Err(package_error(format!(
            "{what} must be {} hex characters",
            N * 2
        )));
    }
    let mut out = [0u8; N];
    for (index, byte) in out.iter_mut().enumerate() {
        let pair = &value[index * 2..index * 2 + 2];
        if !pair
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(package_error(format!("{what} must be lowercase hex")));
        }
        *byte = u8::from_str_radix(pair, 16)
            .map_err(|_| package_error(format!("{what} is not valid hex")))?;
    }
    Ok(out)
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn metro_version() -> Result<Version, CoreError> {
    Version::parse(METRO_VERSION).map_err(|error| package_error(format!("metro version: {error}")))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InstalledPackage {
    pub version: String,
    /// BLAKE3 digest of the canonical tar body, lowercase hex.
    pub digest: String,
    /// BLAKE3 digest of the whole `.maps` archive (D31 allowlist key).
    #[serde(default)]
    pub archive_digest: String,
    pub key_id: String,
    /// Ed25519 signature over `signing_message`, lowercase hex.
    pub signature: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub installed_ns: i64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackageRecord {
    pub name: String,
    pub package: InstalledPackage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltPackage {
    pub name: String,
    pub version: String,
    pub digest: String,
    /// Whole `.maps` archive digest (D31 official allowlist key).
    pub archive_digest: String,
    pub key_id: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackageView {
    pub name: String,
    pub package: InstalledPackage,
    pub manifest: Manifest,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PackageRegistry {
    #[serde(default = "default_registry_version")]
    pub version: u32,
    #[serde(default)]
    pub packages: BTreeMap<String, InstalledPackage>,
}

fn default_registry_version() -> u32 {
    REGISTRY_VERSION
}

impl Default for PackageRegistry {
    fn default() -> Self {
        Self {
            version: REGISTRY_VERSION,
            packages: BTreeMap::new(),
        }
    }
}

impl PackageRegistry {
    fn validate(&self) -> Result<(), CoreError> {
        if self.version != REGISTRY_VERSION {
            return Err(CoreError::UnsupportedFormat(self.version));
        }
        for (name, entry) in &self.packages {
            validate_name(name).map_err(package_error)?;
            let version = Version::parse(&entry.version)
                .map_err(|error| package_error(format!("{name}: version: {error}")))?;
            if version.to_string() != entry.version {
                return Err(package_error(format!(
                    "{name}: version {} is not canonical",
                    entry.version
                )));
            }
            parse_hex::<32>(&entry.digest, "digest")?;
            if !entry.archive_digest.is_empty() {
                parse_hex::<32>(&entry.archive_digest, "archive digest")?;
            }
            parse_hex::<8>(&entry.key_id, "key id")?;
            parse_hex::<64>(&entry.signature, "signature")?;
            for (dependency, requirement) in &entry.dependencies {
                validate_name(dependency).map_err(package_error)?;
                if dependency == name {
                    return Err(package_error(format!("{name} depends on itself")));
                }
                VersionReq::parse(requirement).map_err(|error| {
                    package_error(format!("{name}: dependency {dependency}: {error}"))
                })?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DependencyCheck {
    pub name: String,
    pub requirement: String,
    pub installed: Option<String>,
    pub trusted: bool,
    pub ok: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageVerification {
    pub name: String,
    pub version: String,
    pub digest: String,
    pub key_id: String,
    pub owner: String,
    pub digest_valid: bool,
    pub signature_valid: bool,
    pub key_trusted: bool,
    pub key_revoked: bool,
    pub compatible: bool,
    pub dependencies_ok: bool,
    pub dependencies: Vec<DependencyCheck>,
    pub issues: Vec<String>,
}

/// An extracted package tree verified against cache/registry metadata.
#[derive(Clone, Debug)]
pub struct ExtractedPackage {
    pub manifest: Manifest,
    pub verification: PackageVerification,
}

impl PackageVerification {
    pub fn ok(&self) -> bool {
        self.digest_valid
            && self.signature_valid
            && self.key_trusted
            && !self.key_revoked
            && self.compatible
            && self.dependencies_ok
    }
}

#[derive(Clone, Debug, Default)]
pub struct InstallOptions {
    pub update: bool,
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed(InstalledPackageRecord),
    AlreadyInstalled(InstalledPackageRecord),
}

struct ArchiveCheck {
    package: Package,
    digest_hex: String,
    signature: SignatureBlock,
    key: Option<KeyRecord>,
    signature_valid: bool,
    issues: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RollbackMarker {
    name: String,
    version: String,
}

/// Package operations rooted at one repository.
#[derive(Clone, Debug)]
pub struct PackageManager {
    metro_dir: PathBuf,
    keys: KeyStore,
    lock_timeout: Duration,
}

impl PackageManager {
    pub fn new(metro_dir: impl Into<PathBuf>, keys: KeyStore, lock_timeout: Duration) -> Self {
        Self {
            metro_dir: metro_dir.into(),
            keys,
            lock_timeout,
        }
    }

    pub fn registry_path(&self) -> PathBuf {
        self.metro_dir.join(REGISTRY_FILE)
    }

    fn packages_dir(&self) -> PathBuf {
        self.metro_dir.join(PACKAGES_DIR)
    }

    fn staging_dir(&self) -> PathBuf {
        self.metro_dir.join(STAGING_DIR)
    }

    fn lock_path(&self) -> PathBuf {
        self.metro_dir.join(PACKAGE_LOCK_FILE)
    }

    fn lock(&self) -> Result<WriterLock, CoreError> {
        Ok(WriterLock::acquire_file(
            &self.lock_path(),
            self.lock_timeout,
        )?)
    }

    fn package_dir(&self, name: &str, version: &str) -> Result<PathBuf, CoreError> {
        validate_name(name).map_err(package_error)?;
        let version = Version::parse(version)
            .map_err(|error| package_error(format!("{name}: version: {error}")))?;
        Ok(self.packages_dir().join(name).join(version.to_string()))
    }

    pub fn load_registry(&self) -> Result<PackageRegistry, CoreError> {
        let path = self.registry_path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(PackageRegistry::default())
            }
            Err(error) => return Err(error.into()),
        };
        let registry: PackageRegistry = toml::from_str(&text)
            .map_err(|error| package_error(format!("{REGISTRY_FILE}: {error}")))?;
        registry.validate()?;
        Ok(registry)
    }

    fn write_registry(&self, registry: &PackageRegistry) -> Result<(), CoreError> {
        registry.validate()?;
        let text = toml::to_string_pretty(registry)
            .map_err(|error| package_error(format!("{REGISTRY_FILE}: {error}")))?;
        atomic_write(&self.registry_path(), text.as_bytes())?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<InstalledPackageRecord>, CoreError> {
        Ok(self
            .load_registry()?
            .packages
            .into_iter()
            .map(|(name, package)| InstalledPackageRecord { name, package })
            .collect())
    }

    pub fn show(&self, name: &str) -> Result<InstalledPackageView, CoreError> {
        validate_name(name).map_err(package_error)?;
        let registry = self.load_registry()?;
        let package = registry
            .packages
            .get(name)
            .cloned()
            .ok_or_else(|| package_error(format!("package {name} is not installed")))?;
        let path = self.package_dir(name, &package.version)?;
        let (manifest, _, _) = read_installed_tree(&path, &Limits::default())?;
        Ok(InstalledPackageView {
            name: name.to_owned(),
            package,
            manifest,
            path,
        })
    }

    /// Build and sign a `.mpkg` from a package source directory. This is a
    /// local packaging helper; it does not install anything.
    pub fn build(
        &self,
        source: &Path,
        key_id: &str,
        output: &Path,
    ) -> Result<BuiltPackage, CoreError> {
        let limits = Limits::default();
        let (manifest, files) = read_tree(source, &limits)?;
        let mut writer =
            PackageWriter::with_limits(manifest.clone(), limits).map_err(package_error)?;
        for (path, data) in files {
            writer.add_file(path, data).map_err(package_error)?;
        }
        let tar = writer.tar().map_err(package_error)?;
        let digest = blake3::hash(&tar);
        let secret = self.keys.load_secret(key_id)?;
        let public = metro_sign::public_from_secret(&secret)
            .map_err(|error| package_error(error.to_string()))?;
        let raw_id: [u8; 8] = blake3::hash(&public).as_bytes()[..8]
            .try_into()
            .map_err(|_| package_error("key id is not 8 bytes"))?;
        if key_id_hex(&raw_id) != key_id {
            return Err(package_error(format!(
                "key {key_id} does not match the loaded secret"
            )));
        }
        let placeholder = SignatureBlock::new(raw_id, [0u8; SIGNATURE_LEN]);
        let message = signing_message(digest.as_bytes(), &placeholder);
        let signature = metro_sign::sign(&secret, &message)
            .map_err(|error| package_error(error.to_string()))?;
        let bytes = writer
            .write(SignatureBlock::new(raw_id, signature))
            .map_err(package_error)?;
        let archive_digest = blake3::hash(&bytes).to_hex().to_string();
        let output = if output.is_absolute() {
            output.to_path_buf()
        } else {
            std::env::current_dir()?.join(output)
        };
        atomic_write(&output, &bytes)?;
        Ok(BuiltPackage {
            name: manifest.package.name,
            version: manifest.package.version,
            digest: digest.to_hex().to_string(),
            archive_digest,
            key_id: key_id.to_owned(),
            path: output,
        })
    }

    fn check_archive_bytes(
        &self,
        bytes: &[u8],
        keys: &[KeyRecord],
    ) -> Result<ArchiveCheck, CoreError> {
        let tar = tar_slice(bytes).map_err(package_error)?;
        let digest = blake3::hash(tar);
        let digest_hex = digest.to_hex().to_string();
        let signature = decode_footer(&bytes[tar.len()..]).map_err(package_error)?;
        let key_id = key_id_hex(&signature.key_id);
        let key = keys.iter().find(|record| record.id == key_id).cloned();
        let mut issues = Vec::new();
        let signature_valid = match &key {
            Some(record) => metro_sign::verify(
                &record.public,
                &signing_message(digest.as_bytes(), &signature),
                &signature.signature,
            ),
            None => {
                issues.push(format!("unknown key {key_id}"));
                false
            }
        };
        if let Some(record) = &key {
            if record.revoked {
                issues.push(format!("key {} is revoked", record.id));
            }
            if !record.trusted {
                issues.push(format!("key {} is not trusted", record.id));
            }
            if !signature_valid {
                issues.push(format!("signature does not verify with key {}", record.id));
            }
        }
        let package = PackageReader::read(bytes).map_err(package_error)?;
        Ok(ArchiveCheck {
            package,
            digest_hex,
            signature,
            key,
            signature_valid,
            issues,
        })
    }

    /// Verify a distribution archive without installing it.
    pub fn verify_archive(&self, path: &Path) -> Result<PackageVerification, CoreError> {
        let bytes = read_archive(path)?;
        let keys = self.keys.list()?;
        let check = self.check_archive_bytes(&bytes, &keys)?;
        let registry = self.load_registry()?;
        Ok(self.verification_from_archive(&check, &registry, &keys))
    }

    fn verification_from_archive(
        &self,
        check: &ArchiveCheck,
        registry: &PackageRegistry,
        keys: &[KeyRecord],
    ) -> PackageVerification {
        let manifest = &check.package.manifest;
        let name = manifest.package.name.clone();
        let version = manifest.package.version.clone();
        let compatible = manifest.accepts_metro(
            &Version::parse(METRO_VERSION).unwrap_or_else(|_| Version::new(0, 0, 0)),
        );
        let (dependencies, cycle) = dependency_checks(registry, manifest, &name, keys);
        let mut issues = check.issues.clone();
        if !compatible {
            issues.push(format!(
                "package requires metro {}, this metro is {METRO_VERSION}",
                manifest.package.compat.metro
            ));
        }
        for dependency in &dependencies {
            if !dependency.ok {
                issues.push(format!(
                    "dependency {}: {}",
                    dependency.name, dependency.message
                ));
            }
        }
        if let Some(cycle) = &cycle {
            issues.push(format!("dependency cycle: {}", cycle.join(" -> ")));
        }
        PackageVerification {
            name,
            version,
            digest: check.digest_hex.clone(),
            key_id: key_id_hex(&check.signature.key_id),
            owner: check
                .key
                .as_ref()
                .map(|record| record.owner.clone())
                .unwrap_or_default(),
            digest_valid: true,
            signature_valid: check.signature_valid,
            key_trusted: check
                .key
                .as_ref()
                .map(|record| record.trusted)
                .unwrap_or(false),
            key_revoked: check
                .key
                .as_ref()
                .map(|record| record.revoked)
                .unwrap_or(false),
            compatible,
            dependencies_ok: dependencies.iter().all(|check| check.ok) && cycle.is_none(),
            dependencies,
            issues,
        }
    }

    /// Verify an installed package against the registry and current trust.
    pub fn verify_installed(&self, name: &str) -> Result<PackageVerification, CoreError> {
        validate_name(name).map_err(package_error)?;
        let _lock = self.lock()?;
        self.recover_locked()?;
        let registry = self.load_registry()?;
        let package = registry
            .packages
            .get(name)
            .cloned()
            .ok_or_else(|| package_error(format!("package {name} is not installed")))?;
        let path = self.package_dir(name, &package.version)?;
        let keys = self.keys.list()?;
        let (manifest, _tar, digest_hex) = read_installed_tree(&path, &Limits::default())?;
        let digest_valid = digest_hex == package.digest;
        let recorded_digest = parse_hex::<32>(&package.digest, "registry digest")?;
        let signature_bytes = parse_hex::<SIGNATURE_LEN>(&package.signature, "registry signature")?;
        let key_id_bytes = parse_hex::<8>(&package.key_id, "registry key id")?;
        let signature = SignatureBlock::new(key_id_bytes, signature_bytes);
        let key = keys
            .iter()
            .find(|record| record.id == package.key_id)
            .cloned();
        let signature_valid = match &key {
            Some(record) => metro_sign::verify(
                &record.public,
                &signing_message(&recorded_digest, &signature),
                &signature.signature,
            ),
            None => false,
        };
        let compatible = manifest.accepts_metro(
            &Version::parse(METRO_VERSION).unwrap_or_else(|_| Version::new(0, 0, 0)),
        );
        let (dependencies, cycle) = dependency_checks(&registry, &manifest, name, &keys);
        let mut issues = Vec::new();
        if !digest_valid {
            issues.push("installed files do not match the registry digest".to_owned());
        }
        if manifest.package.name != name {
            issues.push(format!(
                "installed manifest is for {}, not {name}",
                manifest.package.name
            ));
        }
        if manifest.package.version != package.version {
            issues.push(format!(
                "installed manifest is version {}, registry says {}",
                manifest.package.version, package.version
            ));
        }
        match &key {
            None => issues.push(format!("unknown key {}", package.key_id)),
            Some(record) => {
                if record.revoked {
                    issues.push(format!("key {} is revoked", record.id));
                }
                if !record.trusted {
                    issues.push(format!("key {} is not trusted", record.id));
                }
                if !signature_valid {
                    issues.push(format!("signature does not verify with key {}", record.id));
                }
            }
        }
        if !compatible {
            issues.push(format!(
                "package requires metro {}, this metro is {METRO_VERSION}",
                manifest.package.compat.metro
            ));
        }
        for dependency in &dependencies {
            if !dependency.ok {
                issues.push(format!(
                    "dependency {}: {}",
                    dependency.name, dependency.message
                ));
            }
        }
        if let Some(cycle) = &cycle {
            issues.push(format!("dependency cycle: {}", cycle.join(" -> ")));
        }
        Ok(PackageVerification {
            name: name.to_owned(),
            version: package.version.clone(),
            digest: digest_hex,
            key_id: package.key_id.clone(),
            owner: key
                .as_ref()
                .map(|record| record.owner.clone())
                .unwrap_or_else(|| package.owner.clone()),
            digest_valid,
            signature_valid,
            key_trusted: key.as_ref().map(|record| record.trusted).unwrap_or(false),
            key_revoked: key.as_ref().map(|record| record.revoked).unwrap_or(false),
            compatible,
            dependencies_ok: dependencies.iter().all(|check| check.ok) && cycle.is_none(),
            dependencies,
            issues,
        })
    }

    /// Verify an extracted tree (cache or staging) against metadata recorded
    /// by a previous archive verification. Dependencies are checked against
    /// the current package registry.
    pub fn verify_extracted(
        &self,
        path: &Path,
        name: &str,
        version: &str,
        tar_digest: &str,
        key_id: &str,
        signature_hex: &str,
    ) -> Result<ExtractedPackage, CoreError> {
        validate_name(name).map_err(package_error)?;
        let expected_version = Version::parse(version)
            .map_err(|error| package_error(format!("{name}: version: {error}")))?
            .to_string();
        let registry = self.load_registry()?;
        let keys = self.keys.list()?;
        let (manifest, _tar, digest_hex) = read_installed_tree(path, &Limits::default())?;
        let digest_valid = digest_hex == tar_digest;
        let recorded_digest = parse_hex::<32>(tar_digest, "extracted digest")?;
        let signature_bytes = parse_hex::<SIGNATURE_LEN>(signature_hex, "extracted signature")?;
        let key_id_bytes = parse_hex::<8>(key_id, "extracted key id")?;
        let signature = SignatureBlock::new(key_id_bytes, signature_bytes);
        let key = keys.iter().find(|record| record.id == key_id).cloned();
        let signature_valid = match &key {
            Some(record) => metro_sign::verify(
                &record.public,
                &signing_message(&recorded_digest, &signature),
                &signature.signature,
            ),
            None => false,
        };
        let compatible = manifest.accepts_metro(
            &Version::parse(METRO_VERSION).unwrap_or_else(|_| Version::new(0, 0, 0)),
        );
        let (dependencies, cycle) = dependency_checks(&registry, &manifest, name, &keys);
        let mut issues = Vec::new();
        if !digest_valid {
            issues.push("extracted files do not match the recorded digest".to_owned());
        }
        if manifest.package.name != name {
            issues.push(format!(
                "extracted manifest is for {}, not {name}",
                manifest.package.name
            ));
        }
        if manifest.package.version != expected_version {
            issues.push(format!(
                "extracted manifest is version {}, expected {}",
                manifest.package.version, expected_version
            ));
        }
        match &key {
            None => issues.push(format!("unknown key {key_id}")),
            Some(record) => {
                if record.revoked {
                    issues.push(format!("key {} is revoked", record.id));
                }
                if !record.trusted {
                    issues.push(format!("key {} is not trusted", record.id));
                }
                if !signature_valid {
                    issues.push(format!("signature does not verify with key {}", record.id));
                }
            }
        }
        if !compatible {
            issues.push(format!(
                "package requires metro {}, this metro is {METRO_VERSION}",
                manifest.package.compat.metro
            ));
        }
        for dependency in &dependencies {
            if !dependency.ok {
                issues.push(format!(
                    "dependency {}: {}",
                    dependency.name, dependency.message
                ));
            }
        }
        if let Some(cycle) = &cycle {
            issues.push(format!("dependency cycle: {}", cycle.join(" -> ")));
        }
        Ok(ExtractedPackage {
            manifest,
            verification: PackageVerification {
                name: name.to_owned(),
                version: expected_version,
                digest: digest_hex,
                key_id: key_id.to_owned(),
                owner: key
                    .as_ref()
                    .map(|record| record.owner.clone())
                    .unwrap_or_default(),
                digest_valid,
                signature_valid,
                key_trusted: key.as_ref().map(|record| record.trusted).unwrap_or(false),
                key_revoked: key.as_ref().map(|record| record.revoked).unwrap_or(false),
                compatible,
                dependencies_ok: dependencies.iter().all(|check| check.ok) && cycle.is_none(),
                dependencies,
                issues,
            },
        })
    }

    /// Install a signed archive. The registry is the installation boundary.
    pub fn install(
        &self,
        archive: &Path,
        options: &InstallOptions,
    ) -> Result<InstallOutcome, CoreError> {
        let bytes = read_archive(archive)?;
        let _lock = self.lock()?;
        self.recover_locked()?;
        let keys = self.keys.list()?;
        let check = self.check_archive_bytes(&bytes, &keys)?;
        let package = &check.package;
        let manifest = &package.manifest;
        let name = manifest.package.name.clone();
        let version = Version::parse(&manifest.package.version)
            .map_err(|error| package_error(format!("package version: {error}")))?
            .to_string();
        let key = check.key.clone().ok_or_else(|| {
            package_error(format!(
                "unknown key {}",
                key_id_hex(&check.signature.key_id)
            ))
        })?;
        if !check.signature_valid {
            return Err(package_error("package signature is not valid"));
        }
        if !key.trusted {
            return Err(package_error(format!("key {} is not trusted", key.id)));
        }
        if key.revoked {
            return Err(package_error(format!("key {} is revoked", key.id)));
        }
        if !manifest.accepts_metro(&metro_version()?) {
            return Err(package_error(format!(
                "package requires metro {}, this metro is {METRO_VERSION}",
                manifest.package.compat.metro
            )));
        }

        let registry = self.load_registry()?;
        let (dependencies, cycle) = dependency_checks(&registry, manifest, &name, &keys);
        if dependencies.iter().any(|check| !check.ok) || cycle.is_some() {
            let mut messages: Vec<String> = dependencies
                .iter()
                .filter(|check| !check.ok)
                .map(|check| format!("{}: {}", check.name, check.message))
                .collect();
            if let Some(cycle) = cycle {
                messages.push(format!("dependency cycle: {}", cycle.join(" -> ")));
            }
            return Err(package_error(format!(
                "cannot install {name} {version}: {}",
                messages.join("; ")
            )));
        }

        let existing = registry.packages.get(&name).cloned();
        let final_dir = self.package_dir(&name, &version)?;
        let existing_tree_matches = if final_dir.exists() {
            read_installed_tree(&final_dir, &Limits::default())
                .map(|(manifest, _, digest)| {
                    digest == check.digest_hex
                        && manifest.package.name == name
                        && manifest.package.version == version
                })
                .unwrap_or(false)
        } else {
            false
        };
        if let Some(existing) = &existing {
            if existing.version == version
                && existing.digest == check.digest_hex
                && final_dir.exists()
                && existing_tree_matches
                && !options.force
            {
                return Ok(InstallOutcome::AlreadyInstalled(InstalledPackageRecord {
                    name,
                    package: existing.clone(),
                }));
            }
            if existing.version == version
                && existing.digest == check.digest_hex
                && final_dir.exists()
                && !existing_tree_matches
                && !options.force
            {
                return Err(package_error(format!(
                    "installed files for {name} {version} do not match the registry; use --force to repair"
                )));
            }
            if existing.version == version
                && existing.digest != check.digest_hex
                && !(options.update || options.force)
            {
                return Err(package_error(format!(
                    "package {name} {version} is installed with a different digest; use --force to replace it"
                )));
            }
            if existing.version != version && !(options.update || options.force) {
                return Err(package_error(format!(
                    "package {name} {} is already installed; use --update to replace it",
                    existing.version
                )));
            }
        }
        if final_dir.exists() && existing.is_none() && !options.force && !existing_tree_matches {
            return Err(package_error(format!(
                "unregistered directory exists at {}; use --force",
                final_dir.display()
            )));
        }
        let adopt = final_dir.exists() && existing.is_none() && existing_tree_matches;

        if !adopt {
            let staging = self.create_staging()?;
            let staged = (|| -> Result<(), CoreError> {
                package.extract(&staging).map_err(package_error)?;
                let (staged_manifest, _tar, staged_digest) =
                    read_installed_tree(&staging, &Limits::default())?;
                if staged_digest != check.digest_hex {
                    return Err(package_error(
                        "staged package does not reproduce the signed digest",
                    ));
                }
                if staged_manifest.package.name != name
                    || staged_manifest.package.version != manifest.package.version
                {
                    return Err(package_error(
                        "staged package manifest does not match the archive",
                    ));
                }
                Ok(())
            })();
            if let Err(error) = staged {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
            #[cfg(feature = "fault")]
            metro_storage::fault::hit(metro_storage::fault::FaultPoint::PackageAfterStaging)?;

            if let Err(error) = self.publish(&staging, &final_dir, &name, &version) {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
            #[cfg(feature = "fault")]
            metro_storage::fault::hit(metro_storage::fault::FaultPoint::PackageAfterPublish)?;
        }

        let entry = InstalledPackage {
            version: version.clone(),
            digest: check.digest_hex.clone(),
            archive_digest: blake3::hash(&bytes).to_hex().to_string(),
            key_id: key.id.clone(),
            signature: hex_bytes(&check.signature.signature),
            owner: key.owner.clone(),
            source: archive.display().to_string(),
            installed_ns: now_ns(),
            enabled: true,
            dependencies: manifest.package.dependencies.clone(),
        };
        let mut next = registry.clone();
        next.packages.insert(name.clone(), entry.clone());
        // Keep the rollback marker on failure; the next operation restores the
        // old version if the published tree does not match the registry.
        self.write_registry(&next)?;
        #[cfg(feature = "fault")]
        metro_storage::fault::hit(metro_storage::fault::FaultPoint::PackageAfterRegistry)?;
        self.finish_publish();
        if let Some(old) = existing {
            if old.version != version {
                if let Ok(old_dir) = self.package_dir(&name, &old.version) {
                    let _ = fs::remove_dir_all(old_dir);
                }
            }
        }
        let _ = crate::audit::record(
            &self.metro_dir,
            "addon.install",
            metro_domain::ObjectId::ZERO,
        );
        Ok(InstallOutcome::Installed(InstalledPackageRecord {
            name,
            package: entry,
        }))
    }

    /// Remove an installed package. Dependents require `force`.
    pub fn remove(&self, name: &str, force: bool) -> Result<(), CoreError> {
        validate_name(name).map_err(package_error)?;
        let _lock = self.lock()?;
        self.recover_locked()?;
        let mut registry = self.load_registry()?;
        let existing = registry.packages.get(name).cloned();
        if existing.is_none() && !force {
            return Err(package_error(format!("package {name} is not installed")));
        }
        if !force {
            let dependents: Vec<String> = registry
                .packages
                .iter()
                .filter(|(other, entry)| {
                    other.as_str() != name && entry.dependencies.contains_key(name)
                })
                .map(|(other, _)| other.clone())
                .collect();
            if !dependents.is_empty() {
                return Err(package_error(format!(
                    "package {name} is required by {}; use --force",
                    dependents.join(", ")
                )));
            }
        }
        if existing.is_some() {
            registry.packages.remove(name);
            self.write_registry(&registry)?;
        }
        self.remove_name_dirs(name)?;
        let _ = crate::audit::record(
            &self.metro_dir,
            "addon.remove",
            metro_domain::ObjectId::ZERO,
        );
        Ok(())
    }

    fn remove_name_dirs(&self, name: &str) -> Result<(), CoreError> {
        validate_name(name).map_err(package_error)?;
        let dir = self.packages_dir().join(name);
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(package_error(format!(
                        "refusing to remove non-directory {}",
                        dir.display()
                    )));
                }
                fs::remove_dir_all(&dir)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn create_staging(&self) -> Result<PathBuf, CoreError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let staging = self.staging_dir();
        fs::create_dir_all(&staging)?;
        for _ in 0..100 {
            let path = staging.join(format!(
                "{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(package_error("cannot allocate a staging directory"))
    }

    fn publish(
        &self,
        staging: &Path,
        final_dir: &Path,
        name: &str,
        version: &str,
    ) -> Result<(), CoreError> {
        let parent = final_dir
            .parent()
            .ok_or_else(|| package_error("package directory has no parent"))?;
        fs::create_dir_all(parent)?;
        let staging_root = self.staging_dir();
        let rollback = staging_root.join(ROLLBACK_DIR);
        let marker = staging_root.join(ROLLBACK_MARKER);
        if final_dir.exists() {
            let metadata = fs::symlink_metadata(final_dir)?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(package_error(format!(
                    "refusing to replace non-directory {}",
                    final_dir.display()
                )));
            }
            if rollback.exists() {
                fs::remove_dir_all(&rollback)?;
            }
            let text = toml::to_string(&RollbackMarker {
                name: name.to_owned(),
                version: version.to_owned(),
            })
            .map_err(|error| package_error(format!("rollback marker: {error}")))?;
            atomic_write(&marker, text.as_bytes())?;
            fs::rename(final_dir, &rollback)?;
        }
        match fs::rename(staging, final_dir) {
            Ok(()) => Ok(()),
            Err(error) => {
                if rollback.exists() {
                    let _ = fs::rename(&rollback, final_dir);
                    let _ = fs::remove_file(&marker);
                }
                Err(error.into())
            }
        }
    }

    fn finish_publish(&self) {
        let staging = self.staging_dir();
        let rollback = staging.join(ROLLBACK_DIR);
        let marker = staging.join(ROLLBACK_MARKER);
        if rollback.exists() {
            let _ = fs::remove_dir_all(&rollback);
        }
        if marker.exists() {
            let _ = fs::remove_file(&marker);
        }
    }

    /// Repair a crash between publish and registry update. Only called while
    /// the package lock is held.
    fn recover_locked(&self) -> Result<(), CoreError> {
        let staging = self.staging_dir();
        if !staging.exists() {
            return Ok(());
        }
        let rollback = staging.join(ROLLBACK_DIR);
        let marker = staging.join(ROLLBACK_MARKER);
        if marker.is_file() {
            let text = fs::read_to_string(&marker)?;
            let marker_data: RollbackMarker = toml::from_str(&text)
                .map_err(|error| package_error(format!("rollback marker: {error}")))?;
            let final_dir = self.package_dir(&marker_data.name, &marker_data.version)?;
            if rollback.exists() {
                if !final_dir.exists() {
                    if let Some(parent) = final_dir.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::rename(&rollback, &final_dir)?;
                } else {
                    let registry = self.load_registry()?;
                    let keep_final = match registry.packages.get(&marker_data.name) {
                        Some(entry) if entry.version == marker_data.version => {
                            read_installed_tree(&final_dir, &Limits::default())
                                .map(|(_, _, digest)| digest == entry.digest)
                                .unwrap_or(false)
                        }
                        _ => false,
                    };
                    if keep_final {
                        fs::remove_dir_all(&rollback)?;
                    } else {
                        fs::remove_dir_all(&final_dir)?;
                        fs::rename(&rollback, &final_dir)?;
                    }
                }
            }
            fs::remove_file(&marker)?;
        }
        for entry in fs::read_dir(&staging)? {
            let entry = entry?;
            let path = entry.path();
            if path == marker || path == rollback {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

fn read_archive(path: &Path) -> Result<Vec<u8>, CoreError> {
    let metadata = fs::metadata(path)?;
    let limit = Limits::default().max_archive_bytes;
    if metadata.len() > limit {
        return Err(package_error(format!(
            "{} is {} bytes (limit {limit})",
            path.display(),
            metadata.len()
        )));
    }
    let bytes = fs::read(path)?;
    if bytes.len() as u64 > limit {
        return Err(package_error(format!(
            "{} is {} bytes (limit {limit})",
            path.display(),
            bytes.len()
        )));
    }
    Ok(bytes)
}

fn read_tree(
    root: &Path,
    limits: &Limits,
) -> Result<(Manifest, BTreeMap<String, Vec<u8>>), CoreError> {
    let metadata = fs::symlink_metadata(root)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(package_error(format!(
            "package source is not a directory: {}",
            root.display()
        )));
    }
    let mut files = BTreeMap::new();
    let mut total: u64 = 0;
    collect_tree(root, "", &mut files, &mut total, limits)?;
    let manifest_bytes = files
        .remove(MANIFEST_NAME)
        .ok_or_else(|| package_error(format!("{MANIFEST_NAME} is missing")))?;
    if manifest_bytes.len() > limits.max_manifest_bytes {
        return Err(package_error("manifest is too large"));
    }
    let text =
        std::str::from_utf8(&manifest_bytes).map_err(|_| package_error("manifest is not UTF-8"))?;
    let manifest = Manifest::parse(text).map_err(package_error)?;
    Ok((manifest, files))
}

fn read_installed_tree(
    root: &Path,
    limits: &Limits,
) -> Result<(Manifest, Vec<u8>, String), CoreError> {
    let (manifest, files) = read_tree(root, limits)?;
    let mut writer =
        PackageWriter::with_limits(manifest.clone(), limits.clone()).map_err(package_error)?;
    for (path, data) in files {
        writer.add_file(path, data).map_err(package_error)?;
    }
    let tar = writer.tar().map_err(package_error)?;
    let digest = blake3::hash(&tar).to_hex().to_string();
    Ok((manifest, tar, digest))
}

fn collect_tree(
    root: &Path,
    relative: &str,
    files: &mut BTreeMap<String, Vec<u8>>,
    total: &mut u64,
    limits: &Limits,
) -> Result<(), CoreError> {
    for entry in fs::read_dir(if relative.is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    })? {
        let entry = entry?;
        let name = entry
            .file_name()
            .to_str()
            .ok_or_else(|| package_error("installed path is not valid UTF-8"))?
            .to_owned();
        let path = if relative.is_empty() {
            name
        } else {
            format!("{relative}/{name}")
        };
        validate_relative_path(&path).map_err(package_error)?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(package_error(format!(
                "installed package contains a symlink: {path}"
            )));
        }
        if file_type.is_dir() {
            collect_tree(root, &path, files, total, limits)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(package_error(format!(
                "installed package contains a special file: {path}"
            )));
        }
        if files.len() >= limits.max_entries {
            return Err(package_error(format!(
                "installed package has more than {} entries",
                limits.max_entries
            )));
        }
        let size = entry.metadata()?.len();
        if size > limits.max_file_size {
            return Err(package_error(format!(
                "installed file {path} is {size} bytes"
            )));
        }
        *total = total
            .checked_add(size)
            .ok_or_else(|| package_error("installed package size overflow"))?;
        if *total > limits.max_total_size {
            return Err(package_error("installed package is too large"));
        }
        let data = fs::read(entry.path())?;
        if data.len() as u64 != size {
            return Err(package_error(format!(
                "installed file {path} changed while reading"
            )));
        }
        files.insert(path, data);
    }
    Ok(())
}

fn dependency_checks(
    registry: &PackageRegistry,
    manifest: &Manifest,
    package_name: &str,
    keys: &[KeyRecord],
) -> (Vec<DependencyCheck>, Option<Vec<String>>) {
    let mut checks = Vec::new();
    for (name, requirement) in &manifest.package.dependencies {
        let parsed = VersionReq::parse(requirement).ok();
        let entry = registry.packages.get(name);
        let installed = entry.map(|entry| entry.version.clone());
        let mut messages = Vec::new();
        let mut trusted = false;
        if let Some(entry) = entry {
            let version_ok = Version::parse(&entry.version)
                .ok()
                .map(|version| parsed.as_ref().is_some_and(|req| req.matches(&version)))
                .unwrap_or(false);
            if !version_ok {
                messages.push(format!(
                    "installed {} does not satisfy {requirement}",
                    entry.version
                ));
            }
            match keys.iter().find(|key| key.id == entry.key_id) {
                Some(key) => {
                    trusted = key.trusted && !key.revoked;
                    if key.revoked {
                        messages.push(format!("signer {} is revoked", key.id));
                    } else if !key.trusted {
                        messages.push(format!("signer {} is not trusted", key.id));
                    }
                }
                None => messages.push(format!("signer {} is unknown", entry.key_id)),
            }
        } else {
            messages.push("not installed".to_owned());
        }
        checks.push(DependencyCheck {
            name: name.clone(),
            requirement: requirement.clone(),
            installed,
            trusted,
            ok: messages.is_empty(),
            message: messages.join("; "),
        });
    }
    let cycle = find_cycle(registry, package_name, &manifest.package.dependencies);
    (checks, cycle)
}

fn find_cycle(
    registry: &PackageRegistry,
    start: &str,
    start_dependencies: &BTreeMap<String, String>,
) -> Option<Vec<String>> {
    fn visit(
        node: &str,
        path: &[String],
        registry: &PackageRegistry,
        start: &str,
        start_dependencies: &BTreeMap<String, String>,
    ) -> Option<Vec<String>> {
        if node == start {
            let mut cycle = path.to_vec();
            cycle.push(start.to_owned());
            return Some(cycle);
        }
        if path.iter().any(|entry| entry == node) {
            return None;
        }
        let mut next = path.to_vec();
        next.push(node.to_owned());
        let dependencies = if node == start {
            start_dependencies
        } else {
            &registry.packages.get(node)?.dependencies
        };
        for dependency in dependencies.keys() {
            if let Some(cycle) = visit(dependency, &next, registry, start, start_dependencies) {
                return Some(cycle);
            }
        }
        None
    }
    for dependency in start_dependencies.keys() {
        let path = vec![start.to_owned()];
        if let Some(cycle) = visit(dependency, &path, registry, start, start_dependencies) {
            return Some(cycle);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use metro_sign::KeyPair;
    use std::sync::Arc;
    use std::thread;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "metro-pkg-{}-{}",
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

    struct Fixture {
        dir: TestDir,
        manager: PackageManager,
        keys: KeyStore,
        key: KeyPair,
        id: String,
    }

    fn fixture() -> Fixture {
        let dir = TestDir::new();
        let metro = dir.path().join(".metro");
        fs::create_dir_all(metro.join("keys")).unwrap();
        let keys = KeyStore::with_secret_dir(&metro, &dir.path().join("secrets"));
        let key = KeyPair::generate().unwrap();
        let id = key.key_id();
        fs::write(keys.public_path(&id), key.public_bytes()).unwrap();
        keys.trust(&id, "alice").unwrap();
        let manager = PackageManager::new(&metro, keys.clone(), Duration::from_secs(5));
        Fixture {
            dir,
            manager,
            keys,
            key,
            id,
        }
    }

    fn manifest_text(
        name: &str,
        version: &str,
        dependencies: &[(&str, &str)],
        compat: &str,
    ) -> String {
        let mut text =
            format!("manifest = 1\n[package]\nname = \"{name}\"\nversion = \"{version}\"\n");
        if !compat.is_empty() {
            text.push_str(&format!("[package.compat]\nmetro = \"{compat}\"\n"));
        }
        if !dependencies.is_empty() {
            text.push_str("[package.dependencies]\n");
            for (name, range) in dependencies {
                text.push_str(&format!("{name} = \"{range}\"\n"));
            }
        }
        text
    }

    fn key_bytes(key: &KeyPair) -> [u8; 8] {
        blake3::hash(key.public_bytes()).as_bytes()[..8]
            .try_into()
            .unwrap()
    }

    fn archive(key: &KeyPair, manifest: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let manifest = Manifest::parse(manifest).unwrap();
        let mut writer = PackageWriter::new(manifest).unwrap();
        for (path, data) in files {
            writer.add_file(*path, *data).unwrap();
        }
        let tar = writer.tar().unwrap();
        let digest = blake3::hash(&tar);
        let placeholder = SignatureBlock::new(key_bytes(key), [0u8; SIGNATURE_LEN]);
        let message = signing_message(digest.as_bytes(), &placeholder);
        let signature = key.sign(&message).unwrap();
        writer
            .write(SignatureBlock::new(key_bytes(key), signature))
            .unwrap()
    }

    fn install_bytes(
        fixture: &Fixture,
        file: &str,
        bytes: &[u8],
        options: &InstallOptions,
    ) -> Result<InstallOutcome, CoreError> {
        let path = fixture.dir.path().join(file);
        fs::write(&path, bytes).unwrap();
        fixture.manager.install(&path, options)
    }

    fn copy_dir_all(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir_all(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    fn create_rollback(fixture: &Fixture, name: &str, version: &str) {
        let staging = fixture.manager.staging_dir();
        fs::create_dir_all(&staging).unwrap();
        let rollback = staging.join(ROLLBACK_DIR);
        if rollback.exists() {
            fs::remove_dir_all(&rollback).unwrap();
        }
        let final_dir = fixture.manager.package_dir(name, version).unwrap();
        copy_dir_all(&final_dir, &rollback);
        fs::write(
            staging.join(ROLLBACK_MARKER),
            format!("name = \"{name}\"\nversion = \"{version}\"\n"),
        )
        .unwrap();
    }

    #[test]
    fn key_id_and_hex_round_trip() {
        let id = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
        assert_eq!(key_id_hex(&id), "0123456789abcdef");
        assert_eq!(parse_hex::<8>("0123456789abcdef", "key id").unwrap(), id);
        assert!(parse_hex::<8>("0123456789ABCDEF", "key id").is_err());
    }

    #[test]
    fn build_signs_and_installs() {
        let fixture = fixture();
        let secret_dir = fixture.dir.path().join("secrets");
        fs::create_dir_all(&secret_dir).unwrap();
        fs::write(
            secret_dir.join(format!("{}.key", fixture.id)),
            fixture.key.secret_bytes(),
        )
        .unwrap();
        let source = fixture.dir.path().join("source");
        fs::create_dir_all(source.join("docs")).unwrap();
        fs::write(
            source.join(MANIFEST_NAME),
            manifest_text("built", "1.0.0", &[], ""),
        )
        .unwrap();
        fs::write(source.join("a.txt"), b"one").unwrap();
        fs::write(source.join("docs/b.txt"), b"two").unwrap();
        let output = fixture.dir.path().join("built.mpkg");
        let built = fixture
            .manager
            .build(&source, &fixture.id, &output)
            .unwrap();
        assert_eq!(built.name, "built");
        assert_eq!(built.version, "1.0.0");
        assert!(output.is_file());
        install_bytes(
            &fixture,
            "built.mpkg",
            &fs::read(&output).unwrap(),
            &InstallOptions::default(),
        )
        .unwrap();
        assert!(fixture.manager.verify_installed("built").unwrap().ok());
        let installed = fixture.manager.package_dir("built", "1.0.0").unwrap();
        assert_eq!(fs::read(installed.join("docs/b.txt")).unwrap(), b"two");
    }

    #[test]
    fn install_verify_and_remove() {
        let fixture = fixture();
        let manifest = manifest_text("demo", "1.2.3", &[], "");
        let bytes = archive(
            &fixture.key,
            &manifest,
            &[("a.txt", b"one"), ("docs/b.txt", b"two")],
        );
        let outcome =
            install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        assert!(matches!(outcome, InstallOutcome::Installed(_)));
        let installed_dir = fixture.manager.package_dir("demo", "1.2.3").unwrap();
        assert_eq!(fs::read(installed_dir.join("a.txt")).unwrap(), b"one");
        assert_eq!(fs::read(installed_dir.join("docs/b.txt")).unwrap(), b"two");
        assert!(installed_dir.join(MANIFEST_NAME).is_file());

        let listed = fixture.manager.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "demo");
        assert_eq!(listed[0].package.version, "1.2.3");
        assert_eq!(listed[0].package.owner, "alice");
        let shown = fixture.manager.show("demo").unwrap();
        assert_eq!(shown.manifest.package.name, "demo");
        assert_eq!(shown.path, installed_dir);

        let archive_path = fixture.dir.path().join("demo.mpkg");
        assert!(fixture.manager.verify_archive(&archive_path).unwrap().ok());
        assert!(fixture.manager.verify_installed("demo").unwrap().ok());

        let again =
            install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        assert!(matches!(again, InstallOutcome::AlreadyInstalled(_)));

        fixture.manager.remove("demo", false).unwrap();
        assert!(fixture.manager.list().unwrap().is_empty());
        assert!(!installed_dir.exists());
    }

    #[test]
    fn unknown_untrusted_and_revoked_keys_are_rejected() {
        let fixture = fixture();
        let other = KeyPair::generate().unwrap();
        let manifest = manifest_text("demo", "1.0.0", &[], "");
        let bytes = archive(&other, &manifest, &[("a.txt", b"one")]);

        let error = install_bytes(&fixture, "unknown.mpkg", &bytes, &InstallOptions::default())
            .unwrap_err();
        assert!(format!("{error}").contains("unknown key"), "{error}");

        fs::write(
            fixture.keys.public_path(&other.key_id()),
            other.public_bytes(),
        )
        .unwrap();
        let error = install_bytes(
            &fixture,
            "untrusted.mpkg",
            &bytes,
            &InstallOptions::default(),
        )
        .unwrap_err();
        assert!(format!("{error}").contains("not trusted"), "{error}");

        fixture.keys.trust(&other.key_id(), "bob").unwrap();
        fixture.keys.revoke(&other.key_id()).unwrap();
        let error = install_bytes(&fixture, "revoked.mpkg", &bytes, &InstallOptions::default())
            .unwrap_err();
        assert!(format!("{error}").contains("revoked"), "{error}");
        assert!(fixture.manager.list().unwrap().is_empty());
    }

    #[test]
    fn signature_and_tar_tampering_are_detected() {
        let fixture = fixture();
        let manifest = manifest_text("demo", "1.0.0", &[], "");
        let mut bytes = archive(&fixture.key, &manifest, &[("a.txt", b"hello")]);
        // The first entry is a.txt, whose body starts after the first header.
        bytes[512] ^= 0x01;
        let path = fixture.dir.path().join("tampered.mpkg");
        fs::write(&path, &bytes).unwrap();
        let verdict = fixture.manager.verify_archive(&path).unwrap();
        assert!(!verdict.signature_valid);
        assert!(!verdict.ok());
        assert!(install_bytes(
            &fixture,
            "tampered.mpkg",
            &bytes,
            &InstallOptions::default()
        )
        .is_err());
        assert!(fixture.manager.list().unwrap().is_empty());
    }

    #[test]
    fn key_id_swap_and_algorithm_swap_fail() {
        let fixture = fixture();
        let other = KeyPair::generate().unwrap();
        fs::write(
            fixture.keys.public_path(&other.key_id()),
            other.public_bytes(),
        )
        .unwrap();
        fixture.keys.trust(&other.key_id(), "bob").unwrap();

        let manifest = manifest_text("demo", "1.0.0", &[], "");
        let mut bytes = archive(&fixture.key, &manifest, &[("a.txt", b"one")]);
        let footer = bytes.len() - metro_package::FOOTER_LEN;
        bytes[footer + 2..footer + 10].copy_from_slice(&key_bytes(&other));
        let path = fixture.dir.path().join("swapped.mpkg");
        fs::write(&path, &bytes).unwrap();
        let verdict = fixture.manager.verify_archive(&path).unwrap();
        assert!(!verdict.signature_valid);
        assert!(!verdict.ok());
        assert!(
            install_bytes(&fixture, "swapped.mpkg", &bytes, &InstallOptions::default()).is_err()
        );

        let mut alg = archive(&fixture.key, &manifest, &[("a.txt", b"one")]);
        let footer = alg.len() - metro_package::FOOTER_LEN;
        alg[footer + 1] = 2;
        let path = fixture.dir.path().join("alg.mpkg");
        fs::write(&path, &alg).unwrap();
        assert!(fixture.manager.verify_archive(&path).is_err());
    }

    #[test]
    fn key_file_name_must_match_the_public_key() {
        let fixture = fixture();
        let other = KeyPair::generate().unwrap();
        fs::write(fixture.keys.public_path(&fixture.id), other.public_bytes()).unwrap();
        let manifest = manifest_text("demo", "1.0.0", &[], "");
        let bytes = archive(&fixture.key, &manifest, &[("a.txt", b"one")]);
        let error = install_bytes(
            &fixture,
            "mismatch.mpkg",
            &bytes,
            &InstallOptions::default(),
        )
        .unwrap_err();
        assert!(format!("{error}").contains("does not match"), "{error}");
    }

    #[test]
    fn dependency_checks_and_cycles() {
        let fixture = fixture();
        let base = archive(
            &fixture.key,
            &manifest_text("base", "1.0.0", &[], ""),
            &[("base.txt", b"base")],
        );
        install_bytes(&fixture, "base.mpkg", &base, &InstallOptions::default()).unwrap();

        let app = archive(
            &fixture.key,
            &manifest_text("app", "1.0.0", &[("base", "^1")], ""),
            &[("app.txt", b"app")],
        );
        install_bytes(&fixture, "app.mpkg", &app, &InstallOptions::default()).unwrap();
        assert!(
            fixture
                .manager
                .verify_installed("app")
                .unwrap()
                .dependencies_ok
        );

        let missing = archive(
            &fixture.key,
            &manifest_text("missing", "1.0.0", &[("nope", "^1")], ""),
            &[("x", b"x")],
        );
        let error = install_bytes(
            &fixture,
            "missing.mpkg",
            &missing,
            &InstallOptions::default(),
        )
        .unwrap_err();
        assert!(format!("{error}").contains("not installed"), "{error}");

        let mismatch = archive(
            &fixture.key,
            &manifest_text("mismatch", "1.0.0", &[("base", "^2")], ""),
            &[("x", b"x")],
        );
        let error = install_bytes(
            &fixture,
            "mismatch.mpkg",
            &mismatch,
            &InstallOptions::default(),
        )
        .unwrap_err();
        assert!(format!("{error}").contains("does not satisfy"), "{error}");

        // A new version of base that depends on app closes a cycle.
        let cycle = archive(
            &fixture.key,
            &manifest_text("base", "2.0.0", &[("app", "^1")], ""),
            &[("base.txt", b"v2")],
        );
        let error = install_bytes(
            &fixture,
            "cycle.mpkg",
            &cycle,
            &InstallOptions {
                update: true,
                force: false,
            },
        )
        .unwrap_err();
        assert!(format!("{error}").contains("cycle"), "{error}");
        assert_eq!(
            fixture.manager.show("base").unwrap().package.version,
            "1.0.0"
        );

        // Removing a dependency is refused unless forced, and verify reports it.
        let error = fixture.manager.remove("base", false).unwrap_err();
        assert!(format!("{error}").contains("required by app"), "{error}");
        fixture.manager.remove("base", true).unwrap();
        let verdict = fixture.manager.verify_installed("app").unwrap();
        assert!(!verdict.dependencies_ok);
        assert!(verdict
            .issues
            .iter()
            .any(|issue| issue.contains("not installed")));
    }

    #[test]
    fn incompatible_metro_and_revoked_signer_are_reported() {
        let fixture = fixture();
        let incompatible = archive(
            &fixture.key,
            &manifest_text("future", "1.0.0", &[], ">=99.0.0"),
            &[("x", b"x")],
        );
        let path = fixture.dir.path().join("future.mpkg");
        fs::write(&path, &incompatible).unwrap();
        let verdict = fixture.manager.verify_archive(&path).unwrap();
        assert!(!verdict.compatible);
        assert!(!verdict.ok());
        assert!(install_bytes(
            &fixture,
            "future.mpkg",
            &incompatible,
            &InstallOptions::default()
        )
        .is_err());

        let bytes = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        fixture.keys.revoke(&fixture.id).unwrap();
        let verdict = fixture.manager.verify_installed("demo").unwrap();
        assert!(verdict.key_revoked);
        assert!(!verdict.ok());
        assert!(verdict.issues.iter().any(|issue| issue.contains("revoked")));
    }

    #[test]
    fn verify_extracted_matches_installed_tree() {
        let fixture = fixture();
        let bytes = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        let entry = fixture
            .manager
            .load_registry()
            .unwrap()
            .packages
            .get("demo")
            .cloned()
            .unwrap();
        let dir = fixture.manager.package_dir("demo", "1.0.0").unwrap();
        let extracted = fixture
            .manager
            .verify_extracted(
                &dir,
                "demo",
                "1.0.0",
                &entry.digest,
                &entry.key_id,
                &entry.signature,
            )
            .unwrap();
        assert!(extracted.verification.ok());
        assert_eq!(extracted.manifest.package.name, "demo");

        fs::write(dir.join("a.txt"), b"tampered").unwrap();
        let extracted = fixture
            .manager
            .verify_extracted(
                &dir,
                "demo",
                "1.0.0",
                &entry.digest,
                &entry.key_id,
                &entry.signature,
            )
            .unwrap();
        assert!(!extracted.verification.digest_valid);
        assert!(!extracted.verification.ok());
    }

    #[test]
    fn modified_installed_file_is_detected_and_force_repairs() {
        let fixture = fixture();
        let bytes = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        let file = fixture
            .manager
            .package_dir("demo", "1.0.0")
            .unwrap()
            .join("a.txt");
        fs::write(&file, b"tampered").unwrap();
        let verdict = fixture.manager.verify_installed("demo").unwrap();
        assert!(!verdict.digest_valid);
        assert!(!verdict.ok());

        let error =
            install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap_err();
        assert!(format!("{error}").contains("do not match"), "{error}");

        let outcome = install_bytes(
            &fixture,
            "demo.mpkg",
            &bytes,
            &InstallOptions {
                update: false,
                force: true,
            },
        )
        .unwrap();
        assert!(matches!(outcome, InstallOutcome::Installed(_)));
        assert!(fixture.manager.verify_installed("demo").unwrap().ok());
        assert_eq!(fs::read(file).unwrap(), b"one");
    }

    #[test]
    fn staging_and_rollback_states_recover() {
        let fixture = fixture();
        let bytes = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        let final_dir = fixture.manager.package_dir("demo", "1.0.0").unwrap();

        // A stale staging directory is never part of the install.
        fs::create_dir_all(fixture.manager.staging_dir().join("junk")).unwrap();
        fixture.manager.recover_locked().unwrap();
        assert!(!fixture.manager.staging_dir().join("junk").exists());

        // publish moved final away, then the process died before the new tree
        // was renamed into place: restore the rollback.
        create_rollback(&fixture, "demo", "1.0.0");
        fs::remove_dir_all(&final_dir).unwrap();
        fixture.manager.recover_locked().unwrap();
        assert!(final_dir.join("a.txt").is_file());
        assert!(fixture.manager.verify_installed("demo").unwrap().ok());

        // The new tree was published but the registry still has the old digest:
        // the rollback wins.
        create_rollback(&fixture, "demo", "1.0.0");
        fs::write(final_dir.join("a.txt"), b"new").unwrap();
        fixture.manager.recover_locked().unwrap();
        assert_eq!(fs::read(final_dir.join("a.txt")).unwrap(), b"one");

        // The registry was updated: keep the new tree and drop the rollback.
        create_rollback(&fixture, "demo", "1.0.0");
        fs::write(final_dir.join("a.txt"), b"new").unwrap();
        let (_, _, digest) = read_installed_tree(&final_dir, &Limits::default()).unwrap();
        let mut registry = fixture.manager.load_registry().unwrap();
        registry.packages.get_mut("demo").unwrap().digest = digest;
        fixture.manager.write_registry(&registry).unwrap();
        fixture.manager.recover_locked().unwrap();
        assert_eq!(fs::read(final_dir.join("a.txt")).unwrap(), b"new");
        assert!(!fixture.manager.staging_dir().join(ROLLBACK_DIR).exists());
    }

    #[test]
    fn unregistered_directories_are_not_installed_and_need_force() {
        let fixture = fixture();
        let orphan = fixture.manager.packages_dir().join("demo").join("1.0.0");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("old.txt"), b"old").unwrap();
        assert!(fixture.manager.list().unwrap().is_empty());

        let bytes = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        let error =
            install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap_err();
        assert!(format!("{error}").contains("unregistered"), "{error}");
        install_bytes(
            &fixture,
            "demo.mpkg",
            &bytes,
            &InstallOptions {
                update: false,
                force: true,
            },
        )
        .unwrap();
        assert_eq!(fixture.manager.list().unwrap().len(), 1);
        assert!(!orphan.join("old.txt").exists());
    }

    #[test]
    fn registry_cannot_escape_the_package_directory() {
        let fixture = fixture();
        let registry = format!(
            "version = 1\n\n[packages.\"../escape\"]\nversion = \"1.0.0\"\ndigest = \"{}\"\nkey_id = \"{}\"\nsignature = \"{}\"\n",
            "0".repeat(64),
            "0".repeat(16),
            "0".repeat(128)
        );
        fs::create_dir_all(fixture.manager.packages_dir()).unwrap();
        fs::write(fixture.manager.registry_path(), registry.as_bytes()).unwrap();
        assert!(fixture.manager.list().is_err());
        assert!(fixture.manager.remove("../escape", true).is_err());

        let outside = fixture.dir.path().join("escape");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep"), b"keep").unwrap();
        assert!(outside.join("keep").is_file());
    }

    #[test]
    fn same_version_different_digest_requires_force_and_updates() {
        let fixture = fixture();
        let first = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "first.mpkg", &first, &InstallOptions::default()).unwrap();
        let second = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"two")],
        );
        let error = install_bytes(&fixture, "second.mpkg", &second, &InstallOptions::default())
            .unwrap_err();
        assert!(format!("{error}").contains("different digest"), "{error}");
        install_bytes(
            &fixture,
            "second.mpkg",
            &second,
            &InstallOptions {
                update: false,
                force: true,
            },
        )
        .unwrap();
        let file = fixture
            .manager
            .package_dir("demo", "1.0.0")
            .unwrap()
            .join("a.txt");
        assert_eq!(fs::read(file).unwrap(), b"two");
        assert!(fixture.manager.verify_installed("demo").unwrap().ok());
    }

    #[test]
    fn version_update_replaces_the_old_directory() {
        let fixture = fixture();
        let first = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "v1.mpkg", &first, &InstallOptions::default()).unwrap();
        let old_dir = fixture.manager.package_dir("demo", "1.0.0").unwrap();
        let second = archive(
            &fixture.key,
            &manifest_text("demo", "2.0.0", &[], ""),
            &[("a.txt", b"two")],
        );
        let error =
            install_bytes(&fixture, "v2.mpkg", &second, &InstallOptions::default()).unwrap_err();
        assert!(format!("{error}").contains("--update"), "{error}");
        install_bytes(
            &fixture,
            "v2.mpkg",
            &second,
            &InstallOptions {
                update: true,
                force: false,
            },
        )
        .unwrap();
        let new_dir = fixture.manager.package_dir("demo", "2.0.0").unwrap();
        assert!(!old_dir.exists());
        assert!(new_dir.join("a.txt").is_file());
        assert_eq!(fixture.manager.list().unwrap()[0].package.version, "2.0.0");
        assert!(fixture.manager.verify_installed("demo").unwrap().ok());
    }

    #[test]
    fn unknown_key_archive_verdict_reports_the_key() {
        let fixture = fixture();
        let other = KeyPair::generate().unwrap();
        let bytes = archive(
            &other,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        let path = fixture.dir.path().join("unknown.mpkg");
        fs::write(&path, &bytes).unwrap();
        let verdict = fixture.manager.verify_archive(&path).unwrap();
        assert!(!verdict.signature_valid);
        assert!(!verdict.key_trusted);
        assert!(!verdict.ok());
        assert!(verdict
            .issues
            .iter()
            .any(|issue| issue.contains("unknown key")));
    }

    #[test]
    fn dependency_signer_revocation_is_reported() {
        let fixture = fixture();
        let other = KeyPair::generate().unwrap();
        fs::write(
            fixture.keys.public_path(&other.key_id()),
            other.public_bytes(),
        )
        .unwrap();
        fixture.keys.trust(&other.key_id(), "bob").unwrap();

        let base = archive(
            &other,
            &manifest_text("base", "1.0.0", &[], ""),
            &[("base.txt", b"base")],
        );
        install_bytes(&fixture, "base.mpkg", &base, &InstallOptions::default()).unwrap();
        let app = archive(
            &fixture.key,
            &manifest_text("app", "1.0.0", &[("base", "^1")], ""),
            &[("app.txt", b"app")],
        );
        install_bytes(&fixture, "app.mpkg", &app, &InstallOptions::default()).unwrap();
        assert!(
            fixture
                .manager
                .verify_installed("app")
                .unwrap()
                .dependencies_ok
        );

        fixture.keys.revoke(&other.key_id()).unwrap();
        let verdict = fixture.manager.verify_installed("app").unwrap();
        assert!(!verdict.dependencies_ok);
        assert!(verdict.issues.iter().any(|issue| issue.contains("revoked")));
    }

    #[test]
    fn registry_version_and_signature_are_validated() {
        let fixture = fixture();
        let bytes = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();

        let mut registry = fixture.manager.load_registry().unwrap();
        registry.packages.get_mut("demo").unwrap().signature = "0".repeat(128);
        fixture.manager.write_registry(&registry).unwrap();
        let verdict = fixture.manager.verify_installed("demo").unwrap();
        assert!(!verdict.signature_valid);
        assert!(!verdict.ok());

        let registry = format!(
            "version = 1\n\n[packages.demo]\nversion = \"../escape\"\ndigest = \"{}\"\nkey_id = \"{}\"\nsignature = \"{}\"\n",
            "0".repeat(64),
            "0".repeat(16),
            "0".repeat(128)
        );
        fs::write(fixture.manager.registry_path(), registry.as_bytes()).unwrap();
        assert!(fixture.manager.list().is_err());
    }

    #[test]
    fn matching_unregistered_tree_is_adopted_on_retry() {
        let fixture = fixture();
        let bytes = archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        );
        install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        let mut registry = fixture.manager.load_registry().unwrap();
        registry.packages.clear();
        fixture.manager.write_registry(&registry).unwrap();
        assert!(fixture.manager.list().unwrap().is_empty());

        let outcome =
            install_bytes(&fixture, "demo.mpkg", &bytes, &InstallOptions::default()).unwrap();
        assert!(matches!(outcome, InstallOutcome::Installed(_)));
        assert_eq!(fixture.manager.list().unwrap().len(), 1);
        assert!(fixture.manager.verify_installed("demo").unwrap().ok());
    }

    #[test]
    fn concurrent_installs_are_serialized() {
        let fixture = fixture();
        let bytes = Arc::new(archive(
            &fixture.key,
            &manifest_text("demo", "1.0.0", &[], ""),
            &[("a.txt", b"one")],
        ));
        let manager = Arc::new(fixture.manager.clone());
        let dir = fixture.dir.path().to_path_buf();
        let mut handles = Vec::new();
        for index in 0..2 {
            let manager = Arc::clone(&manager);
            let bytes = Arc::clone(&bytes);
            let dir = dir.clone();
            handles.push(thread::spawn(move || {
                let path = dir.join(format!("concurrent-{index}.mpkg"));
                fs::write(&path, bytes.as_ref()).unwrap();
                manager.install(&path, &InstallOptions::default())
            }));
        }
        for handle in handles {
            let outcome = handle.join().unwrap().unwrap();
            assert!(matches!(
                outcome,
                InstallOutcome::Installed(_) | InstallOutcome::AlreadyInstalled(_)
            ));
        }
        assert_eq!(fixture.manager.list().unwrap().len(), 1);
        assert!(fixture.manager.verify_installed("demo").unwrap().ok());
    }
}
