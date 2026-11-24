//! MetroAPI v1 read-only method dispatch.
//!
//! This module implements the method layer defined by `docs/METRO-API.md`:
//! parameter validation, revision resolution, pagination cursors, result-size
//! checks and `worktree.read`. The Timetable transport (JSONL, ids, lifecycle,
//! permissions) lives outside this module; the session layer owns it.
//!
//! The API is strictly read-only. Results never expose `.metro` internals,
//! keys, trust, audit, locks or raw store paths.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::time::{SystemTime, UNIX_EPOCH};

use metro_domain::{Commit, LineId, Object, ObjectId};
use metro_storage::StorageError;
use serde_json::{json, Map, Value};

use crate::diff::{unified_diff, DiffOutput, DEFAULT_CONTEXT};
use crate::error::CoreError;
use crate::repository::{ChangeKind, Repository};
use crate::worktree;

/// Maximum serialized result size (MetroAPI v1, `docs/METRO-API.md` §6).
const MAX_RESULT_BYTES: usize = 1024 * 1024;
/// `repo.diff` body limit before the JSON envelope is added.
const MAX_DIFF_BYTES: usize = 700 * 1024;
/// Upper bound on a full diff retained for `repo.diff_page` (M-4).
const MAX_DIFF_TOTAL_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_DIFF_PAGE_BYTES: u64 = 64 * 1024;
const MAX_DIFF_PAGE_BYTES: u64 = 512 * 1024;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
const DEFAULT_READ_BYTES: u64 = 65_536;
const MAX_READ_BYTES: u64 = 716_800;
const MAX_CONTEXT: usize = 20;
/// Upper bound on retained cursor snapshots. Evicted cursors become stale.
const MAX_SNAPSHOTS: usize = 128;
const CURSOR_PREFIX: &str = "m1";

/// A MetroAPI method error.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiError {
    /// One of the v1 error codes (`docs/METRO-API.md` §5).
    pub code: &'static str,
    /// Diagnostic text; never contains internal paths or secrets.
    pub message: String,
    /// Optional structured detail; never contains internals.
    pub data: Option<Value>,
}

impl ApiError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn method_not_found() -> Self {
        Self::new("METHOD_NOT_FOUND", "The requested method is not defined.")
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self::new("INVALID_PARAMS", message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    fn resource_exhausted(message: impl Into<String>) -> Self {
        Self::new("RESOURCE_EXHAUSTED", message)
    }

    fn stale_cursor() -> Self {
        Self::new("STALE_CURSOR", "The cursor can no longer be continued.")
    }

    fn internal() -> Self {
        Self::new("INTERNAL_ERROR", "The repository could not be read.")
    }
}

/// Read-only MetroAPI dispatcher over one repository handle.
pub struct AddonApi<'a> {
    repo: &'a Repository,
    snapshots: HashMap<String, Snapshot>,
    token_counter: u64,
}

impl<'a> AddonApi<'a> {
    pub fn new(repo: &'a Repository) -> Self {
        Self {
            repo,
            snapshots: HashMap::new(),
            token_counter: 0,
        }
    }

    /// Dispatch a MetroAPI v1 method.
    ///
    /// `params` is untrusted input. Every successful result is a JSON object
    /// whose compact serialization is at most 1 MiB.
    pub fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, ApiError> {
        let known = matches!(
            method,
            "repo.head"
                | "repo.log"
                | "repo.show"
                | "repo.blob"
                | "repo.status"
                | "repo.diff"
                | "repo.diff_page"
                | "repo.tags"
                | "repo.lines"
                | "worktree.read"
        );
        if !known {
            return Err(ApiError::method_not_found());
        }
        let map = params
            .as_object()
            .ok_or_else(|| ApiError::invalid_params("`params` must be a JSON object."))?;

        let result = match method {
            "repo.head" => self.repo_head(map)?,
            "repo.log" => self.repo_log(map)?,
            "repo.show" => self.repo_show(map)?,
            "repo.blob" => self.repo_blob(map)?,
            "repo.status" => self.repo_status(map)?,
            "repo.diff" => self.repo_diff(map)?,
            "repo.diff_page" => self.repo_diff_page(map)?,
            "repo.tags" => self.repo_tags(map)?,
            "repo.lines" => self.repo_lines(map)?,
            "worktree.read" => self.worktree_read(map)?,
            _ => return Err(ApiError::method_not_found()),
        };

        if !result.is_object() {
            return Err(ApiError::internal());
        }
        let encoded = serde_json::to_vec(&result).map_err(|_| ApiError::internal())?;
        if encoded.len() > MAX_RESULT_BYTES {
            return Err(ApiError::resource_exhausted(
                "The result exceeds the 1 MiB MetroAPI limit.",
            ));
        }
        Ok(result)
    }

    // ------------------------------------------------------------ repo.head

