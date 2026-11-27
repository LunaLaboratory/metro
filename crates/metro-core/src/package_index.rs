//! Official metro binary index and archive URLs.
//!
//! Addon indexes stay under `/v1/addon/`. The metro binary itself is published
//! as **one universal `.tar.gz` per version** and described by a single index
//! document:
//!
//! ```text
//! /v1/package/index            # this index
//! /v1/package/<tag>.tar.gz     # Windows x86_64 + Linux x86_64
//! ```
//!
//! Archive layout:
//!
//! ```text
//! windows-x86_64/metro.exe
//! linux-x86_64/metro
//! linux-aarch64/metro
//! ```
//!
//! Extra files (LICENSE, README) may be added; the entries above are the
//! contract. `linux-aarch64` was added in 0.3.1 (the 0.3.0 archive had only
//! the two x86_64 entries). `<tag>` uses the same encoding as addon archive tags
//! (`version_tag`): `0.3.0` -> `v0-3-0`. `latest` resolution lives in the index,
//! so there is no `latest` alias file.
//!
//! Network access is intentionally stubbed in this build; the URL contract and
//! schema are fixed now so the site and a future updater can share them.

use std::collections::BTreeMap;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::addon_index::{parse_checksum, version_tag};

pub const PACKAGE_BASE: &str = "https://metro.nekomakura.space/v1/package";
pub const PACKAGE_INDEX_SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackageIndexError {
    Invalid(String),
    Unsupported(String),
    Checksum(String),
}

impl std::fmt::Display for PackageIndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid package index: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported package index: {message}"),
            Self::Checksum(message) => write!(f, "checksum mismatch: {message}"),
        }
    }
}

impl std::error::Error for PackageIndexError {}

fn invalid(message: impl Into<String>) -> PackageIndexError {
    PackageIndexError::Invalid(message.into())
}

/// Platform-specific binary inside the universal archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackagePlatform {
    Windows,
    Unix,
    LinuxAarch64,
}

impl PackagePlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Unix => "unix",
            Self::LinuxAarch64 => "linux-aarch64",
        }
    }

    /// Path of the binary inside `<tag>.tar.gz`.
    pub const fn archive_entry(self) -> &'static str {
        match self {
            Self::Windows => "windows-x86_64/metro.exe",
            Self::Unix => "linux-x86_64/metro",
            Self::LinuxAarch64 => "linux-aarch64/metro",
        }
    }
}

/// Archive file name inside `/v1/package/` for `tag`.
pub fn package_archive_file(tag: &str) -> String {
    format!("{tag}.tar.gz")
}

/// `https://metro.nekomakura.space/v1/package/index`
pub fn official_package_index_url() -> String {
    format!("{PACKAGE_BASE}/index")
}

/// Archive URL for a canonical version such as `0.3.0`.
pub fn official_package_archive_url(version: &str) -> Result<String, PackageIndexError> {
    let tag = tag_for(version)?;
    Ok(format!("{PACKAGE_BASE}/{}", package_archive_file(&tag)))
}

fn tag_for(version: &str) -> Result<String, PackageIndexError> {
    let parsed = Version::parse(version).map_err(|error| invalid(error.to_string()))?;
    if parsed.to_string() != version {
        return Err(invalid(format!("version {version} is not canonical")));
    }
    Ok(version_tag(&parsed))
}

/// `/v1/package/index`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageIndex {
    pub schema: u32,
    /// `null` while nothing has been published yet (empty `versions`).
    pub latest: Option<String>,
    pub versions: BTreeMap<String, PackageVersion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageVersion {
    /// Bare archive name inside `/v1/package/` (`v0-3-0.tar.gz`).
    pub file: String,
    /// `blake3:<64 lowercase hex>` over the complete `.tar.gz`.
    pub checksum: String,
}

impl PackageIndex {
    pub fn parse(bytes: &[u8]) -> Result<Self, PackageIndexError> {
        let index: Self = serde_json::from_slice(bytes)
            .map_err(|error| invalid(format!("package index JSON: {error}")))?;
        index.validate()?;
        Ok(index)
    }

    pub fn validate(&self) -> Result<(), PackageIndexError> {
        if self.schema != PACKAGE_INDEX_SCHEMA {
            return Err(PackageIndexError::Unsupported(format!(
                "schema {}",
                self.schema
            )));
        }
        match (&self.latest, self.versions.is_empty()) {
            (None, true) => {}
            (None, false) => {
                return Err(invalid("latest is null but versions is not empty"));
            }
            (Some(latest), false) => {
                tag_for(latest)?;
                if !self.versions.contains_key(latest) {
                    return Err(invalid(format!("latest {latest} is not listed")));
                }
            }
            (Some(latest), true) => {
                return Err(invalid(format!(
                    "latest {latest} is set but versions is empty"
                )));
            }
        }
        for (version, entry) in &self.versions {
            let tag = tag_for(version)?;
            entry.validate(version, &tag)?;
        }
        Ok(())
    }

