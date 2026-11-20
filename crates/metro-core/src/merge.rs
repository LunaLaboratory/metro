//! 3-way merge engine (v0.3, D11).
//!
//! Scope: text files only, no rename detection, Git-compatible conflict markers.
//! The engine is independent of the repository/CLI so `pull` can reuse it later.
//!
//! ```text
//! MergeEngine
//! ├── find_merge_base()   (repository::merge_base)
//! ├── merge_trees()
//! ├── merge_text()
//! └── MergeTrees { files, mounts, conflicts }
//! ```

use std::collections::BTreeMap;

use metro_domain::{FileMode, Object, ObjectId};
use metro_storage::ObjectStore;

use crate::error::CoreError;
use crate::index::IndexEntry;
use crate::tree::flatten_tree_with_mounts;

/// Files larger than this are treated as binary conflicts (no text merge).
const MAX_TEXT_MERGE_BYTES: usize = 8 * 1024 * 1024;
/// Bytes inspected when guessing whether a file is binary.
const BINARY_SNIFF_BYTES: usize = 8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileValue {
    pub mode: FileMode,
    pub id: ObjectId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    Content,
    Binary,
    AddAdd,
    DeleteModify,
    Mount,
    TooLarge,
}

impl ConflictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Content => "content",
            Self::Binary => "binary",
            Self::AddAdd => "add/add",
            Self::DeleteModify => "delete/modify",
            Self::Mount => "mount",
            Self::TooLarge => "too-large",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeConflict {
    pub path: String,
    pub kind: ConflictKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeTrees {
    pub files: BTreeMap<String, FileValue>,
    pub mounts: BTreeMap<String, ObjectId>,
    pub conflicts: Vec<MergeConflict>,
}

impl MergeTrees {
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }
}

/// Result of a text merge: file bytes plus whether markers were inserted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedText {
    pub bytes: Vec<u8>,
    pub conflict: bool,
}

struct Side {
    files: BTreeMap<String, FileValue>,
    mounts: BTreeMap<String, ObjectId>,
}

fn flatten(store: &ObjectStore, tree: ObjectId) -> Result<Side, CoreError> {
    let (entries, mounts) = flatten_tree_with_mounts(store, tree)?;
    let files = entries
        .into_iter()
        .map(|entry| {
            (
                entry.path,
                FileValue {
                    mode: entry.mode,
                    id: entry.blob_id,
                },
            )
        })
        .collect();
    Ok(Side {
        files,
        mounts: mounts
            .into_iter()
            .map(|mount| (mount.path, mount.head))
            .collect(),
    })
}

/// Merge three trees. `base` may be absent for unrelated histories (then every
/// differing file is an add/add conflict).
pub fn merge_trees(
    store: &ObjectStore,
    base: Option<ObjectId>,
    ours: ObjectId,
    theirs: ObjectId,
    ours_label: &str,
    theirs_label: &str,
) -> Result<MergeTrees, CoreError> {
    merge_trees_with(store, store, base, ours, theirs, ours_label, theirs_label)
}