    fn repo_head(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &[])?;
        let head = self.repo.head().map_err(map_core)?;
        let (_, line) = self.current_line()?;
        Ok(json!({
            "head": zero_to_none(head),
            "line": line,
        }))
    }

    // ------------------------------------------------------------- repo.log

    fn repo_log(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["line", "limit", "cursor"])?;
        let limit = limit_param(params)?;
        let line_param = opt_string(params, "line")?;
        let cursor = cursor_param(params)?;
        let repo = self.repo;

        let (token, offset) = match cursor {
            Some(raw) => {
                let (token, offset) = parse_cursor(raw, "log")?;
                let snapshot = match self.snapshots.get(&token) {
                    Some(Snapshot::Log(snapshot)) => snapshot,
                    _ => return Err(ApiError::stale_cursor()),
                };
                if let Some(requested) = line_param {
                    if requested != snapshot.line {
                        return Err(ApiError::invalid_params(
                            "The cursor belongs to a different line.",
                        ));
                    }
                }
                (token, offset)
            }
            None => {
                let (line_id, line_name) = self.resolve_line_name(line_param)?;
                let head = repo.line_head(line_id).map_err(map_core)?;
                let snapshot = LogSnapshot {
                    line: line_name,
                    items: Vec::new(),
                    next: if head.is_zero() { None } else { Some(head) },
                };
                (self.insert_snapshot(Snapshot::Log(snapshot)), 0)
            }
        };

        let snapshot = match self.snapshots.get_mut(&token) {
            Some(Snapshot::Log(snapshot)) => snapshot,
            _ => return Err(ApiError::stale_cursor()),
        };
        let target = offset.saturating_add(limit);
        snapshot.load(repo, target)?;
        let total = snapshot.items.len();
        if offset > total {
            return Err(ApiError::stale_cursor());
        }
        let end = target.min(total);
        let items: Vec<Value> = snapshot.items[offset..end]
            .iter()
            .map(|item| {
                json!({
                    "id": item.id.to_string(),
                    "message": item.message,
                    "author": item.author,
                    "timestamp": item.timestamp,
                    "parents": item.parents.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    "line": snapshot.line,
                })
            })
            .collect();
        let next_cursor = if end < total || snapshot.next.is_some() {
            Some(make_cursor("log", &token, end))
        } else {
            None
        };
        Ok(json!({ "items": items, "next_cursor": next_cursor }))
    }

    // ------------------------------------------------------------ repo.show

    fn repo_show(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["revision"])?;
        let revision = required_string(params, "revision")?;
        let id = self.resolve_commit(revision)?;
        let commit = self.load_commit(id)?;
        Ok(commit_json(&commit, id))
    }

    // ------------------------------------------------------------ repo.blob

    /// Read a file at a commit (v2, M-3), with the same paging as
    /// `worktree.read`.
    fn repo_blob(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["revision", "path", "offset", "max_bytes"])?;
        let revision = required_string(params, "revision")?;
        let raw_path = required_string(params, "path")?;
        let id = self.resolve_commit(revision)?;
        let commit = self.load_commit(id)?;
        let normalized = worktree::normalize_relative(raw_path).map_err(map_core)?;
        if normalized.is_empty() {
            return Err(ApiError::invalid_params(
                "`path` must name a file inside the tree.",
            ));
        }
        let entries = self.repo.tree_entries(commit.tree()).map_err(map_core)?;
        let entry = entries
            .iter()
            .find(|entry| entry.path == normalized)
            .ok_or_else(|| ApiError::not_found("The requested path was not found."))?;
        let bytes = self.repo.blob_bytes(entry.blob_id).map_err(map_core)?;
        let total = bytes.len() as u64;
        let offset = opt_u64(params, "offset")?.unwrap_or(0);
        let max_bytes = match opt_u64(params, "max_bytes")? {
            None => DEFAULT_READ_BYTES,
            Some(value) if (1..=MAX_READ_BYTES).contains(&value) => value,
            Some(_) => {
                return Err(ApiError::invalid_params(format!(
                    "`max_bytes` must be between 1 and {MAX_READ_BYTES}."
                )))
            }
        };
        if offset > total {
            return Err(ApiError::invalid_params(
                "`offset` must not be greater than the blob size.",
            ));
        }
        let wanted = max_bytes.min(total - offset) as usize;
        let start = offset as usize;
        let data = &bytes[start..start + wanted];
        let truncated = offset + (wanted as u64) < total;
        Ok(json!({
            "revision": id.to_string(),
            "path": normalized,
            "blob": entry.blob_id.to_string(),
            "offset": offset,
            "data": base64_encode(data),
            "bytes_read": wanted,
            "total_bytes": total,
            "truncated": truncated,
        }))
    }

    // ---------------------------------------------------------- repo.status

    fn repo_status(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["limit", "cursor"])?;
        let limit = limit_param(params)?;
        let cursor = cursor_param(params)?;

        let (token, offset) = match cursor {
            Some(raw) => {
                let (token, offset) = parse_cursor(raw, "status")?;
                match self.snapshots.get(&token) {
                    Some(Snapshot::Status(snapshot)) => {
                        if snapshot.generation != status_generation(self.repo)? {
                            return Err(ApiError::stale_cursor());
                        }
                    }
                    _ => return Err(ApiError::stale_cursor()),
                }
                (token, offset)
            }
            None => {
                let snapshot = build_status(self.repo)?;
                (self.insert_snapshot(Snapshot::Status(snapshot)), 0)
            }
        };

        let snapshot = match self.snapshots.get(&token) {
            Some(Snapshot::Status(snapshot)) => snapshot,
            _ => return Err(ApiError::stale_cursor()),
        };
        let total = snapshot.items.len();
        if offset > total {
            return Err(ApiError::stale_cursor());
        }
        let end = offset.saturating_add(limit).min(total);
        let items: Vec<Value> = snapshot.items[offset..end]
            .iter()
            .map(status_entry_json)
            .collect();
        let next_cursor = if end < total {
            Some(make_cursor("status", &token, end))
        } else {
            None
        };
        Ok(json!({
            "line": snapshot.line,
            "head": snapshot.head,
            "clean": snapshot.clean,
            "items": items,
            "next_cursor": next_cursor,
        }))
    }

    // ------------------------------------------------------------ repo.diff

    fn repo_diff(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["base", "target", "to", "path", "context"])?;
        let (base, target, context, path_filter, to) = diff_params(params)?;
        let diff = self.build_diff(
            &base,
            target,
            context,
            path_filter.as_deref(),
            to.as_deref(),
            MAX_DIFF_BYTES,
        )?;
        Ok(json!({ "format": "unified", "diff": diff }))
    }

    /// Paged unified diff (v2, M-4).
    ///
    /// The first call builds and snapshots the diff; later calls slice the
    /// snapshot by byte offset. `repo.diff` keeps its 700 KiB hard limit.
    fn repo_diff_page(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(
            params,
            &[
                "base",
                "target",
                "to",
                "path",
                "context",
                "max_bytes",
                "cursor",
            ],
        )?;
        let max_bytes = match opt_u64(params, "max_bytes")? {
            None => DEFAULT_DIFF_PAGE_BYTES as usize,
            Some(value) if (1..=MAX_DIFF_PAGE_BYTES).contains(&value) => value as usize,
            Some(_) => {
                return Err(ApiError::invalid_params(format!(
                    "`max_bytes` must be between 1 and {MAX_DIFF_PAGE_BYTES}."
                )))
            }
        };
        let cursor = cursor_param(params)?;
        let (token, offset) = match cursor {
            Some(raw) => {
                let (token, offset) = parse_cursor(raw, "diff")?;
                let generation = status_generation(self.repo)?;
                match self.snapshots.get(&token) {
                    Some(Snapshot::Diff(snapshot)) if snapshot.generation == generation => {}
                    _ => return Err(ApiError::stale_cursor()),
                }
                (token, offset)
            }
            None => {
                let (base, target, context, path_filter, to) = diff_params(params)?;
                let text = self.build_diff(
                    &base,
                    target,
                    context,
                    path_filter.as_deref(),
                    to.as_deref(),
                    MAX_DIFF_TOTAL_BYTES,
                )?;
                let generation = status_generation(self.repo)?;
                (
                    self.insert_snapshot(Snapshot::Diff(DiffSnapshot { generation, text })),
                    0,
                )
            }
        };
        let text = match self.snapshots.get(&token) {
            Some(Snapshot::Diff(snapshot)) => snapshot.text.as_str(),
            _ => return Err(ApiError::stale_cursor()),
        };
        if offset > text.len() {
            return Err(ApiError::stale_cursor());
        }
        let mut end = offset.saturating_add(max_bytes).min(text.len());
        while end > offset && !text.is_char_boundary(end) {
            end -= 1;
        }
        let chunk = &text[offset..end];
        let truncated = end < text.len();
        let next_cursor = if truncated {
            Some(make_cursor("diff", &token, end))
        } else {
            None
        };
        Ok(json!({
            "format": "unified",
            "diff": chunk,
            "bytes": chunk.len(),
            "truncated": truncated,
            "next_cursor": next_cursor,
        }))
    }

    fn build_diff(
        &self,
        base: &str,
        target: &'static str,
        context: usize,
        path_filter: Option<&str>,
        to: Option<&str>,
        limit: usize,
    ) -> Result<String, ApiError> {
        let base_id = self.resolve_commit(base)?;
        let base_commit = self.load_commit(base_id)?;
        let base_entries = self
            .repo
            .tree_entries(base_commit.tree())
            .map_err(map_core)?;
        let base_map: BTreeMap<String, ObjectId> = base_entries
            .into_iter()
            .map(|entry| (entry.path, entry.blob_id))
            .collect();

        let index_map: Option<BTreeMap<String, ObjectId>> = if target == "index" {
            let index = self.repo.read_index().map_err(map_core)?;
            Some(
                index
                    .entries()
                    .iter()
                    .map(|entry| (entry.path.clone(), entry.blob_id))
                    .collect(),
            )
        } else {
            None
        };
        let worktree_map: Option<BTreeMap<String, Vec<u8>>> = if target == "worktree" {
            Some(self.repo.worktree_bytes().map_err(map_core)?)
        } else {
            None
        };
        // v2 snapshot diff: base..to, both commits (M-8).
        let commit_map: Option<BTreeMap<String, ObjectId>> = if target == "commit" {
            let revision = to.ok_or_else(|| {
                ApiError::invalid_params("`to` is required when `target` is \"commit\".")
            })?;
            let id = self.resolve_commit(revision)?;
            let commit = self.load_commit(id)?;
            let entries = self.repo.tree_entries(commit.tree()).map_err(map_core)?;
            Some(
                entries
                    .into_iter()
                    .map(|entry| (entry.path, entry.blob_id))
                    .collect(),
            )
        } else {
            None
        };

        let mut paths: BTreeSet<&String> = BTreeSet::new();
        paths.extend(base_map.keys());
        match (&index_map, &worktree_map, &commit_map) {
            (Some(map), _, _) => paths.extend(map.keys()),
            (_, Some(map), _) => paths.extend(map.keys()),
            (_, _, Some(map)) => paths.extend(map.keys()),
            _ => {}
        }

        if let Some(filter) = path_filter {
            let present = base_map.contains_key(filter)
                || index_map
                    .as_ref()
                    .is_some_and(|map| map.contains_key(filter))
                || worktree_map
                    .as_ref()
                    .is_some_and(|map| map.contains_key(filter))
                || commit_map
                    .as_ref()
                    .is_some_and(|map| map.contains_key(filter));
            if !present {
                return Err(ApiError::not_found("The requested path was not found."));
            }
        }

        let mut diff = String::new();
        for path in paths {
            if let Some(filter) = path_filter {
                if path != filter {
                    continue;
                }
            }
            let old_bytes = match base_map.get(path) {
                Some(id) => Some(self.repo.blob_bytes(*id).map_err(map_core)?),
                None => None,
            };
            let new_bytes = match (&index_map, &worktree_map, &commit_map) {
                (Some(map), _, _) => match map.get(path) {
                    Some(id) => Some(self.repo.blob_bytes(*id).map_err(map_core)?),
                    None => None,
                },
                (_, Some(map), _) => map.get(path).cloned(),
                (_, _, Some(map)) => match map.get(path) {
                    Some(id) => Some(self.repo.blob_bytes(*id).map_err(map_core)?),
                    None => None,
                },
                _ => None,
            };
            if old_bytes.as_deref() == new_bytes.as_deref() {
                continue;
            }

            let old_label = if old_bytes.is_some() {
                format!("a/{path}")
            } else {
                "/dev/null".to_owned()
            };
            let new_label = if new_bytes.is_some() {
                format!("b/{path}")
            } else {
                "/dev/null".to_owned()
            };
            let old = old_bytes.as_deref().unwrap_or(&[]);
            let new = new_bytes.as_deref().unwrap_or(&[]);
            match unified_diff(&old_label, &new_label, old, new, context) {
                DiffOutput::Text(text) => {
                    if text.is_empty() {
                        continue;
                    }
                    diff.push_str(&format!("diff --git a/{path} b/{path}\n"));
                    diff.push_str(&text);
                }
                DiffOutput::Binary => {
                    diff.push_str(&format!(
                        "diff --git a/{path} b/{path}\nBinary files {old_label} and {new_label} differ\n"
                    ));
                }
                DiffOutput::TooLarge => {
                    return Err(ApiError::resource_exhausted(
                        "The diff exceeds the MetroAPI size limit.",
                    ))
                }
            }
            if diff.len() > limit {
                return Err(ApiError::resource_exhausted(
                    "The diff exceeds the MetroAPI size limit.",
                ));
            }
        }
        Ok(diff)
    }

    // ------------------------------------------------------------ repo.tags

    fn repo_tags(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["limit", "cursor"])?;
        let limit = limit_param(params)?;
        let cursor = cursor_param(params)?;

        let (token, offset) = match cursor {
            Some(raw) => {
                let (token, offset) = parse_cursor(raw, "tags")?;
                if !matches!(self.snapshots.get(&token), Some(Snapshot::Tags(_))) {
                    return Err(ApiError::stale_cursor());
                }
                (token, offset)
            }
            None => {
                let mut items: Vec<TagItem> = self
                    .repo
                    .list_tags()
                    .map_err(map_core)?
                    .into_iter()
                    .map(|(name, target)| TagItem { name, target })
                    .collect();
                items.sort_by(|left, right| left.name.cmp(&right.name));
                (self.insert_snapshot(Snapshot::Tags(items)), 0)
            }
        };

        let snapshot = match self.snapshots.get(&token) {
            Some(Snapshot::Tags(items)) => items,
            _ => return Err(ApiError::stale_cursor()),
        };
        let total = snapshot.len();
        if offset > total {
            return Err(ApiError::stale_cursor());
        }
        let end = offset.saturating_add(limit).min(total);
        let items: Vec<Value> = snapshot[offset..end]
            .iter()
            .map(|item| {
                json!({
                    "name": item.name,
                    "target": item.target.to_string(),
                    "timestamp": Value::Null,
                    "message": Value::Null,
                })
            })
            .collect();
        let next_cursor = if end < total {
            Some(make_cursor("tags", &token, end))
        } else {
            None
        };
        Ok(json!({ "items": items, "next_cursor": next_cursor }))
    }

    // ----------------------------------------------------------- repo.lines

    fn repo_lines(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["limit", "cursor"])?;
        let limit = limit_param(params)?;
        let cursor = cursor_param(params)?;

        let (token, offset) = match cursor {
            Some(raw) => {
                let (token, offset) = parse_cursor(raw, "lines")?;
                if !matches!(self.snapshots.get(&token), Some(Snapshot::Lines(_))) {
                    return Err(ApiError::stale_cursor());
                }
                (token, offset)
            }
            None => {
                let current = self.repo.line_id().to_hex();
                let mut items = Vec::new();
                for meta in self.repo.list_lines().map_err(map_core)? {
                    let line_id = LineId::from_hex(&meta.id).map_err(|_| ApiError::internal())?;
                    let head = self.repo.line_head(line_id).map_err(map_core)?;
                    items.push(LineItem {
                        current: meta.id == current,
                        name: meta.name,
                        head: (!head.is_zero()).then_some(head),
                    });
                }
                items.sort_by(|left, right| left.name.cmp(&right.name));
                (self.insert_snapshot(Snapshot::Lines(items)), 0)
            }
        };

        let snapshot = match self.snapshots.get(&token) {
            Some(Snapshot::Lines(items)) => items,
            _ => return Err(ApiError::stale_cursor()),
        };
        let total = snapshot.len();
        if offset > total {
            return Err(ApiError::stale_cursor());
        }
        let end = offset.saturating_add(limit).min(total);
        let items: Vec<Value> = snapshot[offset..end]
            .iter()
            .map(|item| {
                json!({
                    "name": item.name,
                    "head": item.head.map(|head| head.to_string()),
                    "current": item.current,
                })
            })
            .collect();
        let next_cursor = if end < total {
            Some(make_cursor("lines", &token, end))
        } else {
            None
        };
        Ok(json!({ "items": items, "next_cursor": next_cursor }))
    }

    // -------------------------------------------------------- worktree.read

    fn worktree_read(&mut self, params: &Map<String, Value>) -> Result<Value, ApiError> {
        check_fields(params, &["path", "offset", "max_bytes"])?;
        let raw_path = required_string(params, "path")?;
        let offset = opt_u64(params, "offset")?.unwrap_or(0);
        let max_bytes = match opt_u64(params, "max_bytes")? {
            None => DEFAULT_READ_BYTES,
            Some(value) if (1..=MAX_READ_BYTES).contains(&value) => value,
            Some(_) => {
                return Err(ApiError::invalid_params(format!(
                    "`max_bytes` must be between 1 and {MAX_READ_BYTES}."
                )))
            }
        };
        let normalized = worktree::normalize_relative(raw_path).map_err(map_core)?;
        if normalized.is_empty() {
            return Err(ApiError::invalid_params(
                "`path` must name a file inside the worktree.",
            ));
        }
        let full = worktree::safe_worktree_path(self.repo.root(), &normalized).map_err(map_core)?;
        let metadata = match fs::symlink_metadata(&full) {
            Ok(metadata) => metadata,
            Err(error) if worktree::is_missing(&error) => {
                return Err(ApiError::not_found("The requested path was not found."))
            }
            Err(error) => return Err(map_io(error)),
        };
        if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
            return Err(ApiError::invalid_params(
                "`path` must be a regular file inside the worktree.",
            ));
        }
        if !metadata.is_file() {
            return Err(ApiError::invalid_params(
                "`path` must be a regular file inside the worktree.",
            ));
        }

        let total = metadata.len();
        if offset > total {
            return Err(ApiError::invalid_params(
                "`offset` must not be greater than the file size.",
            ));
        }
        let mut data = Vec::new();
        if offset < total {
            let wanted = max_bytes.min(total - offset);
            let mut file = fs::File::open(&full).map_err(map_io)?;
            file.seek(SeekFrom::Start(offset)).map_err(map_io)?;
            data.reserve_exact(usize::try_from(wanted).unwrap_or(0));
            file.take(wanted).read_to_end(&mut data).map_err(map_io)?;
        }
        let bytes_read = data.len() as u64;
        Ok(json!({
            "path": normalized,
            "offset": offset,
            "data": base64_encode(&data),
            "bytes_read": bytes_read,
            "total_bytes": total,
            "truncated": offset + bytes_read < total,
        }))
    }

    // ------------------------------------------------------------- helpers

    fn current_line(&self) -> Result<(LineId, String), ApiError> {
        let id = self.repo.line_id();
        let meta = self.repo.line_meta(&id.to_hex()).map_err(map_core)?;
        Ok((id, meta.name))
    }

    fn resolve_line_name(&self, requested: Option<&str>) -> Result<(LineId, String), ApiError> {
        let Some(name) = requested else {
            return self.current_line();
        };
        for meta in self.repo.list_lines().map_err(map_core)? {
            if meta.name == name {
                let id = LineId::from_hex(&meta.id).map_err(|_| ApiError::internal())?;
                return Ok((id, meta.name));
            }
        }
        Err(ApiError::not_found("The requested line was not found."))
    }

    /// Resolve a v1 revision (`HEAD`, full commit id, tag name or line name).
    fn resolve_commit(&self, revision: &str) -> Result<ObjectId, ApiError> {
        if revision.is_empty() {
            return Err(ApiError::invalid_params("`revision` must not be empty."));
        }
        if revision.trim() != revision {
            return Err(ApiError::invalid_params(
                "`revision` must not contain surrounding whitespace.",
            ));
        }
        if revision == "@"
            || revision.contains('~')
            || revision.contains('^')
            || revision.contains("..")
        {
            return Err(ApiError::invalid_params(
                "Relative and range revisions are not supported.",
            ));
        }
        if revision == "HEAD" {
            let head = self.repo.head().map_err(map_core)?;
            if head.is_zero() {
                return Err(ApiError::not_found("The requested revision was not found."));
            }
            return Ok(head);
        }

        let bare = revision.strip_prefix("b3:").unwrap_or(revision);
        if bare.len() == 64 && bare.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            let id = ObjectId::from_hex(revision)
                .map_err(|_| ApiError::invalid_params("The revision is not a commit id."))?;
            self.repo.read_object(id).map_err(map_core)?;
            return Ok(id);
        }
        if revision.starts_with("b3:") {
            return Err(ApiError::invalid_params("The revision is not a commit id."));
        }

        let tag = self
            .repo
            .list_tags()
            .map_err(map_core)?
            .into_iter()
            .find(|(name, _)| name == revision);
        let line = self.repo.resolve_line(revision);
        let line = match line {
            Ok(id) => Some(id),
            Err(CoreError::LineNotFound(_)) => None,
            Err(error) => return Err(map_core(error)),
        };

        match (tag, line) {
            (Some(_), Some(_)) => Err(ApiError::invalid_params(
                "The revision is ambiguous: a tag and a line share the name.",
            )),
            (Some((_, target)), None) => Ok(target),
            (None, Some(line_id)) => {
                let head = self.repo.line_head(line_id).map_err(map_core)?;
                if head.is_zero() {
                    Err(ApiError::not_found("The requested revision was not found."))
                } else {
                    Ok(head)
                }
            }
            (None, None) => {
                if !bare.is_empty()
                    && bare.len() < 64
                    && bare.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(ApiError::invalid_params(
                        "Short commit ids are not supported.",
                    ));
                }
                Err(ApiError::not_found("The requested revision was not found."))
            }
        }
    }

    fn load_commit(&self, id: ObjectId) -> Result<Commit, ApiError> {
        match self.repo.read_object(id).map_err(map_core)? {
            Object::Commit(commit) => Ok(commit),
            _ => Err(ApiError::invalid_params(
                "The revision does not name a commit.",
            )),
        }
    }

    fn insert_snapshot(&mut self, snapshot: Snapshot) -> String {
        if self.snapshots.len() >= MAX_SNAPSHOTS {
            if let Some(key) = self.snapshots.keys().next().cloned() {
                self.snapshots.remove(&key);
            }
        }
        loop {
            self.token_counter = self.token_counter.wrapping_add(1);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos() as u64)
                .unwrap_or(0);
            let token = format!(
                "{:016x}",
                nanos ^ self.token_counter.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            );
            if !self.snapshots.contains_key(&token) {
                self.snapshots.insert(token.clone(), snapshot);
                return token;
            }
        }
    }
}

