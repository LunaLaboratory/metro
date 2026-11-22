//! Append-only audit log with a BLAKE3 hash chain (v0.2.5).
//!
//! Each line is a JSON record:
//!
//! ```text
//! {"ts":<ns>,"action":"...","head":"...","prev":"<hex>","hash":"<hex>"}
//! ```
//!
//! `prev` is the previous record's `hash` (64 zeros for the first record) and
//! `hash` is `BLAKE3` of the line bytes before `,"hash":"..."}`. A broken chain
//! is evidence that the log was edited or truncated; `fsck` reports it.
//!
//! The log remains best-effort: a missing or truncated tail never blocks a
//! commit. An incomplete trailing record is dropped before the next append so
//! the chain can continue, and `fsck` reports it as a warning.
//!
//! Legacy logs (records without `prev` / `hash`) stay readable: they are
//! accepted as an unchained prefix, and the first chained record must start at
//! the genesis value.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

use metro_domain::ObjectId;
use metro_storage::Durability;
use metro_vrw::WriterLock;

pub const AUDIT_FILE: &str = "audit/log.jsonl";
/// `prev` of the first chained record.
const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// Read at most this many bytes from the end to find the previous hash.
const TAIL_READ_BYTES: u64 = 8192;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditReport {
    pub records: usize,
    pub legacy: usize,
    pub chained: usize,
    pub incomplete_tail: bool,
    pub errors: Vec<String>,
}

impl AuditReport {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

fn audit_path(metro_dir: &Path) -> std::path::PathBuf {
    metro_dir.join(AUDIT_FILE)
}

/// Append one record with the default (`critical`) durability.
///
/// Callers ignore failures; audit is not a commit point.
pub fn record(metro_dir: &Path, action: &str, head: ObjectId) -> std::io::Result<()> {
    record_with(metro_dir, action, head, Durability::Critical)
}

/// Append one record honoring the repository durability policy.
///
/// `critical` syncs the log before returning; `unsafe` skips the fsync but
/// keeps the lock, tail repair and hash chain unchanged (D30).
pub fn record_with(
    metro_dir: &Path,
    action: &str,
    head: ObjectId,
    durability: Durability,
) -> std::io::Result<()> {
    let directory = metro_dir.join("audit");
    fs::create_dir_all(&directory)?;
    let path = directory.join("log.jsonl");
    // Concurrent commands (different lines) append to the same log. The chain
    // is only meaningful if read-tail + append is serialized; audit is
    // best-effort, so a busy lock skips the record instead of failing the
    // command.
    let _lock = match WriterLock::acquire_file(&directory.join("log.lock"), Duration::from_secs(2))
    {
        Ok(lock) => lock,
        Err(_) => return Ok(()),
    };
    // A previously interrupted append would become an unterminated line in the
    // middle of the log. Drop it before linking the new record.
    repair_incomplete_tail(&path)?;
    let prev = tail_hash(&path)?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0);
    let body = format!(
        "{{\"ts\":{timestamp},\"action\":\"{}\",\"head\":\"{}\",\"prev\":\"{prev}\"}}",
        escape(action),
        head
    );
    let hash = blake3::hash(body.as_bytes()).to_hex();
    let line = format!("{},\"hash\":\"{}\"}}\n", body.trim_end_matches('}'), hash);
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line.as_bytes())?;
    if !durability.is_unsafe() {
        sync_file(&path, &file)?;
    }
    Ok(())
}

fn sync_file(path: &Path, file: &File) -> std::io::Result<()> {
    #[cfg(test)]
    note_sync(path);
    let _ = path;
    file.sync_all()
}

/// Test-only fsync counter keyed by audit path, so parallel tests cannot
/// interfere with each other's assertions.
#[cfg(test)]
fn sync_counts(
) -> std::sync::MutexGuard<'static, std::collections::HashMap<std::path::PathBuf, u64>> {
    static COUNTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, u64>>,
    > = std::sync::OnceLock::new();
    COUNTS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap()
}

#[cfg(test)]
fn note_sync(path: &Path) {
    *sync_counts().entry(path.to_path_buf()).or_default() += 1;
}

#[cfg(test)]
fn sync_count(path: &Path) -> u64 {
    sync_counts().get(path).copied().unwrap_or(0)
}

