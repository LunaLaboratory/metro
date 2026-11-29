//! Host-mediated `repo.apply` engine (D32 / ADDON-V2 §5, METRO-API-V2 §4.1).
//!
//! The addon never writes the worktree directly. It puts bytes into a private
//! staging directory and asks for a transaction here. The host validates the
//! request, refuses dirty/untracked targets, backs up the old bytes under
//! `.metro/addons/apply/<txid>/`, applies the worktree changes through VRW,
//! and only then updates the index / creates a commit.
//!
//! # Failure behaviour
//!
//! * All validation, capability checks, dirty checks and staging reads happen
//!   before the first worktree write, so a rejected request leaves nothing
//!   behind.
//! * Worktree writes are followed by "restore the backups" on any later
//!   failure. The index is **not** rolled back: if staging succeeded and the
//!   commit failed, the new index remains (matching the documented
//!   `addon apply --rollback` scope: worktree only).
//! * The transaction marker records `applying` before the first write. A crash
//!   therefore leaves a marker that `rollback(txid)` can use to restore the
//!   old bytes. Rollback never touches the index or refs.
//!
//! # Timeout
//!
//! `repo.apply` has a cooperative 300 second budget ([`APPLY_TIMEOUT_SECS`]).
//! The deadline is checked between phases and before every change. A single
//! long-running core operation (for example a huge `commit`) is not preempted;
//! addons are expected to split large jobs into several `repo.apply` calls.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use metro_domain::{LineId, ObjectId};
use metro_vrw::{Actor, Policy, RelPath, RepoPath, Scope, Vrw, VrwError, WorktreeChange};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::addon_api::ApiError;
use crate::addon_grant::Capability;
use crate::error::CoreError;
use crate::repository::Repository;

/// Total budget for one `repo.apply` (ADDON-V2 §5.3 / METRO-API-V2 §5.1).
pub const APPLY_TIMEOUT_SECS: u64 = 300;
/// Hard cap on `changes` entries per request.
pub const MAX_CHANGES: usize = 10_000;
/// Per-file limit for a staging file.
pub const MAX_STAGING_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Total limit for all staging bytes read by one request.
pub const MAX_STAGING_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Total limit for backed-up worktree bytes (put/delete/rename targets).
pub const MAX_BACKUP_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Commit message limit (bytes).
pub const MAX_COMMIT_MESSAGE_BYTES: usize = 64 * 1024;

const APPLY_DIR: &str = "addons/apply";
const MARKER_FILE: &str = "marker.toml";
const MARKER_VERSION: u32 = 1;

const STATE_PREPARING: &str = "preparing";
const STATE_APPLYING: &str = "applying";
const STATE_APPLIED: &str = "applied";
const STATE_FAILED: &str = "failed";
const STATE_ROLLED_BACK: &str = "rolled_back";

static NONCE: AtomicU64 = AtomicU64::new(0);

/// Everything the host needs to mediate one `repo.apply` call.
pub struct ApplyContext<'a> {
    pub repo: &'a Repository,
    /// Line pinned when the addon started (METRO-API-V2 §4.1).
    pub line_id: LineId,
    /// Private staging directory owned by the host.
    pub staging: &'a Path,
    pub capabilities: &'a BTreeSet<Capability>,
    pub addon_name: &'a str,
    pub addon_version: &'a str,
    pub addon_digest: &'a str,
}

/// Apply a v2 `repo.apply` request.
///
/// The returned object has the MetroAPI v2 shape:
/// `{changed, staged, commit, line, txid}`.
pub fn apply(ctx: &ApplyContext<'_>, params: &Value) -> Result<Value, ApiError> {
    let deadline = Instant::now() + Duration::from_secs(APPLY_TIMEOUT_SECS);
    let request = parse_request(params)?;
    check_capabilities(&request, ctx.capabilities)?;
    check_deadline(deadline)?;

    let line_repo = open_line_repo(ctx.repo, ctx.line_id)?;
    // Dirty check first: it is the only check that must inspect every target.
    ensure_targets_clean(&line_repo, &request.changes)?;
    check_deadline(deadline)?;

    // Read staging bytes and validate every worktree target before any write.
    let changes = prepare_changes(ctx, &request.changes, deadline)?;
    check_deadline(deadline)?;
    let backups = plan_backups(ctx.repo.root(), &changes)?;
    check_deadline(deadline)?;

    let txid = new_txid(ctx);
    let changed = changed_paths(&request.changes);
    let line = line_name(ctx.repo, ctx.line_id);
    let vrw = open_vrw(ctx.repo)?;
    let base_head = line_repo.head().map_err(map_core)?;

    // Marker + backup bytes first. `preparing` is written before the apply
    // transaction; the transaction switches it to `applying` before the first
    // worktree write, so a crash is always recoverable.
    write_marker_and_backups(
        &vrw,
        ctx,
        &txid,
        &changed,
        &backups,
        STATE_PREPARING,
        base_head,
        &[],
    )?;

    let outcome = apply_changes(
        ctx, &line_repo, &request, &changes, &backups, &txid, &changed, base_head, deadline,
    );

    match outcome {
        Ok((commit, applied)) => {
            let commit_id = commit
                .as_deref()
                .and_then(|value| ObjectId::from_hex(value).ok());
            // The operation already happened; a marker update failure must not
            // turn a successful apply into an error.
            let _ = write_marker(
                &vrw,
                ctx,
                &txid,
                &changed,
                &backups,
                STATE_APPLIED,
                base_head,
                commit_id,
                None,
                &applied,
            );
            audit_apply(ctx.repo, "addon.apply", ctx, &txid);
            Ok(json!({
                "changed": changed,
                "staged": request.stage,
                "commit": commit,
                "line": line,
                "txid": txid,
            }))
        }
        Err(error) => {
            // Restore worktree bytes (best effort; the original error wins).
            let _ = restore_backups(&vrw, ctx.line_id, &backups);
            let _ = write_marker(
                &vrw,
                ctx,
                &txid,
                &changed,
                &backups,
                STATE_FAILED,
                base_head,
                None,
                None,
                &[],
            );
            audit_apply(ctx.repo, "addon.apply.failed", ctx, &txid);
            Err(error)
        }
    }
}