// ------------------------------------------------------------------ state

enum Snapshot {
    Log(LogSnapshot),
    Tags(Vec<TagItem>),
    Lines(Vec<LineItem>),
    Status(StatusSnapshot),
    Diff(DiffSnapshot),
}

struct DiffSnapshot {
    generation: String,
    text: String,
}

struct LogSnapshot {
    line: String,
    items: Vec<LogItem>,
    next: Option<ObjectId>,
}

impl LogSnapshot {
    /// Extend the snapshot until it holds `target` commits or the chain ends.
    /// New commits added after the first page are never part of this chain.
    fn load(&mut self, repo: &Repository, target: usize) -> Result<(), ApiError> {
        while self.items.len() < target {
            let Some(id) = self.next else { break };
            let commit = match repo.read_object(id).map_err(map_core)? {
                Object::Commit(commit) => commit,
                _ => return Err(ApiError::stale_cursor()),
            };
            let author = commit.author();
            self.items.push(LogItem {
                id,
                message: commit.message().to_owned(),
                author: author.name.clone(),
                timestamp: author.timestamp_ns.div_euclid(1_000_000_000),
                parents: commit.parents().to_vec(),
            });
            self.next = commit
                .parents()
                .first()
                .copied()
                .filter(|parent| !parent.is_zero());
        }
        Ok(())
    }
}

