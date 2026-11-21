//! `metro.toml` manifest (D23 P1).
//!
//! Strict by design: unknown fields, unknown manifest/addon API versions and
//! unknown permissions are rejected. Trust and signatures are P2.

use std::collections::BTreeMap;

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

use crate::PackageError;

pub const MANIFEST_VERSION: u32 = 1;
pub const MANIFEST_VERSION_V2: u32 = 2;
pub const ADDON_API_VERSION: u32 = 1;
pub const ADDON_API_VERSION_V2: u32 = 2;
pub const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
pub const MAX_DEPENDENCIES: usize = 256;
pub const READ_ONLY_PERMISSIONS: [&str; 2] = ["repo.read", "worktree.read"];
/// Capabilities implemented by the initial v2 host.
pub const CAPABILITIES: [&str; 4] = [
    "worktree.write",
    "worktree.delete",
    "repo.stage",
    "repo.commit",
];
/// Known capability names that are reserved but not implemented yet.
pub const RESERVED_CAPABILITIES: [&str; 3] = ["repo.ref", "repo.gc", "net"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest: u32,
    pub package: PackageInfo,
    #[serde(default)]
    pub addon: Option<Addon>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub compat: Compat,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compat {
    /// semver range for the metro binary (empty = any).
    #[serde(default)]
    pub metro: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Addon {
    pub api: u32,
    #[serde(default = "default_runtime")]
    pub runtime: String,
    /// `manifest = 1` only. `Some([])` is still a write of the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<String>>,
    /// `manifest = 2` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
    /// `manifest = 2` only. Self-declared official native profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
    /// platform -> package-relative executable path.
    pub entry: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    #[serde(default)]
    pub allow: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Native {
    #[serde(default)]
    pub official: bool,
}

impl Addon {
    pub fn permissions(&self) -> &[String] {
        self.permissions.as_deref().unwrap_or(&[])
    }

    pub fn capabilities(&self) -> &[String] {
        self.capabilities
            .as_ref()
            .map(|capabilities| capabilities.allow.as_slice())
            .unwrap_or(&[])
    }

    pub fn is_official(&self) -> bool {
        self.native
            .as_ref()
            .map(|native| native.official)
            .unwrap_or(false)
    }
}

fn default_runtime() -> String {
    "exec".to_owned()
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, PackageError> {
        if text.len() > MAX_MANIFEST_BYTES {
            return Err(PackageError::Limit(format!(
                "manifest is larger than {MAX_MANIFEST_BYTES} bytes"
            )));
        }
        let manifest: Self =
            toml::from_str(text).map_err(|error| PackageError::Manifest(error.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn to_toml(&self) -> Result<String, PackageError> {
        self.validate()?;
        toml::to_string_pretty(self).map_err(|error| PackageError::Manifest(error.to_string()))
    }

    pub fn validate(&self) -> Result<(), PackageError> {
        if self.manifest != MANIFEST_VERSION && self.manifest != MANIFEST_VERSION_V2 {
            return Err(PackageError::Unsupported(format!(
                "manifest version {} is not supported (want {MANIFEST_VERSION} or {MANIFEST_VERSION_V2})",
                self.manifest
            )));
        }
        validate_name(&self.package.name)?;
        Version::parse(&self.package.version)
            .map_err(|error| PackageError::Manifest(format!("package.version: {error}")))?;
        if !self.package.compat.metro.trim().is_empty() {
            VersionReq::parse(&self.package.compat.metro).map_err(|error| {
                PackageError::Manifest(format!("package.compat.metro: {error}"))
            })?;
        }
        if self.package.dependencies.len() > MAX_DEPENDENCIES {
            return Err(PackageError::Limit(format!(
                "more than {MAX_DEPENDENCIES} dependencies"
            )));
        }
        for (name, range) in &self.package.dependencies {
            validate_name(name)?;
            if name == &self.package.name {
                return Err(PackageError::Manifest(format!(
                    "package {name} depends on itself"
                )));
            }
            VersionReq::parse(range)
                .map_err(|error| PackageError::Manifest(format!("dependency {name}: {error}")))?;
        }
        if let Some(addon) = &self.addon {
            match self.manifest {
                MANIFEST_VERSION => {
                    if addon.api != ADDON_API_VERSION {
                        return Err(PackageError::Unsupported(format!(
                            "addon api {} is not supported with manifest 1 (want {ADDON_API_VERSION})",
                            addon.api
                        )));
                    }
                    if addon.capabilities.is_some() {
                        return Err(PackageError::Manifest(
                            "manifest 1 addons must use permissions, not capabilities".to_owned(),
                        ));
                    }
                    if addon.native.is_some() {
                        return Err(PackageError::Manifest(
                            "manifest 1 addons cannot declare addon.native".to_owned(),
                        ));
                    }
                    for permission in addon.permissions() {
                        if !READ_ONLY_PERMISSIONS.contains(&permission.as_str()) {
                            return Err(PackageError::Manifest(format!(
                                "unknown or unsupported permission: {permission}"
                            )));
                        }
                    }
                }
                MANIFEST_VERSION_V2 => {
                    if addon.api != ADDON_API_VERSION_V2 {
                        return Err(PackageError::Unsupported(format!(
                            "addon api {} is not supported with manifest 2 (want {ADDON_API_VERSION_V2})",
                            addon.api
                        )));
                    }
                    if addon.permissions.is_some() {
                        return Err(PackageError::Manifest(
                            "manifest 2 addons must use [addon.capabilities], not permissions"
                                .to_owned(),
                        ));
                    }
                    let mut seen = std::collections::BTreeSet::new();
                    for capability in addon.capabilities() {
                        if !CAPABILITIES.contains(&capability.as_str()) {
                            if RESERVED_CAPABILITIES.contains(&capability.as_str()) {
                                return Err(PackageError::Unsupported(format!(
                                    "capability {capability} is reserved but not implemented"
                                )));
                            }
                            return Err(PackageError::Manifest(format!(
                                "unknown capability: {capability}"
                            )));
                        }
                        if !seen.insert(capability) {
                            return Err(PackageError::Manifest(format!(
                                "duplicate capability: {capability}"
                            )));
                        }
                    }
                    if addon.is_official() && addon.runtime != "exec" {
                        return Err(PackageError::Manifest(
                            "official native addons require runtime = \"exec\"".to_owned(),
                        ));
                    }
                }
                _ => unreachable!(),
            }
            if addon.runtime != "exec" && addon.runtime != "node" {
                return Err(PackageError::Unsupported(format!(
                    "addon runtime {:?} is not supported",
                    addon.runtime
                )));
            }
            if addon.entry.is_empty() {
                return Err(PackageError::Manifest(
                    "addon.entry must list at least one platform".to_owned(),
                ));
            }
            for (platform, path) in &addon.entry {
                let valid_platform = !platform.is_empty()
                    && platform.len() <= 32
                    && platform.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || byte == b'_'
                            || byte == b'-'
                    });
                if !valid_platform {
                    return Err(PackageError::Manifest(format!(
                        "invalid addon platform: {platform}"
                    )));
                }
                validate_relative_path(path)?;
                if path == "metro.toml" {
                    return Err(PackageError::Manifest(
                        "addon.entry cannot point at the manifest".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn is_v2(&self) -> bool {
        self.manifest == MANIFEST_VERSION_V2
    }

    /// Metros that satisfy `package.compat.metro` (empty range allows any).
    pub fn accepts_metro(&self, version: &Version) -> bool {
        if self.package.compat.metro.trim().is_empty() {
            return true;
        }
        match VersionReq::parse(&self.package.compat.metro) {
            Ok(requirement) => requirement.matches(version),
            Err(_) => false,
        }
    }
}

/// Package names are lowercase, URL-safe and at most 64 bytes.
pub fn validate_name(name: &str) -> Result<(), PackageError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'.' | b'_' | b'-'))
        })
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if valid {
        Ok(())
    } else {
        Err(PackageError::Manifest(format!(
            "invalid package name: {name}"
        )))
    }
}

/// Package paths are relative, `/`-separated, without `.`/`..`/empty
/// components and without a trailing slash. They are portable: backslashes,
/// `:`, control characters, Windows reserved device names and components
/// ending in `.` or a space are rejected so extraction behaves the same on
/// every platform.
pub fn validate_relative_path(path: &str) -> Result<(), PackageError> {
    if path.is_empty() || path.len() > 255 {
        return Err(PackageError::Path(path.to_owned()));
    }
    if path
        .bytes()
        .any(|byte| byte == b'\\' || byte == b':' || byte < 0x20 || byte == 0x7f)
    {
        return Err(PackageError::Path(path.to_owned()));
    }
    if path.starts_with('/') || path.ends_with('/') {
        return Err(PackageError::Path(path.to_owned()));
    }
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(PackageError::Path(path.to_owned()));
        }
        if component == ".metro" {
            return Err(PackageError::Path(format!("reserved package path: {path}")));
        }
        if component.ends_with('.') || component.ends_with(' ') {
            return Err(PackageError::Path(path.to_owned()));
        }
        if is_windows_reserved(component) {
            return Err(PackageError::Path(path.to_owned()));
        }
    }
    Ok(())
}

fn is_windows_reserved(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(extra: &str) -> String {
        format!("manifest = 1\n[package]\nname = \"demo\"\nversion = \"1.2.3\"\n{extra}")
    }

    #[test]
    fn accepts_a_minimal_manifest() {
        let parsed = Manifest::parse(&manifest("")).unwrap();
        assert_eq!(parsed.package.name, "demo");
        assert!(parsed.addon.is_none());
    }

    #[test]
    fn rejects_unknown_manifest_version_and_fields() {
        let text = "manifest = 3\n[package]\nname = \"demo\"\nversion = \"1.0.0\"\n";
        assert!(matches!(
            Manifest::parse(text),
            Err(PackageError::Unsupported(_))
        ));
        let text = manifest("unknown = 1\n");
        assert!(matches!(
            Manifest::parse(&text),
            Err(PackageError::Manifest(_))
        ));
    }

    #[test]
    fn rejects_bad_name_version_and_range() {
        for text in [
            "manifest = 1\n[package]\nname = \"Demo\"\nversion = \"1.0.0\"\n",
            "manifest = 1\n[package]\nname = \"demo\"\nversion = \"one\"\n",
            "manifest = 1\n[package]\nname = \"demo\"\nversion = \"1.0.0\"\n[package.compat]\nmetro = \"nope\"\n",
        ] {
            assert!(Manifest::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn addon_permissions_are_read_only_and_known() {
        let base = manifest("[addon]\napi = 1\npermissions = [\"repo.read\"]\n[addon.entry]\nlinux-x86_64 = \"bin/demo\"\n");
        assert!(Manifest::parse(&base).is_ok());
        let write = base.replace("repo.read", "repo.write");
        assert!(Manifest::parse(&write).is_err());
        let api = base.replace("api = 1", "api = 2");
        assert!(Manifest::parse(&api).is_err());
        let traversal = base.replace("bin/demo", "../demo");
        assert!(Manifest::parse(&traversal).is_err());
        let manifest_entry = base.replace("bin/demo", "metro.toml");
        assert!(Manifest::parse(&manifest_entry).is_err());
        let platform = base.replace("linux-x86_64", "linux/x86");
        assert!(Manifest::parse(&platform).is_err());
    }

    #[test]
    fn manifest_v2_capabilities_and_native() {
        let base = "manifest = 2\n[package]\nname = \"demo\"\nversion = \"1.2.3\"\n[addon]\napi = 2\nruntime = \"exec\"\n[addon.capabilities]\nallow = [\"worktree.write\", \"repo.stage\"]\n[addon.native]\nofficial = true\n[addon.entry]\nlinux-x86_64 = \"bin/demo\"\n";
        let parsed = Manifest::parse(base).unwrap();
        let addon = parsed.addon.as_ref().unwrap();
        assert_eq!(addon.capabilities(), ["worktree.write", "repo.stage"]);
        assert!(addon.is_official());

        let with_permissions = base.replace(
            "[addon.capabilities]",
            "permissions = []\n[addon.capabilities]",
        );
        assert!(Manifest::parse(&with_permissions).is_err());

        let v1_with_capabilities = base
            .replace("manifest = 2", "manifest = 1")
            .replace("api = 2", "api = 1");
        assert!(Manifest::parse(&v1_with_capabilities).is_err());

        let unknown = base.replace("repo.stage", "repo.write");
        assert!(Manifest::parse(&unknown).is_err());
        let reserved = base.replace("repo.stage", "repo.gc");
        assert!(Manifest::parse(&reserved).is_err());
        let duplicate = base.replace(
            "\"worktree.write\", \"repo.stage\"",
            "\"worktree.write\", \"worktree.write\"",
        );
        assert!(Manifest::parse(&duplicate).is_err());

        let node_official = base.replace("runtime = \"exec\"", "runtime = \"node\"");
        assert!(Manifest::parse(&node_official).is_err());

        let api_mismatch = base.replace("api = 2", "api = 1");
        assert!(Manifest::parse(&api_mismatch).is_err());
    }

    #[test]
    fn rejects_self_dependency() {
        let text = manifest("[package.dependencies]\ndemo = \"^1\"\n");
        assert!(matches!(
            Manifest::parse(&text),
            Err(PackageError::Manifest(_))
        ));
    }

    #[test]
    fn duplicate_manifest_keys_are_rejected() {
        let text =
            "manifest = 1\n[package]\nname = \"demo\"\nname = \"other\"\nversion = \"1.0.0\"\n";
        assert!(matches!(
            Manifest::parse(text),
            Err(PackageError::Manifest(_))
        ));
    }

    #[test]
    fn path_validation() {
        for bad in [
            "",
            "/abs",
            "a//b",
            "a/./b",
            "a/../b",
            "a/",
            "a/.metro/x",
            "a\\b",
            "C:/x",
            "a:b",
            "a/ ",
            "a/con.txt",
            "a/lpt9",
            "a/\u{7f}",
        ] {
            assert!(validate_relative_path(bad).is_err(), "{bad}");
        }
        assert!(validate_relative_path("docs/readme.md").is_ok());
        assert!(validate_relative_path("metro.toml").is_ok());
    }
}