fn digest_bytes(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

fn applied_records(root: &Path, changes: &[Change]) -> Result<Vec<AppliedRecord>, ApiError> {
    let mut out = Vec::new();
    for change in changes {
        match change {
            Change::Put { path, bytes } => out.push(AppliedRecord {
                path: path.as_str().to_owned(),
                digest: Some(digest_bytes(bytes)),
            }),
            Change::Delete { path } => out.push(AppliedRecord {
                path: path.as_str().to_owned(),
                digest: None,
            }),
            Change::Rename { from, to } => {
                out.push(AppliedRecord {
                    path: from.as_str().to_owned(),
                    digest: None,
                });
                let full = resolve_target(root, to.as_str())?;
                let bytes = fs::read(&full).map_err(|_| {
                    api_error("ROLLBACK_CONFLICT", "A renamed file could not be read.")
                })?;
                out.push(AppliedRecord {
                    path: to.as_str().to_owned(),
                    digest: Some(digest_bytes(&bytes)),
                });
            }
        }
    }
    Ok(out)
}

fn rollback_conflict() -> ApiError {
    api_error(
        "ROLLBACK_CONFLICT",
        "The worktree changed after this apply; rerun with --force to restore it.",
    )
}

/// Verify that the worktree still holds what the apply wrote (M-22).
///
/// Markers written before 2026-11-25 have no `applied` records; they keep the
/// legacy behaviour (restore without verification).
fn verify_applied(repo: &Repository, marker: &Marker, force: bool) -> Result<(), ApiError> {
    if force || marker.applied.is_empty() {
        return Ok(());
    }
    for record in &marker.applied {
        let full = resolve_target(repo.root(), &record.path)?;
        match &record.digest {
            Some(expected) => {
                let bytes = match fs::read(&full) {
                    Ok(bytes) => bytes,
                    Err(_) => return Err(rollback_conflict()),
                };
                if &digest_bytes(&bytes) != expected {
                    return Err(rollback_conflict());
                }
            }
            None => {
                if fs::symlink_metadata(&full).is_ok() {
                    return Err(rollback_conflict());
                }
            }
        }
    }
    Ok(())
}

/// Restore the old worktree bytes of one apply transaction.
///
/// Only files that were changed are restored; newly added files are removed.
/// The index and refs are intentionally untouched (ADDON-V2 §4.4). A second
/// rollback of the same transaction is a no-op and returns `0`.
pub fn rollback(repo: &Repository, txid: &str, force: bool) -> Result<u64, ApiError> {
    if !valid_txid(txid) {
        return Err(rollback_missing());
    }
    let marker = read_marker(repo, txid)?;
    if marker.state == STATE_ROLLED_BACK {
        return Ok(0);
    }
    let line = LineId::from_hex(&marker.line_id).map_err(|_| rollback_missing())?;
    let ref_head = repo.head().map_err(map_core)?;
    let base_head = marker
        .base_head
        .as_deref()
        .and_then(|value| ObjectId::from_hex(value).ok());
    let commit_id = marker
        .commit_id
        .as_deref()
        .and_then(|value| ObjectId::from_hex(value).ok());

    // M-26: if the commit landed before the crash, rolling the worktree back
    // would delete committed content. Only restore when the ref still points
    // at the base the apply started from.
    let committed =
        marker.state == STATE_APPLYING && !ref_head.is_zero() && commit_id == Some(ref_head);
    if marker.state == STATE_APPLYING && !committed && base_head != Some(ref_head) {
        return Err(api_error(
            "ROLLBACK_CONFLICT",
            "The ref moved after this apply; refusing to restore the worktree.",
        ));
    }

    if !committed {
        // M-22: refuse to overwrite user edits made after the apply.
        verify_applied(repo, &marker, force)?;
    }

    let mut changes = Vec::new();
    if !committed {
        for record in marker.backups.iter().rev() {
            // Re-resolve before restoring: a parent directory replaced by a
            // symlink/reparse point after the apply must not be followed.
            resolve_target(repo.root(), &record.path).map_err(|_| rollback_missing())?;
            let path = RelPath::parse(&record.path).map_err(|_| rollback_missing())?;
            if record.existed {
                let file = record.file.as_deref().ok_or_else(rollback_missing)?;
                let relative = RepoPath::parse(file).map_err(|_| rollback_missing())?;
                let prefix = format!("{APPLY_DIR}/{txid}/backup/");
                if !relative.as_str().starts_with(&prefix) {
                    return Err(rollback_missing());
                }
                let bytes = fs::read(repo.metro_dir().join(relative.as_str()))
                    .map_err(|_| rollback_missing())?;
                changes.push(WorktreeChange::Put { path, bytes });
            } else {
                changes.push(WorktreeChange::Delete { path });
            }
        }
    }
    let restored = changes.len() as u64;

    let first = if committed {
        let mut next = marker.clone();
        next.state = STATE_APPLIED.to_owned();
        next
    } else {
        rolled_back_marker(&marker)
    };
    let marker_data = marker_bytes(&first)?;
    let marker_path = RepoPath::parse(&marker_repo_path(txid)).map_err(map_vrw)?;
    let vrw = open_vrw(repo)?;
    vrw.transaction(Scope::Line(line), Actor::Cli, |tx| {
        if !changes.is_empty() {
            tx.apply_worktree(&changes)?;
        }
        tx.write_repo_file(&marker_path, &marker_data)?;
        Ok(())
    })
    .map_err(map_vrw)?;

    let head = repo
        .ref_state()
        .map(|state| state.head)
        .unwrap_or(ObjectId::ZERO);
    let action = format!(
        "addon.rollback name={} version={} digest={} txid={txid}",
        marker.addon_name, marker.addon_version, marker.addon_digest
    );
    let _ = crate::audit::record_with(repo.metro_dir(), &action, head, repo.durability());
    Ok(restored)
}

// ---------------------------------------------------------------- request

#[derive(Clone, Debug)]
enum Op {
    Put { path: RelPath, staging: String },
    Delete { path: RelPath },
    Rename { from: RelPath, to: RelPath },
}

#[derive(Clone, Debug)]
struct Request {
    changes: Vec<Op>,
    stage: bool,
    commit: Option<String>,
}

/// A fully validated change, with staging bytes already read.
enum Change {
    Put { path: RelPath, bytes: Vec<u8> },
    Delete { path: RelPath },
    Rename { from: RelPath, to: RelPath },
}

fn parse_request(params: &Value) -> Result<Request, ApiError> {
    let map = params
        .as_object()
        .ok_or_else(|| invalid_params("`params` must be a JSON object."))?;
    for key in map.keys() {
        if !matches!(key.as_str(), "changes" | "stage" | "commit") {
            return Err(invalid_params(format!("Unknown parameter `{key}`.")));
        }
    }

    let changes = parse_changes(map)?;
    let stage = match map.get("stage") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(invalid_params("`stage` must be a boolean.")),
    };
    let commit = parse_commit(map)?;
    Ok(Request {
        changes,
        stage,
        commit,
    })
}

fn parse_changes(params: &Map<String, Value>) -> Result<Vec<Op>, ApiError> {
    let value = match params.get("changes") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(value) => value,
    };
    let array = value
        .as_array()
        .ok_or_else(|| invalid_params("`changes` must be an array."))?;
    if array.len() > MAX_CHANGES {
        return Err(invalid_params(format!(
            "`changes` exceeds the {MAX_CHANGES} entry limit."
        )));
    }

    let mut ops = Vec::with_capacity(array.len());
    let mut touched: BTreeSet<String> = BTreeSet::new();
    for (index, item) in array.iter().enumerate() {
        let object = item
            .as_object()
            .ok_or_else(|| invalid_params(format!("`changes[{index}]` must be a JSON object.")))?;
        let op = object
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_params(format!("`changes[{index}].op` is required.")))?;
        match op {
            "put" => {
                check_op_fields(object, &["op", "path", "staging"], index)?;
                let path = worktree_path(required_str(object, "path", index)?)?;
                let staging = staging_path(required_str(object, "staging", index)?)?;
                insert_unique(&mut touched, path.as_str(), index)?;
                ops.push(Op::Put { path, staging });
            }
            "delete" => {
                check_op_fields(object, &["op", "path"], index)?;
                let path = worktree_path(required_str(object, "path", index)?)?;
                insert_unique(&mut touched, path.as_str(), index)?;
                ops.push(Op::Delete { path });
            }
            "rename" => {
                check_op_fields(object, &["op", "from", "to"], index)?;
                let from = worktree_path(required_str(object, "from", index)?)?;
                let to = worktree_path(required_str(object, "to", index)?)?;
                if from.as_str() == to.as_str() {
                    return Err(invalid_params(format!(
                        "`changes[{index}]` renames a path onto itself."
                    )));
                }
                insert_unique(&mut touched, from.as_str(), index)?;
                insert_unique(&mut touched, to.as_str(), index)?;
                ops.push(Op::Rename { from, to });
            }
            _ => {
                return Err(invalid_params(format!(
                    "`changes[{index}].op` must be put, delete or rename."
                )))
            }
        }
    }
    Ok(ops)
}

fn parse_commit(params: &Map<String, Value>) -> Result<Option<String>, ApiError> {
    let value = match params.get("commit") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value,
    };
    let object = value
        .as_object()
        .ok_or_else(|| invalid_params("`commit` must be an object."))?;
    for key in object.keys() {
        match key.as_str() {
            "message" => {}
            "sign" => {
                return Err(invalid_params(
                    "`commit.sign` is controlled by the host, not by the addon.",
                ))
            }
            _ => return Err(invalid_params(format!("Unknown parameter `commit.{key}`."))),
        }
    }
    let message = object
        .get("message")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_params("`commit.message` is required and must be a string."))?;
    if message.is_empty() {
        return Err(invalid_params("`commit.message` must not be empty."));
    }
    if message.len() > MAX_COMMIT_MESSAGE_BYTES {
        return Err(invalid_params(format!(
            "`commit.message` exceeds the {MAX_COMMIT_MESSAGE_BYTES} byte limit."
        )));
    }
    Ok(Some(message.to_owned()))
}

fn check_op_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
    index: usize,
) -> Result<(), ApiError> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid_params(format!(
                "Unknown parameter `changes[{index}].{key}`."
            )));
        }
    }
    Ok(())
}

fn required_str<'m>(
    object: &'m Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<&'m str, ApiError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_params(format!("`changes[{index}].{key}` is required.")))
}

fn insert_unique(touched: &mut BTreeSet<String>, path: &str, index: usize) -> Result<(), ApiError> {
    if !touched.insert(path.to_owned()) {
        return Err(invalid_params(format!(
            "`changes[{index}]` touches a path that another change already uses."
        )));
    }
    Ok(())
}

fn worktree_path(value: &str) -> Result<RelPath, ApiError> {
    RelPath::parse(value)
        .map_err(|_| invalid_params("A worktree path is not an allowed relative path."))
}

/// Staging names are `/`-separated and must stay inside the private directory.
fn staging_path(value: &str) -> Result<String, ApiError> {
    if value.is_empty()
        || value.contains('\0')
        || value.contains('\\')
        || value.contains(':')
        || value.starts_with('/')
    {
        return Err(invalid_params(
            "A staging path is not an allowed relative path.",
        ));
    }
    let mut components = Vec::new();
    for component in value.split('/') {
        if component.is_empty()
            || component == "."
            || component == ".."
            || is_windows_reserved(component)
        {
            return Err(invalid_params(
                "A staging path is not an allowed relative path.",
            ));
        }
        components.push(component);
    }
    Ok(components.join("/"))
}

