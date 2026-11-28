//! Working-tree scanning helpers.
//!
//! These functions never delete or modify files. They only enumerate and hash
//! what is on disk so `status`, `add`, and `checkout` can make decisions.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use metro_domain::{Blob, FileMode, Object, ObjectId};
use metro_format::{encode_object, object_id};

use crate::error::CoreError;
use crate::ignore::IgnoreRules;

/// Names that are never part of the tree. `FORMAT.md` forbids entry names
/// starting with `.metro`, and Git metadata must never be staged.
pub fn is_ignored_name(name: &str) -> bool {
    name.starts_with(".metro") || name == ".git"
}

/// Whether the platform normally resolves paths without case sensitivity.
///
/// Windows and macOS default to case-insensitive filesystems. Linux is
/// case-sensitive, and both names may legitimately coexist there.
pub fn case_insensitive_paths() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Resolve a relative path to the case actually stored on disk.
///
/// Directory listings are cached per directory, so `add -A` over a large
/// repository costs one `read_dir` per directory rather than one per file.
pub struct CaseResolver<'a> {
    root: &'a Path,
    dirs: std::collections::HashMap<String, Vec<(String, String)>>,
}

impl<'a> CaseResolver<'a> {
    pub fn new(root: &'a Path) -> Self {
        Self {
            root,
            dirs: std::collections::HashMap::new(),
        }
    }

    fn entries(&mut self, dir: &str) -> Result<&[(String, String)], CoreError> {
        if !self.dirs.contains_key(dir) {
            let path = if dir.is_empty() {
                self.root.to_path_buf()
            } else {
                self.root.join(dir)
            };
            let mut names = Vec::new();
            match fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = entry?;
                        let name = entry.file_name().into_string().map_err(|name| {
                            CoreError::UnsupportedPathEncoding(name.to_string_lossy().into_owned())
                        })?;
                        names.push((name.clone(), name.to_lowercase()));
                    }
                }
                // A parent component was replaced by a file (or removed):
                // there is no on-disk spelling to resolve.
                Err(error) if is_missing(&error) => {}
                Err(error) => return Err(error.into()),
            }
            self.dirs.insert(dir.to_owned(), names);
        }
        Ok(self.dirs.get(dir).expect("inserted").as_slice())
    }

    /// `None` when a component does not exist (exact or case-variant).
    pub fn resolve(&mut self, relative: &str) -> Result<Option<String>, CoreError> {
        let mut actual = String::new();
        let mut parent = String::new();
        for component in relative.split('/').filter(|part| !part.is_empty()) {
            let folded = component.to_lowercase();
            let entries = self.entries(&parent)?;
            let Some((name, _)) =
                entries
                    .iter()
                    .find(|(name, _)| name == component)
                    .or_else(|| {
                        entries
                            .iter()
                            .find(|(_, folded_name)| *folded_name == folded)
                    })
            else {
                return Ok(None);
            };
            if actual.is_empty() {
                actual.push_str(name);
            } else {
                actual.push('/');
                actual.push_str(name);
            }
            if parent.is_empty() {
                parent.push_str(name);
            } else {
                parent.push('/');
                parent.push_str(name);
            }
        }
        Ok(if actual.is_empty() {
            None
        } else {
            Some(actual)
        })
    }
}

/// Rewrite scanned paths to the index's spelling when they differ only by case.
///
/// On a case-insensitive filesystem `Case.txt` and `case.txt` are the same
/// file, so `status` must not report a deletion plus an untracked file.
pub fn adopt_index_case(files: &mut [(String, WorktreeFile)], index_paths: &BTreeSet<String>) {
    if !case_insensitive_paths() {
        return;
    }
    let exact: BTreeSet<&str> = index_paths.iter().map(String::as_str).collect();
    let folded: std::collections::HashMap<String, &str> = index_paths
        .iter()
        .map(|path| (path.to_lowercase(), path.as_str()))
        .collect();
    let mut used = BTreeSet::new();
    let mut changed = false;
    for (path, _) in files.iter_mut() {
        if exact.contains(path.as_str()) {
            used.insert(path.clone());
            continue;
        }
        if let Some(index_path) = folded.get(&path.to_lowercase()) {
            if used.insert((*index_path).to_owned()) {
                *path = (*index_path).to_owned();
                changed = true;
            }
        }
    }
    if changed {
        files.sort_by(|left, right| left.0.cmp(&right.0));
    }
}

