//! Official addon index and reflash plumbing (D23 P3/P4).
//!
//! URL building, index parsing, checksum validation, host policy and the HTTP
//! fetcher are implemented. `addon cache reflash --fetch` uses the network;
//! the default stays cache-only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use metro_package::manifest::validate_name;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

pub const OFFICIAL_BASE: &str = "https://nekomakura.space/metro";
pub const OFFICIAL_HOST: &str = "nekomakura.space";
/// `nekomakura.space` hosts more than metro, so Official trust is limited to
/// this path prefix instead of the whole host.
pub const OFFICIAL_PATH_PREFIX: &str = "/metro";
/// The pre-0.3.3 host. It redirects (301) to `OFFICIAL_BASE`; cached indexes
/// may still contain it, so it stays trusted for compatibility.
pub const LEGACY_OFFICIAL_HOST: &str = "metro.nekomakura.space";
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

pub(crate) fn invalid(message: impl Into<String>) -> IndexError {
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
            let expected = format!("{}_{}.maps", self.addon, version_tag(&parsed));
            if entry.file != expected {
                return Err(invalid(format!(
                    "version {version}: file must be {expected}"
                )));
            }
            parse_checksum(&entry.checksum).map_err(invalid)?;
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

pub(crate) fn parse_version(value: &str) -> Result<Version, String> {
    Version::parse(value).map_err(|error| error.to_string())
}

/// Parse `blake3:<64 lowercase hex>` and return the hex part.
///
/// Shared by the addon index and the metro package index; the caller maps the
/// message into its own error type.
pub(crate) fn parse_checksum(value: &str) -> Result<&str, String> {
    let Some(hex) = value.strip_prefix("blake3:") else {
        return Err(format!("checksum must be blake3:<hex>: {value}"));
    };
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(format!("invalid blake3 checksum: {value}"));
    }
    Ok(hex)
}

/// Verify a downloaded `.maps` archive against an index checksum.
pub fn verify_checksum(bytes: &[u8], checksum: &str) -> Result<(), IndexError> {
    let expected = parse_checksum(checksum).map_err(invalid)?;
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
        version_tag(&parse_version(version).map_err(invalid)?)
    };
    Ok(format!("{OFFICIAL_BASE}/v1/addon/{name}/{name}_{tag}.maps"))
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

pub fn classify_url(url: &HttpsUrl) -> HostTrust {
    let official = (url.host == OFFICIAL_HOST && is_official_path(&url.path))
        || url.host == LEGACY_OFFICIAL_HOST;
    if official {
        HostTrust::Official
    } else if KNOWN_REGISTRY_HOSTS.contains(&url.host.as_str()) {
        HostTrust::KnownRegistry
    } else {
        HostTrust::Unknown
    }
}

/// Official trust covers `nekomakura.space/metro` only. Other apps on the same
/// host are not implicitly trusted.
fn is_official_path(path: &str) -> bool {
    let under_prefix = path == OFFICIAL_PATH_PREFIX
        || path
            .strip_prefix(OFFICIAL_PATH_PREFIX)
            .is_some_and(|rest| rest.starts_with('/'));
    under_prefix && !path.split('/').any(|segment| matches!(segment, "." | ".."))
}

/// Validate a source URL and whether it may be fetched without `--yes`.
pub fn authorize_url(url: &str, allow_unknown: bool) -> Result<HttpsUrl, IndexError> {
    let parsed = parse_https_url(url)?;
    match classify_url(&parsed) {
        HostTrust::Official | HostTrust::KnownRegistry => Ok(parsed),
        HostTrust::Unknown if allow_unknown => Ok(parsed),
        HostTrust::Unknown => Err(IndexError::HostNotApproved(parsed.host)),
    }
}

pub trait AddonFetcher {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, IndexError>;
}

/// Network-disabled fetcher used by the default cache-only reflash path.
#[derive(Clone, Debug, Default)]
pub struct DisabledFetcher;

impl AddonFetcher for DisabledFetcher {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, IndexError> {
        Err(IndexError::Fetch(
            "network addon fetch is disabled (use `addon cache reflash --fetch`)".to_owned(),
        ))
    }
}

/// Maximum archive / index size accepted from the network.
pub const MAX_FETCH_BYTES: u64 = 64 * 1024 * 1024;

/// HTTPS fetcher with a strict timeout, no redirects and a body size limit.
#[derive(Clone, Debug)]
pub struct HttpFetcher {
    pub timeout: Duration,
    pub max_bytes: u64,
}

