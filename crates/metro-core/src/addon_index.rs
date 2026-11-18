//! Official addon index and reflash plumbing (D23 P3/P4).
//!
//! Network access is intentionally stubbed in this build. URL building,
//! index parsing, checksum validation and host policy are implemented now so
//! `reflash` can be wired to a fetcher later without changing the schema.

use std::collections::BTreeMap;
use std::path::PathBuf;

use metro_package::manifest::validate_name;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

pub const OFFICIAL_BASE: &str = "https://metro.nekomakura.space";
pub const OFFICIAL_HOST: &str = "metro.nekomakura.space";
pub const INDEX_SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexError {
    Invalid(String),
    Unsupported(String),
    HostNotApproved(String),
    Checksum(String),
    Fetch(String),
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid addon index: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported addon index: {message}"),
            Self::HostNotApproved(host) => write!(f, "host requires approval: {host}"),
            Self::Checksum(message) => write!(f, "checksum mismatch: {message}"),
            Self::Fetch(message) => write!(f, "addon fetch: {message}"),
        }
    }
}

impl std::error::Error for IndexError {}

fn invalid(message: impl Into<String>) -> IndexError {
    IndexError::Invalid(message.into())
}

/// Global index: which addons exist and what their latest version is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalIndex {
    pub schema: u32,
    pub addons: BTreeMap<String, GlobalAddon>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalAddon {
    pub latest: String,
}

impl GlobalIndex {
    pub fn parse(bytes: &[u8]) -> Result<Self, IndexError> {
        let index: Self = serde_json::from_slice(bytes)
            .map_err(|error| invalid(format!("global index JSON: {error}")))?;
        index.validate()?;
        Ok(index)
    }

    pub fn validate(&self) -> Result<(), IndexError> {
        if self.schema != INDEX_SCHEMA {
            return Err(IndexError::Unsupported(format!(
                "global index schema {}",
                self.schema
            )));
        }
        for (name, addon) in &self.addons {
            validate_name(name).map_err(|error| invalid(error.to_string()))?;
            parse_version(&addon.latest)
                .map_err(|error| invalid(format!("{name}: latest: {error}")))?;
        }
        Ok(())
    }

    pub fn latest(&self, name: &str) -> Option<&str> {
        self.addons.get(name).map(|addon| addon.latest.as_str())
    }
}

/// Per-addon index: which versions exist and their checksums.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddonIndex {
    pub schema: u32,
    pub addon: String,
    pub latest: String,
    pub versions: BTreeMap<String, IndexVersion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexVersion {
    pub file: String,
    /// `blake3:<64 lowercase hex>` over the complete `.maps` archive.
    pub checksum: String,
    #[serde(default = "default_api")]
    pub api: u32,
    #[serde(default)]
    pub min_metro: Option<String>,
}

fn default_api() -> u32 {
    1
}

impl AddonIndex {
    pub fn parse(bytes: &[u8]) -> Result<Self, IndexError> {
        let index: Self = serde_json::from_slice(bytes)
            .map_err(|error| invalid(format!("addon index JSON: {error}")))?;
        index.validate()?;
        Ok(index)
    }

    pub fn validate(&self) -> Result<(), IndexError> {
        if self.schema != INDEX_SCHEMA {
            return Err(IndexError::Unsupported(format!(
                "addon index schema {}",
                self.schema
            )));
        }
        validate_name(&self.addon).map_err(|error| invalid(error.to_string()))?;
        let latest =
            parse_version(&self.latest).map_err(|error| invalid(format!("latest: {error}")))?;
        if !self.versions.contains_key(&latest.to_string()) {
            return Err(invalid(format!(
                "latest {} is not listed in versions",
                latest
            )));
        }
        for (version, entry) in &self.versions {
            let parsed = parse_version(version)
                .map_err(|error| invalid(format!("version {version}: {error}")))?;
            if parsed.to_string() != *version {
                return Err(invalid(format!("version {version} is not canonical")));
            }
            if entry.file.is_empty()
                || entry.file.len() > 255
                || entry.file.contains('/')
                || entry.file.contains('\\')
                || entry.file.contains(':')
                || entry.file == "."
                || entry.file == ".."
            {
                return Err(invalid(format!("invalid file for {version}")));
            }
            parse_checksum(&entry.checksum)?;
            if entry.api != 1 {
                return Err(IndexError::Unsupported(format!(
                    "version {version}: addon api {}",
                    entry.api
                )));
            }
            if let Some(requirement) = &entry.min_metro {
                VersionReq::parse(requirement)
                    .map_err(|error| invalid(format!("version {version}: min_metro: {error}")))?;
            }
        }
        Ok(())
    }

    pub fn version(&self, version: &str) -> Option<&IndexVersion> {
        self.versions.get(version)
    }
}

