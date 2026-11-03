//! Best-effort audit log.
//!
//! v0.1 uses a plain append-only JSONL file. It is diagnostic only: a missing
//! or truncated audit log never affects correctness. The hash chain is v0.2.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use metro_domain::ObjectId;

pub const AUDIT_FILE: &str = "audit/log.jsonl";

/// Append one record. Callers ignore failures; audit is not a commit point.
pub fn record(metro_dir: &Path, action: &str, head: ObjectId) -> std::io::Result<()> {
    let directory = metro_dir.join("audit");
    fs::create_dir_all(&directory)?;
    let path = directory.join("log.jsonl");
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0);
    writeln!(
        file,
        "{{\"ts\":{timestamp},\"action\":\"{}\",\"head\":\"{}\"}}",
        escape(action),
        head
    )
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

/// Returns true when the last line is not newline-terminated.
pub fn has_incomplete_tail(metro_dir: &Path) -> bool {
    let path = metro_dir.join(AUDIT_FILE);
    match fs::read(&path) {
        Ok(bytes) => bytes.last().is_some_and(|byte| *byte != b'\n'),
        Err(_) => false,
    }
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
    fn detects_incomplete_tail() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("audit")).unwrap();
        fs::write(dir.join(AUDIT_FILE), b"{\"ts\":1").unwrap();
        assert!(has_incomplete_tail(&dir));
        let _ = fs::remove_dir_all(dir);
    }
}
