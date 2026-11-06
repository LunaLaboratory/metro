//! Test-only boundary harness for VM power-loss runs.
//!
//! This binary is compiled only with `--features fault` (see `Cargo.toml`) and
//! is never part of a release build of `metro-cli`. It stages a change and
//! aborts the process exactly at the requested persistence boundary, leaving
//! the VM free to power off with dirty disk cache.

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use metro_core::Repository;
use metro_storage::fault::{self, FaultInjector, FaultPoint};
use metro_storage::StorageError;

struct AbortAt(FaultPoint);

impl FaultInjector for AbortAt {
    fn hit(&self, point: FaultPoint) -> Result<(), StorageError> {
        if point == self.0 {
            std::process::exit(134);
        }
        Ok(())
    }
}

fn parse_point(name: &str) -> Option<FaultPoint> {
    Some(match name {
        "object.before_rename" => FaultPoint::ObjectBeforeRename,
        "object.after_rename" => FaultPoint::ObjectAfterRename,
        "atomic_write.before_rename" => FaultPoint::AtomicWriteBeforeRename,
        "atomic_write.after_rename" => FaultPoint::AtomicWriteAfterRename,
        "atomic_replace.before_rename" => FaultPoint::AtomicReplaceBeforeRename,
        "atomic_replace.after_rename" => FaultPoint::AtomicReplaceAfterRename,
        "ref.before_replace" => FaultPoint::BeforeRefReplace,
        "ref.after_replace" => FaultPoint::AfterRefReplace,
        "index_next.before_write" => FaultPoint::BeforeIndexNextWrite,
        "index_next.after_write" => FaultPoint::AfterIndexNextWrite,
        "index.before_apply" => FaultPoint::BeforeIndexApply,
        "index.after_apply" => FaultPoint::AfterIndexApply,
        _ => return None,
    })
}

fn add_boundary(point: FaultPoint) -> bool {
    matches!(
        point,
        FaultPoint::AtomicWriteBeforeRename | FaultPoint::AtomicWriteAfterRename
    )
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: metro-boundary <point> <repo>");
        return ExitCode::from(2);
    }
    let point = match parse_point(&args[0]) {
        Some(point) => point,
        None => {
            eprintln!("unknown fault point: {}", args[0]);
            return ExitCode::from(2);
        }
    };
    let repo_path = Path::new(&args[1]);
    let repo = match Repository::open(repo_path) {
        Ok(repo) => repo,
        Err(error) => {
            eprintln!("cannot open repository: {error}");
            return ExitCode::from(5);
        }
    };

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let relative = "src/mod00/file_000.rs";
    let path = repo_path.join(relative);
    if let Some(parent) = path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            eprintln!("cannot create directory: {error}");
            return ExitCode::from(5);
        }
    }
    if let Err(error) = fs::write(
        &path,
        format!("pub fn boundary_{stamp}() -> u128 {{ {stamp} }}\n"),
    ) {
        eprintln!("cannot write worktree file: {error}");
        return ExitCode::from(5);
    }

    fault::set_injector(Some(Rc::new(AbortAt(point))));
    if add_boundary(point) {
        let _ = repo.add_paths(&[relative.to_string()]);
    } else if repo.add_paths(&[relative.to_string()]).is_err() {
        eprintln!("cannot stage the boundary change");
        return ExitCode::from(5);
    } else {
        let _ = repo.commit(&format!("boundary {} {stamp}", args[0]));
    }

    // Reaching this point means the injector never fired.
    eprintln!("boundary was not reached: {}", args[0]);
    ExitCode::from(3)
}