fn parse_version(value: &str) -> Result<Version, String> {
    Version::parse(value).map_err(|error| error.to_string())
}

fn parse_checksum(value: &str) -> Result<&str, IndexError> {
    let Some(hex) = value.strip_prefix("blake3:") else {
        return Err(invalid(format!("checksum must be blake3:<hex>: {value}")));
    };
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(invalid(format!("invalid blake3 checksum: {value}")));
    }
    Ok(hex)
}

/// Verify a downloaded `.maps` archive against an index checksum.
pub fn verify_checksum(bytes: &[u8], checksum: &str) -> Result<(), IndexError> {
    let expected = parse_checksum(checksum)?;
    let actual = blake3::hash(bytes).to_hex().to_string();
    if actual != expected {
        return Err(IndexError::Checksum(format!(
            "expected {expected}, got {actual}"
        )));
    }
    Ok(())
}

/// `1.2.3` -> `v1-2-3`; prerelease/build are encoded with `-`.
pub fn version_tag(version: &Version) -> String {
    let mut tag = format!("v{}-{}-{}", version.major, version.minor, version.patch);
    if !version.pre.is_empty() {
        tag.push('-');
        tag.push_str(&version.pre.to_string().replace('.', "-"));
    }
    if !version.build.is_empty() {
        tag.push_str("-build-");
        tag.push_str(&version.build.to_string().replace('.', "-"));
    }
    tag
}

pub fn official_archive_url(name: &str, version: &str) -> Result<String, IndexError> {
    validate_name(name).map_err(|error| invalid(error.to_string()))?;
    let tag = if version == "latest" {
        "latest".to_owned()
    } else {
        version_tag(&parse_version(version).map_err(|error| invalid(error))?)
    };
    Ok(format!("{OFFICIAL_BASE}/v1/addon/{name}_{tag}.maps"))
}

pub fn official_global_index_url() -> String {
    format!("{OFFICIAL_BASE}/v1/addon/index")
}

