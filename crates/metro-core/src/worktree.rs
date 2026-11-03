//! Working-tree scanning helpers.
//!
//! These functions never delete or modify files. They only enumerate and hash
//! what is on disk so `status`, `add`, and `checkout` can make decisions.

use std::fs;
use std::path::Path;

use metro_domain::{Blob, Object, ObjectId};
use metro_format::{encode_object, object_id};

use crate::error::CoreError;

/// Names that are never part of the tree. `FORMAT.md` forbids entry names
/// starting with `.metro`, so skipping them here is consistent.
pub fn is_ignored_name(name: &str) -> bool {
    name.starts_with(".metro")
}

/// Recursively list files below `root` as `/`-separated relative paths.
pub fn list_files(root: &Path) -> Result<Vec<String>, CoreError> {
    let mut out = Vec::new();
    walk(root, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// List files below `root/relative`.
pub fn list_files_under(root: &Path, relative: &str) -> Result<Vec<String>, CoreError> {
    let mut out = Vec::new();
    walk(root, relative, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk(root: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), CoreError> {
    let directory = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_ignored_name(&name) {
            continue;
        }
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            walk(root, &relative, out)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            out.push(relative);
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
        components.push(component);
    }
    Ok(components.join("/"))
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
        for value in ["", "/a", "../a", "a/../b", ".metro", ".metro/x", "a//b"] {
            assert!(
                normalize_relative(value).is_err(),
                "{value} should be rejected"
            );
        }
    }
}