/// Mirror of the VRW reserved-name rule; staging files become worktree files.
fn is_windows_reserved(component: &str) -> bool {
    let upper = component.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    matches!(
        stem,
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

// ------------------------------------------------------------- capability

fn check_capabilities(
    request: &Request,
    capabilities: &BTreeSet<Capability>,
) -> Result<(), ApiError> {
    let mut required = BTreeSet::new();
    for op in &request.changes {
        match op {
            Op::Put { .. } | Op::Rename { .. } => {
                required.insert(Capability::WorktreeWrite);
            }
            Op::Delete { .. } => {
                required.insert(Capability::WorktreeDelete);
            }
        }
    }
    if request.stage {
        required.insert(Capability::RepoStage);
    }
    if request.commit.is_some() {
        required.insert(Capability::RepoCommit);
    }
    for capability in Capability::ALL {
        if required.contains(&capability) && !capabilities.contains(&capability) {
            return Err(ApiError {
                code: "PERMISSION_DENIED",
                message: format!("missing capability: {}", capability.as_str()),
                data: Some(json!({ "capability": capability.as_str() })),
            });
        }
    }
    Ok(())
}

// ------------------------------------------------------------ validation

fn open_line_repo(repo: &Repository, line: LineId) -> Result<Repository, ApiError> {
    let name = repo
        .metro_dir()
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| api_error("INTERNAL_ERROR", "The repository could not be opened."))?;
    Repository::open_named(repo.root(), name)
        .and_then(|handle| handle.select_line(line))
        .map_err(|_| invalid_params("The pinned line is not available."))
}

fn ensure_targets_clean(repo: &Repository, ops: &[Op]) -> Result<(), ApiError> {
    let status = repo.status().map_err(map_core)?;
    let unstaged: BTreeSet<&str> = status
        .unstaged
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    let untracked: BTreeSet<&str> = status.untracked.iter().map(String::as_str).collect();
    let mut dirty: Vec<String> = Vec::new();
    for path in changed_paths(ops) {
        if unstaged.contains(path.as_str()) || untracked.contains(path.as_str()) {
            dirty.push(path);
        }
    }
    if dirty.is_empty() {
        return Ok(());
    }
    dirty.sort();
    dirty.truncate(64);
    Err(ApiError {
        code: "WORKTREE_DIRTY",
        message: "A target path has unstaged or untracked changes.".to_owned(),
        data: Some(json!({ "paths": dirty })),
    })
}

fn prepare_changes(
    ctx: &ApplyContext<'_>,
    ops: &[Op],
    deadline: Instant,
) -> Result<Vec<Change>, ApiError> {
    let root = ctx.repo.root();
    let mut staging_total = 0u64;
    let mut changes = Vec::with_capacity(ops.len());
    for op in ops {
        check_deadline(deadline)?;
        match op {
            Op::Put { path, staging } => {
                inspect_target(&resolve_target(root, path.as_str())?)?;
                let bytes = read_staging(ctx.staging, staging, &mut staging_total)?;
                changes.push(Change::Put {
                    path: path.clone(),
                    bytes,
                });
            }
            Op::Delete { path } => {
                let full = resolve_target(root, path.as_str())?;
                if inspect_target(&full)?.is_none() {
                    return Err(api_error(
                        "APPLY_CONFLICT",
                        "A delete target does not exist.",
                    ));
                }
                changes.push(Change::Delete { path: path.clone() });
            }
            Op::Rename { from, to } => {
                let full = resolve_target(root, from.as_str())?;
                if inspect_target(&full)?.is_none() {
                    return Err(api_error(
                        "APPLY_CONFLICT",
                        "A rename source does not exist.",
                    ));
                }
                inspect_target(&resolve_target(root, to.as_str())?)?;
                changes.push(Change::Rename {
                    from: from.clone(),
                    to: to.clone(),
                });
            }
        }
    }
    Ok(changes)
}

fn resolve_target(root: &Path, path: &str) -> Result<PathBuf, ApiError> {
    crate::worktree::safe_worktree_path(root, path).map_err(|error| match error {
        CoreError::SymlinkUnsupported(_) => {
            staging_invalid("A worktree path crosses a symlink or reparse point.")
        }
        _ => invalid_params("A worktree path is not an allowed relative path."),
    })
}

/// Validate an existing target (or note that it does not exist).
fn inspect_target(full: &Path) -> Result<Option<fs::Metadata>, ApiError> {
    match fs::symlink_metadata(full) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || crate::worktree::is_reparse_point(&metadata) {
                return Err(staging_invalid(
                    "Symlinks and reparse points are not allowed.",
                ));
            }
            if !metadata.is_file() {
                return Err(api_error(
                    "APPLY_CONFLICT",
                    "A target path is not a regular file.",
                ));
            }
            Ok(Some(metadata))
        }
        Err(error) if crate::worktree::is_missing(&error) => Ok(None),
        Err(_) => Err(api_error(
            "APPLY_CONFLICT",
            "A target path could not be inspected.",
        )),
    }
}

fn read_staging(root: &Path, relative: &str, total: &mut u64) -> Result<Vec<u8>, ApiError> {
    let root_metadata = fs::symlink_metadata(root)
        .map_err(|_| staging_invalid("The staging directory is not available."))?;
    if !root_metadata.is_dir()
        || root_metadata.file_type().is_symlink()
        || crate::worktree::is_reparse_point(&root_metadata)
    {
        return Err(staging_invalid(
            "The staging directory is not a regular directory.",
        ));
    }
    let canonical_root = fs::canonicalize(root)
        .map_err(|_| staging_invalid("The staging directory is not available."))?;

    let mut current = root.to_path_buf();
    for component in relative.split('/') {
        current.push(component);
        let metadata = fs::symlink_metadata(&current)
            .map_err(|_| staging_invalid("A staging file is not available."))?;
        if metadata.file_type().is_symlink() || crate::worktree::is_reparse_point(&metadata) {
            return Err(staging_invalid(
                "Symlinks and reparse points are not allowed in staging.",
            ));
        }
    }

    let metadata = fs::symlink_metadata(&current)
        .map_err(|_| staging_invalid("A staging file is not available."))?;
    if !metadata.is_file() {
        return Err(staging_invalid("A staging entry is not a regular file."));
    }
    if metadata.len() > MAX_STAGING_FILE_BYTES {
        return Err(staging_invalid(format!(
            "A staging file exceeds the {MAX_STAGING_FILE_BYTES} byte limit."
        )));
    }
    *total = total.saturating_add(metadata.len());
    if *total > MAX_STAGING_TOTAL_BYTES {
        return Err(staging_invalid(format!(
            "The staging data exceeds the {MAX_STAGING_TOTAL_BYTES} byte limit."
        )));
    }

    // Belt and braces against a path replaced between the component walk and
    // the read. `fs::read` itself may still race a concurrent writer; staging
    // is private to the running addon, so an addon racing itself is its own
    // problem (documented limitation).
    let canonical = fs::canonicalize(&current)
        .map_err(|_| staging_invalid("A staging file is not available."))?;
    if !canonical.starts_with(&canonical_root) {
        return Err(staging_invalid(
            "A staging path escapes the staging directory.",
        ));
    }
    fs::read(&current).map_err(|_| staging_invalid("A staging file could not be read."))
}

// --------------------------------------------------------------- backups

struct Backup {
    path: String,
    existed: bool,
    bytes: Option<Vec<u8>>,
    /// Permission bits of an existing executable target (Unix only).
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: Option<u32>,
}

fn plan_backups(root: &Path, changes: &[Change]) -> Result<Vec<Backup>, ApiError> {
    let mut total = 0u64;
    let mut backups = Vec::new();
    for change in changes {
        match change {
            Change::Put { path, .. } => {
                push_backup(root, path.as_str(), false, &mut backups, &mut total)?;
            }
            Change::Delete { path } => {
                push_backup(root, path.as_str(), true, &mut backups, &mut total)?;
            }
            Change::Rename { from, to } => {
                push_backup(root, from.as_str(), true, &mut backups, &mut total)?;
                push_backup(root, to.as_str(), false, &mut backups, &mut total)?;
            }
        }
    }
    Ok(backups)
}

fn push_backup(
    root: &Path,
    path: &str,
    require_existing: bool,
    backups: &mut Vec<Backup>,
    total: &mut u64,
) -> Result<(), ApiError> {
    let full = resolve_target(root, path)?;
    match inspect_target(&full)? {
        Some(metadata) => {
            *total = total.saturating_add(metadata.len());
            if *total > MAX_BACKUP_TOTAL_BYTES {
                return Err(api_error(
                    "APPLY_CONFLICT",
                    "The worktree backup size limit was exceeded.",
                ));
            }
            let bytes = fs::read(&full).map_err(|_| {
                api_error("APPLY_CONFLICT", "A target path could not be backed up.")
            })?;
            backups.push(Backup {
                path: path.to_owned(),
                existed: true,
                bytes: Some(bytes),
                mode: executable_mode(&metadata),
            });
        }
        None if require_existing => {
            return Err(api_error(
                "APPLY_CONFLICT",
                "A source path disappeared during the apply.",
            ))
        }
        None => backups.push(Backup {
            path: path.to_owned(),
            existed: false,
            bytes: None,
            mode: None,
        }),
    }
    Ok(())
}

#[cfg(unix)]
fn executable_mode(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let mode = metadata.permissions().mode() & 0o7777;
    (mode & 0o111 != 0).then_some(mode)
}

#[cfg(not(unix))]
fn executable_mode(_metadata: &fs::Metadata) -> Option<u32> {
    None
}