/// Verify the whole chain. An unterminated final line is reported as
/// `incomplete_tail` and not counted (it was never a complete record).
pub fn verify(metro_dir: &Path) -> AuditReport {
    let path = audit_path(metro_dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AuditReport::default()
        }
        Err(error) => {
            return AuditReport {
                errors: vec![format!("cannot read {}: {error}", path.display())],
                ..AuditReport::default()
            }
        }
    };
    let mut report = AuditReport::default();
    if bytes.is_empty() {
        return report;
    }
    report.incomplete_tail = bytes.last() != Some(&b'\n');
    // Drop the unterminated final line (it was never a complete record).
    let complete = if report.incomplete_tail {
        match bytes.iter().rposition(|byte| *byte == b'\n') {
            Some(position) => &bytes[..position + 1],
            None => &bytes[..0],
        }
    } else {
        &bytes
    };
    let text = match std::str::from_utf8(complete) {
        Ok(text) => text,
        Err(error) => {
            report
                .errors
                .push(format!("audit log is not UTF-8: {error}"));
            return report;
        }
    };
    let mut expected_prev = GENESIS.to_owned();
    let mut seen_chained = false;
    if text.is_empty() {
        return report;
    }
    for (index, line) in text.trim_end_matches('\n').split('\n').enumerate() {
        if line.is_empty() {
            report
                .errors
                .push(format!("line {}: empty record", index + 1));
            continue;
        }
        report.records += 1;
        let Some(split) = line.rfind(",\"hash\":\"") else {
            if seen_chained {
                report.errors.push(format!(
                    "line {}: legacy record after chained records",
                    index + 1
                ));
            } else {
                report.legacy += 1;
            }
            continue;
        };
        let body = format!("{}}}", &line[..split]);
        let hash_part = &line[split + ",\"hash\":\"".len()..];
        let Some(hash) = hash_part.strip_suffix("\"}") else {
            report
                .errors
                .push(format!("line {}: malformed hash field", index + 1));
            continue;
        };
        let actual = blake3::hash(body.as_bytes()).to_hex().to_string();
        if actual != hash {
            report
                .errors
                .push(format!("line {}: hash mismatch", index + 1));
        }
        match field(&body, "prev") {
            Some(prev) if prev == expected_prev => {}
            Some(prev) => report.errors.push(format!(
                "line {}: prev does not link to the previous record ({prev} != {expected_prev})",
                index + 1
            )),
            None => report
                .errors
                .push(format!("line {}: missing prev", index + 1)),
        }
        expected_prev = hash.to_owned();
        seen_chained = true;
        report.chained += 1;
    }
    report
}

/// Returns true when the last line is not newline-terminated.
pub fn has_incomplete_tail(metro_dir: &Path) -> bool {
    match fs::read(audit_path(metro_dir)) {
        Ok(bytes) => bytes.last().is_some_and(|byte| *byte != b'\n'),
        Err(_) => false,
    }
}

fn repair_incomplete_tail(path: &Path) -> std::io::Result<()> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let len = metadata.len();
    if len == 0 {
        return Ok(());
    }
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut last = [0u8; 1];
    file.seek(SeekFrom::Start(len - 1))?;
    file.read_exact(&mut last)?;
    if last[0] == b'\n' {
        return Ok(());
    }
    // Find the last newline within the tail window and truncate there.
    let window = len.min(TAIL_READ_BYTES) as usize;
    let mut buffer = vec![0u8; window];
    file.seek(SeekFrom::Start(len - window as u64))?;
    file.read_exact(&mut buffer)?;
    let keep = buffer
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map(|position| len - window as u64 + position as u64 + 1)
        .unwrap_or(0);
    file.set_len(keep)?;
    file.sync_all()?;
    Ok(())
}

/// Hash of the last complete record (`GENESIS` when none exists).
fn tail_hash(path: &Path) -> std::io::Result<String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(GENESIS.to_owned()),
        Err(error) => return Err(error),
    };
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(GENESIS.to_owned());
    }
    let window = len.min(TAIL_READ_BYTES);
    file.seek(SeekFrom::Start(len - window))?;
    let mut buffer = Vec::with_capacity(window as usize);
    file.read_to_end(&mut buffer)?;
    let text = String::from_utf8_lossy(&buffer);
    let line = text
        .trim_end_matches('\n')
        .rsplit('\n')
        .next()
        .unwrap_or_default();
    match line.rfind(",\"hash\":\"") {
        Some(split) => {
            let tail = &line[split + ",\"hash\":\"".len()..];
            Ok(tail.strip_suffix("\"}").unwrap_or(GENESIS).to_owned())
        }
        None => Ok(GENESIS.to_owned()),
    }
}