/// Drop index entries that are the same file under a different case.
///
/// `add` on a case-insensitive filesystem stages the on-disk spelling; the old
/// spelling must not survive as a second entry (which would trip the case
/// collision check and make the rename uncommittable).
pub fn drop_case_variants(index: &mut crate::index::Index, files: &[String]) {
    if !case_insensitive_paths() {
        return;
    }
    let exact: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let folded: BTreeSet<String> = files.iter().map(|path| path.to_lowercase()).collect();
    let stale: Vec<String> = index
        .entries()
        .iter()
        .filter(|entry| {
            !exact.contains(entry.path.as_str()) && folded.contains(&entry.path.to_lowercase())
        })
        .map(|entry| entry.path.clone())
        .collect();
    for path in stale {
        index.remove(&path);
    }
}

/// The few metadata fields `status` needs. Keeping this compact instead of
/// `fs::Metadata` avoids copying ~144 bytes per file into the scan vector.
#[derive(Clone, Copy, Debug)]
pub struct WorktreeFile {
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub mode: FileMode,
    pub is_file: bool,
    pub is_symlink: bool,
}

impl WorktreeFile {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        let file_type = metadata.file_type();
        Self {
            size: metadata.len(),
            mtime_ns: metadata.modified().map(system_time_ns).unwrap_or(-1),
            ctime_ns: metadata.created().map(system_time_ns).unwrap_or(-1),
            mode: file_mode(metadata),
            is_file: metadata.is_file(),
            is_symlink: file_type.is_symlink() || is_reparse_point(metadata),
        }
    }
}