// ---------------------------------------------------------------- marker

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    txid: String,
    state: String,
    created_ns: i64,
    line_id: String,
    addon_name: String,
    addon_version: String,
    addon_digest: String,
    changed: Vec<String>,
    #[serde(default)]
    backups: Vec<BackupRecord>,
    /// Head the apply started from (M-26).
    #[serde(default)]
    base_head: Option<String>,
    /// Commit created by this apply, written before the ref update (M-26).
    #[serde(default)]
    commit_id: Option<String>,
    /// BLAKE3 of the encoded `index.next` (diagnostics, M-26).
    #[serde(default)]
    index_digest: Option<String>,
    /// Content written by the apply, per path (M-22).
    #[serde(default)]
    applied: Vec<AppliedRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppliedRecord {
    path: String,
    /// `blake3:<hex>` after the apply; `None` means the path was deleted.
    digest: Option<String>,
}

type ApplyOutcome = Result<(Option<String>, Vec<AppliedRecord>), ApiError>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupRecord {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    existed: bool,
}

#[allow(clippy::too_many_arguments)]
fn build_marker(
    ctx: &ApplyContext<'_>,
    txid: &str,
    changed: &[String],
    backups: &[Backup],
    state: &str,
    base_head: ObjectId,
    commit_id: Option<ObjectId>,
    index_digest: Option<&str>,
    applied: &[AppliedRecord],
) -> Marker {
    let records = backups
        .iter()
        .enumerate()
        .map(|(index, backup)| BackupRecord {
            path: backup.path.clone(),
            file: backup
                .bytes
                .as_ref()
                .map(|_| format!("{APPLY_DIR}/{txid}/backup/{index}")),
            existed: backup.existed,
        })
        .collect();
    Marker {
        version: MARKER_VERSION,
        txid: txid.to_owned(),
        state: state.to_owned(),
        created_ns: now_ns(),
        line_id: ctx.line_id.to_hex(),
        addon_name: ctx.addon_name.to_owned(),
        addon_version: ctx.addon_version.to_owned(),
        addon_digest: ctx.addon_digest.to_owned(),
        changed: changed.to_vec(),
        backups: records,
        base_head: Some(base_head.to_hex()),
        commit_id: commit_id.map(|id| id.to_hex()),
        index_digest: index_digest.map(str::to_owned),
        applied: applied.to_vec(),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_marker_and_backups(
    vrw: &Vrw,
    ctx: &ApplyContext<'_>,
    txid: &str,
    changed: &[String],
    backups: &[Backup],
    state: &str,
    base_head: ObjectId,
    applied: &[AppliedRecord],
) -> Result<(), ApiError> {
    let mut backup_paths = Vec::new();
    for (index, backup) in backups.iter().enumerate() {
        if let Some(bytes) = &backup.bytes {
            let path = format!("{APPLY_DIR}/{txid}/backup/{index}");
            let path = RepoPath::parse(&path).map_err(map_vrw)?;
            backup_paths.push((path, bytes.as_slice()));
        }
    }
    let marker = build_marker(
        ctx, txid, changed, backups, state, base_head, None, None, applied,
    );
    let marker_data = marker_bytes(&marker)?;
    let marker_path = RepoPath::parse(&marker_repo_path(txid)).map_err(map_vrw)?;
    vrw.transaction(Scope::Line(ctx.line_id), Actor::Cli, |tx| {
        for (path, bytes) in &backup_paths {
            tx.write_repo_file(path, bytes)?;
        }
        tx.write_repo_file(&marker_path, &marker_data)?;
        Ok(())
    })
    .map_err(map_vrw)
}

#[allow(clippy::too_many_arguments)]
fn write_marker(
    vrw: &Vrw,
    ctx: &ApplyContext<'_>,
    txid: &str,
    changed: &[String],
    backups: &[Backup],
    state: &str,
    base_head: ObjectId,
    commit_id: Option<ObjectId>,
    index_digest: Option<&str>,
    applied: &[AppliedRecord],
) -> Result<(), ApiError> {
    let marker = build_marker(
        ctx,
        txid,
        changed,
        backups,
        state,
        base_head,
        commit_id,
        index_digest,
        applied,
    );
    let data = marker_bytes(&marker)?;
    let path = RepoPath::parse(&marker_repo_path(txid)).map_err(map_vrw)?;
    vrw.transaction(Scope::Line(ctx.line_id), Actor::Cli, |tx| {
        tx.write_repo_file(&path, &data)
    })
    .map_err(map_vrw)
}

fn marker_bytes(marker: &Marker) -> Result<Vec<u8>, ApiError> {
    toml::to_string_pretty(marker)
        .map(String::into_bytes)
        .map_err(|_| {
            api_error(
                "INTERNAL_ERROR",
                "The transaction marker could not be encoded.",
            )
        })
}

fn marker_repo_path(txid: &str) -> String {
    format!("{APPLY_DIR}/{txid}/{MARKER_FILE}")
}

/// Write the marker inside the apply transaction (CoreError flavour).
#[allow(clippy::too_many_arguments)]
fn write_marker_in_tx(
    tx: &metro_vrw::Tx<'_>,
    ctx: &ApplyContext<'_>,
    txid: &str,
    changed: &[String],
    backups: &[Backup],
    state: &str,
    base_head: ObjectId,
    commit_id: Option<ObjectId>,
    index_digest: Option<&str>,
    applied: &[AppliedRecord],
) -> Result<(), CoreError> {
    let marker = build_marker(
        ctx,
        txid,
        changed,
        backups,
        state,
        base_head,
        commit_id,
        index_digest,
        applied,
    );
    let data = marker_bytes(&marker).map_err(|error| CoreError::Config(error.message))?;
    let path = RepoPath::parse(&marker_repo_path(txid))?;
    tx.write_repo_file(&path, &data)?;
    Ok(())
}

fn read_marker(repo: &Repository, txid: &str) -> Result<Marker, ApiError> {
    let relative = RepoPath::parse(&marker_repo_path(txid)).map_err(|_| rollback_missing())?;
    let path = repo.metro_dir().join(relative.as_str());
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return Err(rollback_missing()),
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| rollback_missing())?;
    let marker: Marker = toml::from_str(text).map_err(|_| rollback_missing())?;
    if marker.version != MARKER_VERSION || marker.txid != txid {
        return Err(rollback_missing());
    }
    Ok(marker)
}

fn rolled_back_marker(marker: &Marker) -> Marker {
    let mut next = marker.clone();
    next.state = STATE_ROLLED_BACK.to_owned();
    next
}

/// One row for `metro addon apply --list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyEntry {
    pub txid: String,
    pub state: String,
    pub line_id: String,
    pub addon_name: String,
    pub addon_version: String,
    pub created_ns: i64,
    pub commit_id: Option<String>,
}

/// List apply markers (newest first). Unreadable markers are skipped.
pub fn list(repo: &Repository) -> Result<Vec<ApplyEntry>, ApiError> {
    let dir = repo.metro_dir().join(APPLY_DIR);
    let mut entries = Vec::new();
    if !dir.is_dir() {
        return Ok(entries);
    }
    let dir_iter =
        fs::read_dir(&dir).map_err(|_| api_error("INTERNAL_ERROR", "Cannot read apply dir."))?;
    for entry in dir_iter {
        let Ok(entry) = entry else { continue };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let marker_path = entry.path().join(MARKER_FILE);
        let Ok(text) = fs::read_to_string(&marker_path) else {
            continue;
        };
        let Ok(marker) = toml::from_str::<Marker>(&text) else {
            continue;
        };
        if marker.version != MARKER_VERSION {
            continue;
        }
        entries.push(ApplyEntry {
            txid: marker.txid,
            state: marker.state,
            line_id: marker.line_id,
            addon_name: marker.addon_name,
            addon_version: marker.addon_version,
            created_ns: marker.created_ns,
            commit_id: marker.commit_id,
        });
    }
    entries.sort_by(|left, right| right.created_ns.cmp(&left.created_ns));
    Ok(entries)
}

/// Result of `metro addon apply --prune`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub removed: usize,
    pub kept: usize,
}

/// Remove old apply transactions (M-24).
///
/// Only `applied` / `rolled_back` / `failed` markers older than
/// `older_than_ns` are removed. `preparing` / `applying` and unreadable
/// markers are always kept.
pub fn prune(repo: &Repository, older_than_ns: i64) -> Result<PruneReport, ApiError> {
    let dir = repo.metro_dir().join(APPLY_DIR);
    if !dir.is_dir() {
        return Ok(PruneReport::default());
    }
    let mut report = PruneReport::default();
    let entries = fs::read_dir(&dir)
        .map_err(|_| api_error("INTERNAL_ERROR", "Cannot read the apply directory."))?;
    for entry in entries {
        let Ok(entry) = entry else {
            report.kept += 1;
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            report.kept += 1;
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let marker_path = entry.path().join(MARKER_FILE);
        let text = match fs::read_to_string(&marker_path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                report.kept += 1;
                continue;
            }
            Err(_) => return Err(api_error("INTERNAL_ERROR", "Cannot read an apply marker.")),
        };
        let marker: Marker = match toml::from_str(&text) {
            Ok(marker) => marker,
            // A corrupt marker may still be needed for a manual recovery.
            Err(_) => {
                report.kept += 1;
                continue;
            }
        };
        let removable = matches!(
            marker.state.as_str(),
            STATE_APPLIED | STATE_ROLLED_BACK | STATE_FAILED
        ) && marker.created_ns <= older_than_ns;
        if removable {
            metro_vrw::remove_dir_all(&entry.path())
                .map_err(|error| map_core(CoreError::from(error)))?;
            report.removed += 1;
        } else {
            report.kept += 1;
        }
    }
    Ok(report)
}