pub fn official_addon_index_url(name: &str) -> Result<String, IndexError> {
    validate_name(name).map_err(|error| invalid(error.to_string()))?;
    Ok(format!("{OFFICIAL_BASE}/v1/addon/{name}/index"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsUrl {
    pub host: String,
    pub path: String,
}

pub fn parse_https_url(url: &str) -> Result<HttpsUrl, IndexError> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(invalid("only https:// URLs are allowed"));
    };
    if rest.is_empty() {
        return Err(invalid("URL has no host"));
    }
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    if authority.contains('@') {
        return Err(invalid("URL userinfo is not allowed"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return Err(invalid("invalid URL host"));
    }
    if let Some(port) = port {
        if port != "443" {
            return Err(invalid("only HTTPS port 443 is allowed"));
        }
    }
    Ok(HttpsUrl {
        host: host.to_ascii_lowercase(),
        path,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostTrust {
    Official,
    KnownRegistry,
    Unknown,
}

/// Hosts that may be fetched without an interactive approval in v0.1.
/// Broad code hosts such as github.com / ghcr.io are intentionally excluded.
pub const KNOWN_REGISTRY_HOSTS: &[&str] = &[
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "pypi.org",
    "files.pythonhosted.org",
    "index.crates.io",
    "static.crates.io",
    "repo.packagist.org",
    "repo.maven.apache.org",
    "rubygems.org",
    "formulae.brew.sh",
    "deb.debian.org",
    "archive.ubuntu.com",
    "download.fedoraproject.org",
    "geo.mirror.pkgbuild.com",
    "dl-cdn.alpinelinux.org",
    "community.chocolatey.org",
    "api.nuget.org",
];

pub fn classify_host(host: &str) -> HostTrust {
    if host == OFFICIAL_HOST {
        HostTrust::Official
    } else if KNOWN_REGISTRY_HOSTS.contains(&host) {
        HostTrust::KnownRegistry
    } else {
        HostTrust::Unknown
    }
}

/// Validate a source URL and whether it may be fetched without `--yes`.
pub fn authorize_url(url: &str, allow_unknown: bool) -> Result<HttpsUrl, IndexError> {
    let parsed = parse_https_url(url)?;
    match classify_host(&parsed.host) {
        HostTrust::Official | HostTrust::KnownRegistry => Ok(parsed),
        HostTrust::Unknown if allow_unknown => Ok(parsed),
        HostTrust::Unknown => Err(IndexError::HostNotApproved(parsed.host)),
    }
}

pub trait AddonFetcher {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, IndexError>;
}

/// Network-disabled fetcher used until the real HTTP client lands.
#[derive(Clone, Debug, Default)]
pub struct DisabledFetcher;

impl AddonFetcher for DisabledFetcher {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, IndexError> {
        Err(IndexError::Fetch(
            "not implemented yet: network addon fetch (planned); current build stops here; cached index is used"
                .to_owned(),
        ))
    }
}

pub fn device_official_cache_dir() -> Result<PathBuf, IndexError> {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| invalid("LOCALAPPDATA is not set"))?;
        return Ok(base.join("metro").join("cache").join("official"));
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
            .ok_or_else(|| invalid("XDG_CACHE_HOME / HOME is not set"))?;
        Ok(base.join("metro").join("official"))
    }
}

pub fn global_index_cache_path() -> Result<PathBuf, IndexError> {
    Ok(device_official_cache_dir()?.join("index.json"))
}

pub fn addon_index_cache_path(name: &str) -> Result<PathBuf, IndexError> {
    validate_name(name).map_err(|error| invalid(error.to_string()))?;
    Ok(device_official_cache_dir()?
        .join("addons")
        .join(name)
        .join("index.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_official_urls() {
        assert_eq!(
            official_global_index_url(),
            "https://metro.nekomakura.space/v1/addon/index"
        );
        assert_eq!(
            official_addon_index_url("demo").unwrap(),
            "https://metro.nekomakura.space/v1/addon/demo/index"
        );
        assert_eq!(
            official_archive_url("demo", "1.2.3").unwrap(),
            "https://metro.nekomakura.space/v1/addon/demo_v1-2-3.maps"
        );
        assert_eq!(
            official_archive_url("demo", "latest").unwrap(),
            "https://metro.nekomakura.space/v1/addon/demo_latest.maps"
        );
        assert_eq!(
            version_tag(&Version::parse("1.2.3-alpha.1").unwrap()),
            "v1-2-3-alpha-1"
        );
        assert!(official_archive_url("../demo", "1.0.0").is_err());
    }

    #[test]
    fn validates_global_and_addon_indexes() {
        let global = br#"{"schema":1,"addons":{"demo":{"latest":"1.2.3"}}}"#;
        let parsed = GlobalIndex::parse(global).unwrap();
        assert_eq!(parsed.latest("demo"), Some("1.2.3"));
        assert!(GlobalIndex::parse(br#"{"schema":2,"addons":{}}"#).is_err());
        assert!(
            GlobalIndex::parse(br#"{"schema":1,"addons":{"../x":{"latest":"1.0.0"}}}"#).is_err()
        );

        let addon = br#"{
            "schema":1,
            "addon":"demo",
            "latest":"1.2.3",
            "versions":{
                "1.2.3":{"file":"demo_v1-2-3.maps","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","api":1}
            }
        }"#;
        let parsed = AddonIndex::parse(addon).unwrap();
        assert!(parsed.version("1.2.3").is_some());
        assert!(AddonIndex::parse(
            br#"{"schema":1,"addon":"demo","latest":"1.2.3","versions":{}}"#
        )
        .is_err());
        assert!(AddonIndex::parse(br#"{"schema":1,"addon":"demo","latest":"1.2.3","versions":{"1.2.3":{"file":"../x","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}"#).is_err());
    }

    #[test]
    fn checks_checksum() {
        let bytes = b"hello";
        let checksum = format!("blake3:{}", blake3::hash(bytes).to_hex());
        verify_checksum(bytes, &checksum).unwrap();
        let wrong = format!("blake3:{}", "0".repeat(64));
        assert!(verify_checksum(bytes, &wrong).is_err());
        assert!(verify_checksum(bytes, "sha256:00").is_err());
    }

    #[test]
    fn parses_https_and_authorizes_hosts() {
        let url = parse_https_url("https://metro.nekomakura.space/v1/addon/index").unwrap();
        assert_eq!(url.host, "metro.nekomakura.space");
        assert!(parse_https_url("http://example.com/x").is_err());
        assert!(parse_https_url("https://user@example.com/x").is_err());
        assert!(parse_https_url("https://example.com:8443/x").is_err());
        assert!(parse_https_url("https://example.com:443/x").is_ok());
        assert_eq!(classify_host("metro.nekomakura.space"), HostTrust::Official);
        assert_eq!(
            classify_host("registry.npmjs.org"),
            HostTrust::KnownRegistry
        );
        assert_eq!(classify_host("github.com"), HostTrust::Unknown);
        assert!(authorize_url("https://github.com/x", false).is_err());
        assert!(authorize_url("https://github.com/x", true).is_ok());
    }

    #[test]
    fn disabled_fetcher_reports_not_implemented() {
        let error = DisabledFetcher.fetch("https://example.com").unwrap_err();
        assert!(
            matches!(error, IndexError::Fetch(message) if message.contains("not implemented yet"))
        );
    }
}