fn system_time_ns(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn file_mode(metadata: &fs::Metadata) -> FileMode {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o111 != 0 {
        FileMode::Executable
    } else {
        FileMode::Regular
    }
}

#[cfg(not(unix))]
fn file_mode(_metadata: &fs::Metadata) -> FileMode {
    FileMode::Regular
}

/// Result of walking the worktree once.
pub struct WorktreeScan {
    /// `/`-separated relative paths with their (symlink-following-free) metadata,
    /// sorted by path.
    pub files: Vec<(String, WorktreeFile)>,
    /// `.gitignore` / `.metroignore` rules collected during the walk.
    pub ignore: IgnoreRules,
}

impl WorktreeScan {
    pub fn is_ignored(&self, path: &str, is_dir: bool) -> bool {
        self.ignore.is_ignored(path, is_dir)
    }
}

/// Recursively list files below `root` as `/`-separated relative paths.
pub fn list_files(root: &Path) -> Result<Vec<String>, CoreError> {
    Ok(scan_worktree(root)?
        .files
        .into_iter()
        .map(|(path, _)| path)
        .collect())
}

/// Walk the worktree once, returning file metadata and the traversed
/// directories. `status` uses the metadata instead of statting every index
/// entry a second time.
pub fn scan_worktree(root: &Path) -> Result<WorktreeScan, CoreError> {
    scan_under(root, "")
}

fn scan_under(root: &Path, prefix: &str) -> Result<WorktreeScan, CoreError> {
    let mut scan = WorktreeScan {
        files: Vec::new(),
        ignore: IgnoreRules::default(),
    };
    walk(root, prefix, &mut scan)?;
    scan.files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(scan)
}

/// List files below `root/relative`.
pub fn list_files_under(root: &Path, relative: &str) -> Result<Vec<String>, CoreError> {
    Ok(scan_under(root, relative)?
        .files
        .into_iter()
        .map(|(path, _)| path)
        .collect())
}

/// Result of expanding `add` paths.
pub struct AddScan {
    pub files: Vec<String>,
    /// Symlinks and reparse points that were skipped because metro cannot
    /// represent them yet.
    pub skipped_symlinks: Vec<String>,
}

/// List files below `root/relative` for `add`, applying `.gitignore` and
/// `.metroignore`.
///
/// Ignored files are skipped unless they are already tracked, matching Git's
/// rule that ignore patterns do not hide tracked content. `force` includes
/// ignored untracked files as well, but `.git` and `.metro` are always skipped.
/// Symlinks are skipped and reported; one link must not make the whole
/// directory unaddable.
pub fn list_files_for_add(
    root: &Path,
    relative: &str,
    tracked: &BTreeSet<String>,
    force: bool,
) -> Result<AddScan, CoreError> {
    let mut scan = WorktreeScan {
        files: Vec::new(),
        ignore: IgnoreRules::default(),
    };
    let mut skipped_symlinks = Vec::new();
    load_ancestor_levels(root, relative, true, &mut scan.ignore)?;
    walk_add(
        root,
        relative,
        tracked,
        force,
        &mut scan,
        &mut skipped_symlinks,
    )?;
    scan.files.sort_by(|left, right| left.0.cmp(&right.0));
    skipped_symlinks.sort();
    Ok(AddScan {
        files: scan.files.into_iter().map(|(path, _)| path).collect(),
        skipped_symlinks,
    })
}

/// Whether an explicitly named path is excluded by an ignore file.
pub fn is_path_ignored(root: &Path, relative: &str, is_dir: bool) -> Result<bool, CoreError> {
    let mut rules = IgnoreRules::default();
    load_ancestor_levels(root, relative, is_dir, &mut rules)?;
    Ok(rules.is_ignored(relative, is_dir))
}

/// Whether a directory argument is entirely ignored. Directories that contain
/// tracked files are not treated as ignored; those files still need staging.
pub fn is_dir_ignored(
    root: &Path,
    relative: &str,
    tracked: &BTreeSet<String>,
) -> Result<bool, CoreError> {
    if relative.is_empty() || has_tracked_prefix(tracked, relative) {
        return Ok(false);
    }
    is_path_ignored(root, relative, true)
}

fn load_ancestor_levels(
    root: &Path,
    path: &str,
    is_dir: bool,
    rules: &mut IgnoreRules,
) -> Result<(), CoreError> {
    rules.load_level(root, "")?;
    let parent = if is_dir { path } else { parent_relative(path) };
    let mut directory = String::new();
    for component in parent.split('/').filter(|part| !part.is_empty()) {
        if directory.is_empty() {
            directory.push_str(component);
        } else {
            directory.push('/');
            directory.push_str(component);
        }
        rules.load_level(root, &directory)?;
    }
    Ok(())
}

fn walk_add(
    root: &Path,
    prefix: &str,
    tracked: &BTreeSet<String>,
    force: bool,
    scan: &mut WorktreeScan,
    skipped_symlinks: &mut Vec<String>,
) -> Result<(), CoreError> {
    scan.ignore.load_level(root, prefix)?;
    let directory = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|name| {
            CoreError::UnsupportedPathEncoding(name.to_string_lossy().into_owned())
        })?;
        if is_ignored_name(&name) {
            continue;
        }
        let relative = join_relative(prefix, &name);
        let metadata = entry.metadata()?;
        metro_storage::profile::counters::inc(metro_storage::profile::counters::WORKTREE_STATS);
        if is_reparse_point(&metadata) || metadata.file_type().is_symlink() {
            skipped_symlinks.push(relative);
            continue;
        }
        let file_type = metadata.file_type();
        if file_type.is_dir() {
            if !force
                && !has_tracked_prefix(tracked, &relative)
                && scan.ignore.is_ignored(&relative, true)
            {
                continue;
            }
            walk_add(root, &relative, tracked, force, scan, skipped_symlinks)?;
        } else if file_type.is_file() {
            if !force && !tracked.contains(&relative) && scan.ignore.is_ignored(&relative, false) {
                continue;
            }
            scan.files
                .push((relative, WorktreeFile::from_metadata(&metadata)));
        }
    }
    Ok(())
}