/// Return the txid of an `applying` marker for `line`, if any.
///
/// Mutating operations call this under the line lock (M-25). An unreadable
/// marker is an error: guessing could apply on top of a half-applied tree.
pub(crate) fn incomplete_apply(
    metro_dir: &Path,
    line: LineId,
) -> Result<Option<String>, CoreError> {
    let dir = metro_dir.join(APPLY_DIR);
    if !dir.is_dir() {
        return Ok(None);
    }
    let expected = line.to_hex();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let marker_path = entry.path().join(MARKER_FILE);
        let text = match fs::read_to_string(&marker_path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let marker: Marker = toml::from_str(&text).map_err(|error| {
            CoreError::Config(format!(
                "addon apply marker {}: {error}",
                marker_path.display()
            ))
        })?;
        if marker.state == STATE_APPLYING && marker.line_id == expected {
            return Ok(Some(marker.txid));
        }
    }
    Ok(None)
}

// ------------------------------------------------------------- applying

#[allow(clippy::too_many_arguments)]
fn apply_changes(
    ctx: &ApplyContext<'_>,
    line_repo: &Repository,
    request: &Request,
    changes: &[Change],
    backups: &[Backup],
    txid: &str,
    changed: &[String],
    base_head: ObjectId,
    deadline: Instant,
) -> ApplyOutcome {
    let worktree_changes = worktree_changes(changes);
    let mut add = Vec::new();
    let mut remove = Vec::new();
    for change in changes {
        match change {
            Change::Put { path, .. } => add.push(path.as_str().to_owned()),
            Change::Delete { path } => remove.push(path.as_str().to_owned()),
            Change::Rename { from, to } => {
                remove.push(from.as_str().to_owned());
                add.push(to.as_str().to_owned());
            }
        }
    }

    // One lock for worktree + index + commit (M-20). The index is assembled in
    // memory and written only through the commit protocol, so a failed commit
    // leaves no phantom staged entries (M-23).
    let mut outcome: Option<ApplyOutcome> = None;
    line_repo
        .with_line_tx(|tx| {
            outcome = Some((|| -> ApplyOutcome {
                // From here on a crash must be recovered: switch the marker
                // from `preparing` to `applying` inside the same lock.
                write_marker_in_tx(
                    tx,
                    ctx,
                    txid,
                    changed,
                    backups,
                    STATE_APPLYING,
                    base_head,
                    None,
                    None,
                    &[],
                )
                .map_err(map_core)?;
                tx.apply_worktree(&worktree_changes).map_err(map_vrw)?;
                restore_exec_modes(ctx.repo.root(), changes, backups);
                let applied = applied_records(ctx.repo.root(), changes)?;
                // Record the applied content so rollback can detect edits made
                // after the apply (M-22).
                write_marker_in_tx(
                    tx,
                    ctx,
                    txid,
                    changed,
                    backups,
                    STATE_APPLYING,
                    base_head,
                    None,
                    None,
                    &applied,
                )
                .map_err(map_core)?;
                check_deadline(deadline)?;

                if !request.stage && request.commit.is_none() {
                    return Ok((None, applied));
                }
                let mut index = line_repo.open_index_tx(tx).map_err(map_core)?;
                if request.stage && (!add.is_empty() || !remove.is_empty()) {
                    index.written_at_ns = now_ns();
                    line_repo
                        .stage_paths_into_index_tx(tx, &mut index, &add, &remove)
                        .map_err(map_core)?;
                    check_deadline(deadline)?;
                }
                match &request.commit {
                    Some(message) => {
                        check_deadline(deadline)?;
                        let commit = line_repo
                            .commit_index_with_tx_hook(
                                tx,
                                index,
                                message,
                                &[],
                                false,
                                None,
                                &[],
                                false,
                                |tx, commit_id, next_index| {
                                    let digest = next_index.encode().ok().map(|bytes| {
                                        format!("blake3:{}", blake3::hash(&bytes).to_hex())
                                    });
                                    write_marker_in_tx(
                                        tx,
                                        ctx,
                                        txid,
                                        changed,
                                        backups,
                                        STATE_APPLYING,
                                        base_head,
                                        Some(commit_id),
                                        digest.as_deref(),
                                        &applied,
                                    )
                                },
                            )
                            .map_err(map_core)?;
                        Ok((Some(commit.to_string()), applied))
                    }
                    None => {
                        if request.stage {
                            line_repo.write_index_tx(tx, &index).map_err(map_core)?;
                        }
                        Ok((None, applied))
                    }
                }
            })());
            Ok(())
        })
        .map_err(map_core)?;
    outcome.unwrap_or_else(|| {
        Err(api_error(
            "INTERNAL_ERROR",
            "The apply transaction ended without a result.",
        ))
    })
}

fn worktree_changes(changes: &[Change]) -> Vec<WorktreeChange> {
    let mut out = Vec::with_capacity(changes.len());
    for change in changes {
        match change {
            Change::Put { path, bytes } => out.push(WorktreeChange::Put {
                path: path.clone(),
                bytes: bytes.clone(),
            }),
            Change::Delete { path } => out.push(WorktreeChange::Delete { path: path.clone() }),
            Change::Rename { from, to } => {
                // `fs::rename` does not replace an existing destination on
                // Windows. `Delete` before `Rename` makes the behaviour the
                // same everywhere; a missing destination is a no-op.
                out.push(WorktreeChange::Delete { path: to.clone() });
                out.push(WorktreeChange::Rename {
                    from: from.clone(),
                    to: to.clone(),
                });
            }
        }
    }
    out
}

fn restore_exec_modes(root: &Path, changes: &[Change], backups: &[Backup]) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for change in changes {
            let path = match change {
                Change::Put { path, .. } => Some(path.as_str()),
                Change::Rename { to, .. } => Some(to.as_str()),
                Change::Delete { .. } => None,
            };
            let Some(path) = path else { continue };
            let Some(mode) = backups
                .iter()
                .find(|backup| backup.path == path)
                .and_then(|backup| backup.mode)
            else {
                continue;
            };
            let full = root.join(path);
            if let Ok(metadata) = fs::symlink_metadata(&full) {
                let mut permissions = metadata.permissions();
                permissions.set_mode(mode);
                let _ = fs::set_permissions(&full, permissions);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (root, changes, backups);
    }
}

fn restore_backups(vrw: &Vrw, line: LineId, backups: &[Backup]) -> Result<(), ApiError> {
    let mut changes = Vec::new();
    for backup in backups.iter().rev() {
        let Ok(path) = RelPath::parse(&backup.path) else {
            continue;
        };
        match &backup.bytes {
            Some(bytes) => changes.push(WorktreeChange::Put {
                path,
                bytes: bytes.clone(),
            }),
            None => changes.push(WorktreeChange::Delete { path }),
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    vrw.transaction(Scope::Line(line), Actor::Cli, |tx| {
        tx.apply_worktree(&changes)
    })
    .map_err(map_vrw)
}

// --------------------------------------------------------------- helpers

fn changed_paths(ops: &[Op]) -> Vec<String> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            Op::Put { path, .. } | Op::Delete { path } => out.push(path.as_str().to_owned()),
            Op::Rename { from, to } => {
                out.push(from.as_str().to_owned());
                out.push(to.as_str().to_owned());
            }
        }
    }
    out
}

fn line_name(repo: &Repository, line: LineId) -> String {
    repo.line_store()
        .read(line)
        .ok()
        .flatten()
        .map(|meta| meta.name)
        .unwrap_or_else(|| line.to_hex())
}

fn open_vrw(repo: &Repository) -> Result<Vrw, ApiError> {
    Vrw::open_standard(
        repo.root(),
        Policy::critical(),
        repo.config().max_object_size,
    )
    .map_err(map_vrw)
}

fn new_txid(ctx: &ApplyContext<'_>) -> String {
    let now = now_ns();
    let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
    let mut input = Vec::new();
    input.extend_from_slice(&now.to_le_bytes());
    input.extend_from_slice(&std::process::id().to_le_bytes());
    input.extend_from_slice(&nonce.to_le_bytes());
    input.extend_from_slice(ctx.addon_name.as_bytes());
    input.extend_from_slice(ctx.addon_version.as_bytes());
    input.extend_from_slice(ctx.addon_digest.as_bytes());
    input.extend_from_slice(ctx.staging.to_string_lossy().as_bytes());
    let hash = blake3::hash(&input).to_hex();
    format!(
        "{:016x}{:08x}{}",
        now as u64,
        std::process::id(),
        &hash[..8]
    )
}