struct LogItem {
    id: ObjectId,
    message: String,
    author: String,
    timestamp: i64,
    parents: Vec<ObjectId>,
}

struct TagItem {
    name: String,
    target: ObjectId,
}

struct LineItem {
    name: String,
    head: Option<ObjectId>,
    current: bool,
}

struct StatusSnapshot {
    generation: String,
    line: String,
    head: Option<String>,
    clean: bool,
    items: Vec<ApiStatusEntry>,
}

struct ApiStatusEntry {
    path: String,
    staged: Option<&'static str>,
    unstaged: Option<&'static str>,
    untracked: bool,
    conflicted: bool,
    old_path: Option<String>,
}

// --------------------------------------------------------------- builders

fn build_status(repo: &Repository) -> Result<StatusSnapshot, ApiError> {
    let generation = status_generation(repo)?;
    let status = repo.status().map_err(map_core)?;
    let (_, line) = {
        let id = repo.line_id();
        let meta = repo.line_meta(&id.to_hex()).map_err(map_core)?;
        (id, meta.name)
    };
    let conflicts = repo
        .merge_state()
        .map_err(map_core)?
        .map(|state| state.conflicts)
        .unwrap_or_default();

    let mut entries: BTreeMap<String, ApiStatusEntry> = BTreeMap::new();
    for item in &status.staged {
        status_entry(&mut entries, &item.path).staged = Some(kind_name(item.kind));
    }
    for item in &status.unstaged {
        status_entry(&mut entries, &item.path).unstaged = Some(kind_name(item.kind));
    }
    for path in &status.untracked {
        status_entry(&mut entries, path).untracked = true;
    }
    for path in &conflicts {
        status_entry(&mut entries, path).conflicted = true;
    }

    let clean = status.staged.is_empty()
        && status.unstaged.is_empty()
        && status.untracked.is_empty()
        && conflicts.is_empty();
    Ok(StatusSnapshot {
        generation,
        line,
        head: zero_to_none(status.head),
        clean,
        items: entries.into_values().collect(),
    })
}

fn status_entry<'m>(
    entries: &'m mut BTreeMap<String, ApiStatusEntry>,
    path: &str,
) -> &'m mut ApiStatusEntry {
    entries
        .entry(path.to_owned())
        .or_insert_with(|| ApiStatusEntry {
            path: path.to_owned(),
            staged: None,
            unstaged: None,
            untracked: false,
            conflicted: false,
            old_path: None,
        })
}