fn join_relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        let mut path = String::with_capacity(prefix.len() + 1 + name.len());
        path.push_str(prefix);
        path.push('/');
        path.push_str(name);
        path
    }
}

fn parent_relative(path: &str) -> &str {
    path.rfind('/').map_or("", |index| &path[..index])
}

fn has_tracked_prefix(tracked: &BTreeSet<String>, dir: &str) -> bool {
    if dir.is_empty() {
        return !tracked.is_empty();
    }
    let mut prefix = String::with_capacity(dir.len() + 1);
    prefix.push_str(dir);
    prefix.push('/');
    tracked
        .range(prefix.clone()..)
        .next()
        .is_some_and(|path| path.starts_with(&prefix))
}

fn walk(root: &Path, prefix: &str, scan: &mut WorktreeScan) -> Result<(), CoreError> {
    scan.ignore.load_level(root, prefix)?;
    let directory = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|name| {
            CoreError::UnsupportedPathEncoding(name.to_string_lossy().into_owned())
        })?;
        if is_ignored_name(&name) {
            continue;
        }
        let relative = if prefix.is_empty() {
            name
        } else {
            let mut path = String::with_capacity(prefix.len() + 1 + name.len());
            path.push_str(prefix);
            path.push('/');
            path.push_str(&name);
            path
        };
        // `DirEntry::metadata` is directory-relative and does not follow
        // symlinks, unlike `fs::symlink_metadata(entry.path())`, which
        // re-resolves the whole path for every file.
        let metadata = entry.metadata()?;
        metro_storage::profile::counters::inc(metro_storage::profile::counters::WORKTREE_STATS);
        if is_reparse_point(&metadata) {
            scan.files
                .push((relative, WorktreeFile::from_metadata(&metadata)));
            continue;
        }
        let file_type = metadata.file_type();
        if file_type.is_dir() {
            walk(root, &relative, scan)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            scan.files
                .push((relative, WorktreeFile::from_metadata(&metadata)));
        }
    }
    Ok(())
}

/// Hash the contents of `path` exactly as a blob object would be hashed,
/// without writing the object.
pub fn hash_file(path: &Path) -> Result<ObjectId, CoreError> {
    let bytes = fs::read(path)?;
    let raw = encode_object(&Object::Blob(Blob::new(bytes)))?;
    Ok(object_id(&raw))
}

/// Normalize a user-supplied path against the repository root.
///
/// Accepts `a/b`, `./a/b`, and nested paths. Rejects absolute paths, `..`,
/// and `.metro*` components.
pub fn normalize_relative(input: &str) -> Result<String, CoreError> {
    let replaced = input.replace('\\', "/");
    if replaced == "." || replaced == "./" {
        return Ok(String::new());
    }
    if replaced.starts_with("//") {
        return Err(CoreError::InvalidPath(input.to_owned()));
    }
    let trimmed = replaced.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return Err(CoreError::InvalidPath(input.to_owned()));
    }
    let mut components = Vec::new();
    for component in trimmed.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(CoreError::InvalidPath(input.to_owned()));
        }
        if is_ignored_name(component) {
            return Err(CoreError::InvalidPath(input.to_owned()));
        }
        metro_domain::validate_component(component)
            .map_err(|_| CoreError::InvalidPath(input.to_owned()))?;
        components.push(component);
    }
    Ok(components.join("/"))
}

/// Detect Windows reparse points (junctions, symlinks, cloud placeholders).
/// On other platforms this is always false.
pub fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