fn valid_txid(txid: &str) -> bool {
    (16..=64).contains(&txid.len())
        && txid
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn check_deadline(deadline: Instant) -> Result<(), ApiError> {
    if Instant::now() >= deadline {
        Err(api_error(
            "APPLY_TIMEOUT",
            format!("`repo.apply` exceeded the {APPLY_TIMEOUT_SECS} second budget."),
        ))
    } else {
        Ok(())
    }
}

fn audit_apply(repo: &Repository, action: &str, ctx: &ApplyContext<'_>, txid: &str) {
    let head = repo
        .ref_state()
        .map(|state| state.head)
        .unwrap_or(ObjectId::ZERO);
    let detail = format!(
        "{action} name={} version={} digest={} txid={txid}",
        ctx.addon_name, ctx.addon_version, ctx.addon_digest
    );
    let _ = crate::audit::record_with(repo.metro_dir(), &detail, head, repo.durability());
}

// ---------------------------------------------------------------- errors

fn api_error(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        data: None,
    }
}

fn invalid_params(message: impl Into<String>) -> ApiError {
    api_error("INVALID_PARAMS", message)
}

fn staging_invalid(message: impl Into<String>) -> ApiError {
    api_error("STAGING_INVALID", message)
}

fn rollback_missing() -> ApiError {
    api_error("ROLLBACK_MISSING", "The transaction id was not found.")
}

fn map_core(error: CoreError) -> ApiError {
    match error {
        CoreError::SymlinkUnsupported(_) => {
            staging_invalid("A path crosses a symlink or reparse point.")
        }
        CoreError::InvalidPath(_) | CoreError::InvalidRevision(_) => {
            invalid_params("The request is not valid for this repository.")
        }
        CoreError::Storage(metro_storage::StorageError::LockBusy) => {
            api_error("APPLY_CONFLICT", "The repository is busy; retry.")
        }
        CoreError::RebaseRequired(message) => api_error(
            "APPLY_CONFLICT",
            format!(
                "The repository index is out of date ({message}); run `metro fsck --rebuild-index` and retry."
            ),
        ),
        CoreError::ApplyIncomplete(txid) => api_error(
            "APPLY_CONFLICT",
            format!("An addon apply is incomplete (txid {txid}); roll it back first."),
        ),
        _ => api_error("INTERNAL_ERROR", "The apply operation failed."),
    }
}