impl Default for HttpFetcher {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_bytes: MAX_FETCH_BYTES,
        }
    }
}

impl AddonFetcher for HttpFetcher {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, IndexError> {
        // Reject http://, userinfo, non-443 ports and unknown hosts.
        let _ = authorize_url(url, false)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .max_redirects(0)
            .build()
            .into();
        let mut response = agent
            .get(url)
            .call()
            .map_err(|error| IndexError::Fetch(format!("{url}: {error}")))?;
        response
            .body_mut()
            .with_config()
            .limit(self.max_bytes)
            .read_to_vec()
            .map_err(|error| IndexError::Fetch(format!("{url}: {error}")))
    }
}

pub fn device_official_cache_dir() -> Result<PathBuf, IndexError> {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| invalid("LOCALAPPDATA is not set"))?;
        Ok(base.join("metro").join("cache").join("official"))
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

/// A fetched per-addon index, validated before the caller writes it.
pub struct FetchedAddonIndex {
    pub name: String,
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

/// Fetch a per-addon index from the official site and validate it.
///
/// The caller (CLI) owns the device-cache write; `metro-core` stays read-only
/// for V4. The index is fully parsed before it is returned, so a malformed or
/// wrong-name response never reaches the cache.
pub fn fetch_addon_index_in(
    cache_dir: &Path,
    name: &str,
    fetcher: &impl AddonFetcher,
) -> Result<FetchedAddonIndex, IndexError> {
    validate_name(name).map_err(|error| invalid(error.to_string()))?;
    let url = official_addon_index_url(name)?;
    let bytes = fetcher.fetch(&url)?;
    let index = AddonIndex::parse(&bytes)?;
    if index.addon != name {
        return Err(invalid(format!(
            "{url}: index is for {} but {name} was requested",
            index.addon
        )));
    }
    Ok(FetchedAddonIndex {
        name: name.to_owned(),
        path: cache_dir.join("addons").join(name).join("index.json"),
        bytes,
    })
}

/// A resolved reflash request: `name[@version|@latest]` against the cached index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflashPlan {
    pub name: String,
    pub version: String,
    pub url: String,
    pub checksum: String,
    pub index_path: PathBuf,
}

/// Split `name[@version|@latest]` into a validated name and an optional version.
pub fn split_target(target: &str) -> Result<(String, Option<String>), IndexError> {
    let (name, requested) = match target.rsplit_once('@') {
        Some((name, version)) if !name.is_empty() => (name, Some(version)),
        _ => (target, None),
    };
    validate_name(name).map_err(|error| invalid(error.to_string()))?;
    let requested = match requested {
        None | Some("") | Some("latest") => None,
        Some(version) => {
            let parsed = parse_version(version).map_err(invalid)?;
            if parsed.to_string() != version {
                return Err(invalid(format!("version {version} is not canonical")));
            }
            Some(version.to_owned())
        }
    };
    Ok((name.to_owned(), requested))
}

fn read_index(path: &Path) -> Result<Option<Vec<u8>>, IndexError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(invalid(format!("{}: {error}", path.display()))),
    }
}

/// Resolve a reflash target from the device-level official index cache.
///
/// The network is not touched here: this only proves that the cached index is
/// usable and yields the exact archive URL and checksum.
pub fn plan_reflash_in(cache_dir: &Path, target: &str) -> Result<ReflashPlan, IndexError> {
    let (name, requested) = split_target(target)?;
    let index_path = cache_dir.join("addons").join(&name).join("index.json");
    let addon_bytes = read_index(&index_path)?.ok_or_else(|| {
        invalid(format!(
            "cached addon index is missing: {}; run `addon cache reflash --fetch`",
            index_path.display()
        ))
    })?;
    let addon = AddonIndex::parse(&addon_bytes)?;
    if addon.addon != name {
        return Err(invalid(format!(
            "cached addon index is for {} but {name} was requested",
            addon.addon
        )));
    }
    let version = match requested {
        Some(version) => version,
        None => {
            let global_path = cache_dir.join("index.json");
            match read_index(&global_path)? {
                Some(bytes) => {
                    let global = GlobalIndex::parse(&bytes)?;
                    global
                        .latest(&name)
                        .map(str::to_owned)
                        .unwrap_or_else(|| addon.latest.clone())
                }
                None => addon.latest.clone(),
            }
        }
    };
    let entry = addon
        .version(&version)
        .ok_or_else(|| invalid(format!("{name} {version} is missing from the cached index")))?;
    let url = official_archive_url(&name, &version)?;
    let _ = authorize_url(&url, false)?;
    Ok(ReflashPlan {
        name,
        version,
        url,
        checksum: entry.checksum.clone(),
        index_path,
    })
}