/// Cheap identity of the ref/index state that `repo.status` was computed from.
fn status_generation(repo: &Repository) -> Result<String, ApiError> {
    let reference = repo.ref_state().map_err(map_core)?;
    let index = repo.read_index().map_err(map_core)?;
    Ok(format!(
        "{}:{}:{}:{}",
        reference.head, reference.generation, index.index_generation, index.written_at_ns
    ))
}

fn commit_json(commit: &Commit, id: ObjectId) -> Value {
    let author = commit.author();
    json!({
        "id": id.to_string(),
        "message": commit.message(),
        "author": author.name,
        "timestamp": author.timestamp_ns.div_euclid(1_000_000_000),
        "parents": commit.parents().iter().map(ToString::to_string).collect::<Vec<_>>(),
        "tree": commit.tree().to_string(),
    })
}

fn status_entry_json(entry: &ApiStatusEntry) -> Value {
    json!({
        "path": entry.path,
        "staged": entry.staged,
        "unstaged": entry.unstaged,
        "untracked": entry.untracked,
        "conflicted": entry.conflicted,
        "old_path": entry.old_path,
    })
}

fn kind_name(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Modified => "modified",
        ChangeKind::Deleted => "deleted",
    }
}

fn zero_to_none(id: ObjectId) -> Option<String> {
    if id.is_zero() {
        None
    } else {
        Some(id.to_string())
    }
}

type DiffParams = (String, &'static str, usize, Option<String>, Option<String>);

fn diff_params(params: &Map<String, Value>) -> Result<DiffParams, ApiError> {
    let base = opt_string(params, "base")?.unwrap_or("HEAD").to_owned();
    let target = match opt_string(params, "target")? {
        None => "worktree",
        Some("index") => "index",
        Some("worktree") => "worktree",
        Some("commit") => "commit",
        Some(_) => {
            return Err(ApiError::invalid_params(
                "`target` must be \"index\", \"worktree\" or \"commit\".",
            ))
        }
    };
    let to = opt_string(params, "to")?.map(str::to_owned);
    if target == "commit" && to.is_none() {
        return Err(ApiError::invalid_params(
            "`to` is required when `target` is \"commit\".",
        ));
    }
    if target != "commit" && to.is_some() {
        return Err(ApiError::invalid_params(
            "`to` is only valid with target \"commit\".",
        ));
    }
    let context = context_param(params)?;
    let path_filter = match opt_string(params, "path")? {
        Some(raw) => {
            let normalized = worktree::normalize_relative(raw).map_err(map_core)?;
            if normalized.is_empty() {
                return Err(ApiError::invalid_params(
                    "`path` must name a file inside the worktree.",
                ));
            }
            Some(normalized)
        }
        None => None,
    };
    Ok((base, target, context, path_filter, to))
}

// ---------------------------------------------------------------- cursors

fn make_cursor(kind: &str, token: &str, offset: usize) -> String {
    format!("{CURSOR_PREFIX}.{kind}.{token}.{offset}")
}

fn parse_cursor(raw: &str, kind: &str) -> Result<(String, usize), ApiError> {
    let mut parts = raw.split('.');
    let prefix = parts.next();
    let captured_kind = parts.next();
    let token = parts.next();
    let offset = parts.next();
    if parts.next().is_some() || prefix != Some(CURSOR_PREFIX) || captured_kind != Some(kind) {
        return Err(ApiError::invalid_params("The cursor format is invalid."));
    }
    let token = token
        .filter(|token| {
            token.len() == 16
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        })
        .ok_or_else(|| ApiError::invalid_params("The cursor format is invalid."))?;
    let offset = offset
        .and_then(|offset| offset.parse::<usize>().ok())
        .ok_or_else(|| ApiError::invalid_params("The cursor format is invalid."))?;
    Ok((token.to_owned(), offset))
}

// ----------------------------------------------------------------- params

fn check_fields(params: &Map<String, Value>, allowed: &[&str]) -> Result<(), ApiError> {
    for key in params.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ApiError::invalid_params(format!(
                "Unknown parameter `{key}`."
            )));
        }
    }
    Ok(())
}

fn opt_string<'m>(params: &'m Map<String, Value>, key: &str) -> Result<Option<&'m str>, ApiError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(ApiError::invalid_params(format!(
            "`{key}` must be a string."
        ))),
    }
}

fn required_string<'m>(params: &'m Map<String, Value>, key: &str) -> Result<&'m str, ApiError> {
    match params.get(key) {
        Some(Value::String(text)) => Ok(text.as_str()),
        _ => Err(ApiError::invalid_params(format!(
            "`{key}` is required and must be a string."
        ))),
    }
}

fn opt_u64(params: &Map<String, Value>, key: &str) -> Result<Option<u64>, ApiError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
            ApiError::invalid_params(format!("`{key}` must be a non-negative integer."))
        }),
        Some(_) => Err(ApiError::invalid_params(format!(
            "`{key}` must be a non-negative integer."
        ))),
    }
}

fn limit_param(params: &Map<String, Value>) -> Result<usize, ApiError> {
    match opt_u64(params, "limit")? {
        None => Ok(DEFAULT_LIMIT),
        Some(value) if (1..=MAX_LIMIT as u64).contains(&value) => Ok(value as usize),
        Some(_) => Err(ApiError::invalid_params(format!(
            "`limit` must be between 1 and {MAX_LIMIT}."
        ))),
    }
}

fn context_param(params: &Map<String, Value>) -> Result<usize, ApiError> {
    match opt_u64(params, "context")? {
        None => Ok(DEFAULT_CONTEXT),
        Some(value) if value <= MAX_CONTEXT as u64 => Ok(value as usize),
        Some(_) => Err(ApiError::invalid_params(format!(
            "`context` must be between 0 and {MAX_CONTEXT}."
        ))),
    }
}

fn cursor_param(params: &Map<String, Value>) -> Result<Option<&str>, ApiError> {
    match params.get("cursor") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(ApiError::invalid_params(
            "`cursor` must be a string or null.",
        )),
    }
}

// ----------------------------------------------------------------- errors

fn map_core(error: CoreError) -> ApiError {
    match error {
        CoreError::RevisionNotFound(_)
        | CoreError::PathNotFound(_)
        | CoreError::LineNotFound(_)
        | CoreError::TagNotFound(_)
        | CoreError::UnbornHead => ApiError::not_found("The requested item was not found."),
        CoreError::InvalidPath(_)
        | CoreError::InvalidRevision(_)
        | CoreError::AmbiguousRevision(_)
        | CoreError::InvalidLineName(_)
        | CoreError::InvalidTagName(_)
        | CoreError::SymlinkUnsupported(_) => {
            ApiError::invalid_params("The request is not valid for this repository.")
        }
        CoreError::DiffTooLarge(_) => {
            ApiError::resource_exhausted("The diff exceeds the MetroAPI size limit.")
        }
        CoreError::Storage(StorageError::ObjectNotFound(_)) => {
            ApiError::not_found("The requested item was not found.")
        }
        CoreError::Storage(StorageError::PayloadTooLarge { .. }) => {
            ApiError::resource_exhausted("The requested data exceeds the MetroAPI limit.")
        }
        CoreError::Io(error) if worktree::is_missing(&error) => {
            ApiError::not_found("The requested item was not found.")
        }
        _ => ApiError::internal(),
    }
}

fn map_io(error: std::io::Error) -> ApiError {
    if worktree::is_missing(&error) {
        ApiError::not_found("The requested item was not found.")
    } else {
        ApiError::internal()
    }
}