    /// Version named by `latest`, or `None` for an empty index.
    pub fn latest_version(&self) -> Option<&str> {
        self.latest.as_deref()
    }

    pub fn version(&self, version: &str) -> Option<&PackageVersion> {
        self.versions.get(version)
    }

    /// Archive URL for `latest`, or `None` when the index is empty.
    pub fn latest_archive_url(&self) -> Result<Option<String>, PackageIndexError> {
        match self.latest_version() {
            Some(version) if self.versions.contains_key(version) => {
                Ok(Some(official_package_archive_url(version)?))
            }
            _ => Ok(None),
        }
    }
}

impl PackageVersion {
    fn validate(&self, version: &str, tag: &str) -> Result<(), PackageIndexError> {
        let expected = package_archive_file(tag);
        if self.file != expected {
            return Err(invalid(format!(
                "version {version}: file must be {expected}"
            )));
        }
        parse_checksum(&self.checksum)
            .map_err(|message| invalid(format!("version {version}: {message}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECKSUM: &str =
        "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn index(version: &str, file: &str) -> String {
        format!(
            r#"{{"schema":1,"latest":"{version}","versions":{{"{version}":{{
                "file":"{file}","checksum":"{CHECKSUM}"
            }}}}}}"#
        )
    }

    #[test]
    fn builds_package_urls() {
        assert_eq!(
            official_package_index_url(),
            "https://metro.nekomakura.space/v1/package/index"
        );
        assert_eq!(
            official_package_archive_url("0.3.0").unwrap(),
            "https://metro.nekomakura.space/v1/package/v0-3-0.tar.gz"
        );
        assert_eq!(
            official_package_archive_url("1.2.3-rc.1").unwrap(),
            "https://metro.nekomakura.space/v1/package/v1-2-3-rc-1.tar.gz"
        );
        assert!(official_package_archive_url("v0.3.0").is_err());
        assert!(official_package_archive_url("0.3").is_err());
        assert_eq!(
            PackagePlatform::Windows.archive_entry(),
            "windows-x86_64/metro.exe"
        );
        assert_eq!(PackagePlatform::Unix.archive_entry(), "linux-x86_64/metro");
        assert_eq!(
            PackagePlatform::LinuxAarch64.archive_entry(),
            "linux-aarch64/metro"
        );
    }

    #[test]
    fn validates_package_index() {
        let parsed = PackageIndex::parse(index("0.3.0", "v0-3-0.tar.gz").as_bytes()).unwrap();
        assert_eq!(parsed.latest_version(), Some("0.3.0"));
        assert_eq!(
            parsed.latest_archive_url().unwrap().as_deref(),
            Some("https://metro.nekomakura.space/v1/package/v0-3-0.tar.gz")
        );
        assert!(parsed.version("0.3.0").is_some());
        assert!(parsed.version("9.9.9").is_none());

        // Empty index (the site uses `null` until the first release).
        let empty = PackageIndex::parse(br#"{"schema":1,"latest":null,"versions":{}}"#).unwrap();
        assert_eq!(empty.latest_version(), None);
        assert_eq!(empty.latest_archive_url().unwrap(), None);
        // `latest` must be a string as soon as a version exists.
        let null_with_versions =
            index("0.3.0", "v0-3-0.tar.gz").replace("\"latest\":\"0.3.0\"", "\"latest\":null");
        assert!(PackageIndex::parse(null_with_versions.as_bytes()).is_err());
        // `latest` must be null only when `versions` is empty.
        assert!(PackageIndex::parse(br#"{"schema":1,"latest":"0.3.0","versions":{}}"#).is_err());

        // schema
        assert!(PackageIndex::parse(br#"{"schema":2,"latest":"0.3.0","versions":{}}"#).is_err());
        // latest missing from versions
        assert!(PackageIndex::parse(
            br#"{"schema":1,"latest":"0.3.0","versions":{"0.2.0":{"file":"v0-2-0.tar.gz","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}"#
        )
        .is_err());
        // wrong file names: the archive is always `<tag>.tar.gz`
        assert!(PackageIndex::parse(index("0.3.0", "v0-3-0").as_bytes()).is_err());
        assert!(PackageIndex::parse(index("0.3.0", "v0-3-0.exe").as_bytes()).is_err());
        assert!(PackageIndex::parse(index("0.3.0", "metro.tar.gz").as_bytes()).is_err());
        // non-canonical version
        assert!(PackageIndex::parse(index("v0.3.0", "v0-3-0.tar.gz").as_bytes()).is_err());
        // bad checksum
        assert!(PackageIndex::parse(
            br#"{"schema":1,"latest":"0.3.0","versions":{"0.3.0":{"file":"v0-3-0.tar.gz","checksum":"sha256:00"}}}"#
        )
        .is_err());
        // unknown fields
        assert!(
            PackageIndex::parse(br#"{"schema":1,"latest":"0.3.0","versions":{},"extra":1}"#)
                .is_err()
        );
    }
}
