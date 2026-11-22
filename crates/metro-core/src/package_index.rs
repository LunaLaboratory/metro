//! Official metro binary index and artifact URLs.
//!
//! Addon indexes stay under `/v1/addon/`. The metro binary itself is published
//! from `/v1/package/` and described by a single index document:
//!
//! ```text
//! /v1/package/index            # this index
//! /v1/package/<tag>.exe        # Windows x86_64
//! /v1/package/<tag>            # Unix (Linux x86_64)
//! ```
//!
//! `<tag>` uses the same encoding as addon archive tags (`version_tag`):
//! `0.3.0` -> `v0-3-0`. `latest` resolution lives in the index, so there is no
//! `latest` alias file.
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

/// Download target for a metro release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackagePlatform {
    Windows,
    Unix,
}

impl PackagePlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Unix => "unix",
        }
    }
}

/// File name inside `/v1/package/` for `tag`.
pub fn package_artifact_file(tag: &str, platform: PackagePlatform) -> String {
    match platform {
        PackagePlatform::Windows => format!("{tag}.exe"),
        PackagePlatform::Unix => tag.to_owned(),
    }
}

/// `https://metro.nekomakura.space/v1/package/index`
pub fn official_package_index_url() -> String {
    format!("{PACKAGE_BASE}/index")
}

/// Artifact URL for a canonical version such as `0.3.0`.
pub fn official_package_artifact_url(
    version: &str,
    platform: PackagePlatform,
) -> Result<String, PackageIndexError> {
    let tag = tag_for(version)?;
    Ok(format!(
        "{PACKAGE_BASE}/{}",
        package_artifact_file(&tag, platform)
    ))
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
    pub windows: PackageArtifact,
    pub unix: PackageArtifact,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageArtifact {
    /// Bare file name inside `/v1/package/` (`v0-3-0.exe` or `v0-3-0`).
    pub file: String,
    /// `blake3:<64 lowercase hex>` over the complete artifact.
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

    /// Artifact URL for `latest`, or `None` when the index is empty.
    pub fn latest_artifact_url(
        &self,
        platform: PackagePlatform,
    ) -> Result<Option<String>, PackageIndexError> {
        match self.latest_version() {
            Some(version) if self.versions.contains_key(version) => {
                Ok(Some(official_package_artifact_url(version, platform)?))
            }
            _ => Ok(None),
        }
    }
}

impl PackageVersion {
    pub fn artifact(&self, platform: PackagePlatform) -> &PackageArtifact {
        match platform {
            PackagePlatform::Windows => &self.windows,
            PackagePlatform::Unix => &self.unix,
        }
    }

    fn validate(&self, version: &str, tag: &str) -> Result<(), PackageIndexError> {
        let expected_windows = package_artifact_file(tag, PackagePlatform::Windows);
        let expected_unix = package_artifact_file(tag, PackagePlatform::Unix);
        if self.windows.file != expected_windows {
            return Err(invalid(format!(
                "version {version}: windows file must be {expected_windows}"
            )));
        }
        if self.unix.file != expected_unix {
            return Err(invalid(format!(
                "version {version}: unix file must be {expected_unix}"
            )));
        }
        self.windows.check(version)?;
        self.unix.check(version)?;
        Ok(())
    }
}

impl PackageArtifact {
    fn check(&self, version: &str) -> Result<(), PackageIndexError> {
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

    fn index(version: &str, file_windows: &str, file_unix: &str) -> String {
        format!(
            r#"{{"schema":1,"latest":"{version}","versions":{{"{version}":{{
                "windows":{{"file":"{file_windows}","checksum":"{CHECKSUM}"}},
                "unix":{{"file":"{file_unix}","checksum":"{CHECKSUM}"}}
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
            official_package_artifact_url("0.3.0", PackagePlatform::Windows).unwrap(),
            "https://metro.nekomakura.space/v1/package/v0-3-0.exe"
        );
        assert_eq!(
            official_package_artifact_url("0.3.0", PackagePlatform::Unix).unwrap(),
            "https://metro.nekomakura.space/v1/package/v0-3-0"
        );
        assert_eq!(
            official_package_artifact_url("1.2.3-rc.1", PackagePlatform::Unix).unwrap(),
            "https://metro.nekomakura.space/v1/package/v1-2-3-rc-1"
        );
        assert!(official_package_artifact_url("v0.3.0", PackagePlatform::Unix).is_err());
        assert!(official_package_artifact_url("0.3", PackagePlatform::Unix).is_err());
    }

    #[test]
    fn validates_package_index() {
        let parsed =
            PackageIndex::parse(index("0.3.0", "v0-3-0.exe", "v0-3-0").as_bytes()).unwrap();
        assert_eq!(parsed.latest_version(), Some("0.3.0"));
        assert_eq!(
            parsed
                .latest_artifact_url(PackagePlatform::Windows)
                .unwrap()
                .as_deref(),
            Some("https://metro.nekomakura.space/v1/package/v0-3-0.exe")
        );
        assert!(parsed.version("0.3.0").is_some());
        assert!(parsed.version("9.9.9").is_none());

        // Empty index (the site uses `null` until the first release).
        let empty = PackageIndex::parse(br#"{"schema":1,"latest":null,"versions":{}}"#).unwrap();
        assert_eq!(empty.latest_version(), None);
        assert_eq!(
            empty.latest_artifact_url(PackagePlatform::Unix).unwrap(),
            None
        );
        // `latest` must be a string as soon as a version exists.
        let null_with_versions = index("0.3.0", "v0-3-0.exe", "v0-3-0")
            .replace("\"latest\":\"0.3.0\"", "\"latest\":null");
        assert!(PackageIndex::parse(null_with_versions.as_bytes()).is_err());
        // `latest` must be null only when `versions` is empty.
        assert!(PackageIndex::parse(br#"{"schema":1,"latest":"0.3.0","versions":{}}"#).is_err());

        // schema
        assert!(PackageIndex::parse(br#"{"schema":2,"latest":"0.3.0","versions":{}}"#).is_err());
        // latest missing from versions
        assert!(PackageIndex::parse(
            br#"{"schema":1,"latest":"0.3.0","versions":{"0.2.0":{"windows":{"file":"v0-2-0.exe","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},"unix":{"file":"v0-2-0","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}}"#
        )
        .is_err());
        // wrong file names
        assert!(PackageIndex::parse(index("0.3.0", "metro.exe", "v0-3-0").as_bytes()).is_err());
        assert!(
            PackageIndex::parse(index("0.3.0", "v0-3-0.exe", "v0-3-0.bin").as_bytes()).is_err()
        );
        // non-canonical version
        assert!(PackageIndex::parse(index("v0.3.0", "v0-3-0.exe", "v0-3-0").as_bytes()).is_err());
        // bad checksum
        assert!(PackageIndex::parse(
            br#"{"schema":1,"latest":"0.3.0","versions":{"0.3.0":{"windows":{"file":"v0-3-0.exe","checksum":"sha256:00"},"unix":{"file":"v0-3-0","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}}"#
        )
        .is_err());
        // unknown fields
        assert!(
            PackageIndex::parse(br#"{"schema":1,"latest":"0.3.0","versions":{},"extra":1}"#)
                .is_err()
        );
    }
}