fn map_vrw(error: VrwError) -> ApiError {
    match error {
        VrwError::PathDenied(_) => invalid_params("A path is not allowed."),
        VrwError::CapabilityDenied(_) => api_error(
            "PERMISSION_DENIED",
            "The host refused the write for this actor.",
        ),
        VrwError::LockBusy => api_error("APPLY_CONFLICT", "The repository is busy; retry."),
        VrwError::Staging(_) => staging_invalid("The staging transaction failed."),
        _ => api_error("INTERNAL_ERROR", "The apply transaction failed."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const TEST_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-addon-apply-{tag}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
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
        _dir: TestDir,
        repo: Repository,
    }

    fn fixture(tag: &str) -> Fixture {
        let dir = TestDir::new(tag);
        let repo = Repository::init(dir.path(), "Test", "test@example.com").unwrap();
        Fixture { _dir: dir, repo }
    }

    fn write(dir: &TestDir, path: &str, bytes: &[u8]) {
        let full = dir.path().join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, bytes).unwrap();
    }

    fn commit_all(repo: &Repository, message: &str) {
        repo.add_paths(&[".".to_owned()]).unwrap();
        repo.commit(message).unwrap();
    }

    fn all_capabilities() -> BTreeSet<Capability> {
        Capability::ALL.into_iter().collect()
    }

    fn ctx<'a>(
        repo: &'a Repository,
        staging: &'a Path,
        capabilities: &'a BTreeSet<Capability>,
    ) -> ApplyContext<'a> {
        ApplyContext {
            repo,
            line_id: repo.line_id(),
            staging,
            capabilities,
            addon_name: "example-tool",
            addon_version: "1.2.3",
            addon_digest: TEST_DIGEST,
        }
    }

    #[test]
    fn applies_put_delete_rename_with_stage_and_commit() {
        let fixture = fixture("happy");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "keep.txt", b"keep\n");
        write(dir, "edit.txt", b"old\n");
        write(dir, "gone.txt", b"gone\n");
        write(dir, "move.txt", b"move\n");
        commit_all(repo, "base");

        let staging = TestDir::new("happy-staging");
        fs::write(staging.path().join("edit.txt"), b"new\n").unwrap();

        let params = json!({
            "changes": [
                {"op": "put", "path": "edit.txt", "staging": "edit.txt"},
                {"op": "delete", "path": "gone.txt"},
                {"op": "rename", "from": "move.txt", "to": "dst/moved.txt"}
            ],
            "stage": true,
            "commit": {"message": "apply things"}
        });
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);
        let result = apply(&context, &params).unwrap();

        assert_eq!(fs::read(dir.path().join("edit.txt")).unwrap(), b"new\n");
        assert!(!dir.path().join("gone.txt").exists());
        assert!(!dir.path().join("move.txt").exists());
        assert_eq!(
            fs::read(dir.path().join("dst/moved.txt")).unwrap(),
            b"move\n"
        );
        assert_eq!(fs::read(dir.path().join("keep.txt")).unwrap(), b"keep\n");
        assert_eq!(
            result["changed"],
            json!(["edit.txt", "gone.txt", "move.txt", "dst/moved.txt"])
        );
        assert_eq!(result["staged"], json!(true));
        assert_eq!(result["line"], json!("central"));
        let commit = result["commit"].as_str().unwrap();
        assert!(commit.starts_with("b3:"), "{commit}");
        let txid = result["txid"].as_str().unwrap();
        let marker = dir
            .path()
            .join(".metro/addons/apply")
            .join(txid)
            .join("marker.toml");
        assert!(marker.is_file());
        assert!(fs::read_to_string(&marker)
            .unwrap()
            .contains("state = \"applied\""));

        let reopened = Repository::open(dir.path()).unwrap();
        assert_eq!(reopened.head().unwrap().to_string(), commit);
        assert_eq!(reopened.log(1).unwrap()[0].commit.message(), "apply things");
        let status = reopened.status().unwrap();
        assert!(status.staged.is_empty(), "{status:?}");
        assert!(status.unstaged.is_empty(), "{status:?}");
        assert!(status.untracked.is_empty(), "{status:?}");
    }

    #[cfg(feature = "fault")]
    #[test]
    fn failed_commit_leaves_no_phantom_staged_entries() {
        use metro_test_support::{clear, install, FaultPoint};

        let fixture = fixture("commit-fail");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "keep.txt", b"keep\n");
        commit_all(repo, "base");

        let staging = TestDir::new("commit-fail-staging");
        fs::write(staging.path().join("new.txt"), b"new\n").unwrap();
        let params = json!({
            "changes": [
                {"op": "put", "path": "new.txt", "staging": "new.txt"}
            ],
            "stage": true,
            "commit": {"message": "must fail"}
        });
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);

        // Fail after `index.next` is written but before the ref moves.
        let _plan = install(FaultPoint::BeforeRefReplace);
        let result = apply(&context, &params);
        clear();

        assert!(result.is_err(), "injected ref failure must abort apply");
        // The worktree is restored and the index still holds the old base:
        // nothing was staged on disk (M-23).
        assert!(!dir.path().join("new.txt").exists());
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty(), "{status:?}");
        assert!(status.unstaged.is_empty(), "{status:?}");

        // Recovery discards the stale index.next without rebuilding the index.
        let reopened = Repository::open(dir.path()).unwrap();
        reopened.recover().unwrap();
        let status = reopened.status().unwrap();
        assert!(status.staged.is_empty(), "{status:?}");
        assert!(!dir.path().join("new.txt").exists());
    }

    #[test]
    fn concurrent_applies_leave_a_consistent_repository() {
        let fixture = fixture("concurrent");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "base.txt", b"base\n");
        commit_all(repo, "base");

        let staging_one = TestDir::new("concurrent-one");
        let staging_two = TestDir::new("concurrent-two");
        fs::write(staging_one.path().join("one.txt"), b"one\n").unwrap();
        fs::write(staging_two.path().join("two.txt"), b"two\n").unwrap();

        let repo_one = Repository::open(dir.path()).unwrap();
        let repo_two = Repository::open(dir.path()).unwrap();
        let capabilities = all_capabilities();
        let ctx_one = ctx(&repo_one, staging_one.path(), &capabilities);
        let ctx_two = ctx(&repo_two, staging_two.path(), &capabilities);
        let barrier = std::sync::Barrier::new(2);
        let (first, second) = std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                barrier.wait();
                apply(
                    &ctx_one,
                    &json!({"changes": [{"op": "put", "path": "one.txt", "staging": "one.txt"}],
                            "stage": true}),
                )
            });
            let two = scope.spawn(|| {
                barrier.wait();
                apply(
                    &ctx_two,
                    &json!({"changes": [{"op": "put", "path": "two.txt", "staging": "two.txt"}],
                            "stage": true}),
                )
            });
            (one.join().unwrap(), two.join().unwrap())
        });

        assert!(
            first.is_ok() || second.is_ok(),
            "both concurrent applies failed: {first:?} / {second:?}"
        );
        for result in [&first, &second] {
            if let Err(error) = result {
                assert_eq!(error.code, "APPLY_CONFLICT");
            }
        }
        assert!(repo.fsck().unwrap().ok());
        let status = repo.status().unwrap();
        assert!(
            status
                .staged
                .iter()
                .all(|entry| entry.path == "one.txt" || entry.path == "two.txt"),
            "{status:?}"
        );
        assert!(status.untracked.is_empty(), "{status:?}");
    }

    #[test]
    fn rejects_dirty_and_untracked_targets_without_applying_anything() {
        let fixture = fixture("dirty");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"clean\n");
        commit_all(repo, "base");
        let head = repo.head().unwrap();

        write(dir, "a.txt", b"dirty\n");
        write(dir, "u.txt", b"untracked\n");
        let staging = TestDir::new("dirty-staging");

        let params = json!({
            "changes": [
                {"op": "put", "path": "a.txt", "staging": "a.txt"},
                {"op": "put", "path": "u.txt", "staging": "u.txt"}
            ],
            "stage": true
        });
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);
        let error = apply(&context, &params).unwrap_err();

        assert_eq!(error.code, "WORKTREE_DIRTY");
        assert_eq!(
            error.data.as_ref().unwrap()["paths"],
            json!(["a.txt", "u.txt"])
        );
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"dirty\n");
        assert_eq!(fs::read(dir.path().join("u.txt")).unwrap(), b"untracked\n");
        assert_eq!(repo.head().unwrap(), head);
        assert!(repo.status().unwrap().staged.is_empty());
        assert!(!dir.path().join(".metro/addons/apply").exists());
    }

    #[test]
    fn rejects_unsafe_worktree_and_staging_paths() {
        let fixture = fixture("paths");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"a\n");
        commit_all(repo, "base");
        let staging = TestDir::new("paths-staging");
        fs::write(staging.path().join("a.txt"), b"new\n").unwrap();
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);

        for value in [
            "../a.txt",
            "/etc/passwd",
            ".metro/config.toml",
            "C:/a.txt",
            "a\\b",
        ] {
            let params = json!({
                "changes": [{"op": "put", "path": value, "staging": "a.txt"}]
            });
            let error = apply(&context, &params).unwrap_err();
            assert_eq!(error.code, "INVALID_PARAMS", "{value}: {error:?}");
        }

        for value in ["../a.txt", "/a.txt", "a/../../b", "C:/a.txt"] {
            let params = json!({
                "changes": [{"op": "put", "path": "a.txt", "staging": value}]
            });
            let error = apply(&context, &params).unwrap_err();
            assert_eq!(error.code, "INVALID_PARAMS", "{value}: {error:?}");
        }

        // Staging escape is caught again at the filesystem layer.
        let params = json!({
            "changes": [{"op": "put", "path": "a.txt", "staging": "sub/../../../a.txt"}]
        });
        assert_eq!(apply(&context, &params).unwrap_err().code, "INVALID_PARAMS");
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"a\n");
    }

    #[test]
    fn rejects_oversized_staging_files() {
        let fixture = fixture("oversize");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"a\n");
        commit_all(repo, "base");
        let staging = TestDir::new("oversize-staging");
        let file = fs::File::create(staging.path().join("big.bin")).unwrap();
        file.set_len(MAX_STAGING_FILE_BYTES + 1).unwrap();
        drop(file);

        let params = json!({
            "changes": [{"op": "put", "path": "a.txt", "staging": "big.bin"}]
        });
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);
        let error = apply(&context, &params).unwrap_err();
        assert_eq!(error.code, "STAGING_INVALID");
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"a\n");
    }

    #[test]
    fn rejects_staging_symlinks() {
        let fixture = fixture("symlink");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"a\n");
        commit_all(repo, "base");
        let staging = TestDir::new("symlink-staging");
        let outside = dir.path().join("outside.txt");
        fs::write(&outside, b"outside\n").unwrap();
        let link = staging.path().join("link.txt");
        if !create_file_symlink(&outside, &link) {
            // Windows without Developer Mode cannot create symlinks.
            return;
        }

        let params = json!({
            "changes": [{"op": "put", "path": "a.txt", "staging": "link.txt"}]
        });
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);
        let error = apply(&context, &params).unwrap_err();
        assert_eq!(error.code, "STAGING_INVALID");
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"a\n");
    }

    #[cfg(unix)]
    fn create_file_symlink(original: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(original, link).is_ok()
    }

    #[cfg(windows)]
    fn create_file_symlink(original: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_file(original, link).is_ok()
    }

    #[cfg(not(any(unix, windows)))]
    fn create_file_symlink(_original: &Path, _link: &Path) -> bool {
        false
    }

    #[test]
    fn missing_capabilities_are_reported() {
        let fixture = fixture("caps");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"a\n");
        write(dir, "b.txt", b"b\n");
        commit_all(repo, "base");
        let staging = TestDir::new("caps-staging");
        fs::write(staging.path().join("a.txt"), b"new\n").unwrap();

        let sets: Vec<(BTreeSet<Capability>, Value, &str)> = vec![
            (
                [
                    Capability::WorktreeDelete,
                    Capability::RepoStage,
                    Capability::RepoCommit,
                ]
                .into_iter()
                .collect(),
                json!({"changes": [{"op": "put", "path": "a.txt", "staging": "a.txt"}]}),
                "worktree.write",
            ),
            (
                [
                    Capability::WorktreeWrite,
                    Capability::RepoStage,
                    Capability::RepoCommit,
                ]
                .into_iter()
                .collect(),
                json!({"changes": [{"op": "delete", "path": "b.txt"}]}),
                "worktree.delete",
            ),
            (
                [
                    Capability::WorktreeWrite,
                    Capability::WorktreeDelete,
                    Capability::RepoCommit,
                ]
                .into_iter()
                .collect(),
                json!({"changes": [{"op": "put", "path": "a.txt", "staging": "a.txt"}], "stage": true}),
                "repo.stage",
            ),
            (
                [
                    Capability::WorktreeWrite,
                    Capability::WorktreeDelete,
                    Capability::RepoStage,
                ]
                .into_iter()
                .collect(),
                json!({"changes": [{"op": "put", "path": "a.txt", "staging": "a.txt"}],
                       "commit": {"message": "x"}}),
                "repo.commit",
            ),
        ];

        for (capabilities, params, expected) in sets {
            let context = ctx(repo, staging.path(), &capabilities);
            let error = apply(&context, &params).unwrap_err();
            assert_eq!(error.code, "PERMISSION_DENIED");
            assert_eq!(error.data.as_ref().unwrap()["capability"], json!(expected));
        }
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"a\n");
        assert_eq!(fs::read(dir.path().join("b.txt")).unwrap(), b"b\n");
    }

    #[test]
    fn rollback_restores_bytes_and_removes_added_files() {
        let fixture = fixture("rollback");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"old\n");
        commit_all(repo, "base");
        let head = repo.head().unwrap();

        let staging = TestDir::new("rollback-staging");
        fs::write(staging.path().join("a.txt"), b"new\n").unwrap();
        fs::write(staging.path().join("added.txt"), b"added\n").unwrap();

        let params = json!({
            "changes": [
                {"op": "put", "path": "a.txt", "staging": "a.txt"},
                {"op": "put", "path": "added.txt", "staging": "added.txt"}
            ]
        });
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);
        let result = apply(&context, &params).unwrap();
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"new\n");
        assert!(dir.path().join("added.txt").is_file());

        let txid = result["txid"].as_str().unwrap();
        assert_eq!(rollback(repo, txid, false).unwrap(), 2);
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"old\n");
        assert!(!dir.path().join("added.txt").exists());
        // Rollback never touches the ref or index.
        assert_eq!(repo.head().unwrap(), head);
        assert!(repo.status().unwrap().staged.is_empty());

        // Idempotent second call.
        assert_eq!(rollback(repo, txid, false).unwrap(), 0);

        let missing = rollback(repo, "0123456789abcdef0123456789abcdef", false).unwrap_err();
        assert_eq!(missing.code, "ROLLBACK_MISSING");
    }

    #[test]
    fn rollback_recovers_an_applying_marker_after_a_crash() {
        let fixture = fixture("crash");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"old\n");
        commit_all(repo, "base");

        let txid = "0f1e2d3c4b5a69788796a5b4c3d2e1f0";
        let txdir = dir.path().join(".metro/addons/apply").join(txid);
        let backup_dir = txdir.join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        fs::write(backup_dir.join("0"), b"old\n").unwrap();

        // Simulate a process that died after writing the worktree but before
        // marking the transaction applied.
        fs::write(dir.path().join("a.txt"), b"partial\n").unwrap();
        fs::write(dir.path().join("crash-added.txt"), b"partial\n").unwrap();

        let marker = Marker {
            version: MARKER_VERSION,
            txid: txid.to_owned(),
            state: STATE_APPLYING.to_owned(),
            created_ns: 1,
            line_id: repo.line_id().to_hex(),
            addon_name: "example-tool".to_owned(),
            addon_version: "1.2.3".to_owned(),
            addon_digest: "a".repeat(64),
            changed: vec!["a.txt".to_owned(), "crash-added.txt".to_owned()],
            backups: vec![
                BackupRecord {
                    path: "a.txt".to_owned(),
                    file: Some(format!("{APPLY_DIR}/{txid}/backup/0")),
                    existed: true,
                },
                BackupRecord {
                    path: "crash-added.txt".to_owned(),
                    file: None,
                    existed: false,
                },
            ],
            base_head: Some(repo.head().unwrap().to_hex()),
            commit_id: None,
            index_digest: None,
            applied: Vec::new(),
        };
        fs::write(txdir.join("marker.toml"), marker_bytes(&marker).unwrap()).unwrap();

        assert_eq!(rollback(repo, txid, false).unwrap(), 2);
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"old\n");
        assert!(!dir.path().join("crash-added.txt").exists());
        let text = fs::read_to_string(txdir.join("marker.toml")).unwrap();
        assert!(text.contains("state = \"rolled_back\""), "{text}");
    }

    #[test]
    fn rollback_does_not_restore_after_a_committed_crash() {
        let fixture = fixture("rollback-committed");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"old\n");
        commit_all(repo, "base");
        let base = repo.head().unwrap();
        write(dir, "a.txt", b"new\n");
        repo.stage_file("a.txt").unwrap();
        let commit = repo.commit("change").unwrap();

        // Crash after the ref moved but before the marker became `applied`.
        let txid = "11111111111111111111111111111111";
        let txdir = dir.path().join(".metro/addons/apply").join(txid);
        let backup_dir = txdir.join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        fs::write(backup_dir.join("0"), b"old\n").unwrap();
        let marker = Marker {
            version: MARKER_VERSION,
            txid: txid.to_owned(),
            state: STATE_APPLYING.to_owned(),
            created_ns: 1,
            line_id: repo.line_id().to_hex(),
            addon_name: "example-tool".to_owned(),
            addon_version: "1.2.3".to_owned(),
            addon_digest: "a".repeat(64),
            changed: vec!["a.txt".to_owned()],
            backups: vec![BackupRecord {
                path: "a.txt".to_owned(),
                file: Some(format!("{APPLY_DIR}/{txid}/backup/0")),
                existed: true,
            }],
            base_head: Some(base.to_hex()),
            commit_id: Some(commit.to_hex()),
            index_digest: None,
            applied: Vec::new(),
        };
        fs::write(txdir.join("marker.toml"), marker_bytes(&marker).unwrap()).unwrap();

        // The commit landed: rollback must not delete committed content.
        assert_eq!(rollback(repo, txid, false).unwrap(), 0);
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"new\n");
        let text = fs::read_to_string(txdir.join("marker.toml")).unwrap();
        assert!(text.contains("state = \"applied\""), "{text}");
    }

    #[test]
    fn mutating_ops_are_refused_while_an_apply_is_incomplete() {
        let fixture = fixture("incomplete");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"one\n");
        commit_all(repo, "base");
        let head = repo.head().unwrap();

        let txid = "22222222222222222222222222222222";
        let txdir = dir.path().join(".metro/addons/apply").join(txid);
        fs::create_dir_all(&txdir).unwrap();
        let marker = Marker {
            version: MARKER_VERSION,
            txid: txid.to_owned(),
            state: STATE_APPLYING.to_owned(),
            created_ns: 1,
            line_id: repo.line_id().to_hex(),
            addon_name: "example-tool".to_owned(),
            addon_version: "1.2.3".to_owned(),
            addon_digest: "a".repeat(64),
            changed: Vec::new(),
            backups: Vec::new(),
            base_head: Some(head.to_hex()),
            commit_id: None,
            index_digest: None,
            applied: Vec::new(),
        };
        fs::write(txdir.join("marker.toml"), marker_bytes(&marker).unwrap()).unwrap();

        let entries = list(repo).unwrap();
        assert!(entries.iter().any(|entry| entry.txid == txid));
        let error = repo.stage_file("a.txt").unwrap_err();
        assert!(matches!(error, CoreError::ApplyIncomplete(_)), "{error:?}");
        let error = repo.commit("blocked").unwrap_err();
        assert!(matches!(error, CoreError::ApplyIncomplete(_)), "{error:?}");

        // Rollback is the escape hatch, then mutations work again.
        rollback(repo, txid, false).unwrap();
        repo.stage_file("a.txt").unwrap();
    }

    #[test]
    fn rollback_refuses_to_overwrite_user_edits_unless_forced() {
        let fixture = fixture("rollback-digest");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"old\n");
        commit_all(repo, "base");

        let staging = TestDir::new("rollback-digest-staging");
        fs::write(staging.path().join("a.txt"), b"new\n").unwrap();
        let params = json!({
            "changes": [{"op": "put", "path": "a.txt", "staging": "a.txt"}],
            "stage": false
        });
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);
        let result = apply(&context, &params).unwrap();
        let txid = result["txid"].as_str().unwrap().to_owned();
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"new\n");

        // The user edits the file after the apply.
        fs::write(dir.path().join("a.txt"), b"user\n").unwrap();
        let error = rollback(repo, &txid, false).unwrap_err();
        assert_eq!(error.code, "ROLLBACK_CONFLICT");
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"user\n");

        // `--force` restores the backup anyway.
        rollback(repo, &txid, true).unwrap();
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"old\n");
    }

    #[test]
    fn prune_removes_only_old_finished_applies() {
        let fixture = fixture("prune");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        write(dir, "a.txt", b"one\n");
        commit_all(repo, "base");

        let root = dir.path().join(".metro/addons/apply");
        let make = |txid: &str, state: &str, created_ns: i64| {
            let txdir = root.join(txid);
            fs::create_dir_all(&txdir).unwrap();
            let marker = Marker {
                version: MARKER_VERSION,
                txid: txid.to_owned(),
                state: state.to_owned(),
                created_ns,
                line_id: repo.line_id().to_hex(),
                addon_name: "example-tool".to_owned(),
                addon_version: "1.2.3".to_owned(),
                addon_digest: "a".repeat(64),
                changed: Vec::new(),
                backups: Vec::new(),
                base_head: Some(repo.head().unwrap().to_hex()),
                commit_id: None,
                index_digest: None,
                applied: Vec::new(),
            };
            fs::write(txdir.join("marker.toml"), marker_bytes(&marker).unwrap()).unwrap();
            txdir
        };

        let old_applied = make("a1", STATE_APPLIED, 10);
        let old_rolled = make("a2", STATE_ROLLED_BACK, 10);
        let old_failed = make("a3", STATE_FAILED, 10);
        let old_applying = make("a4", STATE_APPLYING, 10);
        let old_preparing = make("a5", STATE_PREPARING, 10);
        let recent_applied = make("a6", STATE_APPLIED, 1_000);
        let corrupt = root.join("a7");
        fs::create_dir_all(&corrupt).unwrap();
        fs::write(corrupt.join("marker.toml"), "not = [valid").unwrap();

        let report = prune(repo, 100).unwrap();
        assert_eq!(report.removed, 3);
        assert_eq!(report.kept, 4);
        assert!(!old_applied.exists());
        assert!(!old_rolled.exists());
        assert!(!old_failed.exists());
        assert!(old_applying.exists());
        assert!(old_preparing.exists());
        assert!(recent_applied.exists());
        assert!(corrupt.exists());
    }

    #[test]
    fn rejects_unknown_parameters_and_commit_sign() {
        let fixture = fixture("params");
        let dir = &fixture._dir;
        let repo = &fixture.repo;
        let staging = TestDir::new("params-staging");
        let capabilities = all_capabilities();
        let context = ctx(repo, staging.path(), &capabilities);

        for params in [
            json!({"unexpected": true}),
            json!({"changes": [{"op": "put", "path": "a.txt", "staging": "a.txt", "x": 1}]}),
            json!({"changes": [{"op": "copy", "path": "a.txt"}]}),
            json!({"changes": [{"op": "rename", "from": "a.txt", "to": "a.txt"}]}),
            json!({"changes": [], "stage": "yes"}),
            json!({"changes": [], "commit": {"message": "m", "sign": "ed25519"}}),
            json!({"changes": [], "commit": {"sign": "ed25519"}}),
        ] {
            let error = apply(&context, &params).unwrap_err();
            assert_eq!(error.code, "INVALID_PARAMS", "{params}: {error:?}");
        }
        assert!(!dir.path().join("a.txt").exists());
    }

    #[test]
    fn deadline_is_documented_and_enforced() {
        assert_eq!(APPLY_TIMEOUT_SECS, 300);
        assert!(check_deadline(Instant::now() + Duration::from_secs(1)).is_ok());
        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let error = check_deadline(past).unwrap_err();
        assert_eq!(error.code, "APPLY_TIMEOUT");
    }

    #[test]
    fn txids_are_lower_hex_and_unique() {
        let fixture = fixture("txid");
        let staging = TestDir::new("txid-staging");
        let capabilities = all_capabilities();
        let context = ctx(&fixture.repo, staging.path(), &capabilities);
        let first = new_txid(&context);
        let second = new_txid(&context);
        assert_ne!(first, second);
        assert!(valid_txid(&first), "{first}");
        assert!(valid_txid(&second), "{second}");
        assert!(!valid_txid("ABC"));
    }
}