/// Read every file in the working tree. Symlinks and reparse points are
/// rejected so a diff never follows them out of the repository.
pub fn read_all_files(
    root: &Path,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, CoreError> {
    const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
    let mut map = std::collections::BTreeMap::new();
    let mut total = 0u64;
    for path in list_files(root)? {
        let full = safe_worktree_path(root, &path)?;
        let metadata = fs::symlink_metadata(&full)?;
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            return Err(CoreError::SymlinkUnsupported(path));
        }
        if !metadata.is_file() {
            continue;
        }
        total += metadata.len();
        if total > MAX_TOTAL_BYTES {
            return Err(CoreError::DiffTooLarge(format!(
                "working tree exceeds {MAX_TOTAL_BYTES} bytes"
            )));
        }
        map.insert(path, fs::read(&full)?);
    }
    Ok(map)
}

pub fn is_missing(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
        || error.raw_os_error() == Some(20) // ENOTDIR (Unix)
        || error.raw_os_error() == Some(267) // ERROR_DIRECTORY (Windows)
        || error.raw_os_error() == Some(3) // ERROR_PATH_NOT_FOUND (Windows)
}

/// Resolve `relative` under `root` while rejecting any symlink or reparse
/// point in an existing prefix. This prevents checkout/add from walking out of
/// the repository through a replaced directory.
pub fn safe_worktree_path(root: &Path, relative: &str) -> Result<std::path::PathBuf, CoreError> {
    if relative.is_empty() {
        return Ok(root.to_path_buf());
    }
    let mut current = root.to_path_buf();
    for component in relative.split('/') {
        if component.is_empty() {
            return Err(CoreError::InvalidPath(relative.to_owned()));
        }
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() || is_reparse_point(&metadata) => {
                return Err(CoreError::SymlinkUnsupported(relative.to_owned()));
            }
            Ok(_) => {}
            Err(error) if is_missing(&error) => {
                // A missing or non-directory prefix means the rest does not
                // exist either; the final metadata call will decide.
                return Ok(root.join(relative));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(root.join(relative))
}

/// Recursively list `*.tmp` files under a directory (used for metadata temp
/// leftovers in every `.metro` subdirectory).
pub fn list_temp_files(dir: &Path) -> Result<Vec<std::path::PathBuf>, CoreError> {
    let mut out = Vec::new();
    collect_temp_files(dir, &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_temp_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> Result<(), CoreError> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_temp_files(&entry.path(), out)?;
        } else if file_type.is_file() && entry.file_name().to_string_lossy().ends_with(".tmp") {
            out.push(entry.path());
        }
    }
    Ok(())
}

/// List worktree temp files left by an interrupted checkout.
///
/// They use the reserved `.metro-tmp-` prefix, which the walker ignores, so
/// `status` never reports them; only an explicit `fsck --prune-temp` removes
/// them. A plain `*.tmp` in the worktree belongs to the user and is untouched.
pub fn list_worktree_temp_files(root: &Path) -> Result<Vec<PathBuf>, CoreError> {
    let mut out = Vec::new();
    collect_worktree_temp_files(root, &mut out)?;
    out.sort();
    Ok(out)
}

fn collect_worktree_temp_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CoreError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type()?.is_dir() {
            if name == ".metro" {
                continue;
            }
            collect_worktree_temp_files(&entry.path(), out)?;
        } else if name.starts_with(metro_vrw::WORKTREE_TEMP_PREFIX) {
            out.push(entry.path());
        }
    }
    Ok(())
}

/// Read blob bytes from a file, returning `None` when the file is gone.
pub fn file_bytes_if_present(path: &Path) -> Result<Option<Vec<u8>>, CoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_simple_paths() {
        assert_eq!(normalize_relative("a.txt").unwrap(), "a.txt");
        assert_eq!(normalize_relative("./a/b.txt").unwrap(), "a/b.txt");
        assert_eq!(normalize_relative("a\\b.txt").unwrap(), "a/b.txt");
    }

    #[test]
    fn rejects_unsafe_paths() {
        for value in [
            "",
            "/a",
            "//server/share/a",
            "C:/a",
            "../a",
            "a/../b",
            ".metro",
            ".metro/x",
            "a//b",
            "CON",
            "a/NUL.txt",
            "a/b.",
            "a/b ",
        ] {
            assert!(
                normalize_relative(value).is_err(),
                "{value} should be rejected"
            );
        }
    }
}