/// Extract a string field from a record body (`"key":"value"`).
fn field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":\"");
    let start = body.find(&needle)? + needle.len();
    let rest = &body[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn escape(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '"' => "\\\"".to_owned(),
            '\\' => "\\\\".to_owned(),
            '\n' => "\\n".to_owned(),
            '\r' => "\\r".to_owned(),
            other => other.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "metro-audit-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn appends_newline_terminated_records() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([7; 32]);
        record(&dir, "commit", head).unwrap();
        record(&dir, "reset", head).unwrap();
        let text = fs::read_to_string(dir.join(AUDIT_FILE)).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("\"action\":\"commit\""));
        assert!(!has_incomplete_tail(&dir));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unsafe_skips_fsync_and_critical_syncs() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([9; 32]);
        let log = dir.join(AUDIT_FILE);
        assert_eq!(sync_count(&log), 0);
        record_with(&dir, "unsafe", head, Durability::Unsafe).unwrap();
        assert_eq!(sync_count(&log), 0, "unsafe audit append fsynced");
        record_with(&dir, "critical", head, Durability::Critical).unwrap();
        assert_eq!(sync_count(&log), 1, "critical audit append did not fsync");
        let text = fs::read_to_string(dir.join(AUDIT_FILE)).unwrap();
        assert_eq!(text.lines().count(), 2);
        let report = verify(&dir);
        assert!(report.ok(), "{report:?}");
        assert_eq!(report.chained, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn detects_incomplete_tail() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("audit")).unwrap();
        fs::write(dir.join(AUDIT_FILE), b"{\"ts\":1").unwrap();
        assert!(has_incomplete_tail(&dir));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn chain_links_and_verifies() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([1; 32]);
        for action in ["init", "commit", "tag.create", "gc"] {
            record(&dir, action, head).unwrap();
        }
        let report = verify(&dir);
        assert!(report.ok(), "{report:?}");
        assert_eq!(report.chained, 4);
        assert_eq!(report.legacy, 0);
        assert!(!report.incomplete_tail);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn detects_tampering() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([2; 32]);
        record(&dir, "commit", head).unwrap();
        record(&dir, "gc", head).unwrap();
        let path = dir.join(AUDIT_FILE);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            text.replace("\"action\":\"gc\"", "\"action\":\"xx\""),
        )
        .unwrap();
        let report = verify(&dir);
        assert!(!report.ok());
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("hash mismatch")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn detects_a_deleted_record() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([3; 32]);
        record(&dir, "one", head).unwrap();
        record(&dir, "two", head).unwrap();
        record(&dir, "three", head).unwrap();
        let path = dir.join(AUDIT_FILE);
        let text = fs::read_to_string(&path).unwrap();
        let kept: Vec<&str> = text
            .lines()
            .enumerate()
            .filter(|(index, _)| *index != 1)
            .map(|(_, line)| line)
            .collect();
        fs::write(&path, format!("{}\n", kept.join("\n"))).unwrap();
        let report = verify(&dir);
        assert!(!report.ok());
        assert!(report.errors.iter().any(|error| error.contains("prev")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn accepts_a_legacy_prefix() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("audit")).unwrap();
        fs::write(
            dir.join(AUDIT_FILE),
            b"{\"ts\":1,\"action\":\"old\",\"head\":\"b3:00\"}\n",
        )
        .unwrap();
        record(&dir, "new", ObjectId::from_bytes([4; 32])).unwrap();
        let report = verify(&dir);
        assert!(report.ok(), "{report:?}");
        assert_eq!(report.legacy, 1);
        assert_eq!(report.chained, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn repairs_an_incomplete_tail_before_appending() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([5; 32]);
        record(&dir, "one", head).unwrap();
        let path = dir.join(AUDIT_FILE);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"ts\":9")
            .unwrap();
        assert!(has_incomplete_tail(&dir));
        record(&dir, "two", head).unwrap();
        let report = verify(&dir);
        assert!(report.ok(), "{report:?}");
        assert!(!report.incomplete_tail);
        assert_eq!(report.chained, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn incomplete_tail_is_not_an_error() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([6; 32]);
        record(&dir, "one", head).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join(AUDIT_FILE))
            .unwrap()
            .write_all(b"{\"ts\":1")
            .unwrap();
        let report = verify(&dir);
        assert!(report.ok(), "{report:?}");
        assert!(report.incomplete_tail);
        assert_eq!(report.chained, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_appends_keep_the_chain_valid() {
        let dir = temp_dir();
        let head = ObjectId::from_bytes([8; 32]);
        let mut handles = Vec::new();
        for thread in 0..4 {
            let directory = dir.clone();
            handles.push(std::thread::spawn(move || {
                for index in 0..25 {
                    record(&directory, &format!("t{thread}-{index}"), head).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let report = verify(&dir);
        assert!(report.ok(), "{report:?}");
        assert_eq!(report.records, 100);
        assert_eq!(report.chained, 100);
        let _ = fs::remove_dir_all(dir);
    }
}