pub fn plan_reflash(target: &str) -> Result<ReflashPlan, IndexError> {
    plan_reflash_in(&device_official_cache_dir()?, target)
}

/// A fetched archive that matched the cached index checksum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedAddon {
    pub plan: ReflashPlan,
    pub bytes: Vec<u8>,
}

/// Fetch the archive behind a plan and verify it against the cached checksum.
pub fn fetch_reflash<F: AddonFetcher + ?Sized>(
    fetcher: &F,
    plan: ReflashPlan,
) -> Result<FetchedAddon, IndexError> {
    let bytes = fetcher.fetch(&plan.url)?;
    verify_checksum(&bytes, &plan.checksum)?;
    Ok(FetchedAddon { plan, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_official_urls() {
        assert_eq!(
            official_global_index_url(),
            "https://nekomakura.space/metro/v1/addon/index"
        );
        assert_eq!(
            official_addon_index_url("demo").unwrap(),
            "https://nekomakura.space/metro/v1/addon/demo/index"
        );
        assert_eq!(
            official_archive_url("demo", "1.2.3").unwrap(),
            "https://nekomakura.space/metro/v1/addon/demo/demo_v1-2-3.maps"
        );
        assert_eq!(
            official_archive_url("demo", "latest").unwrap(),
            "https://nekomakura.space/metro/v1/addon/demo/demo_latest.maps"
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
        // The file name must follow `<name>_<tag>.maps`: the directory is
        // derived from the addon name, and the tag from the version.
        assert!(AddonIndex::parse(br#"{"schema":1,"addon":"demo","latest":"1.2.3","versions":{"1.2.3":{"file":"other_v1-2-3.maps","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}"#).is_err());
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
        let url = parse_https_url("https://nekomakura.space/metro/v1/addon/index").unwrap();
        assert_eq!(url.host, "nekomakura.space");
        assert_eq!(url.path, "/metro/v1/addon/index");
        assert!(parse_https_url("http://example.com/x").is_err());
        assert!(parse_https_url("https://user@example.com/x").is_err());
        assert!(parse_https_url("https://example.com:8443/x").is_err());
        assert!(parse_https_url("https://example.com:443/x").is_ok());

        let trust = |url: &str| classify_url(&parse_https_url(url).unwrap());
        assert_eq!(trust("https://nekomakura.space/metro"), HostTrust::Official);
        assert_eq!(
            trust("https://nekomakura.space/metro/v1/addon/index"),
            HostTrust::Official
        );
        assert_eq!(
            trust("https://metro.nekomakura.space/v1/addon/index"),
            HostTrust::Official
        );
        // Other apps on the same host are not Official.
        assert_eq!(
            trust("https://nekomakura.space/terra/v1/addon/index"),
            HostTrust::Unknown
        );
        assert_eq!(
            trust("https://nekomakura.space/metro/../terra/index"),
            HostTrust::Unknown
        );
        assert_eq!(
            trust("https://registry.npmjs.org/x"),
            HostTrust::KnownRegistry
        );
        assert_eq!(trust("https://github.com/x"), HostTrust::Unknown);
        assert!(authorize_url("https://nekomakura.space/metro/v1/addon/index", false).is_ok());
        assert!(authorize_url("https://nekomakura.space/terra/v1/addon/index", false).is_err());
        assert!(authorize_url("https://nekomakura.space/terra/v1/addon/index", true).is_ok());
        assert!(authorize_url("https://github.com/x", false).is_err());
        assert!(authorize_url("https://github.com/x", true).is_ok());
    }

    #[test]
    fn disabled_fetcher_reports_the_offline_path() {
        let error = DisabledFetcher.fetch("https://example.com").unwrap_err();
        assert!(matches!(error, IndexError::Fetch(message) if message.contains("--fetch")));
    }

    #[test]
    fn splits_and_validates_targets() {
        assert_eq!(split_target("demo").unwrap(), ("demo".to_owned(), None));
        assert_eq!(
            split_target("demo@latest").unwrap(),
            ("demo".to_owned(), None)
        );
        assert_eq!(
            split_target("demo@1.2.3").unwrap(),
            ("demo".to_owned(), Some("1.2.3".to_owned()))
        );
        assert_eq!(
            split_target("demo@1.2.3-alpha.1").unwrap(),
            ("demo".to_owned(), Some("1.2.3-alpha.1".to_owned()))
        );
        assert!(split_target("../demo").is_err());
        assert!(split_target("demo@1.2").is_err());
        assert!(split_target("demo@..").is_err());
    }

    #[test]
    fn http_fetcher_rejects_non_https_and_unknown_hosts() {
        let fetcher = HttpFetcher::default();
        assert!(matches!(
            fetcher.fetch("http://nekomakura.space/metro/v1/addon/index"),
            Err(IndexError::Invalid(_))
        ));
        assert!(matches!(
            fetcher.fetch("https://nekomakura.space/terra/v1/addon/index"),
            Err(IndexError::HostNotApproved(_))
        ));
    }

    #[test]
    fn fetch_addon_index_validates_before_returning_bytes() {
        let cache = temp_cache_dir("fetch-index");
        let body = br#"{"schema":1,"addon":"demo","latest":"1.2.3","versions":{"1.2.3":{"file":"demo_v1-2-3.maps","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","api":1}}}"#;
        let fetcher = FixtureFetcher {
            url: official_addon_index_url("demo").unwrap(),
            body: body.to_vec(),
        };
        let fetched = fetch_addon_index_in(&cache, "demo", &fetcher).unwrap();
        assert_eq!(fetched.name, "demo");
        assert!(fetched.path.ends_with("addons/demo/index.json"));
        assert_eq!(fetched.bytes, body);

        let wrong = FixtureFetcher {
            url: official_addon_index_url("demo").unwrap(),
            body: br#"{"schema":1,"addon":"other","latest":"1.2.3","versions":{"1.2.3":{"file":"other_v1-2-3.maps","checksum":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","api":1}}}"#.to_vec(),
        };
        assert!(fetch_addon_index_in(&cache, "demo", &wrong).is_err());
    }

    struct FixtureFetcher {
        url: String,
        body: Vec<u8>,
    }

    impl AddonFetcher for FixtureFetcher {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, IndexError> {
            assert_eq!(url, self.url);
            Ok(self.body.clone())
        }
    }

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "metro-addon-index-{tag}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plans_and_fetches_from_the_cached_index() {
        let cache = temp_cache_dir("reflash");
        let body = b"fixture archive".to_vec();
        let checksum = format!("blake3:{}", blake3::hash(&body).to_hex());

        std::fs::write(
            cache.join("index.json"),
            br#"{"schema":1,"addons":{"demo":{"latest":"1.2.3"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(cache.join("addons/demo")).unwrap();
        std::fs::write(
            cache.join("addons/demo/index.json"),
            format!(
                "{{\"schema\":1,\"addon\":\"demo\",\"latest\":\"1.2.3\",\"versions\":{{\"1.2.3\":{{\"file\":\"demo_v1-2-3.maps\",\"checksum\":\"{checksum}\",\"api\":1}}}}}}"
            ),
        )
        .unwrap();

        let plan = plan_reflash_in(&cache, "demo@latest").unwrap();
        assert_eq!(plan.name, "demo");
        assert_eq!(plan.version, "1.2.3");
        assert_eq!(
            plan.url,
            "https://nekomakura.space/metro/v1/addon/demo/demo_v1-2-3.maps"
        );
        let fetched = fetch_reflash(
            &FixtureFetcher {
                url: plan.url.clone(),
                body: body.clone(),
            },
            plan,
        )
        .unwrap();
        assert_eq!(fetched.bytes, body);

        assert!(plan_reflash_in(&cache, "demo@1.0.0").is_err());
        assert!(plan_reflash_in(&cache, "other@latest").is_err());

        let bad = fetch_reflash(
            &FixtureFetcher {
                url: "https://nekomakura.space/metro/v1/addon/demo/demo_v1-2-3.maps".to_owned(),
                body: b"tampered".to_vec(),
            },
            plan_reflash_in(&cache, "demo@latest").unwrap(),
        );
        assert!(matches!(bad, Err(IndexError::Checksum(_))));

        std::fs::remove_dir_all(&cache).unwrap();
    }

    #[test]
    fn reflash_reports_a_missing_index_cache() {
        let cache = temp_cache_dir("missing");
        let error = plan_reflash_in(&cache, "demo").unwrap_err();
        assert!(
            matches!(error, IndexError::Invalid(message) if message.contains("addon cache reflash --fetch"))
        );
        std::fs::remove_dir_all(&cache).unwrap();
    }
}