// ----------------------------------------------------------------- base64

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded Base64, implemented locally to avoid a new dependency.
fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(chunk.get(1).copied().unwrap_or(0));
        let third = u32::from(chunk.get(2).copied().unwrap_or(0));
        let value = (first << 16) | (second << 8) | third;
        out.push(BASE64_ALPHABET[(value >> 18) as usize & 63] as char);
        out.push(BASE64_ALPHABET[(value >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[(value >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[value as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-addon-api-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn init(dir: &TestDir) -> Repository {
        Repository::init(dir.0.as_path(), "Test", "test@example.com").unwrap()
    }

    fn write(dir: &TestDir, path: &str, contents: &str) {
        write_bytes(dir, path, contents.as_bytes());
    }

    fn write_bytes(dir: &TestDir, path: &str, contents: &[u8]) {
        let full = dir.0.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, contents).unwrap();
    }

    fn commit_all(repo: &Repository, message: &str) -> ObjectId {
        repo.add_paths(&[".".to_owned()]).unwrap();
        repo.commit(message).unwrap()
    }

    fn call(api: &mut AddonApi<'_>, method: &str, params: Value) -> Result<Value, ApiError> {
        api.dispatch(method, &params)
    }

    fn error_code(result: Result<Value, ApiError>) -> &'static str {
        match result {
            Ok(value) => panic!("expected an error, got {value}"),
            Err(error) => error.code,
        }
    }

    fn base64_decode(input: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buffer = 0u32;
        let mut bits = 0u32;
        for byte in input.bytes() {
            if byte == b'=' {
                continue;
            }
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                other => panic!("invalid base64 byte {other}"),
            };
            buffer = (buffer << 6) | u32::from(value);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buffer >> bits) as u8);
            }
        }
        out
    }

    #[test]
    fn head_is_null_while_unborn_and_tracks_commits() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let mut api = AddonApi::new(&repo);

        let value = call(&mut api, "repo.head", json!({})).unwrap();
        assert_eq!(value, json!({"head": null, "line": "central"}));

        write(&dir, "a.txt", "one\n");
        let commit = commit_all(&repo, "first");
        let value = call(&mut api, "repo.head", json!({})).unwrap();
        assert_eq!(value["head"], commit.to_string());
        assert_eq!(value["line"], "central");
    }

    #[test]
    fn log_paginates_newest_first_and_is_chained_to_the_first_page() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let mut commits = Vec::new();
        for index in 0..5 {
            write(&dir, &format!("f{index}.txt"), &format!("{index}\n"));
            commits.push(commit_all(&repo, &format!("commit {index}")));
        }
        let mut api = AddonApi::new(&repo);

        let first = call(&mut api, "repo.log", json!({"limit": 2})).unwrap();
        let ids: Vec<&str> = first["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec![commits[4].to_string(), commits[3].to_string()]);
        assert!(first["items"][0]["timestamp"].as_i64().unwrap() > 0);
        assert_eq!(first["items"][0]["author"], "Test");
        let cursor = first["next_cursor"].as_str().unwrap().to_owned();

        // A commit added after page 1 must not enter the in-flight page chain.
        write(&dir, "late.txt", "late\n");
        commit_all(&repo, "late");

        let second = call(&mut api, "repo.log", json!({"limit": 2, "cursor": cursor})).unwrap();
        let ids: Vec<&str> = second["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec![commits[2].to_string(), commits[1].to_string()]);

        let third = call(
            &mut api,
            "repo.log",
            json!({"limit": 2, "cursor": second["next_cursor"].as_str().unwrap()}),
        )
        .unwrap();
        assert_eq!(third["items"].as_array().unwrap().len(), 1);
        assert_eq!(third["items"][0]["id"], commits[0].to_string());
        assert_eq!(third["next_cursor"], Value::Null);

        // Another dispatcher does not know the token.
        let mut other = AddonApi::new(&repo);
        assert_eq!(
            error_code(call(
                &mut other,
                "repo.log",
                json!({"cursor": first["next_cursor"].as_str().unwrap()}),
            )),
            "STALE_CURSOR"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.log", json!({"cursor": "garbage"}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.log",
                json!({"cursor": "m1.log.0000000000000000.0"}),
            )),
            "STALE_CURSOR"
        );
    }

    #[test]
    fn log_filters_by_line_and_rejects_unknown_lines() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_all(&repo, "first");
        let meta = repo.add_line("feature", None).unwrap();
        let feature_id = LineId::from_hex(&meta.id).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(feature_id)
            .unwrap();
        write(&dir, "b.txt", "two\n");
        let second = commit_all(&feature, "second");

        let mut api = AddonApi::new(&repo);
        let value = call(&mut api, "repo.log", json!({"line": "feature"})).unwrap();
        assert_eq!(value["items"][0]["id"], second.to_string());
        assert_eq!(value["items"][0]["line"], "feature");
        let value = call(&mut api, "repo.log", json!({"line": "central"})).unwrap();
        assert_eq!(value["items"].as_array().unwrap().len(), 1);
        assert_eq!(value["items"][0]["id"], first.to_string());
        assert_eq!(
            error_code(call(&mut api, "repo.log", json!({"line": "nope"}))),
            "NOT_FOUND"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.log",
                json!({"line": "nope", "cursor": "m1.log.0000000000000000.0"}),
            )),
            "STALE_CURSOR"
        );
    }

    #[test]
    fn show_resolves_head_tag_line_and_full_ids() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let commit = commit_all(&repo, "first");
        repo.create_tag("v1.0.0", None).unwrap();
        let mut api = AddonApi::new(&repo);

        let value = call(&mut api, "repo.show", json!({"revision": "HEAD"})).unwrap();
        assert_eq!(value["id"], commit.to_string());
        assert_eq!(value["message"], "first");
        assert_eq!(value["author"], "Test");
        assert_eq!(value["parents"], json!([]));
        assert!(value["tree"].as_str().unwrap().starts_with("b3:"));

        let by_tag = call(&mut api, "repo.show", json!({"revision": "v1.0.0"})).unwrap();
        assert_eq!(by_tag["id"], commit.to_string());
        let by_line = call(&mut api, "repo.show", json!({"revision": "central"})).unwrap();
        assert_eq!(by_line["id"], commit.to_string());
        let by_full = call(
            &mut api,
            "repo.show",
            json!({"revision": commit.to_string()}),
        )
        .unwrap();
        assert_eq!(by_full["id"], commit.to_string());
        let by_hex = call(&mut api, "repo.show", json!({"revision": commit.to_hex()})).unwrap();
        assert_eq!(by_hex["id"], commit.to_string());

        repo.add_line("release", None).unwrap();
        repo.create_tag("release", None).unwrap();
        assert_eq!(
            error_code(call(&mut api, "repo.show", json!({"revision": "release"}))),
            "INVALID_PARAMS"
        );

        let short = &commit.to_hex()[..8];
        assert_eq!(
            error_code(call(&mut api, "repo.show", json!({"revision": short}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.show", json!({"revision": ""}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.show", json!({"revision": "HEAD~1"}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.show", json!({"revision": "a..b"}),)),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.show",
                json!({"revision": format!("b3:{}", "f".repeat(64))}),
            )),
            "NOT_FOUND"
        );
    }

    #[test]
    fn status_reports_independent_staged_and_unstaged_changes() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "A1\n");
        write(&dir, "b.txt", "B1\n");
        write(&dir, "d.txt", "D1\n");
        commit_all(&repo, "base");

        write(&dir, "b.txt", "B2\n");
        write(&dir, "a.txt", "A2\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        write(&dir, "a.txt", "A3\n");
        fs::remove_file(dir.0.join("d.txt")).unwrap();
        write(&dir, "c.txt", "C1\n");

        let mut api = AddonApi::new(&repo);
        let value = call(&mut api, "repo.status", json!({})).unwrap();
        assert_eq!(value["line"], "central");
        assert_eq!(value["clean"], false);
        let paths: Vec<&str> = value["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["a.txt", "b.txt", "c.txt", "d.txt"]);
        let items = value["items"].as_array().unwrap();
        assert_eq!(items[0]["staged"], "modified");
        assert_eq!(items[0]["unstaged"], "modified");
        assert_eq!(items[0]["untracked"], false);
        assert_eq!(items[0]["conflicted"], false);
        assert_eq!(items[0]["old_path"], Value::Null);
        assert_eq!(items[1]["staged"], Value::Null);
        assert_eq!(items[1]["unstaged"], "modified");
        assert_eq!(items[2]["staged"], Value::Null);
        assert_eq!(items[2]["unstaged"], Value::Null);
        assert_eq!(items[2]["untracked"], true);
        assert_eq!(items[3]["unstaged"], "deleted");
    }

    #[test]
    fn status_is_clean_and_pages_with_a_stable_generation() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "A\n");
        commit_all(&repo, "base");
        let mut api = AddonApi::new(&repo);

        let value = call(&mut api, "repo.status", json!({})).unwrap();
        assert_eq!(value["clean"], true);
        assert_eq!(value["items"], json!([]));
        assert_eq!(value["next_cursor"], Value::Null);
        assert!(value["head"].as_str().is_some());

        write(&dir, "a.txt", "A2\n");
        write(&dir, "b.txt", "B\n");
        write(&dir, "c.txt", "C\n");
        write(&dir, "d.txt", "D\n");

        let first = call(&mut api, "repo.status", json!({"limit": 2})).unwrap();
        assert_eq!(first["clean"], false);
        assert_eq!(first["items"].as_array().unwrap().len(), 2);
        let cursor = first["next_cursor"].as_str().unwrap().to_owned();
        let second = call(
            &mut api,
            "repo.status",
            json!({"limit": 2, "cursor": cursor}),
        )
        .unwrap();
        assert_eq!(second["clean"], false);
        assert_eq!(second["items"].as_array().unwrap().len(), 2);
        assert_eq!(second["next_cursor"], Value::Null);

        // Changing the index generation invalidates an outstanding cursor.
        let first = call(&mut api, "repo.status", json!({"limit": 2})).unwrap();
        let cursor = first["next_cursor"].as_str().unwrap().to_owned();
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.status",
                json!({"limit": 2, "cursor": cursor}),
            )),
            "STALE_CURSOR"
        );
    }

    #[test]
    fn diff_compares_base_to_worktree_and_index() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\ntwo\nthree\n");
        write(&dir, "b.txt", "bee\n");
        write_bytes(&dir, "bin.dat", &[0, 1, 2]);
        let base = commit_all(&repo, "base");
        repo.create_tag("v1", None).unwrap();

        write(&dir, "a.txt", "one\nTWO\nthree\n");
        write(&dir, "b.txt", "bee2\n");
        write_bytes(&dir, "bin.dat", &[0, 9]);
        let mut api = AddonApi::new(&repo);

        let value = call(&mut api, "repo.diff", json!({})).unwrap();
        assert_eq!(value["format"], "unified");
        let diff = value["diff"].as_str().unwrap();
        assert!(diff.contains("--- a/a.txt"));
        assert!(diff.contains("-two\n+TWO\n"));
        assert!(diff.contains("--- a/b.txt"));
        assert!(diff.contains("Binary files a/bin.dat and b/bin.dat differ"));

        let value = call(&mut api, "repo.diff", json!({"path": "a.txt"})).unwrap();
        let diff = value["diff"].as_str().unwrap();
        assert!(diff.contains("a/a.txt"));
        assert!(!diff.contains("b.txt"));

        assert_eq!(
            error_code(call(&mut api, "repo.diff", json!({"path": "missing.txt"}),)),
            "NOT_FOUND"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.diff", json!({"context": 21}))),
            "INVALID_PARAMS"
        );
        assert!(call(&mut api, "repo.diff", json!({"context": 0})).is_ok());
        assert!(call(&mut api, "repo.diff", json!({"base": "v1"})).is_ok());
        assert!(call(&mut api, "repo.diff", json!({"base": base.to_string()}),).is_ok());
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.diff",
                json!({"base": &base.to_hex()[..8]}),
            )),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.diff",
                json!({"base": format!("b3:{}", "e".repeat(64))}),
            )),
            "NOT_FOUND"
        );

        // Staged state: index target now differs but only for a.txt.
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        let value = call(&mut api, "repo.diff", json!({"target": "index"})).unwrap();
        let diff = value["diff"].as_str().unwrap();
        assert!(diff.contains("a/a.txt"));
        assert!(!diff.contains("b.txt"));
        assert!(!diff.contains("bin.dat"));
    }

    #[test]
    fn diff_is_empty_without_changes() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "same\n");
        commit_all(&repo, "base");
        let mut api = AddonApi::new(&repo);
        let value = call(&mut api, "repo.diff", json!({})).unwrap();
        assert_eq!(value["diff"], "");
        let value = call(&mut api, "repo.diff", json!({"target": "index"})).unwrap();
        assert_eq!(value["diff"], "");
    }

    #[test]
    fn tags_and_lines_are_sorted_and_paged() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "A\n");
        let commit = commit_all(&repo, "base");
        repo.create_tag("b", None).unwrap();
        repo.create_tag("a", None).unwrap();
        repo.create_tag("c", None).unwrap();
        repo.add_line("zeta", None).unwrap();
        repo.add_line("alpha", None).unwrap();

        let mut api = AddonApi::new(&repo);
        let value = call(&mut api, "repo.tags", json!({})).unwrap();
        let names: Vec<&str> = value["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["a", "b", "c"]);
        assert_eq!(value["items"][0]["target"], commit.to_string());
        assert_eq!(value["items"][0]["timestamp"], Value::Null);
        assert_eq!(value["items"][0]["message"], Value::Null);

        let first = call(&mut api, "repo.tags", json!({"limit": 2})).unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 2);
        let second = call(
            &mut api,
            "repo.tags",
            json!({"cursor": first["next_cursor"].as_str().unwrap()}),
        )
        .unwrap();
        assert_eq!(second["items"].as_array().unwrap().len(), 1);
        assert_eq!(second["items"][0]["name"], "c");
        assert_eq!(second["next_cursor"], Value::Null);

        let value = call(&mut api, "repo.lines", json!({})).unwrap();
        let names: Vec<&str> = value["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["alpha", "central", "zeta"]);
        assert_eq!(value["items"][0]["current"], false);
        assert_eq!(value["items"][1]["current"], true);
        assert_eq!(value["items"][1]["head"], commit.to_string());

        let first = call(&mut api, "repo.lines", json!({"limit": 2})).unwrap();
        let second = call(
            &mut api,
            "repo.lines",
            json!({"cursor": first["next_cursor"].as_str().unwrap()}),
        )
        .unwrap();
        assert_eq!(second["items"].as_array().unwrap().len(), 1);
        assert_eq!(second["items"][0]["name"], "zeta");
        assert_eq!(second["next_cursor"], Value::Null);
    }

    #[test]
    fn lines_report_an_unborn_head_as_null() {
        let dir = TestDir::new();
        let repo = init(&dir);
        repo.add_line("feature", None).unwrap();
        let mut api = AddonApi::new(&repo);
        let value = call(&mut api, "repo.lines", json!({})).unwrap();
        let items = value["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item["head"] == Value::Null));
    }

    #[test]
    fn worktree_read_reports_exact_offsets_and_truncation() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "hello.txt", "hello\n");
        write(&dir, "empty.txt", "");
        fs::create_dir_all(dir.0.join("sub")).unwrap();
        let mut api = AddonApi::new(&repo);

        let value = call(&mut api, "worktree.read", json!({"path": "hello.txt"})).unwrap();
        assert_eq!(value["path"], "hello.txt");
        assert_eq!(value["offset"], 0);
        assert_eq!(value["bytes_read"], 6);
        assert_eq!(value["total_bytes"], 6);
        assert_eq!(value["truncated"], false);
        assert_eq!(base64_decode(value["data"].as_str().unwrap()), b"hello\n");

        let value = call(
            &mut api,
            "worktree.read",
            json!({"path": "hello.txt", "max_bytes": 3}),
        )
        .unwrap();
        assert_eq!(value["bytes_read"], 3);
        assert_eq!(value["truncated"], true);
        assert_eq!(base64_decode(value["data"].as_str().unwrap()), b"hel");

        let value = call(
            &mut api,
            "worktree.read",
            json!({"path": "hello.txt", "offset": 3, "max_bytes": 100}),
        )
        .unwrap();
        assert_eq!(value["bytes_read"], 3);
        assert_eq!(value["truncated"], false);
        assert_eq!(base64_decode(value["data"].as_str().unwrap()), b"lo\n");

        let value = call(
            &mut api,
            "worktree.read",
            json!({"path": "hello.txt", "offset": 6}),
        )
        .unwrap();
        assert_eq!(value["data"], "");
        assert_eq!(value["bytes_read"], 0);
        assert_eq!(value["truncated"], false);

        assert_eq!(
            error_code(call(
                &mut api,
                "worktree.read",
                json!({"path": "hello.txt", "offset": 7}),
            )),
            "INVALID_PARAMS"
        );
        let value = call(&mut api, "worktree.read", json!({"path": "empty.txt"})).unwrap();
        assert_eq!(value["data"], "");
        assert_eq!(value["total_bytes"], 0);
        assert_eq!(value["truncated"], false);
    }

    #[test]
    fn worktree_read_rejects_unsafe_and_missing_paths() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "A\n");
        fs::create_dir_all(dir.0.join("sub")).unwrap();
        let mut api = AddonApi::new(&repo);

        for path in [
            "missing.txt",
            "sub",
            ".metro/config.toml",
            "../a.txt",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "",
        ] {
            let code = error_code(call(&mut api, "worktree.read", json!({"path": path})));
            assert!(
                code == "NOT_FOUND" || code == "INVALID_PARAMS",
                "{path} returned {code}"
            );
        }
        assert_eq!(
            error_code(call(
                &mut api,
                "worktree.read",
                json!({"path": "missing.txt"}),
            )),
            "NOT_FOUND"
        );
        assert_eq!(
            error_code(call(&mut api, "worktree.read", json!({"path": "sub"}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "worktree.read",
                json!({"path": ".metro/config.toml"}),
            )),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "worktree.read", json!({"path": "../a.txt"}),)),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "worktree.read",
                json!({"path": "/etc/passwd"}),
            )),
            "INVALID_PARAMS"
        );

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", dir.0.join("link")).unwrap();
            assert_eq!(
                error_code(call(&mut api, "worktree.read", json!({"path": "link"}),)),
                "INVALID_PARAMS"
            );
        }
    }

    #[test]
    fn strict_parameter_validation() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "A\n");
        commit_all(&repo, "base");
        let mut api = AddonApi::new(&repo);

        assert_eq!(
            error_code(call(&mut api, "repo.head", json!({"extra": 1}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.head", json!(null))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.head", json!([]))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "nope.method", json!({}))),
            "METHOD_NOT_FOUND"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.log", json!({"limit": 0}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.log", json!({"limit": 201}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.log", json!({"limit": "50"}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.log", json!({"line": 5}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.show", json!({}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.show", json!({"revision": 5}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.show",
                json!({"revision": "HEAD", "extra": 1}),
            )),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.diff", json!({"context": "3"}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.diff", json!({"target": "commit"}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.diff", json!({"path": 5}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(&mut api, "repo.status", json!({"offset": 1}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.status",
                json!({"cursor": "m1.status.0000000000000000.0", "offset": 0}),
            )),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "worktree.read",
                json!({"path": "a.txt", "max_bytes": 0}),
            )),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "worktree.read",
                json!({"path": "a.txt", "max_bytes": 716801}),
            )),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "worktree.read",
                json!({"path": "a.txt", "cursor": "x"}),
            )),
            "INVALID_PARAMS"
        );
    }

    #[test]
    fn oversized_results_are_rejected() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "A\n");
        let message = "x".repeat(1_048_576);
        commit_all(&repo, &message);
        let mut api = AddonApi::new(&repo);
        assert_eq!(
            error_code(call(&mut api, "repo.log", json!({"limit": 1}))),
            "RESOURCE_EXHAUSTED"
        );
    }

    #[test]
    fn repo_blob_reads_a_commit_path_with_paging() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "hello\n");
        write(&dir, "big.txt", "0123456789");
        let commit = commit_all(&repo, "base");
        let mut api = AddonApi::new(&repo);

        let value = call(
            &mut api,
            "repo.blob",
            json!({"revision": "HEAD", "path": "a.txt"}),
        )
        .unwrap();
        assert_eq!(value["revision"], json!(commit.to_string()));
        assert_eq!(value["path"], json!("a.txt"));
        assert_eq!(value["total_bytes"], json!(6));
        assert_eq!(value["truncated"], json!(false));
        assert_eq!(base64_decode(value["data"].as_str().unwrap()), b"hello\n");

        let page = call(
            &mut api,
            "repo.blob",
            json!({"revision": "HEAD", "path": "big.txt", "offset": 3, "max_bytes": 4}),
        )
        .unwrap();
        assert_eq!(base64_decode(page["data"].as_str().unwrap()), b"3456");
        assert_eq!(page["bytes_read"], json!(4));
        assert_eq!(page["truncated"], json!(true));

        // The path is resolved in the requested tree, not the worktree.
        write(&dir, "later.txt", "later\n");
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.blob",
                json!({"revision": "HEAD", "path": "later.txt"})
            )),
            "NOT_FOUND"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.blob",
                json!({"revision": "HEAD", "path": "../a.txt"})
            )),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.blob",
                json!({"revision": "nope", "path": "a.txt"})
            )),
            "NOT_FOUND"
        );
    }

    #[test]
    fn repo_diff_commit_targets_are_snapshots() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "one\n");
        let first = commit_all(&repo, "first");
        write(&dir, "a.txt", "two\n");
        write(&dir, "b.txt", "two\n");
        let second = commit_all(&repo, "second");

        // Worktree edits must not leak into a commit..commit diff (M-8).
        write(&dir, "a.txt", "worktree\n");
        let mut api = AddonApi::new(&repo);

        let value = call(
            &mut api,
            "repo.diff",
            json!({
                "base": first.to_string(),
                "target": "commit",
                "to": second.to_string()
            }),
        )
        .unwrap();
        let diff = value["diff"].as_str().unwrap();
        assert!(diff.contains("+two"), "{diff}");
        assert!(diff.contains("b.txt"), "{diff}");
        assert!(!diff.contains("worktree"), "{diff}");

        let filtered = call(
            &mut api,
            "repo.diff",
            json!({
                "base": first.to_string(),
                "target": "commit",
                "to": second.to_string(),
                "path": "a.txt"
            }),
        )
        .unwrap();
        let filtered = filtered["diff"].as_str().unwrap();
        assert!(filtered.contains("a.txt"));
        assert!(!filtered.contains("b.txt"));

        assert_eq!(
            error_code(call(&mut api, "repo.diff", json!({"target": "commit"}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.diff",
                json!({"target": "worktree", "to": second.to_string()})
            )),
            "INVALID_PARAMS"
        );
    }

    #[test]
    fn repo_diff_page_paginates_and_concatenates() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\ntwo\nthree\n");
        write(&dir, "b.txt", "b\n");
        commit_all(&repo, "base");
        write(&dir, "a.txt", "one\nTWO\nthree\n");
        write(&dir, "b.txt", "B\n");

        let mut api = AddonApi::new(&repo);
        let full = call(&mut api, "repo.diff", json!({})).unwrap();
        let full = full["diff"].as_str().unwrap().to_owned();
        assert!(!full.is_empty());

        let mut api = AddonApi::new(&repo);
        let mut text = String::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            let params = match &cursor {
                Some(value) => json!({"max_bytes": 16, "cursor": value}),
                None => json!({"max_bytes": 16}),
            };
            let page = call(&mut api, "repo.diff_page", params).unwrap();
            text.push_str(page["diff"].as_str().unwrap());
            pages += 1;
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
            assert!(pages < 100, "diff_page did not terminate");
        }
        assert!(pages > 1, "a 16-byte page should split the diff");
        assert_eq!(text, full);

        assert_eq!(
            error_code(call(&mut api, "repo.diff_page", json!({"max_bytes": 0}))),
            "INVALID_PARAMS"
        );
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.diff_page",
                json!({"max_bytes": MAX_DIFF_PAGE_BYTES + 1})
            )),
            "INVALID_PARAMS"
        );

        // A status cursor is not a diff cursor.
        let status = call(&mut api, "repo.status", json!({"limit": 1})).unwrap();
        let status_cursor = status["next_cursor"].as_str().unwrap();
        assert_eq!(
            error_code(call(
                &mut api,
                "repo.diff_page",
                json!({"cursor": status_cursor})
            )),
            "INVALID_PARAMS"
        );
    }
}