/// `merge_trees` with an explicit object writer (V2c: VRW).
pub fn merge_trees_with<W: crate::tree::ObjectWriter + ?Sized>(
    store: &ObjectStore,
    writer: &W,
    base: Option<ObjectId>,
    ours: ObjectId,
    theirs: ObjectId,
    ours_label: &str,
    theirs_label: &str,
) -> Result<MergeTrees, CoreError> {
    let base = match base {
        Some(tree) => flatten(store, tree)?,
        None => Side {
            files: BTreeMap::new(),
            mounts: BTreeMap::new(),
        },
    };
    let ours = flatten(store, ours)?;
    let theirs = flatten(store, theirs)?;
    let mut result = MergeTrees::default();

    // Mounts are opaque here: 3-way compare, never text-merge.
    for path in base
        .mounts
        .keys()
        .chain(ours.mounts.keys())
        .chain(theirs.mounts.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let base_value = base.mounts.get(path);
        let ours_value = ours.mounts.get(path);
        let theirs_value = theirs.mounts.get(path);
        match merge_value(base_value, ours_value, theirs_value) {
            Some(value) => {
                if let Some(value) = value {
                    result.mounts.insert(path.clone(), value);
                }
            }
            None => {
                result.conflicts.push(MergeConflict {
                    path: path.clone(),
                    kind: ConflictKind::Mount,
                });
                if let Some(value) = ours_value.or(theirs_value) {
                    result.mounts.insert(path.clone(), *value);
                }
            }
        }
    }

    let mut paths = std::collections::BTreeSet::new();
    paths.extend(base.files.keys().cloned());
    paths.extend(ours.files.keys().cloned());
    paths.extend(theirs.files.keys().cloned());
    for path in paths {
        let base_value = base.files.get(&path);
        let ours_value = ours.files.get(&path);
        let theirs_value = theirs.files.get(&path);
        if let Some(value) = merge_value(base_value, ours_value, theirs_value) {
            if let Some(value) = value {
                result.files.insert(path, value);
            }
            continue;
        }
        let kind = if base_value.is_some() && (ours_value.is_none() || theirs_value.is_none()) {
            ConflictKind::DeleteModify
        } else if base_value.is_none() {
            ConflictKind::AddAdd
        } else {
            ConflictKind::Content
        };
        // Keep the current side in the result so nothing is lost from the
        // worktree; a delete/modify conflict keeps whichever side exists.
        let kept = match (ours_value, theirs_value) {
            (Some(value), _) => *value,
            (None, Some(value)) => *value,
            (None, None) => continue,
        };
        result.conflicts.push(MergeConflict {
            path: path.clone(),
            kind,
        });
        if kind == ConflictKind::Content || kind == ConflictKind::AddAdd {
            match merged_file(
                store,
                writer,
                &path,
                base_value,
                kept,
                theirs_value,
                ours_label,
                theirs_label,
            ) {
                Ok(Some(value)) => {
                    result.files.insert(path, value);
                }
                Ok(None) => {
                    result.conflicts.last_mut().expect("just pushed").kind = ConflictKind::Binary;
                    result.files.insert(path, kept);
                }
                Err(error) => return Err(error),
            }
        } else {
            result.files.insert(path, kept);
        }
    }
    Ok(result)
}

/// Try a text merge. Returns `None` when the content must stay a binary
/// conflict (non-UTF-8, NUL bytes, or too large).
#[allow(clippy::too_many_arguments)]
fn merged_file<W: crate::tree::ObjectWriter + ?Sized>(
    store: &ObjectStore,
    writer: &W,
    path: &str,
    base: Option<&FileValue>,
    ours: FileValue,
    theirs: Option<&FileValue>,
    ours_label: &str,
    theirs_label: &str,
) -> Result<Option<FileValue>, CoreError> {
    let Some(theirs) = theirs else {
        return Ok(Some(ours));
    };
    if ours.id == theirs.id {
        return Ok(Some(ours));
    }
    if let Some(base) = base {
        if base.id == ours.id || base.id == theirs.id {
            // Not a content conflict (mode-only); leave the caller's choice.
            return Ok(Some(ours));
        }
    }
    let base_bytes = match base {
        Some(value) => read_bytes(store, value.id)?,
        None => Vec::new(),
    };
    let ours_bytes = read_bytes(store, ours.id)?;
    let theirs_bytes = read_bytes(store, theirs.id)?;
    if is_binary(&base_bytes) || is_binary(&ours_bytes) || is_binary(&theirs_bytes) {
        return Ok(None);
    }
    if base_bytes.len() > MAX_TEXT_MERGE_BYTES
        || ours_bytes.len() > MAX_TEXT_MERGE_BYTES
        || theirs_bytes.len() > MAX_TEXT_MERGE_BYTES
    {
        return Ok(None);
    }
    let merged = merge_text_bytes(
        &base_bytes,
        &ours_bytes,
        &theirs_bytes,
        ours_label,
        theirs_label,
    )?;
    check_path(path)?;
    let blob = Object::Blob(metro_domain::Blob::new(merged.bytes));
    let id = writer.write_object(&blob)?;
    let mode = merge_mode(base.map(|value| value.mode), ours.mode, theirs.mode);
    Ok(Some(FileValue { mode, id }))
}

/// Resolve a mode 3-way; on conflict keep ours (the content merge keeps the
/// file and the conflict is reported by the caller).
fn merge_mode(base: Option<FileMode>, ours: FileMode, theirs: FileMode) -> FileMode {
    if ours == theirs {
        return ours;
    }
    match base {
        Some(base) if base == ours => theirs,
        Some(base) if base == theirs => ours,
        _ => ours,
    }
}

fn read_bytes(store: &ObjectStore, id: ObjectId) -> Result<Vec<u8>, CoreError> {
    match store.read(id)? {
        Object::Blob(blob) => Ok(blob.into_bytes()),
        Object::ChunkList(list) => crate::chunk::assemble(store, &list),
        other => Err(CoreError::CorruptRef(format!(
            "expected blob or chunk list, got {:?}: {id}",
            other.object_type()
        ))),
    }
}

fn is_binary(bytes: &[u8]) -> bool {
    if bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0) {
        return true;
    }
    std::str::from_utf8(bytes).is_err()
}

fn check_path(path: &str) -> Result<(), CoreError> {
    if path.is_empty() || path.contains('\0') {
        return Err(CoreError::InvalidPath(path.to_owned()));
    }
    Ok(())
}

/// 3-way merge of two files with a common base (Git-compatible markers).
pub fn merge_text_bytes(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    ours_label: &str,
    theirs_label: &str,
) -> Result<MergedText, CoreError> {
    if is_binary(base) || is_binary(ours) || is_binary(theirs) {
        return Ok(MergedText {
            bytes: ours.to_vec(),
            conflict: true,
        });
    }
    let base_lines = split_lines(base);
    let ours_lines = split_lines(ours);
    let theirs_lines = split_lines(theirs);
    let (ness, conflict) = merge_lines(
        &base_lines,
        &ours_lines,
        &theirs_lines,
        ours_label,
        theirs_label,
    );
    Ok(MergedText {
        bytes: ness.concat().into_bytes(),
        conflict,
    })
}

fn split_lines(bytes: &[u8]) -> Vec<String> {
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    text.split_inclusive('\n').map(str::to_owned).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hunk {
    base_start: usize,
    base_end: usize,
    lines: Vec<String>,
}

fn diff_hunks(base: &[String], other: &[String]) -> Vec<Hunk> {
    let base_refs: Vec<&str> = base.iter().map(String::as_str).collect();
    let other_refs: Vec<&str> = other.iter().map(String::as_str).collect();
    let matches = lcs_matches(&base_refs, &other_refs);
    let mut hunks = Vec::new();
    let mut base_pos = 0usize;
    let mut other_pos = 0usize;
    for (base_match, other_match) in matches
        .into_iter()
        .chain(std::iter::once((base.len(), other.len())))
    {
        if base_match > base_pos || other_match > other_pos {
            hunks.push(Hunk {
                base_start: base_pos,
                base_end: base_match,
                lines: other[other_pos..other_match].to_vec(),
            });
        }
        base_pos = base_match + 1;
        other_pos = other_match + 1;
    }
    hunks
}

/// Match pairs `(base_index, other_index)` of a longest common subsequence
/// (Myers' O(ND) algorithm with an explicit trace).
fn lcs_matches(base: &[&str], other: &[&str]) -> Vec<(usize, usize)> {
    let n = base.len() as isize;
    let m = other.len() as isize;
    if n == 0 || m == 0 {
        return Vec::new();
    }
    let max = (n + m) as usize;
    let offset = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 2];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut final_d = 0usize;
    'outer: for d in 0..=max as isize {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let index = (offset + k) as usize;
            let mut x = if k == -d || (k != d && v[index - 1] < v[index + 1]) {
                v[index + 1]
            } else {
                v[index - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && base[x as usize] == other[y as usize] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x >= n && y >= m {
                final_d = d as usize;
                break 'outer;
            }
            k += 2;
        }
    }
    let mut matches = Vec::new();
    let mut x = n;
    let mut y = m;
    for d in (0..=final_d as isize).rev() {
        let snapshot = &trace[d as usize];
        let k = x - y;
        let prev_k = if k == -d
            || (k != d && snapshot[(offset + k - 1) as usize] < snapshot[(offset + k + 1) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = snapshot[(offset + prev_k) as usize];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            matches.push((x as usize, y as usize));
        }
        x = prev_x;
        y = prev_y;
    }
    matches.reverse();
    matches
}

fn overlaps(left: &Hunk, right: &Hunk) -> bool {
    let left_empty = left.base_start == left.base_end;
    let right_empty = right.base_start == right.base_end;
    if left_empty && right_empty {
        return left.base_start == right.base_start;
    }
    if left_empty {
        return right.base_start < left.base_start && left.base_start < right.base_end;
    }
    if right_empty {
        return left.base_start < right.base_start && right.base_start < left.base_end;
    }
    left.base_start < right.base_end && right.base_start < left.base_end
}

fn apply_group(base: &[String], hunks: &[Hunk], start: usize, end: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = start;
    for hunk in hunks {
        if hunk.base_start < start || hunk.base_end > end {
            continue;
        }
        out.extend(base[cursor..hunk.base_start].iter().cloned());
        out.extend(hunk.lines.iter().cloned());
        cursor = hunk.base_end;
    }
    out.extend(base[cursor..end].iter().cloned());
    out
}

fn merge_lines(
    base: &[String],
    ours: &[String],
    theirs: &[String],
    ours_label: &str,
    theirs_label: &str,
) -> (Vec<String>, bool) {
    let ours_hunks = diff_hunks(base, ours);
    let theirs_hunks = diff_hunks(base, theirs);
    let mut out = Vec::new();
    let mut conflicts = false;
    let (mut i, mut j, mut cursor) = (0usize, 0usize, 0usize);

    loop {
        let ours_next = ours_hunks.get(i);
        let theirs_next = theirs_hunks.get(j);
        match (ours_next, theirs_next) {
            (None, None) => break,
            (Some(ours_hunk), Some(theirs_hunk)) if overlaps(ours_hunk, theirs_hunk) => {
                let mut group_start = ours_hunk.base_start.min(theirs_hunk.base_start);
                let mut group_end = ours_hunk.base_end.max(theirs_hunk.base_end);
                let mut next_i = i;
                let mut next_j = j;
                loop {
                    let mut extended = false;
                    while let Some(hunk) = ours_hunks.get(next_i) {
                        if hunk.base_start < group_end
                            || (hunk.base_start == hunk.base_end
                                && hunk.base_start == group_end
                                && group_end == group_start)
                        {
                            group_start = group_start.min(hunk.base_start);
                            group_end = group_end.max(hunk.base_end);
                            next_i += 1;
                            extended = true;
                        } else {
                            break;
                        }
                    }
                    while let Some(hunk) = theirs_hunks.get(next_j) {
                        if hunk.base_start < group_end
                            || (hunk.base_start == hunk.base_end
                                && hunk.base_start == group_end
                                && group_end == group_start)
                        {
                            group_start = group_start.min(hunk.base_start);
                            group_end = group_end.max(hunk.base_end);
                            next_j += 1;
                            extended = true;
                        } else {
                            break;
                        }
                    }
                    if !extended {
                        break;
                    }
                }
                out.extend(base[cursor..group_start].iter().cloned());
                let ours_text = apply_group(base, &ours_hunks[i..next_i], group_start, group_end);
                let theirs_text =
                    apply_group(base, &theirs_hunks[j..next_j], group_start, group_end);
                if ours_text == theirs_text {
                    out.extend(ours_text);
                } else {
                    conflicts = true;
                    push_markers(&mut out, ours_label, &ours_text, theirs_label, &theirs_text);
                }
                cursor = group_end;
                i = next_i;
                j = next_j;
            }
            (Some(ours_hunk), next_theirs)
                if next_theirs
                    .map(|theirs_hunk| ours_hunk.base_end <= theirs_hunk.base_start)
                    .unwrap_or(true) =>
            {
                out.extend(base[cursor..ours_hunk.base_start].iter().cloned());
                out.extend(ours_hunk.lines.iter().cloned());
                cursor = ours_hunk.base_end;
                i += 1;
            }
            (_, Some(theirs_hunk)) => {
                out.extend(base[cursor..theirs_hunk.base_start].iter().cloned());
                out.extend(theirs_hunk.lines.iter().cloned());
                cursor = theirs_hunk.base_end;
                j += 1;
            }
            (Some(ours_hunk), None) => {
                out.extend(base[cursor..ours_hunk.base_start].iter().cloned());
                out.extend(ours_hunk.lines.iter().cloned());
                cursor = ours_hunk.base_end;
                i += 1;
            }
        }
    }
    out.extend(base[cursor..].iter().cloned());
    (out, conflicts)
}

fn push_markers(
    out: &mut Vec<String>,
    ours_label: &str,
    ours: &[String],
    theirs_label: &str,
    theirs: &[String],
) {
    out.push(format!("<<<<<<< {ours_label}\n"));
    push_body(out, ours);
    out.push("=======\n".to_owned());
    push_body(out, theirs);
    out.push(format!(">>>>>>> {theirs_label}\n"));
}

fn push_body(out: &mut Vec<String>, lines: &[String]) {
    if let Some(last) = lines.last() {
        if !last.ends_with('\n') {
            out.extend(lines[..lines.len() - 1].iter().cloned());
            out.push(format!("{last}\n"));
            return;
        }
    }
    out.extend(lines.iter().cloned());
}

/// Build index entries from a merged tree (stat fields are filled by checkout).
pub fn merged_entries(
    store: &ObjectStore,
    merged: &MergeTrees,
) -> Result<Vec<IndexEntry>, CoreError> {
    let mut entries = Vec::with_capacity(merged.files.len());
    for (path, value) in &merged.files {
        let flags = match store.object_type(value.id)? {
            metro_domain::ObjectType::ChunkList => 1,
            _ => 0,
        };
        entries.push(IndexEntry::new(
            path.clone(),
            value.mode,
            value.id,
            0,
            0,
            0,
            [0; 24],
            flags,
        )?);
    }
    Ok(entries)
}

/// Mount heads for `write_tree_with_limits`.
pub fn merged_mounts(merged: &MergeTrees) -> Vec<crate::tree::MountEntry> {
    merged
        .mounts
        .iter()
        .map(|(path, head)| crate::tree::MountEntry {
            path: path.clone(),
            head: *head,
        })
        .collect()
}

/// 3-way compare: `Some(Some(v))` = take v, `Some(None)` = delete, `None` =
/// conflict.
fn merge_value<T: Clone + Eq>(
    base: Option<&T>,
    ours: Option<&T>,
    theirs: Option<&T>,
) -> Option<Option<T>> {
    if ours == theirs {
        return Some(ours.cloned());
    }
    if ours == base {
        return Some(theirs.cloned());
    }
    if theirs == base {
        return Some(ours.cloned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merge(base: &str, ours: &str, theirs: &str) -> (String, bool) {
        let merged = merge_text_bytes(
            base.as_bytes(),
            ours.as_bytes(),
            theirs.as_bytes(),
            "HEAD",
            "theirs",
        )
        .unwrap();
        (String::from_utf8(merged.bytes).unwrap(), merged.conflict)
    }

    #[test]
    fn merges_changes_at_different_places() {
        let (text, conflict) = merge("a\nb\nc\n", "A\nb\nc\n", "a\nb\nC\n");
        assert!(!conflict);
        assert_eq!(text, "A\nb\nC\n");
    }

    #[test]
    fn merges_identical_changes() {
        let (text, conflict) = merge("a\nb\n", "a\nB\n", "a\nB\n");
        assert!(!conflict);
        assert_eq!(text, "a\nB\n");
    }

    #[test]
    fn conflicts_on_the_same_line() {
        let (text, conflict) = merge("a\nb\nc\n", "a\nours\nc\n", "a\ntheirs\nc\n");
        assert!(conflict);
        assert!(text.contains("<<<<<<< HEAD\n"), "{text}");
        assert!(text.contains("ours\n=======\ntheirs\n"), "{text}");
        assert!(text.contains(">>>>>>> theirs\n"), "{text}");
    }

    #[test]
    fn merges_insertions_at_different_places() {
        let (text, conflict) = merge("a\nb\n", "x\na\nb\n", "a\nb\ny\n");
        assert!(!conflict);
        assert_eq!(text, "x\na\nb\ny\n");
    }

    #[test]
    fn conflicts_on_insertions_at_the_same_place() {
        let (text, conflict) = merge("a\n", "x\na\n", "y\na\n");
        assert!(conflict);
        assert!(text.starts_with("<<<<<<< HEAD\nx\n=======\ny\n"), "{text}");
    }

    #[test]
    fn deletion_on_one_side_wins_if_the_other_side_did_not_change() {
        let (text, conflict) = merge("a\nb\n", "a\n", "a\nb\n");
        assert!(!conflict);
        assert_eq!(text, "a\n");
    }

    #[test]
    fn both_deleting_is_clean() {
        let (text, conflict) = merge("a\nb\n", "a\n", "a\n");
        assert!(!conflict);
        assert_eq!(text, "a\n");
    }

    #[test]
    fn binary_content_conflicts_without_markers() {
        let base = b"a\0b";
        let ours = b"a\0ours";
        let theirs = b"a\0theirs";
        let merged = merge_text_bytes(base, ours, theirs, "HEAD", "theirs").unwrap();
        assert!(merged.conflict);
        assert_eq!(merged.bytes, ours.to_vec());
    }

    #[test]
    fn adds_trailing_newlines_around_markers() {
        let (text, conflict) = merge("a", "ours", "theirs");
        assert!(conflict);
        assert!(text.contains("<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> theirs\n"));
    }

    #[test]
    fn computes_a_deterministic_lcs() {
        let base: Vec<&str> = vec!["a", "b", "c", "d"];
        let other: Vec<&str> = vec!["a", "x", "c", "d"];
        let matches = lcs_matches(&base, &other);
        assert_eq!(matches, vec![(0, 0), (2, 2), (3, 3)]);
    }

    #[test]
    fn three_way_value_resolution() {
        // add/add different = conflict
        assert_eq!(merge_value::<u8>(None, Some(&1), Some(&2)), None);
        // one side changed = take it
        assert_eq!(merge_value(Some(&1), Some(&1), Some(&2)), Some(Some(2)));
        // delete vs unchanged = delete
        assert_eq!(merge_value(Some(&1), None, Some(&1)), Some(None));
    }
}
