#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{BufReader, BufWriter, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::time::Duration;

use metro_core::addon::{self, AddonCommand, MethodError, MethodHandler, SessionOptions};
use metro_core::addon_api::AddonApi;
use metro_core::addon_apply::{self, ApplyContext};
use metro_core::addon_grant::{self, Capability, GrantIdentity, GrantState, GrantStore};
use metro_core::addon_index::{
    device_official_cache_dir, fetch_addon_index_in, fetch_reflash, plan_reflash_in, split_target,
    DisabledFetcher, FetchedAddon, HttpFetcher,
};
use metro_core::official::{official_allowlist, official_keys, verify_official, OfficialStatus};
use metro_core::remote::{self, RemoteTarget, Remotes};
use metro_core::{
    unified_diff, worktree, AddonCache, CacheMetadata, CachedAddonView, ChangeKind, CoreError,
    DeltaMode, DeviceConfig, DiffOutput, Durability, FsckReport, IndexEntry, IndexRebaseOptions,
    IndexRebaseStrategy, InstallOptions, InstallOutcome, InstalledPackageRecord, KeyRecord,
    LineMeta, LogEntry, MergeOutcome, PackageVerification, Repository, Status, StatusEntry,
};
use metro_domain::{Commit, LineId, Object, ObjectId};

const EXIT_OK: u8 = 0;
const EXIT_GENERAL: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_INTEGRITY: u8 = 3;
const EXIT_RETRYABLE: u8 = 4;

/// Remote / origin commands are disabled until an origin is actually used.
/// The implementation and its tests remain; only the CLI entry points are off.
const REMOTE_CLI_ENABLED: bool = true;

// Remote / origin commands are listed in usage when REMOTE_CLI_ENABLED is true.
const USAGE: &str = "\
usage: metro [options] <command> [args]

options:
  --repo <path>        repository root or a path inside it
  --line <name|id>     select a line (default: METRO_LINE, then .metro/current)
  --json               machine-readable output
  --quiet              suppress progress output
  --no-color           accepted for compatibility
  --lock-timeout <sec> writer lock wait (default 5)

commands:
  init [--durability critical|unsafe] [<dir>]
  add [-f|--force] <path>... | add -A
  commit -m <msg> [--amend] [--sign <key-id>]
  config get durability.mode [--json]
  config set durability.mode <critical|unsafe> [--yes]
  config get chunk.threshold_bytes [--json]
  config set chunk.threshold_bytes <bytes>
  status [--short]
  log [-n <count>] [--oneline] [<rev>|A..B]
  diff [--staged] [--all] [<rev>] [<rev1> <rev2>] [-- <path>...]
  show <rev>
  checkout [--force] <rev>
  reset --soft|--mixed|--hard <rev>
  fsck [--rebuild-index] [--prune-temp] [--orphans] [--prune-corrupt [--dry-run]] [--json]
  index migrate [--force] [--json]
  index rebase [--from <rev>] [--ours|--theirs] [--discard-staged] [--json]
  recover [--to <rev> | --list [--limit <n>]] [--json]
  line add <name> [--from <rev>]
  line list [--all]
  line show <name|id>
  line rename <old> <new>
  line branchline add <name> [--from <rev>]
  line branchline list
  line branchline remove <name> [--force]
  line branchline copy <src> <dst-name|path>
  line branchline adopt <name> [--path <dir>]
  line sideline add <path>
  line sideline list
  line sideline merge <path>
  line sideline pack <path>
  line sideline restore <path>
  line sideline import <path> --from <pack-dir>
  line sideline remove <path> [--force]
  line close <name|id> [--force]
  line end <name|id> [--reason <text>] [--force]
  change <name|id> [--force]
  close <name|id> [--force]
  end <name|id> [--reason <text>] [--force]
  tag [<name>] [<rev>] | tag -d <name>
  gc [--prune-now [--grace-days <N>] [--force]] [--pack | --prune-packed | --compact | --sidelines] [--delta | --no-delta] [--dry-run]
  merge <rev> [--sign <key-id>] [-m <msg>] | merge --continue [--sign <key-id>] [-m <msg>] | merge --abort
  view set|add <name> <path>... | view list | view show <name>
  view apply <name> | view clear | view delete <name>
  pin add <name> <rev|id> | pin list | pin show <name> | pin remove <name>
  key generate | key import <file> | key list
  key trust <id> [--owner <name>] [--pub <file>] | key revoke <id>
  verify [<rev>] [--all]
  addon build <dir> --key <id> --out <file>
  addon install <file> [--update] [--force] [--grant <caps> | --no-grant]
  addon grant <name> --capabilities <list>
  addon revoke <name> [--capability <name>]
  addon apply --rollback <txid> [--force]
  addon apply --list [--json]
  addon apply --prune [--keep-days <n>] [--json]
  addon list [--all] [--json]
  addon show <name>
  addon verify <name|file>
  addon remove <name> [--force]
  addon run <name> [-- <args>...]
  addon cache list | load <file> | unload <name[@version]|digest> | prune [--max-mib N] | clear
  addon cache reflash [--fetch] <name[@version|@latest]>
  official list [--json]
  official allowlist [--json]
  official verify <file.maps> [--json]
  official revoke <key_id> [--reason <text>] [--yes] [--json]
  migrate [--check] [--json]
  remote add <name> <url> | remote list
  fetch [<remote>] [<line>]
  push [<remote>] [<line>]
  pull [<remote>] [<line>] [--sign <key-id>]
  clone <url> <dir> [--line <name>]
  serve --stdio <repo>
  help [<command>]";

fn main() -> ExitCode {
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let json_requested = raw_args.iter().any(|arg| arg.to_str() == Some("--json"));
    // Non-UTF-8 argv is not representable in the v0.1 format (paths are UTF-8).
    let args = match raw_args
        .into_iter()
        .map(OsString::into_string)
        .collect::<Result<Vec<String>, OsString>>()
    {
        Ok(args) => args,
        Err(arg) => {
            let error = CliError::Core(CoreError::UnsupportedPathEncoding(
                arg.to_string_lossy().into_owned(),
            ));
            report_error(&error, json_requested);
            return ExitCode::from(error.exit_code());
        }
    };
    match run(args) {
        Ok(code) => {
            metro_core::profile::dump("metro");
            ExitCode::from(code)
        }
        Err(error) => {
            metro_core::profile::dump("metro");
            report_error(&error, json_requested);
            ExitCode::from(error.exit_code())
        }
    }
}

enum CliError {
    /// Invalid invocation (unknown flag, missing argument): exit 2 plus a
    /// short per-command usage line. `command` is filled in by the dispatcher
    /// so that `report_error` does not have to print the full command list.
    Usage {
        message: String,
        command: Option<String>,
    },
    /// Operational failure (missing addon, non-empty clone target, ...):
    /// exit 1 and the message only.
    Runtime(String),
    Core(CoreError),
    Addon(String),
}

impl From<CoreError> for CliError {
    fn from(value: CoreError) -> Self {
        Self::Core(value)
    }
}

impl CliError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Usage { .. } => EXIT_USAGE,
            Self::Runtime(_) | Self::Addon(_) => EXIT_GENERAL,
            Self::Core(error) => {
                if error.is_retryable() || error.is_unsupported() {
                    EXIT_RETRYABLE
                } else if error.is_integrity() {
                    EXIT_INTEGRITY
                } else {
                    EXIT_GENERAL
                }
            }
        }
    }

    /// Attach the command name for the short usage line. The innermost
    /// dispatcher wins, so `addon run` keeps its two-word key even though the
    /// top-level dispatcher also tags the error with `addon`.
    fn with_usage_command(mut self, name: impl Into<String>) -> Self {
        if let Self::Usage { command, .. } = &mut self {
            if command.is_none() {
                *command = Some(name.into());
            }
        }
        self
    }
}

fn report_error(error: &CliError, json: bool) {
    if json {
        let (code, retryable) = match error {
            CliError::Usage { .. } => ("usage", false),
            CliError::Runtime(_) => ("error", false),
            CliError::Addon(_) => ("addon", false),
            CliError::Core(core) => (
                if core.is_retryable() {
                    "retryable"
                } else if core.is_integrity() {
                    "corrupt_repository"
                } else {
                    "error"
                },
                core.is_retryable(),
            ),
        };
        eprintln!(
            "{{\"error\":{{\"code\":{},\"message\":{},\"retryable\":{}}}}}",
            json_string(code),
            json_string(&error.to_string()),
            retryable
        );
        return;
    }
    match error {
        CliError::Usage { message, command } => {
            eprintln!("metro: {message}");
            match command.as_deref().and_then(usage_text) {
                Some(usage) => eprintln!("\n{usage}"),
                None => eprintln!("\nrun `metro help` to list commands"),
            }
        }
        CliError::Runtime(message) => eprintln!("metro: {message}"),
        CliError::Core(error) => eprintln!("metro: {error}"),
        CliError::Addon(message) => eprintln!("metro: {message}"),
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Usage { message, .. } => f.write_str(message),
            Self::Runtime(message) => f.write_str(message),
            Self::Core(error) => write!(f, "{error}"),
            Self::Addon(message) => f.write_str(message),
        }
    }
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage {
        message: message.into(),
        command: None,
    }
}

fn usage_for(command: impl Into<String>, message: impl Into<String>) -> CliError {
    CliError::Usage {
        message: message.into(),
        command: Some(command.into()),
    }
}

fn runtime(message: impl Into<String>) -> CliError {
    CliError::Runtime(message.into())
}

/// Short (1-2 line) usage per command, used for argument errors and
/// `metro help <command>`. `USAGE` (the full list) is only for `metro help`.
fn usage_text(command: &str) -> Option<&'static str> {
    let text = match command {
        "init" => "usage: metro init [--durability critical|unsafe] [<dir>]",
        "add" => "usage: metro add [-f|--force] <path>... | metro add -A",
        "commit" => "usage: metro commit -m <msg> [--amend] [--sign <key-id>]",
        "config" => "usage: metro config get <key> | metro config set <key> <value> [--yes]",
        "status" => "usage: metro status [--short]",
        "log" => "usage: metro log [-n <count>] [--oneline]",
        "diff" => "usage: metro diff [--staged] [--all] [<rev>] [<rev1> <rev2>] [-- <path>...]",
        "show" => "usage: metro show <rev>",
        "checkout" => "usage: metro checkout [--force] <rev>",
        "reset" => "usage: metro reset --soft|--mixed|--hard <rev>",
        "fsck" => "usage: metro fsck [--rebuild-index] [--prune-temp] [--orphans] [--prune-corrupt [--dry-run]] [--json]",
        "index" => "usage: metro index migrate [--force] | metro index rebase [--from <rev>]",
        "recover" => "usage: metro recover [--to <rev> | --list [--limit <n>]] [--json]",
        "line" => "usage: metro line add|list|show|rename|branchline|sideline|end|close ...",
        "line branchline" => {
            "usage: metro line branchline add|list|remove|copy|adopt ... (copy dst: branchline name or absolute path under .metro/branches)"
        }
        "change" => "usage: metro change <name|id> [--force]",
        "close" => "usage: metro close <name|id> [--force]",
        "end" => "usage: metro end <name|id> [--reason <text>] [--force]",
        "tag" => "usage: metro tag [<name>] [<rev>] | metro tag -d <name>",
        "gc" => "usage: metro gc [--dry-run] [--prune-now [--grace-days <N>] [--force]] [--pack | --prune-packed | --compact | --sidelines] [--delta | --no-delta]",
        "merge" => "usage: metro merge <rev> [--sign <key-id>] [-m <msg>] | metro merge --continue [--sign <key-id>] [-m <msg>] | metro merge --abort",
        "view" => "usage: metro view set|add <name> <path>... | metro view list|show|apply|clear|delete",
        "pin" => "usage: metro pin add <name> <rev|id> | metro pin list|show|remove",
        "key" => "usage: metro key generate | metro key import <file> | metro key list | metro key trust <id> [--owner <name>] [--pub <file>] | metro key revoke <id>",
        "verify" => "usage: metro verify [<rev>] [--all]",
        "addon" => "usage: metro addon build|install|grant|revoke|apply|list|show|verify|remove|run|cache",
        "addon run" => "usage: metro addon run <name> [-- <args>...]",
        "addon install" => "usage: metro addon install <file> [--update] [--force] [--grant <caps> | --no-grant]",
        "official" => "usage: metro official list|allowlist|verify|revoke ...",
        "migrate" => "usage: metro migrate [--check] [--json]",
        "remote" => "usage: metro remote add <name> <url> | metro remote list",
        "fetch" => "usage: metro fetch [<remote>] [<line>]",
        "push" => "usage: metro push [<remote>] [<line>]",
        "pull" => "usage: metro pull [<remote>] [<line>] [--sign <key-id>]",
        "clone" => "usage: metro clone <url> <dir> [--line <name>]",
        "serve" => "usage: metro serve --stdio <repo>",
        _ => return None,
    };
    Some(text)
}

fn run(args: Vec<String>) -> Result<u8, CliError> {
    let mut global = Global::default();
    let mut index = 0;

    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--repo" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage("--repo requires a path"))?;
                global.repo = Some(PathBuf::from(value));
            }
            "--json" => global.json = true,
            "--quiet" => global.quiet = true,
            "--line" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage("--line requires a name or id"))?;
                global.line = Some(value.clone());
            }
            "--no-color" => {}
            "-v" | "-vv" => {}
            "--lock-timeout" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage("--lock-timeout requires seconds"))?;
                let seconds: f64 = value
                    .parse()
                    .map_err(|_| usage("--lock-timeout must be a number"))?;
                if !seconds.is_finite() || !(0.0..=3600.0).contains(&seconds) {
                    return Err(usage("--lock-timeout must be between 0 and 3600"));
                }
                global.lock_timeout = Duration::from_secs_f64(seconds);
            }
            "--version" | "-V" => {
                println!("metro {}", metro_core::VERSION);
                return Ok(EXIT_OK);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(EXIT_OK);
            }
            "--" => {
                index += 1;
                break;
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown global option: {value}")));
            }
            _ => break,
        }
        index += 1;
    }

    let command = match args.get(index) {
        Some(command) => command.clone(),
        None => {
            println!("{USAGE}");
            return Ok(EXIT_USAGE);
        }
    };
    index += 1;
    let rest = &args[index..];

    if !REMOTE_CLI_ENABLED
        && matches!(
            command.as_str(),
            "remote" | "fetch" | "push" | "pull" | "clone" | "serve"
        )
    {
        return Err(usage(
            "remote / origin support is disabled (REMOTE_CLI_ENABLED = false)",
        ));
    }

    let result = match command.as_str() {
        "init" => cmd_init(&global, rest),
        "add" => cmd_add(&global, rest),
        "commit" => cmd_commit(&global, rest),
        "config" => cmd_config(&global, rest),
        "status" => cmd_status(&global, rest),
        "log" => cmd_log(&global, rest),
        "diff" => cmd_diff(&global, rest),
        "show" => cmd_show(&global, rest),
        "checkout" => cmd_checkout(&global, rest),
        "reset" => cmd_reset(&global, rest),
        "fsck" => cmd_fsck(&global, rest),
        "index" => cmd_index(&global, rest),
        "recover" => cmd_recover(&global, rest),
        "line" => cmd_line(&global, rest),
        "change" => cmd_change(&global, rest),
        "close" => cmd_close(&global, rest),
        "end" => cmd_end(&global, rest),
        "tag" => cmd_tag(&global, rest),
        "gc" => cmd_gc(&global, rest),
        "key" => cmd_key(&global, rest),
        "addon" => cmd_addon(&global, rest),
        "official" => cmd_official(&global, rest),
        "verify" => cmd_verify(&global, rest),
        "merge" => cmd_merge(&global, rest),
        "view" => cmd_view(&global, rest),
        "pin" => cmd_pin(&global, rest),
        "serve" => cmd_serve(&global, rest),
        "remote" => cmd_remote(&global, rest),
        "fetch" => cmd_fetch(&global, rest),
        "push" => cmd_push(&global, rest),
        "pull" => cmd_pull(&global, rest),
        "clone" => cmd_clone(&global, rest),
        "migrate" => cmd_migrate(&global, rest),
        "help" => cmd_help(rest),
        other => Err(usage(format!("unknown command: {other}"))),
    };
    // Tag argument errors with their command so report_error can print a
    // short usage line instead of the 100-line command list.
    result.map_err(|error| error.with_usage_command(command))
}

/// `metro help` prints the full command list; `metro help <command>` prints
/// the same short line used for argument errors.
fn cmd_help(args: &[String]) -> Result<u8, CliError> {
    if args.is_empty() {
        println!("{USAGE}");
        return Ok(EXIT_OK);
    }
    let first = args[0].as_str();
    let two_word = args.get(1).map(|second| format!("{first} {second}"));
    let text = two_word
        .as_deref()
        .and_then(usage_text)
        .or_else(|| usage_text(first));
    match text {
        Some(text) => {
            println!("{text}");
            Ok(EXIT_OK)
        }
        None => Err(runtime(format!(
            "no help for '{first}'; run `metro help` to list commands"
        ))),
    }
}

#[derive(Clone, Debug)]
struct Global {
    repo: Option<PathBuf>,
    line: Option<String>,
    json: bool,
    quiet: bool,
    lock_timeout: Duration,
}

impl Default for Global {
    fn default() -> Self {
        Self {
            repo: None,
            line: None,
            json: false,
            quiet: false,
            lock_timeout: Duration::from_secs(5),
        }
    }
}

impl Global {
    fn open(&self) -> Result<Repository, CliError> {
        let start = match &self.repo {
            Some(path) => path.clone(),
            None => std::env::current_dir().map_err(CoreError::from)?,
        };
        if let Some(branch_dir) = find_branchline_root(&start) {
            if self.line.is_some() {
                return Err(usage("--line cannot be used inside a branchline"));
            }
            return Ok(
                Repository::open_branchline(&branch_dir)?.with_lock_timeout(self.lock_timeout)
            );
        }
        let root = discover_root(&start)?;
        let repo = Repository::open(root)?.with_lock_timeout(self.lock_timeout);
        let spec = match &self.line {
            Some(line) => Some(line.clone()),
            None => std::env::var("METRO_LINE")
                .ok()
                .filter(|value| !value.trim().is_empty()),
        };
        match spec {
            Some(spec) => {
                let id = repo.resolve_line(&spec)?;
                Ok(repo.select_line(id)?)
            }
            None => Ok(repo),
        }
    }
}

fn find_branchline_root(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_dir() {
        start.to_path_buf()
    } else {
        start.parent()?.to_path_buf()
    };
    loop {
        if current
            .join(".metro_branchline")
            .join("branchline.toml")
            .is_file()
        {
            return Some(current);
        }
        if current.join(".metro").join("config.toml").is_file() {
            return None;
        }
        current = current.parent()?.to_path_buf();
    }
}

fn discover_root(start: &Path) -> Result<PathBuf, CliError> {
    let mut current = if start.is_file() {
        start.parent().unwrap_or(start).to_path_buf()
    } else {
        start.to_path_buf()
    };
    if current.join(".metro").is_dir() {
        return Ok(current);
    }
    loop {
        if current.join(".metro").is_dir() {
            return Ok(current);
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => {
                return Err(CoreError::NotInitialized.into());
            }
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Convert a user-supplied path (relative to the current directory) into a
/// repository-root-relative path.
fn repo_relative(repo: &Repository, arg: &str) -> Result<String, CliError> {
    let cwd = std::env::current_dir().map_err(CoreError::from)?;
    let cwd = std::fs::canonicalize(&cwd).unwrap_or_else(|_| normalize_lexical(&cwd));
    let root =
        std::fs::canonicalize(repo.root()).unwrap_or_else(|_| normalize_lexical(repo.root()));
    let raw = Path::new(arg);
    let target = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        cwd.join(raw)
    };
    let target = std::fs::canonicalize(&target).unwrap_or_else(|_| normalize_lexical(&target));
    let relative = target
        .strip_prefix(&root)
        .map_err(|_| CoreError::InvalidPath(arg.to_owned()))?;
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        Ok(".".to_owned())
    } else {
        Ok(text)
    }
}

fn cmd_line(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let subcommand = args
        .first()
        .ok_or_else(|| usage("line requires a subcommand: add, list, show, rename"))?;
    let rest = &args[1..];
    match subcommand.as_str() {
        "add" => cmd_line_add(global, rest),
        "list" | "ls" => cmd_line_list(global, rest),
        "show" => cmd_line_show(global, rest),
        "rename" => cmd_line_rename(global, rest),
        "branchline" | "branch" => cmd_line_branchline(global, rest),
        "sideline" => cmd_line_sideline(global, rest),
        // `metro end` / `metro close` are the canonical commands; the `line`
        // spellings are aliases for scripts that group lifecycle operations.
        "end" => cmd_end(global, rest),
        "close" => cmd_close(global, rest),
        other => Err(usage(format!("unknown line subcommand: {other}"))),
    }
}

fn cmd_line_sideline(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let subcommand = args
        .first()
        .ok_or_else(|| usage("line sideline requires add or list"))?;
    let rest = &args[1..];
    match subcommand.as_str() {
        "add" => cmd_line_sideline_add(global, rest),
        "list" | "ls" => cmd_line_sideline_list(global, rest),
        "merge" => cmd_line_sideline_merge(global, rest),
        "pack" => cmd_line_sideline_pack(global, rest),
        "restore" => cmd_line_sideline_restore(global, rest),
        "import" => cmd_line_sideline_import(global, rest),
        "remove" | "rm" => cmd_line_sideline_remove(global, rest),
        other => Err(usage(format!("unknown line sideline subcommand: {other}"))),
    }
}

fn cmd_line_sideline_pack(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut path: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown sideline pack option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("sideline pack takes exactly one path"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("sideline pack requires a path"))?;
    let repo = global.open()?;
    let objects = repo.pack_sideline(&path)?;
    if json {
        println!(
            "{{\"sideline_pack\":{{\"path\":{},\"objects\":{}}}}}",
            json_string(&path),
            objects
        );
    } else {
        println!("packed {objects} objects for sideline {path}");
    }
    Ok(EXIT_OK)
}

fn cmd_line_sideline_restore(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown sideline restore option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("sideline restore takes exactly one path"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("sideline restore requires a path"))?;
    let repo = global.open()?;
    let entry = repo.restore_sideline(&path)?;
    if json {
        println!(
            "{{\"sideline\":{{\"id\":{},\"path\":{}}}}}",
            json_string(&entry.id),
            json_string(&entry.path)
        );
    } else if !global.quiet {
        println!("restored sideline {} at {}", &entry.id[..8], entry.path);
    }
    Ok(EXIT_OK)
}

fn cmd_line_sideline_import(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut from: Option<String> = None;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--from" => {
                index += 1;
                from = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--from requires a pack directory"))?
                        .clone(),
                );
            }
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown sideline import option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("sideline import takes exactly one path"));
                }
                path = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let path = path.ok_or_else(|| usage("sideline import <path> --from <pack-dir>"))?;
    let from = from.ok_or_else(|| usage("sideline import requires --from <pack-dir>"))?;
    let repo = global.open()?;
    let entry = repo.import_sideline(&path, std::path::Path::new(&from))?;
    if json {
        println!(
            "{{\"sideline\":{{\"id\":{},\"name\":{},\"path\":{}}}}}",
            json_string(&entry.id),
            json_string(&entry.name),
            json_string(&entry.path)
        );
    } else if !global.quiet {
        println!(
            "imported sideline {} at {} (run `metro line sideline merge {}` to mount it)",
            &entry.id[..8],
            entry.path,
            entry.path
        );
    }
    Ok(EXIT_OK)
}

fn cmd_line_sideline_remove(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut json = global.json;
    let mut force = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--force" | "-f" => force = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown sideline remove option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("sideline remove takes exactly one path"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("sideline remove <path> [--force]"))?;
    let repo = global.open()?;
    repo.remove_sideline(&path, force)?;
    if json {
        println!("{{\"removed\":{}}}", json_string(&path));
    } else {
        println!("removed sideline {path} (central backup kept)");
    }
    Ok(EXIT_OK)
}

fn cmd_line_sideline_merge(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown sideline merge option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("sideline merge takes exactly one path"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("sideline merge requires a path"))?;
    let repo = global.open()?;
    let mount = repo.merge_sideline(&path)?;
    if json {
        println!(
            "{{\"sideline\":{{\"path\":{},\"head\":{}}}}}",
            json_string(&mount.path),
            json_string(&mount.head.to_string())
        );
    } else if !global.quiet {
        println!("merged sideline {} at {}", mount.path, short_id(mount.head));
    }
    Ok(EXIT_OK)
}

fn cmd_line_sideline_add(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown sideline add option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("sideline add takes exactly one path"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("sideline add requires a path"))?;
    let mut repo = global.open()?;
    if repo.config().format_version < 2 {
        repo.migrate_format()?;
    }
    let entry = repo.add_sideline(&path)?;
    if json {
        println!(
            "{{\"sideline\":{{\"id\":{},\"name\":{},\"path\":{}}}}}",
            json_string(&entry.id),
            json_string(&entry.name),
            json_string(&entry.path)
        );
    } else if !global.quiet {
        println!("created sideline {} at {}", &entry.id[..8], entry.path);
    }
    Ok(EXIT_OK)
}

fn cmd_line_sideline_list(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(usage(format!("unknown sideline list option: {other}"))),
        }
    }
    let repo = global.open()?;
    let entries = repo.list_sidelines()?;
    if json {
        let mut out = String::from("{\"sidelines\":[");
        for (position, entry) in entries.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"id\":{},\"name\":{},\"path\":{},\"merged_into\":{}}}",
                json_string(&entry.id),
                json_string(&entry.name),
                json_string(&entry.path),
                match &entry.merged_into {
                    Some(id) => json_string(id),
                    None => "null".to_owned(),
                }
            ));
        }
        out.push_str("]}");
        println!("{out}");
    } else {
        for entry in entries {
            match entry.merged_into {
                Some(id) => println!("{}  {}  -> {}", &entry.id[..8], entry.path, &id[..8]),
                None => println!("{}  {}", &entry.id[..8], entry.path),
            }
        }
    }
    Ok(EXIT_OK)
}

fn cmd_line_branchline(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let subcommand = args.first().ok_or_else(|| {
        usage_for(
            "line branchline",
            "line branchline requires add, list, remove, copy or adopt",
        )
    })?;
    let rest = &args[1..];
    match subcommand.as_str() {
        "add" => cmd_line_branchline_add(global, rest),
        "list" | "ls" => cmd_line_branchline_list(global, rest),
        "remove" | "rm" => cmd_line_branchline_remove(global, rest),
        "copy" => cmd_line_branchline_copy(global, rest),
        "adopt" => cmd_line_branchline_adopt(global, rest),
        other => Err(usage_for(
            "line branchline",
            format!("unknown line branchline subcommand: {other}"),
        )),
    }
}

fn cmd_line_branchline_add(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut name: Option<String> = None;
    let mut from: Option<String> = None;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--from" => {
                index += 1;
                from = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--from requires a revision"))?
                        .clone(),
                );
            }
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown branchline add option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("branchline add takes exactly one name"));
                }
                name = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let name = name.ok_or_else(|| usage("branchline add requires a name"))?;
    let repo = global.open()?;
    let entry = repo.add_branchline(&name, from.as_deref())?;
    if json {
        println!(
            "{{\"branchline\":{{\"name\":{},\"line_id\":{},\"path\":{}}}}}",
            json_string(&entry.name),
            json_string(&entry.line_id),
            json_string(&entry.path)
        );
    } else if !global.quiet {
        println!("created branchline {} at {}", entry.name, entry.path);
    }
    Ok(EXIT_OK)
}

fn cmd_line_branchline_list(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(usage(format!("unknown branchline list option: {other}"))),
        }
    }
    let repo = global.open()?;
    let branches = repo.list_branchlines()?;
    if json {
        let mut out = String::from("{\"branchlines\":[");
        for (position, entry) in branches.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"name\":{},\"line_id\":{},\"path\":{}}}",
                json_string(&entry.name),
                json_string(&entry.line_id),
                json_string(&entry.path)
            ));
        }
        out.push_str("]}");
        println!("{out}");
    } else {
        for entry in branches {
            println!("{}  {}  {}", entry.name, &entry.line_id[..8], entry.path);
        }
    }
    Ok(EXIT_OK)
}

fn cmd_line_branchline_remove(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut force = false;
    let mut name: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--force" | "-f" => force = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown branchline remove option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("branchline remove takes one name"));
                }
                name = Some(value.to_owned());
            }
        }
    }
    let name = name.ok_or_else(|| usage("branchline remove <name> [--force]"))?;
    let repo = global.open()?;
    repo.remove_branchline(&name, force)?;
    if json {
        println!("{{\"removed\":{}}}", json_string(&name));
    } else {
        println!("removed branchline {name} (line and history kept)");
    }
    Ok(EXIT_OK)
}

fn cmd_line_branchline_copy(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut positional = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage_for(
                    "line branchline",
                    format!("unknown branchline copy option: {value}"),
                ))
            }
            value => positional.push(value.to_owned()),
        }
    }
    if positional.len() != 2 {
        return Err(usage_for(
            "line branchline",
            "branchline copy <src> <dst-name|path>",
        ));
    }
    let src = &positional[0];
    let dst = if metro_core::line::validate_name(&positional[1]).is_ok() {
        positional[1].clone()
    } else {
        let path = PathBuf::from(&positional[1]);
        if path.is_absolute() {
            path
        } else {
            std::env::current_dir().map_err(CoreError::from)?.join(path)
        }
        .display()
        .to_string()
    };

    let repo = global.open()?;
    let entry = repo.copy_branchline(src, &dst)?;
    if json {
        println!(
            "{{\"branchline\":{{\"name\":{},\"line_id\":{},\"path\":{}}}}}",
            json_string(&entry.name),
            json_string(&entry.line_id),
            json_string(&entry.path)
        );
    } else if !global.quiet {
        println!(
            "copied branchline {src} to {} (line {})",
            entry.name, entry.line_id
        );
    }
    Ok(EXIT_OK)
}

fn cmd_line_branchline_adopt(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut path: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--path" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage_for("line branchline", "--path requires a directory"))?;
                path = Some(PathBuf::from(value));
            }
            value if value.starts_with('-') => {
                return Err(usage_for(
                    "line branchline",
                    format!("unknown branchline adopt option: {value}"),
                ))
            }
            value => {
                if name.is_some() {
                    return Err(usage_for(
                        "line branchline",
                        "branchline adopt takes exactly one name",
                    ));
                }
                name = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let name =
        name.ok_or_else(|| usage_for("line branchline", "branchline adopt <name> [--path <dir>]"))?;
    let repo = global.open()?;
    let checkout = match path {
        Some(path) if path.is_absolute() => path,
        Some(path) => std::env::current_dir().map_err(CoreError::from)?.join(path),
        // Inside the copied checkout the current root is the best default;
        // from central, adopt the conventional `.metro/branches/<name>` copy.
        None if repo
            .root()
            .join(".metro_branchline")
            .join("branchline.toml")
            .is_file() =>
        {
            repo.root().to_path_buf()
        }
        None => repo.metro_dir().join("branches").join(&name),
    };
    let entry = repo.adopt_branchline(&name, &checkout)?;
    if json {
        println!(
            "{{\"branchline\":{{\"name\":{},\"line_id\":{},\"path\":{}}}}}",
            json_string(&entry.name),
            json_string(&entry.line_id),
            json_string(&entry.path)
        );
    } else if !global.quiet {
        println!(
            "adopted branchline {} at {} (line {})",
            entry.name, entry.path, entry.line_id
        );
    }
    Ok(EXIT_OK)
}

fn cmd_line_add(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut name: Option<String> = None;
    let mut from: Option<String> = None;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--from" => {
                index += 1;
                from = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--from requires a revision"))?
                        .clone(),
                );
            }
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown line add option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("line add takes exactly one name"));
                }
                name = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let name = name.ok_or_else(|| usage("line add requires a name"))?;
    let repo = global.open()?;
    let meta = repo.add_line(&name, from.as_deref())?;
    let id = line_id_of(&meta)?;
    let head = repo.line_head(id)?;
    if json {
        print_line_json(&meta, head, id == repo.line_id());
    } else {
        let parent = if meta.parent.is_empty() {
            "unborn".to_owned()
        } else {
            meta.parent.chars().skip(3).take(8).collect()
        };
        println!(
            "created line {} ({}) from {parent}",
            meta.name,
            short_line_id(id)
        );
    }
    Ok(EXIT_OK)
}

fn cmd_line_list(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut all = false;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--all" | "-a" => all = true,
            "--json" => json = true,
            other => return Err(usage(format!("unknown line list option: {other}"))),
        }
    }
    let repo = global.open()?;
    let current = repo.line_id();
    let mut lines = Vec::new();
    for meta in repo.list_lines()? {
        if !all && meta.status != "open" {
            continue;
        }
        let id = line_id_of(&meta)?;
        lines.push((meta, repo.line_head(id)?, id == current));
    }
    let tombstones = if all {
        repo.list_tombstones()?
    } else {
        Vec::new()
    };
    if json {
        let mut out = String::from("{\"lines\":[");
        let mut first = true;
        for (meta, head, is_current) in &lines {
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str(&line_json(meta, *head, *is_current));
        }
        for (id, tombstone) in &tombstones {
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str(&ended_line_json(id, tombstone));
        }
        out.push_str("]}");
        println!("{out}");
    } else {
        let width = lines
            .iter()
            .map(|(meta, _, _)| meta.name.len())
            .chain(
                tombstones
                    .iter()
                    .map(|(id, tombstone)| tombstone_display_name(id, tombstone).len()),
            )
            .max()
            .unwrap_or(0);
        for (meta, head, is_current) in lines {
            let marker = if is_current { '*' } else { ' ' };
            println!(
                "{marker} {:<width$}  {:<7}  {:<8}  ({})",
                meta.name,
                meta.status,
                short_or_unborn(head),
                &meta.id[..8],
                width = width
            );
        }
        for (id, tombstone) in tombstones {
            let name = tombstone_display_name(&id, &tombstone);
            let reason = if tombstone.reason.is_empty() {
                "-"
            } else {
                &tombstone.reason
            };
            println!(
                "  {:<width$}  {:<7}  {:<8}  ({})  {}  ended_ns={}",
                name,
                "ended",
                short_hex_string(&tombstone.head),
                &id[..8],
                reason,
                tombstone.ended_ns,
                width = width
            );
        }
    }
    Ok(EXIT_OK)
}

fn cmd_line_show(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut spec: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown line show option: {value}")))
            }
            value => {
                if spec.is_some() {
                    return Err(usage("line show takes exactly one name or id"));
                }
                spec = Some(value.to_owned());
            }
        }
    }
    let spec = spec.ok_or_else(|| usage("line show requires a name or id"))?;
    let repo = global.open()?;
    let meta = match repo.line_meta(&spec) {
        Ok(meta) => meta,
        Err(CoreError::LineNotFound(_)) => {
            let tombstone = repo.list_tombstones()?.into_iter().find(|(id, tombstone)| {
                id == &spec || (!tombstone.name.is_empty() && tombstone.name == spec)
            });
            let Some((id, tombstone)) = tombstone else {
                return Err(CoreError::LineNotFound(spec).into());
            };
            if json {
                println!("{{\"line\":{}}}", ended_line_json(&id, &tombstone));
            } else {
                println!("name:        {}", tombstone_display_name(&id, &tombstone));
                println!("id:          {id}");
                println!("status:      ended");
                println!("head:        {}", tombstone.head);
                println!(
                    "reason:      {}",
                    if tombstone.reason.is_empty() {
                        "-"
                    } else {
                        &tombstone.reason
                    }
                );
                println!("ended_ns:    {}", tombstone.ended_ns);
            }
            return Ok(EXIT_OK);
        }
        Err(error) => return Err(error.into()),
    };
    let id = line_id_of(&meta)?;
    let head = repo.line_head(id)?;
    if json {
        print_line_json(&meta, head, id == repo.line_id());
    } else {
        println!("name:        {}", meta.name);
        println!("id:          {}", meta.id);
        println!("status:      {}", meta.status);
        println!("head:        {}", short_or_unborn(head));
        println!(
            "parent:      {}",
            if meta.parent.is_empty() {
                "-"
            } else {
                &meta.parent
            }
        );
        println!(
            "parent_line: {}",
            if meta.parent_line.is_empty() {
                "-"
            } else {
                &meta.parent_line
            }
        );
        if id == repo.line_id() {
            println!("current:     yes");
        }
    }
    Ok(EXIT_OK)
}

fn cmd_line_rename(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut names: Vec<String> = Vec::new();
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown line rename option: {value}")))
            }
            value => names.push(value.to_owned()),
        }
    }
    if names.len() != 2 {
        return Err(usage("line rename takes <old> <new>"));
    }
    let repo = global.open()?;
    let meta = repo.rename_line(&names[0], &names[1])?;
    let id = line_id_of(&meta)?;
    let head = repo.line_head(id)?;
    if json {
        print_line_json(&meta, head, id == repo.line_id());
    } else {
        println!("renamed {} -> {}", names[0], meta.name);
    }
    Ok(EXIT_OK)
}

fn line_id_of(meta: &LineMeta) -> Result<LineId, CliError> {
    LineId::from_hex(&meta.id).map_err(|_| CliError::Core(CoreError::InvalidLineId))
}

fn short_line_id(id: LineId) -> String {
    id.to_hex()[..8].to_owned()
}

fn short_or_unborn(id: ObjectId) -> String {
    if id.is_zero() {
        "unborn".to_owned()
    } else {
        short_id(id)
    }
}

fn line_json(meta: &LineMeta, head: ObjectId, current: bool) -> String {
    format!(
        "{{\"id\":{},\"name\":{},\"status\":{},\"head\":{},\"parent\":{},\"parent_line\":{},\"current\":{}}}",
        json_string(&meta.id),
        json_string(&meta.name),
        json_string(&meta.status),
        if head.is_zero() {
            "null".to_owned()
        } else {
            json_string(&head.to_string())
        },
        if meta.parent.is_empty() {
            "null".to_owned()
        } else {
            json_string(&meta.parent)
        },
        json_string(&meta.parent_line),
        current
    )
}

fn ended_line_json(id: &str, tombstone: &metro_core::line::Tombstone) -> String {
    format!(
        "{{\"id\":{},\"name\":{},\"status\":\"ended\",\"head\":{},\"parent\":null,\"parent_line\":\"\",\"current\":false,\"ended_ns\":{},\"reason\":{}}}",
        json_string(id),
        json_string(&tombstone.name),
        json_string(&tombstone.head),
        tombstone.ended_ns,
        json_string(&tombstone.reason)
    )
}

fn tombstone_display_name(id: &str, tombstone: &metro_core::line::Tombstone) -> String {
    if tombstone.name.is_empty() {
        id.to_owned()
    } else {
        tombstone.name.clone()
    }
}

fn short_hex_string(value: &str) -> String {
    value.chars().take(8).collect()
}

fn print_line_json(meta: &LineMeta, head: ObjectId, current: bool) {
    println!("{{\"line\":{}}}", line_json(meta, head, current));
}

fn cmd_gc(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut dry_run = false;
    let mut prune_now = false;
    let mut force = false;
    let mut grace_days: Option<u64> = None;
    let mut pack = false;
    let mut prune_packed = false;
    let mut compact = false;
    let mut sidelines = false;
    let mut delta: Option<bool> = None;
    let mut json = global.json;
    let mut position = 0;
    while position < args.len() {
        match args[position].as_str() {
            "--dry-run" => dry_run = true,
            "--prune-now" => prune_now = true,
            "--force" => force = true,
            "--grace-days" => {
                position += 1;
                let value = args
                    .get(position)
                    .ok_or_else(|| usage("--grace-days requires a number of days"))?;
                grace_days =
                    Some(value.parse().map_err(|_| {
                        usage("--grace-days must be a non-negative number of days")
                    })?);
            }
            "--pack" => pack = true,
            "--prune-packed" => prune_packed = true,
            "--compact" => compact = true,
            "--sidelines" => sidelines = true,
            "--delta" => delta = Some(true),
            "--no-delta" => delta = Some(false),
            "--json" => json = true,
            other => return Err(usage(format!("unknown gc option: {other}"))),
        }
        position += 1;
    }
    if sidelines && (grace_days.is_some() || force) {
        return Err(usage(
            "gc: --sidelines does not combine with --grace-days or --force (sideline sweeps always prune every unreachable object)",
        ));
    }
    if force && !prune_now {
        return Err(usage("--force requires --prune-now"));
    }
    if sidelines && (pack || prune_packed || compact || prune_now) {
        return Err(usage(
            "gc: --sidelines does not combine with --pack, --prune-packed, --compact or --prune-now",
        ));
    }
    if dry_run && prune_now {
        return Err(usage("--prune-now and --dry-run are mutually exclusive"));
    }
    if (prune_now || force || grace_days.is_some()) && (pack || prune_packed || compact) {
        return Err(usage(
            "gc: --prune-now, --grace-days and --force do not combine with --pack, --prune-packed or --compact",
        ));
    }
    if delta.is_some() && !pack && !compact {
        return Err(usage("--delta requires --pack or --compact"));
    }
    if delta == Some(true) && prune_packed {
        return Err(usage(
            "--prune-packed does not write a pack; --delta is unused",
        ));
    }
    if usize::from(pack) + usize::from(prune_packed) + usize::from(compact) > 1 {
        return Err(usage(
            "gc: --pack, --prune-packed and --compact are separate runs".to_owned(),
        ));
    }
    let repo = global.open()?;
    if sidelines {
        let report = repo.gc_sidelines(dry_run)?;
        if json {
            let entries: Vec<String> = report
                .sidelines
                .iter()
                .map(|entry| {
                    let ids: Vec<String> = entry
                        .unreachable
                        .iter()
                        .map(|id| json_string(&id.to_string()))
                        .collect();
                    format!(
                        "{{\"id\":{},\"path\":{},\"reachable\":{},\"unreachable\":[{}],\"loose_unreachable\":{},\"packed_unreachable\":{},\"removed\":{},\"removed_loose\":{},\"removed_packed\":{}}}",
                        json_string(&entry.id),
                        json_string(&entry.path),
                        entry.reachable,
                        ids.join(","),
                        entry.loose_unreachable,
                        entry.packed_unreachable,
                        entry.removed,
                        entry.removed_loose,
                        entry.removed_packed
                    )
                })
                .collect();
            println!(
                "{{\"gc_sidelines\":{{\"sidelines\":[{}],\"removed\":{},\"dry_run\":{}}}}}",
                entries.join(","),
                report.removed,
                report.dry_run
            );
        } else if report.sidelines.is_empty() {
            println!("no sideline stores");
        } else {
            for entry in &report.sidelines {
                println!(
                    "sideline {} ({}): reachable {}, unreachable {} (loose {}, packed {}), removed {} (loose {}, packed {})",
                    entry.path,
                    entry.id,
                    entry.reachable,
                    entry.unreachable.len(),
                    entry.loose_unreachable,
                    entry.packed_unreachable,
                    entry.removed,
                    entry.removed_loose,
                    entry.removed_packed
                );
            }
            println!(
                "{} sideline(s), removed {} object(s){}",
                report.sidelines.len(),
                report.removed,
                if report.dry_run {
                    " (dry run; nothing deleted)"
                } else {
                    ""
                }
            );
        }
        return Ok(EXIT_OK);
    }
    if compact {
        let mode = match delta {
            Some(true) => DeltaMode::On,
            Some(false) => DeltaMode::Off,
            None => DeltaMode::Preserve,
        };
        let report = repo.compact_packs_with_delta(dry_run, mode)?;
        if json {
            println!(
                "{{\"compact\":{{\"old_packs\":{},\"objects_before\":{},\"objects_after\":{},\"removed_duplicates\":{},\"retired\":{},\"pack_id\":{},\"pack_bytes\":{},\"index_bytes\":{},\"bytes_before\":{},\"delta\":{},\"dry_run\":{}}}}}",
                report.old_packs,
                report.objects_before,
                report.objects_after,
                report.removed_duplicates,
                report.retired,
                json_string(&report.pack_id),
                report.pack_bytes,
                report.index_bytes,
                report.bytes_before,
                report.delta,
                dry_run
            );
        } else if report.old_packs < 2 {
            println!(
                "nothing to compact ({} pack{})",
                report.old_packs,
                if report.old_packs == 1 { "" } else { "s" }
            );
        } else if dry_run {
            println!(
                "would merge {} packs ({} objects, {} bytes) into one; no pack written",
                report.old_packs, report.objects_before, report.bytes_before
            );
        } else {
            println!(
                "compacted {} packs into pack-{}.pack ({} objects, {} duplicates removed, {} old files retired, {} bytes, index {} bytes)",
                report.old_packs,
                report.pack_id,
                report.objects_after,
                report.removed_duplicates,
                report.retired,
                report.pack_bytes,
                report.index_bytes
            );
        }
        return Ok(EXIT_OK);
    }
    if prune_packed {
        let report = repo.prune_packed(dry_run)?;
        if json {
            let unverified: Vec<String> = report
                .unverified
                .iter()
                .map(|id| json_string(&id.to_string()))
                .collect();
            let busy: Vec<String> = report
                .busy
                .iter()
                .map(|id| json_string(&id.to_string()))
                .collect();
            println!(
                "{{\"prune_packed\":{{\"loose_objects\":{},\"candidates\":{},\"removed\":{},\"unverified\":[{}],\"busy\":[{}],\"dry_run\":{}}}}}",
                report.loose_objects,
                report.candidates,
                report.removed,
                unverified.join(","),
                busy.join(","),
                dry_run
            );
        } else if dry_run {
            println!(
                "would remove {} loose duplicates of packed objects ({} loose, {} candidates); no file deleted",
                report.candidates, report.loose_objects, report.candidates
            );
        } else {
            println!(
                "removed {} loose duplicates ({} loose, {} candidates, {} unverified, {} busy)",
                report.removed,
                report.loose_objects,
                report.candidates,
                report.unverified.len(),
                report.busy.len()
            );
            for id in &report.unverified {
                println!("  kept (packed copy failed verification): {id}");
            }
            for id in &report.busy {
                println!("  kept (file busy): {id}");
            }
        }
        return Ok(EXIT_OK);
    }
    if pack {
        let report = repo.pack_all_with_delta(dry_run, delta.unwrap_or(false))?;
        if json {
            println!(
                "{{\"pack\":{{\"loose_objects\":{},\"packed_objects\":{},\"pack_id\":{},\"pack_bytes\":{},\"index_bytes\":{},\"dry_run\":{},\"delta\":{}}}}}",
                report.loose_objects,
                report.packed_objects,
                json_string(&report.pack_id),
                report.pack_bytes,
                report.index_bytes,
                dry_run,
                report.delta
            );
        } else if dry_run {
            println!(
                "would pack {} loose objects; no pack written",
                report.loose_objects
            );
        } else if report.packed_objects == 0 {
            println!("nothing to pack ({} loose objects)", report.loose_objects);
        } else {
            println!(
                "packed {} of {} loose objects into pack-{}.pack ({} bytes, index {} bytes); loose objects kept",
                report.packed_objects,
                report.loose_objects,
                report.pack_id,
                report.pack_bytes,
                report.index_bytes
            );
        }
        return Ok(EXIT_OK);
    }
    let options = metro_core::repository::GcOptions {
        prune: prune_now,
        grace_days: grace_days.unwrap_or(14),
        force,
        ..Default::default()
    };
    let report = repo.gc_with_options(options)?;
    if json {
        let ids: Vec<String> = report
            .unreachable
            .iter()
            .map(|id| json_string(&id.to_string()))
            .collect();
        println!(
            "{{\"gc\":{{\"scanned\":{},\"reachable\":{},\"reachable_loose\":{},\"reachable_packed\":{},\"unreachable\":[{}],\"loose_unreachable\":{},\"packed_unreachable\":{},\"removed\":{},\"removed_loose\":{},\"removed_packed\":{},\"repacked_objects\":{},\"packs_before\":{},\"retired_packs\":{},\"dry_run\":{},\"prune\":{},\"grace_days\":{},\"force\":{},\"kept_loose\":{},\"kept_packed\":{}}}}}",
            report.scanned,
            report.reachable,
            report.reachable_loose,
            report.reachable_packed,
            ids.join(","),
            report.loose_unreachable,
            report.packed_unreachable,
            report.removed,
            report.removed_loose,
            report.removed_packed,
            report.repacked_objects,
            report.packs_before,
            report.retired_packs,
            report.dry_run,
            report.pruned,
            report.grace_days,
            report.force,
            report.kept_loose,
            report.kept_packed
        );
    } else {
        println!(
            "scanned {}, reachable {} (loose {}, packed {}), unreachable {} (loose {}, packed {})",
            report.scanned,
            report.reachable,
            report.reachable_loose,
            report.reachable_packed,
            report.unreachable.len(),
            report.loose_unreachable,
            report.packed_unreachable
        );
        if report.pruned {
            println!(
                "removed {} (loose {}, packed {}), kept {} inside the {} day grace, repacked {}, packs {} -> {}",
                report.removed,
                report.removed_loose,
                report.removed_packed,
                report.kept_loose + report.kept_packed,
                report.grace_days,
                report.repacked_objects,
                report.packs_before,
                report.retired_packs
            );
        } else {
            println!(
                "would remove {} (loose {}, packed {}), repacked {}, packs {} -> {} (report only)",
                report.loose_unreachable + report.packed_unreachable,
                report.loose_unreachable,
                report.packed_unreachable,
                report.repacked_objects,
                report.packs_before,
                report.retired_packs
            );
            println!(
                "no objects deleted; run `metro gc --prune-now` to delete (grace {} days; --force ignores age)",
                report.grace_days
            );
        }
        for id in &report.unreachable {
            println!("  {id}");
        }
    }
    Ok(EXIT_OK)
}

fn cmd_key(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut filtered = Vec::with_capacity(args.len());
    for arg in args {
        if arg == "--json" {
            json = true;
        } else {
            filtered.push(arg.clone());
        }
    }
    let args = filtered.as_slice();
    let action = args
        .first()
        .ok_or_else(|| usage("key requires generate | import | list | trust | revoke"))?;
    let mut rest = &args[1..];
    let store = global.open()?.key_store();
    match action.as_str() {
        "generate" => {
            if !rest.is_empty() {
                return Err(usage("key generate takes no arguments"));
            }
            let generated = store.generate()?;
            if json {
                println!(
                    "{{\"generated\":{{\"key\":{},\"public\":{},\"secret\":{}}}}}",
                    json_string(&generated.id),
                    json_string(&generated.public_path.display().to_string()),
                    json_string(&generated.secret_path.display().to_string())
                );
            } else {
                println!("key {}", generated.id);
                println!("public {}", generated.public_path.display());
                println!("secret {} (0600)", generated.secret_path.display());
            }
            Ok(EXIT_OK)
        }
        "import" => {
            let mut file = None;
            while let Some(arg) = rest.first() {
                if arg.starts_with('-') {
                    return Err(usage(format!("unknown key import option: {arg}")));
                }
                if file.is_some() {
                    return Err(usage("key import takes exactly one public key file"));
                }
                file = Some(arg.clone());
                rest = &rest[1..];
            }
            let file = file.ok_or_else(|| usage("key import <file>"))?;
            let imported = store.import(Path::new(&file))?;
            if json {
                println!(
                    "{{\"imported\":{{\"key\":{},\"public\":{},\"created\":{}}}}}",
                    json_string(&imported.id),
                    json_string(&imported.public_path.display().to_string()),
                    imported.created
                );
            } else {
                println!("key {}", imported.id);
                println!("public {}", imported.public_path.display());
                if !imported.created {
                    println!("already imported");
                }
            }
            Ok(EXIT_OK)
        }
        "list" => {
            if !rest.is_empty() {
                return Err(usage("key list takes no arguments"));
            }
            let keys = store.list()?;
            if json {
                print_keys_json(&keys);
            } else if keys.is_empty() {
                println!("no keys");
            } else {
                for key in keys {
                    println!(
                        "{} trusted={} revoked={} owner={}",
                        key.id,
                        key.trusted,
                        key.revoked,
                        if key.owner.is_empty() {
                            "-"
                        } else {
                            key.owner.as_str()
                        }
                    );
                }
            }
            Ok(EXIT_OK)
        }
        "trust" => {
            let mut id = None;
            let mut owner = None;
            let mut public_file = None;
            while let Some(arg) = rest.first() {
                match arg.as_str() {
                    "--owner" => {
                        owner = rest.get(1).cloned();
                        if owner.is_none() {
                            return Err(usage("--owner requires a name"));
                        }
                        rest = &rest[2..];
                    }
                    "--pub" => {
                        public_file = rest.get(1).cloned();
                        if public_file.is_none() {
                            return Err(usage("--pub requires a public key file"));
                        }
                        rest = &rest[2..];
                    }
                    value if value.starts_with('-') => {
                        return Err(usage(format!("unknown key trust option: {value}")))
                    }
                    value => {
                        id = Some(value.to_owned());
                        rest = &rest[1..];
                    }
                }
            }
            let usage_line = "key trust <id> [--owner <name>] [--pub <file>]";
            let id = id.ok_or_else(|| usage(usage_line))?;
            if let Some(file) = public_file {
                let imported = store.import(Path::new(&file))?;
                if imported.id != id {
                    return Err(CliError::Core(CoreError::Config(format!(
                        "key {id}: {} contains key {}",
                        file, imported.id
                    ))));
                }
            }
            // `--owner` stays optional for `--pub` imports; the key id is a
            // stable, explicit owner label until owners.toml names it.
            let owner = owner.unwrap_or_else(|| id.clone());
            let key = store.trust(&id, &owner)?;
            if json {
                print_key_json(&key);
            } else {
                println!("trusted {} for {}", key.id, key.owner);
            }
            Ok(EXIT_OK)
        }
        "revoke" => {
            let id = rest
                .first()
                .ok_or_else(|| usage("key revoke <id>"))?
                .to_owned();
            if rest.len() > 1 {
                return Err(usage("key revoke takes one key id"));
            }
            let key = store.revoke(&id)?;
            if json {
                print_key_json(&key);
            } else {
                println!("revoked {}", key.id);
            }
            Ok(EXIT_OK)
        }
        other => Err(usage(format!("unknown key action: {other}"))),
    }
}

fn print_key_json(key: &KeyRecord) {
    println!(
        "{{\"key\":{{\"id\":{},\"owner\":{},\"trusted\":{},\"revoked\":{}}}}}",
        json_string(&key.id),
        json_string(&key.owner),
        key.trusted,
        key.revoked
    );
}

fn print_keys_json(keys: &[KeyRecord]) {
    let mut out = String::from("{\"keys\":[");
    for (position, key) in keys.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":{},\"owner\":{},\"trusted\":{},\"revoked\":{}}}",
            json_string(&key.id),
            json_string(&key.owner),
            key.trusted,
            key.revoked
        ));
    }
    out.push_str("]}");
    println!("{out}");
}

/// Enforces the addon manifest's permissions / granted capabilities.
struct AddonPermissions<'a> {
    api: AddonApi<'a>,
    v2: bool,
    repo_read: bool,
    worktree_read: bool,
    capabilities: BTreeSet<Capability>,
    apply_repo: Option<&'a Repository>,
    line_id: LineId,
    staging: Option<PathBuf>,
    addon_name: String,
    addon_version: String,
    addon_digest: String,
}

fn apply_capabilities(params: &serde_json::Value) -> BTreeSet<Capability> {
    let mut needed = BTreeSet::new();
    let Some(changes) = params.get("changes").and_then(serde_json::Value::as_array) else {
        return needed;
    };
    for change in changes {
        match change.get("op").and_then(serde_json::Value::as_str) {
            Some("put") | Some("rename") => {
                needed.insert(Capability::WorktreeWrite);
            }
            Some("delete") => {
                needed.insert(Capability::WorktreeDelete);
            }
            _ => {}
        }
    }
    if params.get("stage").and_then(serde_json::Value::as_bool) == Some(true) {
        needed.insert(Capability::RepoStage);
    }
    if params.get("commit").is_some() {
        needed.insert(Capability::RepoCommit);
    }
    needed
}

impl MethodHandler for AddonPermissions<'_> {
    fn call(
        &mut self,
        method: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, MethodError> {
        if self.v2 {
            match method {
                "worktree.read" => {}
                m if m.starts_with("repo.") && m != "repo.apply" => {}
                "repo.apply" => {
                    for capability in apply_capabilities(params) {
                        if !self.capabilities.contains(&capability) {
                            return Err(MethodError::with_data(
                                "PERMISSION_DENIED",
                                format!("the addon was not granted {}", capability.as_str()),
                                serde_json::json!({"capability": capability.as_str()}),
                            ));
                        }
                    }
                    if let (Some(repo), Some(staging)) = (self.apply_repo, self.staging.as_deref())
                    {
                        let context = ApplyContext {
                            repo,
                            line_id: self.line_id,
                            staging,
                            capabilities: &self.capabilities,
                            addon_name: &self.addon_name,
                            addon_version: &self.addon_version,
                            addon_digest: &self.addon_digest,
                        };
                        return addon_apply::apply(&context, params).map_err(|error| MethodError {
                            code: error.code,
                            message: error.message,
                            data: error.data,
                        });
                    }
                    return Err(MethodError::new(
                        "METHOD_NOT_FOUND",
                        "repo.apply is not available in this session",
                    ));
                }
                _ => {
                    return Err(MethodError::new(
                        "PERMISSION_DENIED",
                        format!("method {method} is not available to addons"),
                    ))
                }
            }
        } else {
            let allowed = if method == "worktree.read" {
                self.worktree_read
            } else if method.starts_with("repo.") {
                if matches!(method, "repo.blob" | "repo.diff_page") {
                    return Err(MethodError::new(
                        "METHOD_NOT_FOUND",
                        format!("{method} requires addon api = 2"),
                    ));
                }
                let snapshot_diff = params.get("to").is_some()
                    || params.get("target").and_then(|value| value.as_str()) == Some("commit");
                if method == "repo.diff" && snapshot_diff {
                    return Err(MethodError::new(
                        "METHOD_NOT_FOUND",
                        "repo.diff target \"commit\" requires addon api = 2",
                    ));
                }
                self.repo_read
            } else {
                false
            };
            if !allowed {
                return Err(MethodError::new(
                    "PERMISSION_DENIED",
                    format!("the addon does not declare permission for {method}"),
                ));
            }
        }
        self.api
            .dispatch(method, params)
            .map_err(|error| MethodError {
                code: error.code,
                message: error.message,
                data: error.data,
            })
    }
}

fn addon_grant_identity(
    repo: &Repository,
    record: &InstalledPackageRecord,
) -> Result<GrantIdentity, CliError> {
    let device_id = DeviceConfig::load()?.installation_id.unwrap_or_default();
    Ok(GrantIdentity {
        digest: record.package.digest.clone(),
        version: record.package.version.clone(),
        key_id: record.package.key_id.clone(),
        repo_id: repo.line_id().to_hex(),
        user_id: addon_grant::current_user_id(),
        device_id,
    })
}

fn addon_grant_state(
    repo: &Repository,
    record: &InstalledPackageRecord,
    addon: &metro_package::manifest::Addon,
) -> (GrantState, BTreeSet<Capability>) {
    if addon.capabilities().is_empty() {
        return (GrantState::None, BTreeSet::new());
    }
    let identity = match addon_grant_identity(repo, record) {
        Ok(identity) => identity,
        Err(_) => return (GrantState::Unknown, BTreeSet::new()),
    };
    let store = GrantStore::new(repo.metro_dir());
    (
        store.state(&record.name, &identity),
        store.granted_capabilities(&record.name, &identity),
    )
}

fn parse_capabilities(value: &str) -> Result<Vec<Capability>, CliError> {
    let mut out = Vec::new();
    for item in value.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let capability =
            Capability::parse(item).ok_or_else(|| usage(format!("unknown capability: {item}")))?;
        out.push(capability);
    }
    if out.is_empty() {
        return Err(usage("capability list is empty"));
    }
    let mut seen = BTreeSet::new();
    for capability in &out {
        if !seen.insert(*capability) {
            return Err(usage(format!(
                "duplicate capability: {}",
                capability.as_str()
            )));
        }
    }
    Ok(out)
}

fn capability_strings(capabilities: &BTreeSet<Capability>) -> String {
    capabilities
        .iter()
        .map(|capability| json_string(capability.as_str()))
        .collect::<Vec<_>>()
        .join(",")
}

fn write_grant_audit(repo: &Repository, action: &str, name: &str) {
    let _ = metro_core::audit::record(
        repo.metro_dir(),
        &format!("addon.{action}.{name}"),
        ObjectId::ZERO,
    );
}

fn cmd_official(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let action = args
        .first()
        .ok_or_else(|| usage("official requires list | allowlist | verify | revoke"))?;
    let rest = &args[1..];
    match action.as_str() {
        "list" | "ls" => cmd_official_list(global, rest),
        "allowlist" => cmd_official_allowlist(global, rest),
        "verify" => cmd_official_verify(global, rest),
        "revoke" => cmd_official_revoke(global, rest),
        other => Err(usage(format!("unknown official action: {other}"))),
    }
}

fn cmd_official_revoke(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut yes = false;
    let mut key_id: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--yes" | "-y" => yes = true,
            "--reason" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage("official revoke --reason requires a value"))?;
                reason = Some(value.clone());
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown official revoke option: {value}")))
            }
            value => {
                if key_id.is_some() {
                    return Err(usage("official revoke takes one key_id"));
                }
                key_id = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let key_id = key_id.ok_or_else(|| usage("official revoke <key_id>"))?;
    if !is_lower_hex16(&key_id) {
        return Err(usage(
            "official revoke key_id must be 16 lowercase hex characters",
        ));
    }
    if !yes {
        if !std::io::stdin().is_terminal() {
            return Err(runtime(
                "official revoke requires --yes when stdin is not a terminal",
            ));
        }
        if !confirm_official_revoke(&key_id, reason.as_deref())? {
            return Err(runtime("official revoke aborted"));
        }
    }
    let mut config = DeviceConfig::load().map_err(CliError::Core)?;
    let already = config
        .official_revocations
        .iter()
        .any(|entry| entry.key_id == key_id);
    let revoked_at = now_seconds();
    if !already {
        config
            .official_revocations
            .push(metro_core::device_config::OfficialRevocation {
                key_id: key_id.clone(),
                reason: reason.clone(),
                revoked_at,
            });
        config.save().map_err(CliError::Core)?;
    }
    if json {
        println!(
            "{{\"revoked\":{{\"key_id\":{},\"reason\":{},\"revoked_at\":{},\"already\":{}}}}}",
            json_string(&key_id),
            reason
                .as_ref()
                .map(|value| json_string(value))
                .unwrap_or_else(|| "null".to_owned()),
            revoked_at,
            already
        );
    } else if already {
        println!("already revoked {key_id}");
    } else {
        println!("revoked {key_id}");
    }
    Ok(EXIT_OK)
}

/// Ask on stderr; only "y"/"yes" confirms. Used for irreversible local
/// actions (`official revoke`) that do not change repository state.
fn confirm_official_revoke(key_id: &str, reason: Option<&str>) -> Result<bool, CliError> {
    let prompt = match reason {
        Some(reason) => format!("Revoke official key {key_id}? (reason: {reason}) [y/N] "),
        None => format!("Revoke official key {key_id}? [y/N] "),
    };
    eprint!("{prompt}");
    use std::io::Write as _;
    std::io::stderr()
        .flush()
        .map_err(|error| runtime(format!("prompt: {error}")))?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|error| runtime(format!("prompt: {error}")))?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn is_lower_hex16(value: &str) -> bool {
    value.len() == 16
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

fn cmd_official_list(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value => return Err(usage(format!("unknown official list option: {value}"))),
        }
    }
    let (keys, source) = official_keys();
    let revoked: BTreeSet<String> = DeviceConfig::load()
        .map(|config| {
            config
                .official_revocations
                .into_iter()
                .map(|entry| entry.key_id)
                .collect()
        })
        .unwrap_or_default();
    if json {
        let items: Vec<String> = keys
            .iter()
            .map(|key| {
                let key_id = key.key_id_hex();
                let is_revoked = revoked.contains(&key_id);
                format!(
                    "{{\"key_id\":{},\"status\":{},\"revoked\":{},\"not_before\":{},\"not_after\":{}}}",
                    json_string(&key_id),
                    json_string(if is_revoked {
                        "revoked"
                    } else {
                        match key.status {
                            metro_core::OfficialKeyStatus::Active => "active",
                            metro_core::OfficialKeyStatus::Retired => "retired",
                        }
                    }),
                    is_revoked,
                    key.not_before,
                    key.not_after
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "null".to_owned())
                )
            })
            .collect();
        println!(
            "{{\"source\":{},\"keys\":[{}]}}",
            json_string(source),
            items.join(",")
        );
    } else {
        println!("official key set ({source})");
        for key in keys {
            let key_id = key.key_id_hex();
            let status = if revoked.contains(&key_id) {
                "revoked"
            } else {
                match key.status {
                    metro_core::OfficialKeyStatus::Active => "active",
                    metro_core::OfficialKeyStatus::Retired => "retired",
                }
            };
            println!(
                "  {}  {}  not_before={} not_after={}",
                key_id,
                status,
                key.not_before,
                key.not_after
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "-".to_owned())
            );
        }
    }
    Ok(EXIT_OK)
}

fn cmd_official_allowlist(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value => return Err(usage(format!("unknown official allowlist option: {value}"))),
        }
    }
    let allowlist = official_allowlist().map_err(CliError::Addon)?;
    if json {
        let items: Vec<String> = allowlist
            .addons
            .iter()
            .map(|entry| {
                format!(
                    "{{\"name\":{},\"version\":{},\"digest\":{},\"platforms\":[{}]}}",
                    json_string(&entry.name),
                    json_string(&entry.version),
                    json_string(&entry.digest),
                    entry
                        .platforms
                        .iter()
                        .map(|platform| json_string(platform))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            })
            .collect();
        println!("{{\"addons\":[{}]}}", items.join(","));
    } else if allowlist.addons.is_empty() {
        println!("official allowlist is empty");
    } else {
        for entry in allowlist.addons {
            println!(
                "{} {} {} {}",
                entry.name,
                entry.version,
                entry.digest,
                entry.platforms.join(",")
            );
        }
    }
    Ok(EXIT_OK)
}

fn cmd_official_verify(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown official verify option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("official verify takes one .maps file"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("official verify <file.maps>"))?;
    require_maps_archive(&path, "official verify")?;
    let bytes =
        std::fs::read(&path).map_err(|error| CliError::Addon(format!("{path}: {error}")))?;
    let package = metro_package::PackageReader::read(&bytes)
        .map_err(|error| CliError::Addon(format!("{path}: {error}")))?;
    let addon = package
        .manifest
        .addon
        .as_ref()
        .ok_or_else(|| runtime(format!("{path} is a data package, not an addon")))?;
    let digest = blake3::hash(&bytes).to_hex().to_string();
    let key_id = hex_lower(&package.signature.key_id);
    let status = official_status(
        &package.manifest.package.name,
        &package.manifest.package.version,
        &key_id,
        addon,
        &digest,
    );
    if json {
        println!(
            "{{\"official\":{{\"official\":{},\"source\":{},\"key_found\":{},\"key_usable\":{},\"key_revoked\":{},\"digest_allowed\":{},\"platform_covered\":{},\"platform\":{},\"issues\":[{}]}}}}",
            status.official(),
            json_string(status.source),
            status.key_found,
            status.key_usable,
            status.key_revoked,
            status.digest_allowed,
            status.platform_covered,
            json_string(addon_platform()),
            status
                .issues
                .iter()
                .map(|issue| json_string(issue))
                .collect::<Vec<_>>()
                .join(",")
        );
    } else {
        println!(
            "official {} ({})",
            if status.official() { "yes" } else { "no" },
            status.source
        );
        println!("  key found {}", status.key_found);
        println!("  key usable {}", status.key_usable);
        println!("  key revoked {}", status.key_revoked);
        println!("  digest allowed {}", status.digest_allowed);
        println!(
            "  platform {} {}",
            addon_platform(),
            status.platform_covered
        );
        for issue in &status.issues {
            println!("  issue {issue}");
        }
    }
    Ok(if status.official() {
        EXIT_OK
    } else {
        EXIT_GENERAL
    })
}

fn cmd_addon(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let action = args.first().ok_or_else(|| {
        usage("addon requires build | install | list | show | verify | remove | run | cache")
    })?;
    let rest = &args[1..];
    let result = match action.as_str() {
        "build" => cmd_addon_build(global, rest),
        "install" => cmd_addon_install(global, rest),
        "grant" => cmd_addon_grant(global, rest),
        "revoke" => cmd_addon_revoke(global, rest),
        "apply" => cmd_addon_apply(global, rest),
        "list" | "ls" => cmd_addon_list(global, rest),
        "show" => cmd_addon_show(global, rest),
        "verify" => cmd_addon_verify(global, rest),
        "remove" | "rm" => cmd_addon_remove(global, rest),
        "run" => cmd_addon_run(global, rest),
        "cache" => cmd_addon_cache(global, rest),
        other => Err(usage(format!("unknown addon action: {other}"))),
    };
    result.map_err(|error| error.with_usage_command(format!("addon {action}")))
}

fn cmd_addon_list(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut all = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--all" | "-a" => all = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon list option: {value}")))
            }
            value => return Err(usage(format!("addon list takes no arguments: {value}"))),
        }
    }
    let repo = global.open()?;
    let manager = repo.package_manager();
    let mut packages = Vec::new();
    for record in manager.list()? {
        let view = manager.show(&record.name)?;
        let addon = view.manifest.addon.clone();
        if all || addon.is_some() {
            packages.push((record, addon));
        }
    }
    if json {
        let items: Vec<String> = packages
            .iter()
            .map(|(record, addon)| {
                let (grant_state, granted, requested, official, api) = match addon {
                    Some(addon) => {
                        let (state, granted) = addon_grant_state(&repo, record, addon);
                        (
                            state,
                            granted,
                            addon.capabilities(),
                            addon.is_official(),
                            addon.api.to_string(),
                        )
                    }
                    None => (
                        GrantState::None,
                        BTreeSet::new(),
                        &[] as &[String],
                        false,
                        "null".to_owned(),
                    ),
                };
                let kind = if addon.is_some() { "addon" } else { "data" };
                let permissions = addon
                    .as_ref()
                    .map(|addon| {
                        addon
                            .permissions()
                            .iter()
                            .map(|value| json_string(value))
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                let platforms = addon
                    .as_ref()
                    .map(|addon| {
                        addon
                            .entry
                            .keys()
                            .map(|value| json_string(value))
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                let requested = requested
                    .iter()
                    .map(|value| json_string(value))
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    "{{\"name\":{},\"version\":{},\"kind\":{},\"api\":{},\"permissions\":[{}],\"platforms\":[{}],\"official\":{},\"capabilities_requested\":[{}],\"capabilities_granted\":[{}],\"grant_state\":{}}}",
                    json_string(&record.name),
                    json_string(&record.package.version),
                    json_string(kind),
                    api,
                    permissions,
                    platforms,
                    official,
                    requested,
                    capability_strings(&granted),
                    json_string(grant_state.as_str())
                )
            })
            .collect();
        println!("{{\"addons\":[{}]}}", items.join(","));
    } else if packages.is_empty() {
        println!("no addons installed");
    } else {
        for (record, addon) in packages {
            match addon {
                Some(addon) => {
                    let (state, granted) = addon_grant_state(&repo, &record, &addon);
                    println!(
                        "{} {} addon api={} official={} permissions={} capabilities={} grant={} granted={} platforms={}",
                        record.name,
                        record.package.version,
                        addon.api,
                        addon.is_official(),
                        addon.permissions().join(","),
                        addon.capabilities().join(","),
                        state.as_str(),
                        granted
                            .iter()
                            .map(|capability| capability.as_str())
                            .collect::<Vec<_>>()
                            .join(","),
                        addon.entry.keys().cloned().collect::<Vec<_>>().join(",")
                    );
                }
                None => println!("{} {} data", record.name, record.package.version),
            }
        }
    }
    Ok(EXIT_OK)
}

fn cmd_addon_cache(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let action = args.first().ok_or_else(|| {
        usage("addon cache requires list | load | unload | prune | clear | reflash")
    })?;
    let rest = &args[1..];
    match action.as_str() {
        "list" | "ls" => cmd_addon_cache_list(global, rest),
        "load" | "add" => cmd_addon_cache_load(global, rest),
        "unload" | "remove" | "rm" | "offload" => cmd_addon_cache_unload(global, rest),
        "prune" => cmd_addon_cache_prune(global, rest),
        "clear" => cmd_addon_cache_clear(global, rest),
        "reflash" | "refresh" => cmd_addon_cache_reflash(global, rest),
        other => Err(usage(format!("unknown addon cache action: {other}"))),
    }
}

fn cmd_addon_cache_list(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value => return Err(usage(format!("unknown addon cache list option: {value}"))),
        }
    }
    let repo = global.open()?;
    let cache = open_addon_cache(&repo)?;
    let entries = cache.list()?;
    if json {
        let items: Vec<String> = entries
            .iter()
            .map(|entry| {
                format!(
                    "{{\"name\":{},\"version\":{},\"archive_digest\":{},\"tar_digest\":{},\"key_id\":{},\"source\":{},\"cached_ns\":{},\"last_used_ns\":{}}}",
                    json_string(&entry.name),
                    json_string(&entry.version),
                    json_string(&entry.archive_digest),
                    json_string(&entry.tar_digest),
                    json_string(&entry.key_id),
                    json_string(&entry.source),
                    entry.cached_ns,
                    entry.last_used_ns
                )
            })
            .collect();
        println!("{{\"cache\":[{}]}}", items.join(","));
    } else if entries.is_empty() {
        println!("addon cache is empty");
    } else {
        for entry in entries {
            println!(
                "{}\t{}\t{}\t{}",
                entry.name, entry.version, entry.archive_digest, entry.source
            );
        }
    }
    Ok(EXIT_OK)
}

fn cmd_addon_cache_load(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon cache load option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("addon cache load takes one archive"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("addon cache load <file>"))?;
    require_maps_archive(&path, "addon cache load")?;
    let repo = global.open()?;
    let cached = cache_archive(&repo, &path)?;
    if json {
        println!(
            "{{\"cached\":{{\"name\":{},\"version\":{},\"archive_digest\":{},\"path\":{}}}}}",
            json_string(&cached.entry.name),
            json_string(&cached.entry.version),
            json_string(&cached.entry.archive_digest),
            json_string(&cached.path.display().to_string())
        );
    } else {
        println!(
            "cached {} {} ({})",
            cached.entry.name, cached.entry.version, cached.entry.archive_digest
        );
    }
    Ok(EXIT_OK)
}

fn cache_archive(repo: &Repository, path: &str) -> Result<CachedAddonView, CliError> {
    let bytes = std::fs::read(path).map_err(|error| CliError::Addon(format!("{path}: {error}")))?;
    let package = metro_package::PackageReader::read(&bytes)
        .map_err(|error| CliError::Addon(format!("{path}: {error}")))?;
    package
        .manifest
        .addon
        .as_ref()
        .ok_or_else(|| runtime(format!("{path} is a data package, not an addon")))?;
    let manager = repo.package_manager();
    let verification = manager.verify_archive(Path::new(path))?;
    if !verification.ok() {
        let issues = if verification.issues.is_empty() {
            "verification failed".to_owned()
        } else {
            verification.issues.join("; ")
        };
        return Err(CliError::Addon(format!(
            "refusing to cache {path}: {issues}"
        )));
    }
    let metadata = CacheMetadata {
        archive_digest: blake3::hash(&bytes).to_hex().to_string(),
        tar_digest: verification.digest.clone(),
        key_id: verification.key_id.clone(),
        signature: hex_lower(&package.signature.signature),
        source: path.to_owned(),
    };
    let cache = open_addon_cache(repo)?;
    cache.store(&package, &metadata).map_err(CliError::from)
}

fn open_addon_cache(repo: &Repository) -> Result<AddonCache, CliError> {
    let max_bytes = DeviceConfig::load()?.cache_max_bytes();
    Ok(AddonCache::new(repo.metro_dir(), max_bytes))
}

fn cmd_addon_cache_unload(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut target: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon cache unload option: {value}")))
            }
            value => {
                if target.is_some() {
                    return Err(usage("addon cache unload takes one target"));
                }
                target = Some(value.to_owned());
            }
        }
    }
    let target = target.ok_or_else(|| usage("addon cache unload <name[@version]|digest>"))?;
    let repo = global.open()?;
    let cache = open_addon_cache(&repo)?;
    let removed = if target.len() == 64
        && target
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        cache.unload(&target)?;
        1
    } else {
        let (name, version) = match target.split_once('@') {
            Some((name, version)) => (name, Some(version)),
            None => (target.as_str(), None),
        };
        if let Some(version) = version {
            if version == "latest" {
                cache.unload_name(name, None)?
            } else {
                cache.unload_name(name, Some(version))?
            }
        } else {
            let mut removed = 0;
            for entry in cache.list()? {
                if entry.name == name {
                    cache.unload(&entry.archive_digest)?;
                    removed += 1;
                }
            }
            removed
        }
    };
    if json {
        println!(
            "{{\"unloaded\":{},\"removed\":{}}}",
            json_string(&target),
            removed
        );
    } else {
        println!(
            "unloaded {removed} cache entr{} for {target}",
            if removed == 1 { "y" } else { "ies" }
        );
    }
    Ok(EXIT_OK)
}

fn cmd_addon_cache_prune(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut max_mib: u64 = 256;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--max-mib" | "--max-size" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage("--max-mib requires a value"))?;
                max_mib = value
                    .parse()
                    .map_err(|_| usage(format!("invalid --max-mib: {value}")))?;
            }
            value => return Err(usage(format!("unknown addon cache prune option: {value}"))),
        }
        index += 1;
    }
    let repo = global.open()?;
    let mut cache = open_addon_cache(&repo)?;
    cache.set_max_bytes(max_mib.saturating_mul(1024 * 1024));
    let removed = cache.prune()?;
    if json {
        println!("{{\"pruned\":{},\"max_mib\":{}}}", removed, max_mib);
    } else {
        println!(
            "pruned {removed} cache entr{} (max {max_mib} MiB)",
            if removed == 1 { "y" } else { "ies" }
        );
    }
    Ok(EXIT_OK)
}

fn cmd_addon_cache_clear(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(usage(format!("unknown addon cache clear option: {other}"))),
        }
    }
    let repo = global.open()?;
    let cache = open_addon_cache(&repo)?;
    cache.clear()?;
    if json {
        println!("{{\"cleared\":true}}");
    } else {
        println!("addon cache cleared");
    }
    Ok(EXIT_OK)
}

fn index_cli_error(error: metro_core::addon_index::IndexError) -> CliError {
    CliError::Core(CoreError::Config(error.to_string()))
}

fn write_cache_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(CoreError::from)?;
    }
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, bytes).map_err(CoreError::from)?;
    std::fs::rename(&temp, path).map_err(CoreError::from)?;
    Ok(())
}

fn cmd_addon_cache_reflash(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut target: Option<String> = None;
    let mut json = global.json;
    let mut fetch = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--fetch" => fetch = true,
            value if value.starts_with('-') => {
                return Err(usage(format!(
                    "unknown addon cache reflash option: {value}"
                )))
            }
            value => {
                if target.is_some() {
                    return Err(usage("addon cache reflash takes one target"));
                }
                target = Some(value.to_owned());
            }
        }
    }
    let target = target.ok_or_else(|| usage("addon cache reflash <name[@version|@latest]>"))?;
    let repo = global.open()?;
    let cache_dir = device_official_cache_dir().map_err(index_cli_error)?;
    let http = HttpFetcher::default();
    let resolved = if fetch {
        let (name, _) = split_target(&target).map_err(index_cli_error)?;
        let fetched = fetch_addon_index_in(&cache_dir, &name, &http).map_err(index_cli_error)?;
        write_cache_file(&fetched.path, &fetched.bytes)?;
        plan_reflash_in(&cache_dir, &target)
    } else {
        plan_reflash_in(&cache_dir, &target)
    };
    let (status, message, plan) = match resolved {
        Ok(plan) => {
            let fetcher: &dyn metro_core::addon_index::AddonFetcher =
                if fetch { &http } else { &DisabledFetcher };
            match fetch_reflash(fetcher, plan.clone()) {
                Ok(fetched) => {
                    let cached = store_fetched_addon(&repo, fetched)?;
                    (
                        "cached",
                        format!(
                            "cached {} {} from {} ({})",
                            cached.entry.name,
                            cached.entry.version,
                            plan.url,
                            plan.index_path.display()
                        ),
                        Some(plan),
                    )
                }
                Err(error) => (
                    if fetch {
                        "fetch-failed"
                    } else {
                        "network-disabled"
                    },
                    if fetch {
                        format!("addon fetch failed: {error}")
                    } else {
                        format!(
                            "network addon fetch is disabled (use --fetch): {error}; resolved {}@{} from {}",
                            plan.name,
                            plan.version,
                            plan.index_path.display()
                        )
                    },
                    Some(plan),
                ),
            }
        }
        Err(error) => (
            if fetch {
                "fetch-failed"
            } else {
                "network-disabled"
            },
            if fetch {
                format!("addon fetch failed: {error}")
            } else {
                format!("network addon fetch is disabled (use --fetch): {error}")
            },
            None,
        ),
    };
    if json {
        let resolved = plan
            .as_ref()
            .map(|plan| {
                format!(
                    "{{\"name\":{},\"version\":{},\"url\":{},\"index\":{}}}",
                    json_string(&plan.name),
                    json_string(&plan.version),
                    json_string(&plan.url),
                    json_string(&plan.index_path.display().to_string())
                )
            })
            .unwrap_or_else(|| "null".to_owned());
        println!(
            "{{\"reflash\":{{\"target\":{},\"status\":{},\"message\":{},\"resolved\":{resolved}}}}}",
            json_string(&target),
            json_string(status),
            json_string(&message)
        );
    } else {
        eprintln!("{message}");
    }
    Ok(if status == "cached" {
        EXIT_OK
    } else {
        EXIT_GENERAL
    })
}

/// Write a fetched archive to a temporary `.maps` file and adopt it into the cache.
///
/// The HTTP fetcher is disabled in this build, so this path is only reachable
/// once a real fetcher is wired in; it keeps the success path complete.
fn store_fetched_addon(
    repo: &Repository,
    fetched: FetchedAddon,
) -> Result<CachedAddonView, CliError> {
    let downloads = repo.metro_dir().join("cache").join("downloads");
    std::fs::create_dir_all(&downloads)
        .map_err(|error| CliError::Addon(format!("{}: {error}", downloads.display())))?;
    let archive = downloads.join(format!(
        "{}_{}.maps",
        fetched.plan.name, fetched.plan.version
    ));
    std::fs::write(&archive, &fetched.bytes)
        .map_err(|error| CliError::Addon(format!("{}: {error}", archive.display())))?;
    let path = archive
        .to_str()
        .ok_or_else(|| usage("fetched archive path is not UTF-8"))?
        .to_owned();
    let cached = cache_archive(repo, &path);
    let _ = std::fs::remove_file(&archive);
    let cached = cached?;
    if cached.entry.name != fetched.plan.name || cached.entry.version != fetched.plan.version {
        return Err(CliError::Addon(format!(
            "cached archive is {} {} but {} {} was requested",
            cached.entry.name, cached.entry.version, fetched.plan.name, fetched.plan.version
        )));
    }
    Ok(cached)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn require_maps_archive(path: &str, command: &str) -> Result<(), CliError> {
    if Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        != Some("maps")
    {
        return Err(usage(format!("{command} requires a .maps archive: {path}")));
    }
    Ok(())
}

fn cmd_addon_run(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut name: Option<String> = None;
    let mut addon_args: Vec<String> = Vec::new();
    let mut json = global.json;
    let mut after_separator = false;
    for arg in args {
        if after_separator {
            addon_args.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" => after_separator = true,
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon run option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("addon run takes one package name"));
                }
                name = Some(value.to_owned());
            }
        }
    }
    let target = name.ok_or_else(|| usage_for("addon run", "addon run <name> [-- <args>...]"))?;
    let (mut target_name, target_version) = match target.split_once('@') {
        Some((name, version)) => (name.to_owned(), Some(version.to_owned())),
        None => (target.clone(), None),
    };
    let version_filter = match target_version.as_deref() {
        None | Some("latest") => None,
        Some(version) => Some(version.to_owned()),
    };
    let repo = global.open()?;
    let manager = repo.package_manager();
    let cache = open_addon_cache(&repo)?;
    let mut resolved: Option<(metro_package::Manifest, PathBuf, PackageVerification)> = None;

    if Path::new(&target).is_file() {
        require_maps_archive(&target, "addon run")?;
        let cached = cache_archive(&repo, &target)?;
        let extracted = manager.verify_extracted(
            &cached.path,
            &cached.entry.name,
            &cached.entry.version,
            &cached.entry.tar_digest,
            &cached.entry.key_id,
            &cached.entry.signature,
        )?;
        if !extracted.verification.ok() {
            let issues = if extracted.verification.issues.is_empty() {
                "verification failed".to_owned()
            } else {
                extracted.verification.issues.join("; ")
            };
            return Err(runtime(format!(
                "refusing to run cached {}: {issues}",
                cached.entry.name
            )));
        }
        cache.touch(&cached.entry.archive_digest)?;
        target_name = cached.entry.name.clone();
        resolved = Some((extracted.manifest, cached.path, extracted.verification));
    }

    if resolved.is_none() {
        if let Some(record) = manager
            .list()?
            .into_iter()
            .find(|record| record.name == target_name)
        {
            let matches = version_filter
                .as_deref()
                .map(|version| record.package.version == version)
                .unwrap_or(true);
            if matches {
                let view = manager.show(&target_name)?;
                let verification = manager.verify_installed(&target_name)?;
                if !verification.ok() {
                    let issues = if verification.issues.is_empty() {
                        "verification failed".to_owned()
                    } else {
                        verification.issues.join("; ")
                    };
                    return Err(runtime(format!("refusing to run {target_name}: {issues}")));
                }
                resolved = Some((view.manifest, view.path, verification));
            }
        }
    }

    if resolved.is_none() {
        if let Some(cached) = cache.get(&target_name, version_filter.as_deref())? {
            let extracted = manager.verify_extracted(
                &cached.path,
                &cached.entry.name,
                &cached.entry.version,
                &cached.entry.tar_digest,
                &cached.entry.key_id,
                &cached.entry.signature,
            )?;
            if !extracted.verification.ok() {
                let issues = if extracted.verification.issues.is_empty() {
                    "verification failed".to_owned()
                } else {
                    extracted.verification.issues.join("; ")
                };
                return Err(runtime(format!(
                    "refusing to run cached {target_name}: {issues}"
                )));
            }
            cache.touch(&cached.entry.archive_digest)?;
            resolved = Some((extracted.manifest, cached.path, extracted.verification));
        }
    }

    let Some((manifest, package_dir, verification)) = resolved else {
        return Err(runtime(format!(
            "addon {target} is neither installed nor cached; run `metro addon install <file>` or `metro addon list`"
        )));
    };
    let addon = manifest
        .addon
        .clone()
        .ok_or_else(|| runtime(format!("{target_name} is a data package, not an addon")))?;
    if addon.api != addon::API_VERSION && addon.api != addon::API_VERSION_V2 {
        return Err(runtime(format!(
            "{target_name} requires addon api {}, but metro implements {} and {}",
            addon.api,
            addon::API_VERSION,
            addon::API_VERSION_V2
        )));
    }

    let (grant_state, granted) = if addon.api == addon::API_VERSION_V2 {
        let device_id = DeviceConfig::load()?.installation_id.unwrap_or_default();
        let identity = GrantIdentity {
            digest: verification.digest.clone(),
            version: verification.version.clone(),
            key_id: verification.key_id.clone(),
            repo_id: repo.line_id().to_hex(),
            user_id: addon_grant::current_user_id(),
            device_id,
        };
        let store = GrantStore::new(repo.metro_dir());
        (
            store.state(&target_name, &identity),
            store.granted_capabilities(&target_name, &identity),
        )
    } else {
        (GrantState::None, BTreeSet::new())
    };
    if addon.api == addon::API_VERSION_V2 && !addon.capabilities().is_empty() {
        match grant_state {
            GrantState::Granted => {}
            GrantState::None => {
                return Err(runtime(format!(
                    "{target_name} requests capabilities but has no grant; run `metro addon grant {target_name} --capabilities ...`"
                )))
            }
            GrantState::Stale => {
                return Err(runtime(format!(
                    "{target_name} has a stale grant (package, repo, user or device changed); grant it again"
                )))
            }
            GrantState::Revoked => {
                return Err(runtime(format!(
                    "{target_name} has been revoked; grant it again with `metro addon grant`"
                )))
            }
            GrantState::Unknown => {
                return Err(runtime(format!(
                    "{target_name}: the grant store is corrupt or unreadable"
                )))
            }
        }
    }
    if granted.contains(&Capability::RepoCommit) {
        if !addon.is_official() {
            return Err(runtime(format!(
                "{target_name}: repo.commit requires addon.native.official = true"
            )));
        }
        let archive_digest = if Path::new(&target).is_file() {
            std::fs::read(&target)
                .map(|bytes| blake3::hash(&bytes).to_hex().to_string())
                .unwrap_or_default()
        } else {
            manager
                .list()?
                .into_iter()
                .find(|record| record.name == target_name)
                .map(|record| record.package.archive_digest)
                .unwrap_or_default()
        };
        let status = official_status(
            &target_name,
            &verification.version,
            &verification.key_id,
            &addon,
            &archive_digest,
        );
        if !status.official() {
            return Err(runtime(format!(
                "{target_name}: repo.commit is not allowed: {}",
                status.issues.join("; ")
            )));
        }
    }

    let package_dir_raw = package_dir.clone();
    let package_dir = package_dir
        .canonicalize()
        .map_err(|error| CliError::Addon(format!("package directory: {error}")))?;
    let platform = addon_platform();
    let entry = addon
        .entry
        .get(platform)
        .or_else(|| addon.entry.get("any"))
        .ok_or_else(|| {
            runtime(format!(
                "{target_name} has no entry for {platform} (available: {})",
                addon.entry.keys().cloned().collect::<Vec<_>>().join(", ")
            ))
        })?;
    let entry_file = package_dir_raw.join(entry);
    let entry_file = if entry_file.is_absolute() {
        entry_file
    } else {
        std::env::current_dir()
            .map_err(|error| CliError::Addon(format!("addon entry: {error}")))?
            .join(entry_file)
    };
    // Canonicalize only for the containment check and the Unix exec bit.
    // Windows extended paths (`\\?\C:\...`) are not accepted by Node's loader.
    let entry_real = entry_file
        .canonicalize()
        .map_err(|error| CliError::Addon(format!("addon entry {entry}: {error}")))?;
    if !entry_real.starts_with(&package_dir) || !entry_real.is_file() {
        return Err(CliError::Addon(format!(
            "addon entry {entry} is not a regular file inside the package"
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&entry_real)
            .map_err(|error| CliError::Addon(format!("addon entry: {error}")))?
            .permissions()
            .mode();
        std::fs::set_permissions(&entry_real, std::fs::Permissions::from_mode(mode | 0o755))
            .map_err(|error| CliError::Addon(format!("addon entry: {error}")))?;
    }

    let workdir = addon_workdir()?;
    let needs_staging = granted.iter().any(|capability| {
        matches!(
            capability,
            Capability::WorktreeWrite
                | Capability::WorktreeDelete
                | Capability::RepoStage
                | Capability::RepoCommit
        )
    });
    let staging_dir = if needs_staging {
        Some(addon_staging_dir()?)
    } else {
        None
    };
    let mut command = match addon.runtime.as_str() {
        "exec" => AddonCommand::new(&entry_real),
        "node" => AddonCommand::new(resolve_node()?).arg(entry_file.to_string_lossy().to_string()),
        other => {
            return Err(CliError::Addon(format!(
                "unsupported addon runtime: {other}"
            )))
        }
    }
    .cwd(&workdir)
    .env("METRO_ADDON_API", addon.api.to_string())
    .env("METRO_ADDON_PROTOCOL", addon::PROTOCOL_VERSION)
    .env("METRO_REPO_ROOT", repo.root().display().to_string());
    if !granted.is_empty() {
        command = command.env(
            "METRO_ADDON_CAPABILITIES",
            granted
                .iter()
                .map(|capability| capability.as_str())
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(staging) = &staging_dir {
        command = command.env("METRO_ADDON_STAGING", staging.display().to_string());
    }
    let options = SessionOptions {
        args: addon_args,
        api: addon.api,
        ..SessionOptions::default()
    };
    let mut handler = AddonPermissions {
        api: AddonApi::new(&repo),
        v2: addon.api == addon::API_VERSION_V2,
        repo_read: addon.permissions().iter().any(|value| value == "repo.read"),
        worktree_read: addon
            .permissions()
            .iter()
            .any(|value| value == "worktree.read"),
        capabilities: granted,
        apply_repo: Some(&repo),
        line_id: repo.line_id(),
        staging: staging_dir.clone(),
        addon_name: target_name.clone(),
        addon_version: verification.version.clone(),
        addon_digest: verification.digest.clone(),
    };
    // Register the session before the child starts: `gc` takes the same lock
    // exclusively, so the revision the addon reads cannot be collected (M-1).
    let _session = metro_core::addon_session::ActiveSession::begin(
        repo.metro_dir(),
        &target_name,
        &verification.version,
        repo.line_id(),
        repo.head()?,
    )
    .map_err(|error| CliError::Addon(error.to_string()))?;
    let outcome = addon::run_child(&command, &options, &mut handler);
    let _ = std::fs::remove_dir_all(&workdir);
    if let Some(staging) = staging_dir {
        let _ = std::fs::remove_dir_all(staging);
    }

    let outcome = outcome.map_err(|error| CliError::Addon(error.to_string()))?;
    if outcome.killed {
        return Err(CliError::Addon(format!(
            "{target_name} did not exit within the shutdown timeout and was killed"
        )));
    }
    if let Some(code) = outcome.exit_code {
        if code != 0 {
            return Err(CliError::Addon(format!(
                "{target_name} exited with status {code}{}",
                if outcome.stderr.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", outcome.stderr.trim())
                }
            )));
        }
    }
    if json {
        println!(
            "{{\"addon\":{},\"result\":{},\"killed\":{},\"exit_code\":{}}}",
            json_string(&target_name),
            serde_json::to_string(&outcome.result).unwrap_or_else(|_| "null".to_owned()),
            outcome.killed,
            outcome
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "null".to_owned())
        );
    } else {
        println!(
            "{}: {}",
            target_name,
            serde_json::to_string(&outcome.result).unwrap_or_else(|_| "null".to_owned())
        );
    }
    Ok(EXIT_OK)
}

fn resolve_node() -> Result<PathBuf, CliError> {
    if let Some(value) = std::env::var_os("METRO_NODE") {
        return node_from_path(PathBuf::from(value), "METRO_NODE");
    }
    if let Some(value) = DeviceConfig::load()?.node.path {
        return node_from_path(PathBuf::from(value), "device config node.path");
    }
    let names: &[&str] = if cfg!(windows) {
        &["node.exe", "node.cmd", "node.bat"]
    } else {
        &["node"]
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }
    Err(CliError::Addon(
        "addon runtime \"node\" requires a node binary in device config (node.path), METRO_NODE or PATH"
            .to_owned(),
    ))
}

fn node_from_path(path: PathBuf, source: &str) -> Result<PathBuf, CliError> {
    if path.is_file() {
        return Ok(path);
    }
    Err(CliError::Addon(format!(
        "{source} does not point at a file: {}",
        path.display()
    )))
}

fn addon_platform() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x86_64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-aarch64"
    }
}

fn addon_workdir() -> Result<PathBuf, CliError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("metro-addon-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&path)
        .map_err(|error| CliError::Addon(format!("addon work directory: {error}")))?;
    Ok(path)
}

fn addon_staging_dir() -> Result<PathBuf, CliError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "metro-addon-staging-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path)
        .map_err(|error| CliError::Addon(format!("addon staging directory: {error}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(path)
}

fn cmd_addon_install(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut path: Option<String> = None;
    let mut json = global.json;
    let mut update = false;
    let mut force = false;
    let mut grant: Option<String> = None;
    let mut no_grant = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--update" | "-u" => update = true,
            "--force" | "-f" => force = true,
            "--yes" | "-y" => {}
            "--no-grant" => no_grant = true,
            "--grant" => {
                index += 1;
                grant = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--grant requires a capability list"))?
                        .clone(),
                );
            }
            value if value.starts_with("--grant=") => {
                grant = Some(value["--grant=".len()..].to_owned());
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon install option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("addon install takes one archive"));
                }
                path = Some(value.to_owned());
            }
        }
        index += 1;
    }
    if grant.is_some() && no_grant {
        return Err(usage("--grant and --no-grant are mutually exclusive"));
    }
    let path =
        path.ok_or_else(|| usage("addon install <file> [--update] [--force] [--grant <caps>]"))?;
    if path.starts_with("http://") || path.starts_with("https://") {
        return Err(runtime(
            "addon install accepts local .maps files only; URL install is not supported. \
             Fetch it with `metro addon cache reflash --fetch <name[@version]>` instead.",
        ));
    }
    require_maps_archive(&path, "addon install")?;

    let bytes =
        std::fs::read(&path).map_err(|error| CliError::Addon(format!("{path}: {error}")))?;
    let package = metro_package::PackageReader::read(&bytes)
        .map_err(|error| CliError::Addon(format!("{path}: {error}")))?;
    let addon = package.manifest.addon.clone();
    let requested: Vec<Capability> = match &addon {
        Some(addon) if addon.api == addon::API_VERSION_V2 => addon
            .capabilities()
            .iter()
            .map(|value| {
                Capability::parse(value)
                    .ok_or_else(|| runtime(format!("unknown capability in manifest: {value}")))
            })
            .collect::<Result<_, _>>()?,
        Some(_) if grant.is_some() => {
            return Err(runtime("manifest 1 addons have no capabilities to grant"))
        }
        _ => Vec::new(),
    };

    let requested_strings: Vec<String> = requested
        .iter()
        .map(|capability| capability.as_str().to_owned())
        .collect();
    let grant_strings: Option<Vec<String>> = match &grant {
        Some(spec) => {
            let capabilities = parse_capabilities(spec)?;
            for capability in &capabilities {
                if !requested.contains(capability) {
                    return Err(runtime(format!(
                        "{} does not request {}",
                        package.manifest.package.name,
                        capability.as_str()
                    )));
                }
            }
            Some(
                capabilities
                    .iter()
                    .map(|capability| capability.as_str().to_owned())
                    .collect(),
            )
        }
        None => None,
    };
    let is_tty = std::io::stdin().is_terminal();
    let needs_prompt = grant_strings.is_none() && !no_grant && !requested.is_empty() && is_tty;
    let answer = if needs_prompt {
        Some(prompt_capabilities(
            &package.manifest.package.name,
            &requested,
        )?)
    } else {
        None
    };
    let mut grant_caps: Vec<Capability> = Vec::new();
    match capability_decision(
        &requested_strings,
        grant_strings,
        no_grant,
        is_tty,
        answer.as_deref(),
    ) {
        Ok(CapabilityDecision::Grant(capabilities)) => {
            for capability in &capabilities {
                grant_caps.push(
                    Capability::parse(capability)
                        .ok_or_else(|| runtime(format!("unknown capability: {capability}")))?,
                );
            }
        }
        Ok(CapabilityDecision::InstallWithoutGrant) => {}
        Err(message) => return Err(runtime(message)),
    }
    if grant_caps.contains(&Capability::RepoCommit) {
        let official = addon
            .as_ref()
            .filter(|addon| addon.is_official())
            .ok_or_else(|| runtime("repo.commit requires addon.native.official = true"))?;
        let archive_digest = blake3::hash(&bytes).to_hex().to_string();
        let key_id = hex_lower(&package.signature.key_id);
        let status = official_status(
            &package.manifest.package.name,
            &package.manifest.package.version,
            &key_id,
            official,
            &archive_digest,
        );
        if !status.official() {
            return Err(runtime(format!(
                "repo.commit is not allowed: {}",
                status.issues.join("; ")
            )));
        }
    }

    let repo = global.open()?;
    let outcome = repo
        .package_manager()
        .install(Path::new(&path), &InstallOptions { update, force })?;
    let (record, status) = match outcome {
        InstallOutcome::Installed(record) => (record, "installed"),
        InstallOutcome::AlreadyInstalled(record) => (record, "already-installed"),
    };
    let mut granted: Vec<Capability> = Vec::new();
    if !grant_caps.is_empty() {
        let mut device = DeviceConfig::load()?;
        let device_id = device.ensure_installation_id()?;
        let identity = GrantIdentity {
            digest: record.package.digest.clone(),
            version: record.package.version.clone(),
            key_id: record.package.key_id.clone(),
            repo_id: repo.line_id().to_hex(),
            user_id: addon_grant::current_user_id(),
            device_id,
        };
        GrantStore::new(repo.metro_dir()).grant(&record.name, &identity, &grant_caps)?;
        write_grant_audit(&repo, "grant", &record.name);
        granted = grant_caps;
    }
    let granted_json = granted
        .iter()
        .map(|capability| json_string(capability.as_str()))
        .collect::<Vec<_>>()
        .join(",");
    if json {
        println!(
            "{{\"package\":{{\"name\":{},\"version\":{},\"digest\":{},\"key_id\":{},\"status\":{},\"granted\":[{}]}}}}",
            json_string(&record.name),
            json_string(&record.package.version),
            json_string(&record.package.digest),
            json_string(&record.package.key_id),
            json_string(status),
            granted_json
        );
    } else if status == "already-installed" {
        println!(
            "{} {} is already installed",
            record.name, record.package.version
        );
    } else {
        println!(
            "installed {} {} ({})",
            record.name, record.package.version, record.package.digest
        );
    }
    if !granted.is_empty() && !json {
        println!(
            "granted {} for {}",
            granted
                .iter()
                .map(|capability| capability.as_str())
                .collect::<Vec<_>>()
                .join(","),
            record.name
        );
    }
    Ok(EXIT_OK)
}

fn official_status(
    name: &str,
    version: &str,
    key_id: &str,
    addon: &metro_package::manifest::Addon,
    archive_digest: &str,
) -> OfficialStatus {
    let platform = addon_platform();
    let entry_present = addon.entry.contains_key(platform) || addon.entry.contains_key("any");
    let mut status = verify_official(name, version, key_id, archive_digest, platform);
    if !entry_present {
        status.platform_covered = false;
        status
            .issues
            .push(format!("package has no entry for {platform}"));
    }
    status
}

fn capability_description(capability: Capability) -> &'static str {
    match capability {
        Capability::WorktreeWrite => "change worktree files",
        Capability::WorktreeDelete => "delete worktree files",
        Capability::RepoStage => "update the index",
        Capability::RepoCommit => "commit to the pinned line",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CapabilityDecision {
    /// Grant exactly these capabilities.
    Grant(Vec<String>),
    /// Proceed with the install without granting any capability.
    InstallWithoutGrant,
}

/// Pure grant decision for `addon install` when the manifest requests
/// capabilities. An explicit `--grant` wins, `--no-grant` installs
/// without a grant, and on a terminal only an affirmative (`y`/`yes`)
/// answer grants the requested capabilities — any other answer
/// (including EOF) installs without the grant, matching `--no-grant`
/// semantics instead of aborting the install. Without a terminal and
/// without either flag the install is refused.
fn capability_decision(
    requested: &[String],
    grant: Option<Vec<String>>,
    no_grant: bool,
    is_tty: bool,
    answer: Option<&str>,
) -> Result<CapabilityDecision, String> {
    if grant.is_some() && no_grant {
        return Err("--grant and --no-grant are mutually exclusive".to_owned());
    }
    if no_grant {
        return Ok(CapabilityDecision::InstallWithoutGrant);
    }
    if let Some(grant) = grant {
        return Ok(CapabilityDecision::Grant(grant));
    }
    if requested.is_empty() {
        return Ok(CapabilityDecision::InstallWithoutGrant);
    }
    if !is_tty {
        return Err(
            "this addon requests capabilities; pass --grant <list> or --no-grant".to_owned(),
        );
    }
    match answer {
        Some(answer) if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") => {
            Ok(CapabilityDecision::Grant(requested.to_vec()))
        }
        _ => Ok(CapabilityDecision::InstallWithoutGrant),
    }
}

/// Print the requested capabilities, prompt `[y/N]`, and return the raw
/// answer line for [`capability_decision`] to interpret.
fn prompt_capabilities(name: &str, requested: &[Capability]) -> Result<String, CliError> {
    eprintln!("{name} requests:");
    for capability in requested {
        eprintln!(
            "  {:<16} {}",
            capability.as_str(),
            capability_description(*capability)
        );
    }
    eprint!("Grant these capabilities? [y/N] ");
    use std::io::Write as _;
    std::io::stderr()
        .flush()
        .map_err(|error| CliError::Addon(format!("prompt: {error}")))?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|error| CliError::Addon(format!("prompt: {error}")))?;
    Ok(line)
}

fn cmd_addon_grant(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut name: Option<String> = None;
    let mut capabilities: Option<String> = None;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--capabilities" | "--capability" => {
                index += 1;
                capabilities = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--capabilities requires a list"))?
                        .clone(),
                );
            }
            value if value.starts_with("--capabilities=") => {
                capabilities = Some(value["--capabilities=".len()..].to_owned());
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon grant option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("addon grant takes one name"));
                }
                name = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let name = name.ok_or_else(|| usage("addon grant <name> --capabilities <list>"))?;
    let spec = capabilities.ok_or_else(|| usage("addon grant requires --capabilities"))?;
    let requested = parse_capabilities(&spec)?;
    let repo = global.open()?;
    let manager = repo.package_manager();
    let view = manager.show(&name)?;
    let addon = view
        .manifest
        .addon
        .clone()
        .ok_or_else(|| runtime(format!("{name} is a data package, not an addon")))?;
    if addon.api != addon::API_VERSION_V2 {
        return Err(runtime(format!(
            "{name} is an api=1 addon and has no capabilities"
        )));
    }
    let declared: Vec<Capability> = addon
        .capabilities()
        .iter()
        .map(|value| {
            Capability::parse(value)
                .ok_or_else(|| runtime(format!("unknown capability in manifest: {value}")))
        })
        .collect::<Result<_, _>>()?;
    for capability in &requested {
        if !declared.contains(capability) {
            return Err(runtime(format!(
                "{name} does not request {}",
                capability.as_str()
            )));
        }
    }
    let record = manager
        .list()?
        .into_iter()
        .find(|record| record.name == name)
        .ok_or_else(|| {
            runtime(format!(
                "{name} is not installed; run `metro addon install <file>` first"
            ))
        })?;
    if requested.contains(&Capability::RepoCommit) {
        if !addon.is_official() {
            return Err(runtime("repo.commit requires addon.native.official = true"));
        }
        let status = official_status(
            &name,
            &record.package.version,
            &record.package.key_id,
            &addon,
            &record.package.archive_digest,
        );
        if !status.official() {
            return Err(runtime(format!(
                "repo.commit is not allowed: {}",
                status.issues.join("; ")
            )));
        }
    }
    let mut device = DeviceConfig::load()?;
    let device_id = device.ensure_installation_id()?;
    let identity = GrantIdentity {
        digest: record.package.digest.clone(),
        version: record.package.version.clone(),
        key_id: record.package.key_id.clone(),
        repo_id: repo.line_id().to_hex(),
        user_id: addon_grant::current_user_id(),
        device_id,
    };
    let entry = GrantStore::new(repo.metro_dir()).grant(&name, &identity, &requested)?;
    write_grant_audit(&repo, "grant", &name);
    if json {
        println!(
            "{{\"grant\":{{\"name\":{},\"digest\":{},\"version\":{},\"capabilities\":[{}],\"revoked\":{}}}}}",
            json_string(&name),
            json_string(&entry.digest),
            json_string(&entry.version),
            entry
                .capabilities
                .iter()
                .map(|capability| json_string(capability.as_str()))
                .collect::<Vec<_>>()
                .join(","),
            entry.revoked
        );
    } else {
        println!(
            "granted {} to {} {}",
            entry
                .capabilities
                .iter()
                .map(|capability| capability.as_str())
                .collect::<Vec<_>>()
                .join(","),
            name,
            entry.version
        );
    }
    Ok(EXIT_OK)
}

fn cmd_addon_revoke(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut name: Option<String> = None;
    let mut capability: Option<Capability> = None;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--capability" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage("--capability requires a name"))?;
                capability = Some(
                    Capability::parse(value)
                        .ok_or_else(|| usage(format!("unknown capability: {value}")))?,
                );
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon revoke option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("addon revoke takes one name"));
                }
                name = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let name = name.ok_or_else(|| usage("addon revoke <name> [--capability <name>]"))?;
    let repo = global.open()?;
    GrantStore::new(repo.metro_dir()).revoke(&name, capability)?;
    write_grant_audit(&repo, "revoke", &name);
    if json {
        println!(
            "{{\"revoked\":{},\"capability\":{}}}",
            json_string(&name),
            capability
                .map(|capability| json_string(capability.as_str()))
                .unwrap_or_else(|| "null".to_owned())
        );
    } else {
        match capability {
            Some(capability) => println!("revoked {} from {name}", capability.as_str()),
            None => println!("revoked all capabilities for {name}"),
        }
    }
    Ok(EXIT_OK)
}

fn cmd_addon_apply(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut txid: Option<String> = None;
    let mut list = false;
    let mut prune = false;
    let mut force = false;
    let mut keep_days: u64 = 7;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--list" => list = true,
            "--prune" => prune = true,
            "--force" => force = true,
            "--keep-days" => {
                index += 1;
                keep_days = args
                    .get(index)
                    .ok_or_else(|| usage("--keep-days requires a number"))?
                    .parse::<u64>()
                    .map_err(|_| usage("--keep-days must be a non-negative integer"))?;
            }
            "--rollback" => {
                index += 1;
                txid = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--rollback requires a txid"))?
                        .clone(),
                );
            }
            value => return Err(usage(format!("unknown addon apply option: {value}"))),
        }
        index += 1;
    }
    if list && (prune || txid.is_some()) {
        return Err(usage(
            "addon apply takes only one of --list, --prune, --rollback",
        ));
    }
    if prune && txid.is_some() {
        return Err(usage("addon apply takes either --prune or --rollback"));
    }
    if list {
        let repo = global.open()?;
        let entries = addon_apply::list(&repo)
            .map_err(|error| CliError::Addon(format!("{}: {}", error.code, error.message)))?;
        if json {
            let items: Vec<String> = entries
                .iter()
                .map(|entry| {
                    format!(
                        "{{\"txid\":{},\"state\":{},\"line\":{},\"addon\":{},\"version\":{},\"created_ns\":{},\"commit\":{}}}",
                        json_string(&entry.txid),
                        json_string(&entry.state),
                        json_string(&entry.line_id),
                        json_string(&entry.addon_name),
                        json_string(&entry.addon_version),
                        entry.created_ns,
                        entry
                            .commit_id
                            .as_deref()
                            .map(json_string)
                            .unwrap_or_else(|| "null".to_owned())
                    )
                })
                .collect();
            println!("{{\"applies\":[{}]}}", items.join(","));
        } else if entries.is_empty() {
            println!("no addon apply transactions");
        } else {
            for entry in &entries {
                println!(
                    "{} {} {}@{} line={} commit={}",
                    entry.txid,
                    entry.state,
                    entry.addon_name,
                    entry.addon_version,
                    entry.line_id,
                    entry.commit_id.as_deref().unwrap_or("-")
                );
            }
        }
        return Ok(EXIT_OK);
    }
    if prune {
        let repo = global.open()?;
        let now_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
            .unwrap_or(0);
        let keep_days = keep_days.min(36_500) as i64;
        let cutoff = now_ns.saturating_sub(keep_days.saturating_mul(86_400_000_000_000));
        let report = addon_apply::prune(&repo, cutoff)
            .map_err(|error| CliError::Addon(format!("{}: {}", error.code, error.message)))?;
        if json {
            println!(
                "{{\"prune\":{{\"removed\":{},\"kept\":{},\"keep_days\":{}}}}}",
                report.removed, report.kept, keep_days
            );
        } else {
            println!(
                "pruned {} transaction(s), kept {} (older than {} day(s))",
                report.removed, report.kept, keep_days
            );
        }
        return Ok(EXIT_OK);
    }
    let txid = txid.ok_or_else(|| usage("addon apply --rollback <txid>"))?;
    let repo = global.open()?;
    let restored = addon_apply::rollback(&repo, &txid, force)
        .map_err(|error| CliError::Addon(format!("{}: {}", error.code, error.message)))?;
    write_grant_audit(&repo, "rollback", &txid);
    if json {
        println!(
            "{{\"rollback\":{{\"txid\":{},\"restored\":{}}}}}",
            json_string(&txid),
            restored
        );
    } else {
        println!("rolled back {restored} path(s) for {txid}");
    }
    Ok(EXIT_OK)
}

fn cmd_addon_build(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut source: Option<String> = None;
    let mut key: Option<String> = None;
    let mut output: Option<String> = None;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--key" => {
                index += 1;
                key = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--key requires a key id"))?
                        .clone(),
                );
            }
            "--out" | "-o" => {
                index += 1;
                output = Some(
                    args.get(index)
                        .ok_or_else(|| usage("--out requires a file"))?
                        .clone(),
                );
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon build option: {value}")))
            }
            value => {
                if source.is_some() {
                    return Err(usage("addon build takes one source directory"));
                }
                source = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let source = source.ok_or_else(|| usage("addon build <dir> --key <id> --out <file>"))?;
    let key = key.ok_or_else(|| usage("addon build requires --key <id>"))?;
    let output = output.ok_or_else(|| usage("addon build requires --out <file>"))?;
    require_maps_archive(&output, "addon build")?;
    let repo = global.open()?;
    let built = repo
        .package_manager()
        .build(Path::new(&source), &key, Path::new(&output))?;
    if json {
        println!(
            "{{\"package\":{{\"name\":{},\"version\":{},\"digest\":{},\"archive_digest\":{},\"key_id\":{},\"path\":{}}}}}",
            json_string(&built.name),
            json_string(&built.version),
            json_string(&built.digest),
            json_string(&built.archive_digest),
            json_string(&built.key_id),
            json_string(&built.path.display().to_string())
        );
    } else {
        println!(
            "built {} {} ({}) -> {}",
            built.name,
            built.version,
            built.digest,
            built.path.display()
        );
    }
    Ok(EXIT_OK)
}

fn cmd_addon_show(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut name: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon show option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("addon show takes one name"));
                }
                name = Some(value.to_owned());
            }
        }
    }
    let name = name.ok_or_else(|| usage("addon show <name>"))?;
    let repo = global.open()?;
    let view = repo.package_manager().show(&name)?;
    let addon = view.manifest.addon.clone();
    let (grant_state, granted) = match &addon {
        Some(_) => {
            let device_id = DeviceConfig::load()?.installation_id.unwrap_or_default();
            let identity = GrantIdentity {
                digest: view.package.digest.clone(),
                version: view.package.version.clone(),
                key_id: view.package.key_id.clone(),
                repo_id: repo.line_id().to_hex(),
                user_id: addon_grant::current_user_id(),
                device_id,
            };
            let store = GrantStore::new(repo.metro_dir());
            (
                store.state(&name, &identity),
                store.granted_capabilities(&name, &identity),
            )
        }
        None => (GrantState::None, BTreeSet::new()),
    };
    if json {
        let dependencies: Vec<String> = view
            .manifest
            .package
            .dependencies
            .iter()
            .map(|(name, range)| format!("{}:{}", json_string(name), json_string(range)))
            .collect();
        let addon_json = match &addon {
            Some(addon) => format!(
                "{{\"api\":{},\"official\":{},\"runtime\":{},\"capabilities_requested\":[{}],\"capabilities_granted\":[{}],\"grant_state\":{}}}",
                addon.api,
                addon.is_official(),
                json_string(&addon.runtime),
                addon
                    .capabilities()
                    .iter()
                    .map(|value| json_string(value))
                    .collect::<Vec<_>>()
                    .join(","),
                capability_strings(&granted),
                json_string(grant_state.as_str())
            ),
            None => "null".to_owned(),
        };
        println!(
            "{{\"package\":{{\"name\":{},\"version\":{},\"digest\":{},\"archive_digest\":{},\"key_id\":{},\"owner\":{},\"source\":{},\"path\":{},\"enabled\":{},\"description\":{},\"license\":{},\"dependencies\":{{{}}},\"addon\":{}}}}}",
            json_string(&view.name),
            json_string(&view.package.version),
            json_string(&view.package.digest),
            json_string(&view.package.archive_digest),
            json_string(&view.package.key_id),
            json_string(&view.package.owner),
            json_string(&view.package.source),
            json_string(&view.path.display().to_string()),
            view.package.enabled,
            json_string(&view.manifest.package.description),
            json_string(&view.manifest.package.license),
            dependencies.join(","),
            addon_json
        );
    } else {
        println!("package {} {}", view.name, view.package.version);
        println!("  digest {}", view.package.digest);
        println!("  signer {} ({})", view.package.key_id, view.package.owner);
        println!("  source {}", view.package.source);
        println!("  path {}", view.path.display());
        println!("  enabled {}", view.package.enabled);
        if !view.manifest.package.description.is_empty() {
            println!("  description {}", view.manifest.package.description);
        }
        if !view.manifest.package.license.is_empty() {
            println!("  license {}", view.manifest.package.license);
        }
        if let Some(addon) = &addon {
            println!("  addon api {}", addon.api);
            println!("  runtime {}", addon.runtime);
            if addon.is_official() {
                println!("  profile official-native");
            }
            if !addon.permissions().is_empty() {
                println!("  permissions {}", addon.permissions().join(","));
            }
            if !addon.capabilities().is_empty() {
                println!("  capabilities {}", addon.capabilities().join(","));
            }
            println!("  grant {}", grant_state.as_str());
            if !granted.is_empty() {
                println!(
                    "  granted {}",
                    granted
                        .iter()
                        .map(|capability| capability.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                );
            }
        }
        for (name, range) in &view.manifest.package.dependencies {
            println!("  dependency {name} {range}");
        }
    }
    Ok(EXIT_OK)
}

fn cmd_addon_verify(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut target: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon verify option: {value}")))
            }
            value => {
                if target.is_some() {
                    return Err(usage("addon verify takes one name or archive"));
                }
                target = Some(value.to_owned());
            }
        }
    }
    let target = target.ok_or_else(|| usage("addon verify <name|file>"))?;
    if Path::new(&target).is_file() {
        require_maps_archive(&target, "addon verify")?;
    }
    let repo = global.open()?;
    let manager = repo.package_manager();
    let verification = if Path::new(&target).is_file() {
        manager.verify_archive(Path::new(&target))?
    } else {
        manager.verify_installed(&target)?
    };
    if json {
        print_package_verification_json(&verification);
    } else {
        print_package_verification(&verification);
    }
    if verification.ok() {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_GENERAL)
    }
}

fn cmd_addon_remove(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut name: Option<String> = None;
    let mut json = global.json;
    let mut force = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--force" | "-f" => force = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown addon remove option: {value}")))
            }
            value => {
                if name.is_some() {
                    return Err(usage("addon remove takes one name"));
                }
                name = Some(value.to_owned());
            }
        }
    }
    let name = name.ok_or_else(|| usage("addon remove <name> [--force]"))?;
    let repo = global.open()?;
    repo.package_manager().remove(&name, force)?;
    if json {
        println!("{{\"removed\":{}}}", json_string(&name));
    } else {
        println!("removed package {name}");
    }
    Ok(EXIT_OK)
}

fn print_package_verification(verification: &PackageVerification) {
    println!("package {} {}", verification.name, verification.version);
    println!("  digest {}", verification.digest);
    println!("  signer {} ({})", verification.key_id, verification.owner);
    println!(
        "  digest_valid={} signature_valid={} trusted={} revoked={} compatible={} deps_ok={}",
        verification.digest_valid,
        verification.signature_valid,
        verification.key_trusted,
        verification.key_revoked,
        verification.compatible,
        verification.dependencies_ok
    );
    for dependency in &verification.dependencies {
        println!(
            "  dependency {} {} installed={} trusted={} ok={} {}",
            dependency.name,
            dependency.requirement,
            dependency.installed.as_deref().unwrap_or("-"),
            dependency.trusted,
            dependency.ok,
            dependency.message
        );
    }
    for issue in &verification.issues {
        println!("  issue {issue}");
    }
    println!(
        "  result {}",
        if verification.ok() { "ok" } else { "FAILED" }
    );
}

fn print_package_verification_json(verification: &PackageVerification) {
    let dependencies: Vec<String> = verification
        .dependencies
        .iter()
        .map(|dependency| {
            format!(
                "{{\"name\":{},\"requirement\":{},\"installed\":{},\"trusted\":{},\"ok\":{},\"message\":{}}}",
                json_string(&dependency.name),
                json_string(&dependency.requirement),
                dependency
                    .installed
                    .as_ref()
                    .map(|version| json_string(version))
                    .unwrap_or_else(|| "null".to_owned()),
                dependency.trusted,
                dependency.ok,
                json_string(&dependency.message)
            )
        })
        .collect();
    let issues: Vec<String> = verification
        .issues
        .iter()
        .map(|issue| json_string(issue))
        .collect();
    println!(
        "{{\"package\":{{\"name\":{},\"version\":{},\"digest\":{},\"key_id\":{},\"owner\":{}}},\"verification\":{{\"digest_valid\":{},\"signature_valid\":{},\"key_trusted\":{},\"key_revoked\":{},\"compatible\":{},\"dependencies_ok\":{},\"ok\":{},\"dependencies\":[{}],\"issues\":[{}]}}}}",
        json_string(&verification.name),
        json_string(&verification.version),
        json_string(&verification.digest),
        json_string(&verification.key_id),
        json_string(&verification.owner),
        verification.digest_valid,
        verification.signature_valid,
        verification.key_trusted,
        verification.key_revoked,
        verification.compatible,
        verification.dependencies_ok,
        verification.ok(),
        dependencies.join(","),
        issues.join(",")
    );
}

fn cmd_verify(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut all = false;
    let mut revision: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--all" => all = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown verify option: {value}")))
            }
            value => revision = Some(value.to_owned()),
        }
    }
    if all && revision.is_some() {
        return Err(usage("verify takes <rev> or --all, not both"));
    }
    let repo = global.open()?;
    let strict = repo.policy()?.is_strict();
    let verdicts = if all {
        repo.verify_history(true)?
    } else {
        vec![repo.verify_commit(revision.as_deref().unwrap_or("HEAD"))?]
    };
    let errors = verdicts
        .iter()
        .filter(|verdict| verdict.has_errors(strict))
        .count();
    let warnings = verdicts
        .iter()
        .filter(|verdict| !verdict.is_clean() && !verdict.has_errors(strict))
        .count();
    if json {
        let mut out = String::from("{\"verify\":{\"ok\":");
        out.push_str(if errors == 0 { "true" } else { "false" });
        out.push_str(&format!(
            ",\"strict\":{strict},\"warnings\":{warnings},\"commits\":["
        ));
        for (position, verdict) in verdicts.iter().enumerate() {
            if position > 0 {
                out.push(',');
            }
            let key = verdict
                .key_id
                .as_deref()
                .map(json_string)
                .unwrap_or_else(|| "null".to_owned());
            out.push_str(&format!(
                "{{\"commit\":{},\"signed\":{},\"key\":{},\"trusted\":{},\"revoked\":{},\"status\":{},\"issues\":[{}]}}",
                json_string(&verdict.commit.to_string()),
                verdict.signed,
                key,
                verdict.trusted,
                verdict.revoked,
                json_string(if verdict.has_errors(strict) {
                    "error"
                } else if verdict.is_clean() {
                    "ok"
                } else {
                    "warning"
                }),
                verdict
                    .error
                    .iter()
                    .chain(verdict.violations.iter())
                    .map(|issue| json_string(issue))
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        out.push_str("]}}");
        println!("{out}");
    } else {
        for verdict in &verdicts {
            let status = if verdict.has_errors(strict) {
                "error"
            } else if verdict.is_clean() {
                "ok"
            } else {
                "warning"
            };
            let key = verdict
                .key_id
                .as_deref()
                .map(|id| format!(" key {id}"))
                .unwrap_or_default();
            println!(
                "{} {}{}: {} [{}]",
                short_id(verdict.commit),
                if verdict.signed { "signed" } else { "unsigned" },
                key,
                status,
                verdict.summary()
            );
        }
        if verdicts.iter().any(|verdict| verdict.unknown_key) {
            println!(
                "hint: import the signer's public key with `metro key import <file>` \
                 (or `metro key trust <id> --pub <file>`) and trust it, then run `metro verify` again"
            );
        }
    }
    if errors == 0 {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_GENERAL)
    }
}

/// Resolve `--sign <key-id|secret-path>` to a raw secret and its key id.
fn signing_key(repo: &Repository, spec: &str) -> Result<([u8; 32], String), CliError> {
    let store = repo.key_store();
    let path = Path::new(spec);
    if path.is_file() {
        let id = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok((store.load_secret_file(path)?, id))
    } else {
        Ok((store.load_secret(spec)?, spec.to_owned()))
    }
}

fn cmd_merge(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut abort = false;
    let mut continue_merge = false;
    let mut sign: Option<String> = None;
    let mut message: Option<String> = None;
    let mut revision: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => json = true,
            "--abort" => abort = true,
            "--continue" => continue_merge = true,
            "--sign" => {
                index += 1;
                sign = args.get(index).cloned();
                if sign.is_none() {
                    return Err(usage("--sign requires a key id or secret path"));
                }
            }
            "-m" | "--message" => {
                index += 1;
                message = args.get(index).cloned();
                if message.is_none() {
                    return Err(usage("-m requires a message"));
                }
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown merge option: {value}")))
            }
            value => {
                if revision.is_some() {
                    return Err(usage("merge takes exactly one revision"));
                }
                revision = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let repo = global.open()?;
    if abort {
        if revision.is_some() || sign.is_some() || message.is_some() || continue_merge {
            return Err(usage("merge --abort takes no other arguments"));
        }
        repo.merge_abort()?;
        if json {
            println!("{{\"merge\":{{\"aborted\":true}}}}");
        } else {
            println!("merge aborted; HEAD, index and worktree restored");
        }
        return Ok(EXIT_OK);
    }
    if continue_merge {
        if revision.is_some() {
            return Err(usage("merge --continue takes no revision"));
        }
        let (signer, sign_id) = match sign {
            Some(spec) => {
                let (secret, id) = signing_key(&repo, &spec)?;
                (Some(secret), Some(id))
            }
            None => (None, None),
        };
        let commit = repo.finish_merge(message.as_deref(), signer.as_ref())?;
        if json {
            println!(
                "{{\"merge\":{{\"continued\":true,\"commit\":{}}}}}",
                json_string(&commit.to_string())
            );
        } else {
            let suffix = sign_id
                .as_deref()
                .map(|id| format!(" (signed {id})"))
                .unwrap_or_default();
            println!("merge continued: commit {}{suffix}", short_id(commit));
        }
        return Ok(EXIT_OK);
    }
    let revision = revision
        .ok_or_else(|| usage_for("merge", "merge requires <rev>, --abort, or --continue"))?;
    let (signer, sign_id) = match sign {
        Some(spec) => {
            let (secret, id) = signing_key(&repo, &spec)?;
            (Some(secret), Some(id))
        }
        None => (None, None),
    };
    let report = repo.merge(&revision, signer.as_ref(), message.as_deref())?;
    let kind = match report.outcome {
        MergeOutcome::UpToDate => "up-to-date",
        MergeOutcome::FastForward => "fast-forward",
        MergeOutcome::Clean => "clean",
        MergeOutcome::Conflicts => "conflicts",
    };
    if json {
        let commit = report
            .commit
            .map(|id| json_string(&id.to_string()))
            .unwrap_or_else(|| "null".to_owned());
        let conflicts: Vec<String> = report
            .conflicts
            .iter()
            .map(|path| json_string(path))
            .collect();
        println!(
            "{{\"merge\":{{\"outcome\":{},\"ours\":{},\"theirs\":{},\"base\":{},\"commit\":{},\"conflicts\":[{}]}}}}",
            json_string(kind),
            json_string(&report.ours.to_string()),
            json_string(&report.theirs.to_string()),
            json_string(&report.base.to_string()),
            commit,
            conflicts.join(",")
        );
    } else {
        match report.outcome {
            MergeOutcome::UpToDate => println!("already up to date"),
            MergeOutcome::FastForward => {
                println!("fast-forward to {}", short_id(report.theirs))
            }
            MergeOutcome::Clean => {
                let suffix = sign_id
                    .as_deref()
                    .map(|id| format!(" (signed {id})"))
                    .unwrap_or_default();
                println!(
                    "merged {revision} into HEAD: commit {}{suffix}",
                    report
                        .commit
                        .map(short_id)
                        .unwrap_or_else(|| "-".to_owned())
                );
            }
            MergeOutcome::Conflicts => {
                println!("merge stopped with {} conflict(s):", report.conflicts.len());
                for path in &report.conflicts {
                    println!("  {path}");
                }
                println!("resolve the files, `metro add` them, then `metro merge --continue` (or `metro commit`); or run `metro merge --abort`");
            }
        }
    }
    Ok(if report.outcome == MergeOutcome::Conflicts {
        EXIT_GENERAL
    } else {
        EXIT_OK
    })
}

fn cmd_serve(_global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut stdio = false;
    let mut path: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--stdio" => stdio = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown serve option: {value}")))
            }
            value => {
                if path.is_some() {
                    return Err(usage("serve takes one repository path"));
                }
                path = Some(value.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| usage("serve requires --stdio <path>"))?;
    if !stdio {
        return Err(usage("serve requires --stdio <path>"));
    }
    let repo = Repository::open(Path::new(&path))?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    remote::serve(&repo, &mut stdin.lock(), &mut stdout.lock())?;
    Ok(EXIT_OK)
}

struct Connection {
    child: Child,
    reader: BufReader<ChildStdout>,
    writer: BufWriter<ChildStdin>,
}

impl Connection {
    fn open(url: &str) -> Result<Self, CliError> {
        let target = remote::parse_url(url)?;
        let mut command = match target {
            RemoteTarget::Local { path } => {
                let exe = std::env::current_exe().map_err(CoreError::from)?;
                let mut command = Command::new(exe);
                command.arg("serve").arg("--stdio").arg(path);
                command
            }
            RemoteTarget::Ssh { host, port, path } => {
                let mut command = Command::new("ssh");
                if let Some(port) = port {
                    command.arg("-p").arg(port.to_string());
                }
                command
                    .arg(host)
                    .arg("metro")
                    .arg("serve")
                    .arg("--stdio")
                    .arg(path);
                command
            }
        };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = command.spawn().map_err(CoreError::from)?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        Ok(Self {
            child,
            reader: BufReader::new(stdout),
            writer: BufWriter::new(stdin),
        })
    }

    fn finish(mut self) -> Result<(), CliError> {
        drop(self.writer);
        let status = self.child.wait().map_err(CoreError::from)?;
        if !status.success() {
            return Err(CliError::Core(CoreError::Config(format!(
                "remote server exited with {status}"
            ))));
        }
        Ok(())
    }
}

fn cmd_remote(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let json = global.json;
    let repo = global.open()?;
    let mut remotes = Remotes::read(repo.metro_dir())?;
    match args.first().map(String::as_str) {
        None | Some("list") => {
            if json {
                let mut out = String::from("{\"remotes\":[");
                for (position, (name, entry)) in remotes.remotes.iter().enumerate() {
                    if position > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!(
                        "{{\"name\":{},\"url\":{}}}",
                        json_string(name),
                        json_string(&entry.url)
                    ));
                }
                out.push_str("]}");
                println!("{out}");
            } else if remotes.remotes.is_empty() {
                println!("no remotes");
            } else {
                for (name, entry) in &remotes.remotes {
                    println!("{name}\t{}", entry.url);
                }
            }
            Ok(EXIT_OK)
        }
        Some("add") => {
            let name = args
                .get(1)
                .ok_or_else(|| usage_for("remote", "remote add <name> <url>"))?;
            let url = args
                .get(2)
                .ok_or_else(|| usage_for("remote", "remote add <name> <url>"))?;
            remotes.add(name, url)?;
            remotes.write(repo.metro_dir())?;
            if !global.quiet && !json {
                println!("added remote {name} {url}");
            }
            if json {
                println!(
                    "{{\"remote\":{{\"name\":{},\"url\":{}}}}}",
                    json_string(name),
                    json_string(url)
                );
            }
            Ok(EXIT_OK)
        }
        Some(other) => Err(usage(format!("unknown remote action: {other}"))),
    }
}

fn cmd_fetch(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut positional = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown fetch option: {value}")))
            }
            value => positional.push(value.to_owned()),
        }
    }
    let remote_name = positional
        .first()
        .cloned()
        .unwrap_or_else(|| "origin".to_owned());
    let line = positional
        .get(1)
        .cloned()
        .unwrap_or_else(|| "central".to_owned());
    if positional.len() > 2 {
        return Err(usage("fetch takes [<remote>] [<line>]"));
    }
    let repo = global.open()?;
    let remotes = Remotes::read(repo.metro_dir())?;
    let url = remotes.get(&remote_name)?.url.clone();
    let mut connection = Connection::open(&url)?;
    let report = remote::fetch_into(
        &repo,
        &remote_name,
        &line,
        &mut connection.reader,
        &mut connection.writer,
    )?;
    connection.finish()?;
    if json {
        println!(
            "{{\"fetch\":{{\"remote\":{},\"line\":{},\"head\":{},\"objects\":{},\"written\":{}}}}}",
            json_string(&report.remote),
            json_string(&report.line),
            json_string(&report.head.to_string()),
            report.objects,
            report.written
        );
    } else {
        println!(
            "{}/{}: {} ({} objects, {} new) at {}",
            report.remote,
            report.line,
            short_id(report.head),
            report.objects,
            report.written,
            remote_name
        );
    }
    Ok(EXIT_OK)
}

fn cmd_push(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let json = global.json;
    let mut positional = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => {}
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown push option: {value}")))
            }
            value => positional.push(value.to_owned()),
        }
    }
    if positional.len() > 2 {
        return Err(usage("push takes [<remote>] [<line>]"));
    }
    let remote_name = positional
        .first()
        .cloned()
        .unwrap_or_else(|| "origin".to_owned());
    let line = positional
        .get(1)
        .cloned()
        .unwrap_or_else(|| "central".to_owned());
    let repo = global.open()?;
    let remotes = Remotes::read(repo.metro_dir())?;
    let url = remotes.get(&remote_name)?.url.clone();
    let mut connection = Connection::open(&url)?;
    let report = remote::push_to(
        &repo,
        &remote_name,
        &line,
        &mut connection.reader,
        &mut connection.writer,
    )?;
    connection.finish()?;
    if json {
        println!(
            "{{\"push\":{{\"remote\":{},\"line\":{},\"head\":{},\"objects\":{}}}}}",
            json_string(&report.remote),
            json_string(&report.line),
            json_string(&report.head.to_string()),
            report.objects
        );
    } else {
        println!(
            "pushed {} to {}/{} ({} objects)",
            short_id(report.head),
            report.remote,
            report.line,
            report.objects
        );
    }
    Ok(EXIT_OK)
}

fn cmd_pull(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let json = global.json;
    let mut positional = Vec::new();
    let mut sign: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => {}
            "--sign" => {
                index += 1;
                sign = args.get(index).cloned();
                if sign.is_none() {
                    return Err(usage("--sign requires a key id or secret path"));
                }
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown pull option: {value}")))
            }
            value => positional.push(value.to_owned()),
        }
        index += 1;
    }
    if positional.len() > 2 {
        return Err(usage("pull takes [<remote>] [<line>] [--sign <key-id>]"));
    }
    let remote_name = positional
        .first()
        .cloned()
        .unwrap_or_else(|| "origin".to_owned());
    let line = positional
        .get(1)
        .cloned()
        .unwrap_or_else(|| "central".to_owned());
    let repo = global.open()?;
    let (signer, sign_id) = match sign {
        Some(spec) => {
            let (secret, id) = signing_key(&repo, &spec)?;
            (Some(secret), Some(id))
        }
        None => (None, None),
    };
    let remotes = Remotes::read(repo.metro_dir())?;
    let url = remotes.get(&remote_name)?.url.clone();
    let mut connection = Connection::open(&url)?;
    let fetched = remote::fetch_into(
        &repo,
        &remote_name,
        &line,
        &mut connection.reader,
        &mut connection.writer,
    )?;
    connection.finish()?;

    // The remote is not trusted: verify the fetched head independently before
    // merging it into the working line (D12).
    let verdict = repo.verify_commit(&fetched.head.to_string())?;
    if let Some(error) = &verdict.error {
        return Err(CliError::Core(CoreError::Config(format!(
            "pull rejected: {}: {error}",
            fetched.head
        ))));
    }
    if verdict.unknown_key {
        return Err(CliError::Core(CoreError::Config(format!(
            "pull rejected: {}: signature key is not known locally; import it with `metro key import <file>` or `metro key trust <id> --pub <file>`",
            fetched.head
        ))));
    }
    if repo.policy()?.is_strict() && !verdict.violations.is_empty() {
        return Err(CliError::Core(CoreError::Config(format!(
            "pull rejected: {}: {}",
            fetched.head,
            verdict.violations.join("; ")
        ))));
    }
    let report = repo.merge(&fetched.head.to_string(), signer.as_ref(), None)?;
    let kind = match report.outcome {
        MergeOutcome::UpToDate => "up-to-date",
        MergeOutcome::FastForward => "fast-forward",
        MergeOutcome::Clean => "clean",
        MergeOutcome::Conflicts => "conflicts",
    };
    if json {
        let commit = report
            .commit
            .map(|id| json_string(&id.to_string()))
            .unwrap_or_else(|| "null".to_owned());
        let conflicts: Vec<String> = report
            .conflicts
            .iter()
            .map(|path| json_string(path))
            .collect();
        println!(
            "{{\"pull\":{{\"remote\":{},\"line\":{},\"outcome\":{},\"head\":{},\"commit\":{},\"objects\":{},\"conflicts\":[{}]}}}}",
            json_string(&remote_name),
            json_string(&line),
            json_string(kind),
            json_string(&fetched.head.to_string()),
            commit,
            fetched.objects,
            conflicts.join(",")
        );
    } else {
        match report.outcome {
            MergeOutcome::UpToDate => println!("already up to date"),
            MergeOutcome::FastForward => {
                println!("fast-forward to {}", short_id(report.theirs))
            }
            MergeOutcome::Clean => {
                let suffix = sign_id
                    .as_deref()
                    .map(|id| format!(" (signed {id})"))
                    .unwrap_or_default();
                println!(
                    "pulled {}/{}: merge commit {}{}",
                    remote_name,
                    line,
                    report
                        .commit
                        .map(short_id)
                        .unwrap_or_else(|| "-".to_owned()),
                    suffix
                )
            }
            MergeOutcome::Conflicts => {
                println!("pull stopped with {} conflict(s):", report.conflicts.len());
                for path in &report.conflicts {
                    println!("  {path}");
                }
                println!("resolve, `metro add`, then `metro commit`; or `metro merge --abort`");
            }
        }
    }
    Ok(if report.outcome == MergeOutcome::Conflicts {
        EXIT_GENERAL
    } else {
        EXIT_OK
    })
}

fn cmd_clone(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let json = global.json;
    let mut positional = Vec::new();
    let mut line = "central".to_owned();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => {}
            "--line" => {
                index += 1;
                line = args
                    .get(index)
                    .cloned()
                    .ok_or_else(|| usage("--line requires a name"))?;
            }
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown clone option: {value}")))
            }
            value => positional.push(value.to_owned()),
        }
        index += 1;
    }
    if positional.len() != 2 {
        return Err(usage_for("clone", "clone <url> <dir>"));
    }
    let (url, directory) = (&positional[0], Path::new(&positional[1]));
    if directory.exists() {
        let empty = std::fs::read_dir(directory)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if !empty {
            return Err(runtime(format!(
                "clone target exists and is not empty: {}; choose an empty or new directory",
                directory.display()
            )));
        }
    }
    let mut connection = Connection::open(url)?;
    let (name, email) = default_identity();
    let (repo, report) = remote::clone_into_as(
        directory,
        "origin",
        &line,
        &mut connection.reader,
        &mut connection.writer,
        &name,
        &email,
    )?;
    connection.finish()?;
    let mut remotes = Remotes::read(repo.metro_dir())?;
    remotes.add("origin", url)?;
    remotes.write(repo.metro_dir())?;
    if json {
        println!(
            "{{\"clone\":{{\"path\":{},\"line\":{},\"head\":{},\"objects\":{}}}}}",
            json_string(&directory.display().to_string()),
            json_string(&report.line),
            json_string(&report.head.to_string()),
            report.objects
        );
    } else if !global.quiet {
        println!(
            "cloned {} into {} (line {}, {} objects)",
            url,
            directory.display(),
            report.line,
            report.objects
        );
    }
    Ok(EXIT_OK)
}

fn cmd_view(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut filtered = Vec::with_capacity(args.len());
    for arg in args {
        if arg == "--json" {
            json = true;
        } else {
            filtered.push(arg.clone());
        }
    }
    let args = filtered.as_slice();
    let action = args
        .first()
        .ok_or_else(|| usage("view requires set | add | list | show | apply | clear | delete"))?;
    let rest = &args[1..];
    let repo = global.open()?;
    match action.as_str() {
        "set" | "add" => {
            let name = rest
                .first()
                .ok_or_else(|| usage("view set|add <name> <path>..."))?;
            let mut paths: Vec<String> = if action == "add" {
                repo.read_view(name)
                    .map(|view| view.paths)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            paths.extend(rest[1..].iter().cloned());
            if paths.is_empty() {
                return Err(usage("view set|add requires at least one path"));
            }
            let view = repo.save_view(name, &paths)?;
            if json {
                print_view_json(&view, false);
            } else {
                println!("view {}: {} path(s)", view.name, view.paths.len());
            }
            Ok(EXIT_OK)
        }
        "list" => {
            let active = repo.view_store().active()?;
            let names = repo.list_views()?;
            if json {
                let mut out = String::from("{\"views\":[");
                for (position, name) in names.iter().enumerate() {
                    if position > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!(
                        "{{\"name\":{},\"active\":{}}}",
                        json_string(name),
                        active.as_deref() == Some(name.as_str())
                    ));
                }
                out.push_str("]}");
                println!("{out}");
            } else if names.is_empty() {
                println!("no views");
            } else {
                for name in names {
                    let mark = if active.as_deref() == Some(name.as_str()) {
                        "*"
                    } else {
                        " "
                    };
                    println!("{mark} {name}");
                }
            }
            Ok(EXIT_OK)
        }
        "show" => {
            let name = rest.first().ok_or_else(|| usage("view show <name>"))?;
            let view = repo.read_view(name)?;
            let active = repo.view_store().active()?.as_deref() == Some(name.as_str());
            if json {
                print_view_json(&view, active);
            } else {
                println!("view {} (version {})", view.name, view.version);
                for path in &view.paths {
                    println!("  {path}");
                }
                if active {
                    println!("active");
                }
            }
            Ok(EXIT_OK)
        }
        "apply" => {
            let name = rest.first().ok_or_else(|| usage("view apply <name>"))?;
            let written = repo.apply_view(name)?;
            if json {
                println!(
                    "{{\"view\":{{\"name\":{},\"applied\":true,\"written\":{written}}}}}",
                    json_string(name)
                );
            } else {
                println!("applied view {name} ({written} file(s) materialized)");
            }
            Ok(EXIT_OK)
        }
        "clear" => {
            if !rest.is_empty() {
                return Err(usage("view clear takes no arguments"));
            }
            let written = repo.clear_view()?;
            if json {
                println!("{{\"view\":{{\"cleared\":true,\"written\":{written}}}}}");
            } else {
                println!("view cleared ({written} file(s) materialized)");
            }
            Ok(EXIT_OK)
        }
        "delete" => {
            let name = rest.first().ok_or_else(|| usage("view delete <name>"))?;
            repo.remove_view(name)?;
            if json {
                println!("{{\"deleted\":{}}}", json_string(name));
            } else {
                println!("deleted view {name}");
            }
            Ok(EXIT_OK)
        }
        other => Err(usage(format!("unknown view action: {other}"))),
    }
}

fn print_view_json(view: &metro_core::View, active: bool) {
    let paths: Vec<String> = view.paths.iter().map(|path| json_string(path)).collect();
    println!(
        "{{\"view\":{{\"name\":{},\"version\":{},\"active\":{},\"paths\":[{}]}}}}",
        json_string(&view.name),
        view.version,
        active,
        paths.join(",")
    );
}

fn cmd_pin(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut filtered = Vec::with_capacity(args.len());
    for arg in args {
        if arg == "--json" {
            json = true;
        } else {
            filtered.push(arg.clone());
        }
    }
    let args = filtered.as_slice();
    let action = args
        .first()
        .ok_or_else(|| usage("pin requires add | list | show | remove"))?;
    let rest = &args[1..];
    let repo = global.open()?;
    match action.as_str() {
        "add" => {
            let name = rest
                .first()
                .ok_or_else(|| usage("pin add <name> <rev|id>"))?;
            let revision = rest
                .get(1)
                .ok_or_else(|| usage("pin add <name> <rev|id>"))?;
            if rest.len() > 2 {
                return Err(usage("pin add takes <name> <rev|id>"));
            }
            let entry = repo.pin_add(name, revision)?;
            if json {
                print_pin_json(name, &entry);
            } else {
                println!("pinned {name} -> {} ({})", entry.id, entry.kind);
            }
            Ok(EXIT_OK)
        }
        "list" => {
            let pins = repo.pin_list()?;
            if json {
                let mut out = String::from("{\"pins\":[");
                for (position, (name, entry)) in pins.iter().enumerate() {
                    if position > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!(
                        "{{\"name\":{},\"id\":{},\"kind\":{}}}",
                        json_string(name),
                        json_string(&entry.id),
                        json_string(&entry.kind)
                    ));
                }
                out.push_str("]}");
                println!("{out}");
            } else if pins.is_empty() {
                println!("no pins");
            } else {
                for (name, entry) in pins {
                    println!("{name}\t{}\t{}", entry.id, entry.kind);
                }
            }
            Ok(EXIT_OK)
        }
        "show" => {
            let name = rest.first().ok_or_else(|| usage("pin show <name>"))?;
            let entry = repo.pin_show(name)?;
            if json {
                print_pin_json(name, &entry);
            } else {
                println!("{name}\t{} ({})", entry.id, entry.kind);
            }
            Ok(EXIT_OK)
        }
        "remove" => {
            let name = rest.first().ok_or_else(|| usage("pin remove <name>"))?;
            if rest.len() > 1 {
                return Err(usage("pin remove takes one name"));
            }
            repo.pin_remove(name)?;
            if json {
                println!("{{\"removed\":{}}}", json_string(name));
            } else {
                println!("removed pin {name}");
            }
            Ok(EXIT_OK)
        }
        other => Err(usage(format!("unknown pin action: {other}"))),
    }
}

fn print_pin_json(name: &str, entry: &metro_core::PinEntry) {
    println!(
        "{{\"pin\":{{\"name\":{},\"id\":{},\"kind\":{}}}}}",
        json_string(name),
        json_string(&entry.id),
        json_string(&entry.kind)
    );
}

fn cmd_migrate(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut check = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--check" => check = true,
            other => return Err(usage(format!("unknown migrate option: {other}"))),
        }
    }
    let repo = global.open()?;
    if check {
        let current = repo.format_version();
        let target = repo.target_format_version();
        if json {
            println!(
                "{{\"format_version\":{current},\"target\":{target},\"up_to_date\":{},\"objects_rewritten\":false}}",
                current >= target
            );
        } else if !global.quiet {
            println!(
                "repository format is v{current} (target v{target}); objects are not rewritten"
            );
        }
        return Ok(EXIT_OK);
    }
    if repo.line_store().read_current_next()?.is_some() {
        return Err(CliError::Core(CoreError::NotImplemented(
            "run `metro recover` before migrating",
        )));
    }
    let mut repo = repo;
    let version = repo.migrate_format()?;
    if json {
        println!("{{\"format_version\":{version}}}");
    } else if !global.quiet {
        println!("repository format is v{version}");
    }
    Ok(EXIT_OK)
}

fn cmd_change(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut force = false;
    let mut spec: Option<String> = None;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--force" => force = true,
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown change option: {value}")))
            }
            value => {
                if spec.is_some() {
                    return Err(usage("change takes exactly one line"));
                }
                spec = Some(value.to_owned());
            }
        }
    }
    let spec = spec.ok_or_else(|| usage("change requires a line name or id"))?;
    let repo = global.open()?;
    let meta = repo.change_line(&spec, force)?;
    let id = line_id_of(&meta)?;
    if json {
        let head = repo.line_head(id)?;
        print_line_json(&meta, head, true);
    } else if !global.quiet {
        println!("changed to {} ({})", meta.name, short_line_id(id));
    }
    Ok(EXIT_OK)
}

fn cmd_close(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut spec: Option<String> = None;
    let mut json = global.json;
    let mut force = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--force" | "-f" => force = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown close option: {value}")))
            }
            value => {
                if spec.is_some() {
                    return Err(usage("close takes exactly one line"));
                }
                spec = Some(value.to_owned());
            }
        }
    }
    let spec = spec.ok_or_else(|| usage("close requires a line name or id"))?;
    let repo = global.open()?;
    let meta = repo.close_line(&spec, force)?;
    let id = line_id_of(&meta)?;
    if json {
        let head = repo.line_head(id)?;
        print_line_json(&meta, head, id == repo.line_id());
    } else if !global.quiet {
        println!("closed {}", meta.name);
    }
    Ok(EXIT_OK)
}

fn cmd_end(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut spec: Option<String> = None;
    let mut reason = String::new();
    let mut json = global.json;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--reason" => {
                index += 1;
                reason = args
                    .get(index)
                    .ok_or_else(|| usage("--reason requires text"))?
                    .clone();
            }
            "--json" => json = true,
            "--force" | "-f" => force = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown end option: {value}")))
            }
            value => {
                if spec.is_some() {
                    return Err(usage("end takes exactly one line"));
                }
                spec = Some(value.to_owned());
            }
        }
        index += 1;
    }
    let spec = spec.ok_or_else(|| usage("end requires a line name or id"))?;
    let repo = global.open()?;
    let meta = repo.end_line(&spec, &reason, force)?;
    if json {
        println!(
            "{{\"line\":{{\"id\":{},\"name\":{},\"status\":\"ended\"}}}}",
            json_string(&meta.id),
            json_string(&meta.name)
        );
    } else if !global.quiet {
        println!("ended {}", meta.name);
    }
    Ok(EXIT_OK)
}

fn cmd_tag(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut delete = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "-d" | "--delete" => delete = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown tag option: {value}")))
            }
            value => positional.push(value.to_owned()),
        }
    }
    let repo = global.open()?;
    if delete {
        if positional.len() != 1 {
            return Err(usage("tag -d takes exactly one name"));
        }
        repo.delete_tag(&positional[0])?;
        if !global.quiet && !json {
            println!("deleted tag {}", positional[0]);
        }
        if json {
            println!("{{\"deleted\":{}}}", json_string(&positional[0]));
        }
        return Ok(EXIT_OK);
    }
    if positional.is_empty() {
        let tags = repo.list_tags()?;
        if json {
            let mut out = String::from("{\"tags\":[");
            for (position, (name, head)) in tags.iter().enumerate() {
                if position > 0 {
                    out.push(',');
                }
                out.push_str(&format!(
                    "{{\"name\":{},\"head\":{}}}",
                    json_string(name),
                    json_string(&head.to_string())
                ));
            }
            out.push_str("]}");
            println!("{out}");
        } else {
            for (name, head) in tags {
                println!("{name} {}", short_id(head));
            }
        }
        return Ok(EXIT_OK);
    }
    if positional.len() > 2 {
        return Err(usage_for("tag", "tag takes [<name>] [<rev>]"));
    }
    let name = &positional[0];
    let rev = positional.get(1).map(String::as_str);
    let head = repo.create_tag(name, rev)?;
    if json {
        println!(
            "{{\"tag\":{{\"name\":{},\"head\":{}}}}}",
            json_string(name),
            json_string(&head.to_string())
        );
    } else if !global.quiet {
        println!("tagged {name} {}", short_id(head));
    }
    Ok(EXIT_OK)
}

fn cmd_init(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut target_arg: Option<String> = None;
    let mut durability = Durability::Critical;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--durability" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| usage("init --durability requires critical or unsafe"))?;
            durability = parse_durability(value)?;
            index += 2;
            continue;
        }
        if let Some(value) = arg.strip_prefix("--durability=") {
            durability = parse_durability(value)?;
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            return Err(usage(format!("unknown init option: {arg}")));
        }
        if target_arg.is_some() {
            return Err(usage_for("init", "init takes at most one directory"));
        }
        target_arg = Some(arg.clone());
        index += 1;
    }
    let target = match target_arg {
        Some(path) => PathBuf::from(path),
        None => match &global.repo {
            Some(path) => path.clone(),
            None => std::env::current_dir().map_err(CoreError::from)?,
        },
    };
    let (name, email) = default_identity();
    warn_if_onedrive(&target);
    warn_if_mnt_path(&target);
    if !global.quiet && target.join(".git").exists() {
        eprintln!(
            "warning: .git found in {}; metro ignores .git/ and does not import Git history",
            target.display()
        );
    }
    Repository::init_with_durability(&target, name, email, durability)?;
    if durability == Durability::Unsafe {
        eprintln!(
            "warning: durability.mode=unsafe\n  fsync is disabled. A power loss or crash can lose recent writes.\n  commit verification and gc/pack durability remain enabled.\n  This mode is intended for benchmarks and presentations only."
        );
    }
    if global.json {
        println!(
            "{{\"initialized\":true,\"path\":{},\"durability\":{}}}",
            json_string(&target.display().to_string()),
            json_string(durability_name(durability))
        );
    } else if !global.quiet {
        println!("Initialized empty metro repository in {}", target.display());
    }
    Ok(EXIT_OK)
}

const DURABILITY_KEY: &str = "durability.mode";
const CHUNK_THRESHOLD_KEY: &str = "chunk.threshold_bytes";

fn cmd_config(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let subcommand = args
        .first()
        .ok_or_else(|| usage("config requires a subcommand: get, set"))?;
    let rest = &args[1..];
    match subcommand.as_str() {
        "get" => cmd_config_get(global, rest),
        "set" => cmd_config_set(global, rest),
        other => Err(usage(format!("unknown config subcommand: {other}"))),
    }
}

fn cmd_config_get(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut key: Option<&str> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown config get option: {value}")))
            }
            value => {
                if key.is_some() {
                    return Err(usage("config get takes exactly one key"));
                }
                key = Some(value);
            }
        }
    }
    let key = key.ok_or_else(|| usage("config get requires a key (durability.mode)"))?;
    if key != DURABILITY_KEY && key != CHUNK_THRESHOLD_KEY {
        return Err(usage(format!(
            "unknown config key: {key} (expected {DURABILITY_KEY} or {CHUNK_THRESHOLD_KEY})"
        )));
    }
    let repo = global.open()?;
    if key == CHUNK_THRESHOLD_KEY {
        let value = repo.chunk_threshold_bytes();
        if json {
            println!(
                "{{\"key\":{},\"value\":{value}}}",
                json_string(CHUNK_THRESHOLD_KEY)
            );
        } else {
            println!("{value}");
        }
        return Ok(EXIT_OK);
    }
    let durability = repo.durability();
    if json {
        println!(
            "{{\"key\":{},\"value\":{}}}",
            json_string(DURABILITY_KEY),
            json_string(durability_name(durability))
        );
    } else {
        println!("{}", durability_name(durability));
    }
    Ok(EXIT_OK)
}

fn cmd_config_set(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut key: Option<&str> = None;
    let mut value: Option<&str> = None;
    let mut yes = false;
    for arg in args {
        match arg.as_str() {
            "--yes" => yes = true,
            other if other.starts_with('-') => {
                return Err(usage(format!("unknown config set option: {other}")))
            }
            other => {
                if key.is_none() {
                    key = Some(other);
                } else if value.is_none() {
                    value = Some(other);
                } else {
                    return Err(usage("config set takes exactly <key> <value>"));
                }
            }
        }
    }
    let key = key.ok_or_else(|| usage("config set requires <key> <value>"))?;
    let value = value.ok_or_else(|| usage("config set requires <key> <value>"))?;
    if key != DURABILITY_KEY && key != CHUNK_THRESHOLD_KEY {
        return Err(usage(format!(
            "unknown config key: {key} (expected {DURABILITY_KEY} or {CHUNK_THRESHOLD_KEY})"
        )));
    }
    if key == CHUNK_THRESHOLD_KEY {
        let bytes = value
            .parse::<u64>()
            .map_err(|_| usage("chunk.threshold_bytes must be a positive integer"))?;
        let mut repo = global.open()?;
        let previous = repo.chunk_threshold_bytes();
        repo.set_chunk_threshold_bytes(bytes)?;
        if previous != bytes {
            eprintln!(
                "warning: chunk.threshold_bytes changed; files crossing the threshold get a new ObjectId when staged again (old history remains readable)"
            );
        }
        if global.json {
            println!(
                "{{\"key\":{},\"value\":{bytes}}}",
                json_string(CHUNK_THRESHOLD_KEY)
            );
        } else if !global.quiet {
            println!("{CHUNK_THRESHOLD_KEY} = {bytes}");
        }
        return Ok(EXIT_OK);
    }
    let durability = parse_durability(value)?;
    if durability == Durability::Unsafe && !yes {
        return Err(usage("config set durability.mode unsafe requires --yes"));
    }
    let mut repo = global.open()?;
    repo.set_durability(durability)?;
    if durability == Durability::Unsafe {
        eprintln!(
            "warning: durability.mode=unsafe\n  fsync is disabled. A power loss or crash can lose recent writes.\n  commit verification and gc/pack durability remain enabled.\n  This mode is intended for benchmarks and presentations only."
        );
    }
    if global.json {
        println!(
            "{{\"key\":{},\"value\":{}}}",
            json_string(DURABILITY_KEY),
            json_string(durability_name(durability))
        );
    } else if !global.quiet {
        println!("{DURABILITY_KEY} = {}", durability_name(durability));
    }
    Ok(EXIT_OK)
}

fn parse_durability(value: &str) -> Result<Durability, CliError> {
    match value {
        "critical" => Ok(Durability::Critical),
        "unsafe" => Ok(Durability::Unsafe),
        other => Err(usage(format!(
            "unknown durability mode: {other} (expected critical or unsafe)"
        ))),
    }
}

fn durability_name(durability: Durability) -> &'static str {
    match durability {
        Durability::Critical => "critical",
        Durability::Unsafe => "unsafe",
    }
}

/// Commit identity for a new repository (`init` and `clone`).
///
/// `METRO_USER_NAME` / `METRO_USER_EMAIL` win, then `USERNAME` / `USER`,
/// then `metro user <name>@localhost`.
fn default_identity() -> (String, String) {
    let name = std::env::var("METRO_USER_NAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| std::env::var("USERNAME").ok())
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "metro user".to_owned());
    let email = std::env::var("METRO_USER_EMAIL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("{name}@localhost"));
    (name, email)
}

fn warn_if_onedrive(target: &Path) {
    let Ok(onedrive) = std::env::var("OneDrive") else {
        return;
    };
    if onedrive.trim().is_empty() {
        return;
    }
    let root = if target.is_absolute() {
        target.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(target))
            .unwrap_or_else(|_| target.to_path_buf())
    };
    let root = root.to_string_lossy().to_lowercase();
    let onedrive = PathBuf::from(onedrive).to_string_lossy().to_lowercase();
    if root.starts_with(&onedrive) {
        eprintln!("warning: repositories under OneDrive are not supported in v0.1");
    }
}

fn warn_if_mnt_path(target: &Path) {
    let text = target.to_string_lossy();
    if text.starts_with("/mnt/") {
        eprintln!("warning: /mnt/* in WSL uses 9p; use a repository under the ext4 filesystem");
    }
}

fn cmd_add(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut force = false;
    let mut all_tracked = false;
    let mut raw_paths = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-A" => all_tracked = true,
            "-f" | "--force" => force = true,
            _ => raw_paths.push(arg),
        }
    }
    if all_tracked {
        if !raw_paths.is_empty() {
            return Err(usage("-A cannot be combined with explicit paths"));
        }
        if force {
            return Err(usage("--force cannot be combined with -A"));
        }
        let repo = global.open()?;
        let count = repo.add_all_tracked()?;
        if global.json {
            println!("{{\"staged\":{count}}}");
        } else if !global.quiet {
            println!("staged {count} tracked path(s)");
        }
        return Ok(EXIT_OK);
    }
    if raw_paths.is_empty() {
        return Err(usage("add requires <path>... or -A"));
    }
    let repo = global.open()?;
    let paths: Vec<String> = raw_paths
        .iter()
        .map(|arg| repo_relative(&repo, arg))
        .collect::<Result<_, _>>()?;
    let report = repo.add_paths_with_report(&paths, force)?;
    for path in report.skipped_symlinks.iter().take(10) {
        eprintln!("warning: symlink is not supported and was skipped: {path}");
    }
    if report.skipped_symlinks.len() > 10 {
        eprintln!(
            "warning: {} more symlinks were skipped",
            report.skipped_symlinks.len() - 10
        );
    }
    let count = report.staged;
    if global.json {
        println!("{{\"staged\":{count}}}");
    } else if !global.quiet {
        println!("staged {count} path(s)");
    }
    Ok(EXIT_OK)
}

/// Paths the prospective commit would change relative to its first
/// parent: HEAD for a normal commit, HEAD's parent for `--amend`. This
/// mirrors how `verify` computes changed paths for the resulting commit.
fn pending_changed_paths(repo: &Repository, amend: bool) -> Result<Vec<String>, CliError> {
    let current: BTreeMap<String, ObjectId> = repo
        .read_index()?
        .entries()
        .iter()
        .map(|entry| (entry.path.clone(), entry.blob_id))
        .collect();
    let baseline = if amend {
        match repo.head_commit()? {
            Some(head) => match head.parents().first() {
                Some(parent) => repo.tree_entries_at_commit(*parent)?,
                None => Vec::new(),
            },
            None => Vec::new(),
        }
    } else {
        repo.head_tree_entries()?
    };
    let previous: BTreeMap<String, ObjectId> = baseline
        .iter()
        .map(|entry| (entry.path.clone(), entry.blob_id))
        .collect();
    Ok(metro_core::signing::changed_entry_paths(
        &current, &previous,
    ))
}

fn cmd_commit(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut message = None;
    let mut sign: Option<String> = None;
    let mut amend = false;
    let mut json = global.json;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-m" => {
                index += 1;
                message = args.get(index).cloned();
                if message.is_none() {
                    return Err(usage("-m requires a message"));
                }
            }
            "--sign" => {
                index += 1;
                sign = args.get(index).cloned();
                if sign.is_none() {
                    return Err(usage("--sign requires a key id or secret path"));
                }
            }
            "--amend" => amend = true,
            "--json" => json = true,
            other => return Err(usage(format!("unknown commit option: {other}"))),
        }
        index += 1;
    }
    let message = message.ok_or_else(|| usage_for("commit", "commit requires -m <msg>"))?;
    let repo = global.open()?;
    if repo.durability() == Durability::Unsafe {
        eprintln!("warning: durability.mode=unsafe (fsync disabled)");
    }
    let mut signed_by: Option<String> = None;
    let mut signer_secret: Option<[u8; 32]> = None;
    if let Some(spec) = sign {
        let store = repo.key_store();
        let path = std::path::Path::new(&spec);
        let (secret, key_id) = if path.is_file() {
            let key_id = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            (store.load_secret_file(path)?, key_id)
        } else {
            (store.load_secret(&spec)?, spec.clone())
        };
        signed_by = Some(key_id);
        signer_secret = Some(secret);
    } else if let Some(path) = std::env::var_os("METRO_SIGNING_KEY") {
        let path = std::path::PathBuf::from(path);
        let store = repo.key_store();
        let key_id = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let secret = store.load_secret_file(&path)?;
        signed_by = Some(key_id);
        signer_secret = Some(secret);
    }
    // Strict policy is enforced here, before any commit object or ref
    // update exists; the core commit APIs keep their own behaviour. The
    // signer/trust/path rules are the same checks `verify` applies, via
    // `signing::check_pending_commit_signer`.
    if repo.policy()?.is_strict() {
        let changed = pending_changed_paths(&repo, amend)?;
        metro_core::signing::check_pending_commit_signer(
            &repo.key_store(),
            repo.root(),
            signer_secret.as_ref(),
            &changed,
        )
        .map_err(|error| runtime(error.to_string()))?;
    }
    let id = match (&signer_secret, amend) {
        (Some(secret), true) => repo.commit_amend(&message, Some(secret))?,
        (Some(secret), false) => repo.commit_signed(&message, secret)?,
        (None, true) => repo.commit_amend(&message, None)?,
        (None, false) => repo.commit(&message)?,
    };
    let subject = message.lines().next().unwrap_or("").trim();
    let line_name = repo
        .current_line_name()
        .unwrap_or_else(|_| "central".to_owned());
    if json {
        let signed = match &signed_by {
            Some(key) => format!("true,\"key\":{}", json_string(key)),
            None => "false".to_owned(),
        };
        println!(
            "{{\"commit\":\"{}\",\"subject\":{},\"signed\":{}}}",
            id,
            json_string(subject),
            signed
        );
    } else {
        let suffix = match &signed_by {
            Some(key) => format!(" (signed {key})"),
            None => String::new(),
        };
        println!("[{line_name} {}] {subject}{suffix}", short_id(id));
    }
    Ok(EXIT_OK)
}

fn cmd_status(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut short = false;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--short" | "-s" => short = true,
            "--json" => json = true,
            other => return Err(usage(format!("unknown status option: {other}"))),
        }
    }
    let repo = global.open()?;
    let status = repo.status()?;
    let durability = repo.durability();
    let line_name = repo
        .current_line_name()
        .unwrap_or_else(|_| "central".to_owned());
    if json {
        print_status_json(&status, durability, &line_name);
    } else if short {
        print_status_short(&status);
    } else {
        print_status_long(&status, durability, &line_name);
    }
    Ok(EXIT_OK)
}

fn print_status_json(status: &Status, durability: Durability, line: &str) {
    let head = if status.head.is_zero() {
        "null".to_owned()
    } else {
        json_string(&status.head.to_string())
    };
    println!(
        "{{\"line\":{},\"head\":{},\"durability\":\"{}\",\"staged\":{},\"unstaged\":{},\"untracked\":{},\"mounts\":{},\"base_mismatch\":{},\"base_head\":{}}}",
        json_string(line),
        head,
        durability_name(durability),
        json_entries(&status.staged),
        json_entries(&status.unstaged),
        json_paths(&status.untracked),
        json_mounts(&status.mounts),
        status.base_mismatch,
        if status.base_head.is_zero() {
            "null".to_owned()
        } else {
            json_string(&status.base_head.to_string())
        }
    );
}

fn json_mounts(mounts: &[metro_core::tree::MountEntry]) -> String {
    let items: Vec<String> = mounts
        .iter()
        .map(|mount| {
            format!(
                "{{\"path\":{},\"head\":{}}}",
                json_string(&mount.path),
                json_string(&mount.head.to_string())
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn json_entries(entries: &[StatusEntry]) -> String {
    let items: Vec<String> = entries
        .iter()
        .map(|entry| {
            format!(
                "{{\"path\":{},\"status\":\"{}\"}}",
                json_string(&entry.path),
                kind_name(entry.kind)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn json_paths(paths: &[String]) -> String {
    let items: Vec<String> = paths.iter().map(|path| json_string(path)).collect();
    format!("[{}]", items.join(","))
}

fn kind_name(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Modified => "modified",
        ChangeKind::Deleted => "deleted",
    }
}

fn print_status_long(status: &Status, durability: Durability, line: &str) {
    println!("On line {line}\n");
    if durability == Durability::Unsafe {
        println!("durability: unsafe (fsync disabled)\n");
    }
    if status.base_mismatch {
        println!(
            "Index base: out of date (index {}, HEAD {})",
            short_id(status.base_head),
            short_id(status.head)
        );
        println!("  run `metro index rebase` to carry changes, or `metro fsck --rebuild-index` to discard them\n");
    }
    if status.head.is_zero() {
        println!("No commits yet\n");
    }
    if !status.staged.is_empty() {
        println!("Changes to be committed:");
        for entry in &status.staged {
            println!(
                "  {:<10} {}",
                format!("{}:", kind_name(entry.kind)),
                entry.path
            );
        }
        println!();
    }
    if !status.unstaged.is_empty() {
        println!("Changes not staged for commit:");
        for entry in &status.unstaged {
            println!(
                "  {:<10} {}",
                format!("{}:", kind_name(entry.kind)),
                entry.path
            );
        }
        println!();
    }
    if !status.untracked.is_empty() {
        println!("Untracked files:");
        for path in &status.untracked {
            println!("  {path}");
        }
        println!();
    }
    if !status.mounts.is_empty() {
        println!("Sideline mounts:");
        for mount in &status.mounts {
            println!("  {: <12} {}", short_id(mount.head), mount.path);
        }
        println!();
    }
    if status.staged.is_empty()
        && status.unstaged.is_empty()
        && status.untracked.is_empty()
        && status.mounts.is_empty()
    {
        println!("nothing to commit, working tree clean");
    }
}

fn print_status_short(status: &Status) {
    for entry in &status.staged {
        let code = match entry.kind {
            ChangeKind::Added => "A ",
            ChangeKind::Modified => "M ",
            ChangeKind::Deleted => "D ",
        };
        println!("{code} {}", entry.path);
    }
    for entry in &status.unstaged {
        let code = match entry.kind {
            ChangeKind::Added => " A",
            ChangeKind::Modified => " M",
            ChangeKind::Deleted => " D",
        };
        println!("{code} {}", entry.path);
    }
    for path in &status.untracked {
        println!("?? {path}");
    }
    for mount in &status.mounts {
        println!("mm {}", mount.path);
    }
}

/// Split `A..B` into its two revisions. Empty sides are rejected so a single
/// revision containing dots is never mistaken for a range.
fn split_revision_range(value: &str) -> Option<(String, String)> {
    let (left, right) = value.split_once("..")?;
    if left.is_empty() || right.is_empty() || right.contains("..") {
        return None;
    }
    Some((left.to_owned(), right.to_owned()))
}

/// Expand a single `A..B` positional into two revisions in place.
fn expand_revision_range(positionals: &mut Vec<String>) {
    if positionals.len() != 1 {
        return;
    }
    let Some((from, to)) = split_revision_range(&positionals[0]) else {
        return;
    };
    *positionals = vec![from, to];
}

fn cmd_log(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut limit = 20usize;
    let mut oneline = false;
    let mut json = global.json;
    let mut positionals = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-n" | "--max-count" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| usage("-n requires a number"))?;
                limit = value.parse().map_err(|_| usage("-n must be a number"))?;
            }
            "--oneline" => oneline = true,
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown log option: {value}")))
            }
            value => positionals.push(value.to_owned()),
        }
        index += 1;
    }
    let repo = global.open()?;
    let entries = match positionals.len() {
        0 => repo.log(limit)?,
        1 => {
            let spec = &positionals[0];
            match split_revision_range(spec) {
                Some((from, to)) => repo.log_range(&from, &to, limit)?,
                None => repo.log_at(spec, limit)?,
            }
        }
        _ => return Err(usage("log takes at most one revision or range")),
    };
    if json {
        print_log_json(&entries);
    } else {
        for (position, entry) in entries.iter().enumerate() {
            if oneline {
                let subject = entry.commit.message().lines().next().unwrap_or("").trim();
                println!("{} {subject}", short_id(entry.id));
            } else {
                if position > 0 {
                    println!();
                }
                print_commit(&entry.id, &entry.commit);
            }
        }
    }
    Ok(EXIT_OK)
}

fn print_log_json(entries: &[LogEntry]) {
    let items: Vec<String> = entries
        .iter()
        .map(|entry| {
            format!(
                "{{\"id\":{},\"parents\":{},\"author\":{},\"committer\":{},\"message\":{},\"tree\":{}}}",
                json_string(&entry.id.to_string()),
                json_ids(entry.commit.parents()),
                json_identity(&entry.commit.author().name, &entry.commit.author().email),
                json_identity(
                    &entry.commit.committer().name,
                    &entry.commit.committer().email
                ),
                json_string(entry.commit.message()),
                json_string(&entry.commit.tree().to_string())
            )
        })
        .collect();
    println!("{{\"commits\":[{}]}}", items.join(","));
}

fn json_ids(ids: &[ObjectId]) -> String {
    let items: Vec<String> = ids.iter().map(|id| json_string(&id.to_string())).collect();
    format!("[{}]", items.join(","))
}

fn json_identity(name: &str, email: &str) -> String {
    format!(
        "{{\"name\":{},\"email\":{}}}",
        json_string(name),
        json_string(email)
    )
}

fn print_commit(id: &ObjectId, commit: &Commit) {
    println!("commit {id}");
    if !commit.parents().is_empty() {
        for parent in commit.parents() {
            println!("parent {parent}");
        }
    }
    println!("tree {}", commit.tree());
    println!(
        "Author: {} <{}>",
        commit.author().name,
        commit.author().email
    );
    println!(
        "Date:   {}",
        format_time(commit.author().timestamp_ns, commit.author().tz_offset_min)
    );
    if commit.committer().name != commit.author().name
        || commit.committer().email != commit.author().email
    {
        println!(
            "Committer: {} <{}>",
            commit.committer().name,
            commit.committer().email
        );
    }
    println!();
    for line in commit.message().lines() {
        println!("    {line}");
    }
}

fn cmd_show(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut json = global.json;
    let mut positionals = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown show option: {value}")))
            }
            value => positionals.push(value.to_owned()),
        }
    }
    let revision = match positionals.len() {
        1 => positionals.remove(0),
        0 => return Err(usage("show requires a revision")),
        _ => return Err(usage("show takes exactly one revision")),
    };
    let repo = global.open()?;
    let id = repo.resolve_revision(&revision)?;
    match repo.read_object(id)? {
        Object::Commit(commit) => {
            if json {
                println!(
                    "{{\"type\":\"commit\",\"id\":{},\"parents\":{},\"tree\":{},\"author\":{},\"committer\":{},\"message\":{}}}",
                    json_string(&id.to_string()),
                    json_ids(commit.parents()),
                    json_string(&commit.tree().to_string()),
                    json_identity(&commit.author().name, &commit.author().email),
                    json_identity(&commit.committer().name, &commit.committer().email),
                    json_string(commit.message())
                );
            } else {
                print_commit(&id, &commit);
            }
        }
        Object::Tree(tree) => {
            if json {
                let items: Vec<String> = tree
                    .entries()
                    .iter()
                    .map(|entry| {
                        format!(
                            "{{\"name\":{},\"mode\":\"{:o}\",\"kind\":\"{}\",\"id\":{}}}",
                            json_string(&entry.name),
                            entry.mode.as_u32(),
                            match entry.kind {
                                metro_domain::TreeEntryKind::Blob => "blob",
                                metro_domain::TreeEntryKind::Tree => "tree",
                                metro_domain::TreeEntryKind::Mount => "mount",
                                metro_domain::TreeEntryKind::ChunkList => "chunklist",
                            },
                            json_string(&entry.id.to_string())
                        )
                    })
                    .collect();
                println!(
                    "{{\"type\":\"tree\",\"id\":{},\"entries\":[{}]}}",
                    json_string(&id.to_string()),
                    items.join(",")
                );
            } else {
                println!("tree {id}");
                for entry in tree.entries().iter() {
                    println!(
                        "{:06o} {} {}",
                        entry.mode.as_u32(),
                        match entry.kind {
                            metro_domain::TreeEntryKind::Blob => "blob",
                            metro_domain::TreeEntryKind::Tree => "tree",
                            metro_domain::TreeEntryKind::Mount => "mount",
                            metro_domain::TreeEntryKind::ChunkList => "chunklist",
                        },
                        entry.name
                    );
                }
            }
        }
        Object::Blob(blob) => {
            let bytes = blob.bytes();
            if json {
                println!(
                    "{{\"type\":\"blob\",\"id\":{},\"size\":{}}}",
                    json_string(&id.to_string()),
                    bytes.len()
                );
            } else if is_binary(bytes) {
                println!("blob {id} ({} bytes, binary)", bytes.len());
            } else {
                print!("{}", String::from_utf8_lossy(bytes));
            }
        }
        Object::ChunkList(list) => {
            let bytes = repo.blob_bytes(id)?;
            if json {
                println!(
                    "{{\"type\":\"chunklist\",\"id\":{},\"size\":{},\"chunks\":{}}}",
                    json_string(&id.to_string()),
                    bytes.len(),
                    list.chunks().len()
                );
            } else {
                println!(
                    "chunklist {id} ({} bytes, {} chunks)",
                    bytes.len(),
                    list.chunks().len()
                );
            }
        }
    }
    Ok(EXIT_OK)
}

fn cmd_checkout(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut force = false;
    let mut revision = None;
    for arg in args {
        match arg.as_str() {
            "--force" | "-f" => force = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown checkout option: {value}")))
            }
            value => {
                if revision.is_some() {
                    return Err(usage("checkout takes exactly one revision"));
                }
                revision = Some(value.to_owned());
            }
        }
    }
    let revision = revision.ok_or_else(|| usage_for("checkout", "checkout requires a revision"))?;
    let repo = global.open()?;
    if force {
        repo.checkout_force(&revision)?;
    } else {
        repo.checkout(&revision)?;
    }
    if global.json {
        println!(
            "{{\"checkout\":{},\"force\":{}}}",
            json_string(&revision),
            force
        );
    } else if !global.quiet {
        if force {
            println!("switched working tree to {revision} (forced)");
        } else {
            println!("switched working tree to {revision}");
        }
        println!(
            "note: HEAD is unchanged; run `metro checkout HEAD` to return to the current commit"
        );
    }
    Ok(EXIT_OK)
}

fn cmd_reset(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut mode = None;
    let mut revision = None;
    for arg in args {
        match arg.as_str() {
            "--soft" => mode = Some("soft"),
            "--mixed" => mode = Some("mixed"),
            "--hard" => mode = Some("hard"),
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown reset option: {value}")))
            }
            value => {
                if revision.is_some() {
                    return Err(usage("reset takes exactly one revision"));
                }
                revision = Some(value.to_owned());
            }
        }
    }
    let mode =
        mode.ok_or_else(|| usage_for("reset", "reset requires --soft, --mixed or --hard"))?;
    let revision = revision.ok_or_else(|| usage_for("reset", "reset requires a revision"))?;
    let repo = global.open()?;
    match mode {
        "soft" => repo.reset_soft(&revision)?,
        "hard" => repo.reset_hard(&revision)?,
        _ => repo.reset_mixed(&revision)?,
    }
    if global.json {
        println!(
            "{{\"reset\":{},\"revision\":{}}}",
            json_string(mode),
            json_string(&revision)
        );
    } else if !global.quiet {
        println!("reset ({mode}) to {revision}");
    }
    Ok(EXIT_OK)
}

enum Side {
    Head,
    Index,
    Revision(String),
    Worktree,
}

fn cmd_diff(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut staged = false;
    let mut all = false;
    let mut positionals = Vec::new();
    let mut filters = Vec::new();
    let mut after_separator = false;
    for arg in args {
        if after_separator {
            filters.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--staged" | "--cached" => staged = true,
            "--all" => all = true,
            "--" => after_separator = true,
            value if value.starts_with('-') => {
                return Err(usage(format!("unknown diff option: {value}")))
            }
            value => positionals.push(value.to_owned()),
        }
    }
    expand_revision_range(&mut positionals);
    if positionals.len() > 2 {
        return Err(usage("diff takes at most two revisions"));
    }
    if staged && positionals.len() > 1 {
        return Err(usage(
            "--staged accepts at most one revision (metro diff --staged [<rev>]); two revisions cannot be combined with --staged",
        ));
    }

    let repo = global.open()?;
    let snapshot = repo.consistent_state()?;
    let filters: Vec<String> = filters
        .iter()
        .map(|filter| repo_relative(&repo, filter))
        .collect::<Result<_, _>>()?;
    let (left, right, left_label, right_label) = match positionals.len() {
        0 if staged => (
            Side::Head,
            Side::Index,
            "HEAD".to_owned(),
            "index".to_owned(),
        ),
        1 if staged => {
            let revision = positionals[0].clone();
            (
                Side::Revision(revision.clone()),
                Side::Index,
                revision,
                "index".to_owned(),
            )
        }
        0 => (
            Side::Index,
            Side::Worktree,
            "index".to_owned(),
            "worktree".to_owned(),
        ),
        1 => {
            let revision = positionals[0].clone();
            (
                Side::Revision(revision.clone()),
                Side::Worktree,
                revision,
                "worktree".to_owned(),
            )
        }
        _ => {
            let left = positionals[0].clone();
            let right = positionals[1].clone();
            (
                Side::Revision(left.clone()),
                Side::Revision(right.clone()),
                left,
                right,
            )
        }
    };

    let left_map = side_map(&repo, &left, &snapshot, all)?;
    let right_map = side_map(&repo, &right, &snapshot, all)?;
    let mut printed = 0;
    let mut read_total = 0u64;
    for path in union_keys(&left_map, &right_map) {
        if !filters.is_empty() && !filters.iter().any(|filter| matches_filter(&path, filter)) {
            continue;
        }
        let old_entry = left_map.entries.get(&path);
        let new_entry = right_map.entries.get(&path);
        if let (Some(Some(old_id)), Some(Some(new_id))) = (old_entry, new_entry) {
            if old_id == new_id {
                continue;
            }
        }
        let old = side_bytes(&repo, &path, old_entry, &mut read_total)?;
        let new = side_bytes(&repo, &path, new_entry, &mut read_total)?;
        if old == new {
            continue;
        }
        let old_label = format!("{left_label}/{path}");
        let new_label = format!("{right_label}/{path}");
        match unified_diff(&old_label, &new_label, &old, &new, 3) {
            DiffOutput::Text(text) => {
                if !text.is_empty() {
                    print!("{text}");
                    printed += 1;
                }
            }
            DiffOutput::Binary => {
                println!("Binary files {old_label} and {new_label} differ");
                printed += 1;
            }
            DiffOutput::TooLarge => {
                println!("File {old_label} is too large to diff");
                printed += 1;
            }
        }
    }
    if printed == 0 && !global.quiet {
        // no output for a clean diff, matching common VCS behaviour
    }
    Ok(EXIT_OK)
}

/// One side of a diff. `Some(blob_id)` is content already in the object store;
/// `None` means "read the worktree file lazily"; a missing key is empty.
struct DiffSide {
    entries: BTreeMap<String, Option<ObjectId>>,
}

const MAX_WORKTREE_DIFF_BYTES: u64 = 64 * 1024 * 1024;

fn side_map(
    repo: &Repository,
    side: &Side,
    snapshot: &(metro_core::Ref, metro_core::Index),
    all: bool,
) -> Result<DiffSide, CliError> {
    let entries: Vec<IndexEntry> = match side {
        Side::Head => repo.tree_entries_at_commit(snapshot.0.head)?,
        Side::Index => snapshot.1.entries().to_vec(),
        Side::Revision(revision) => repo.revision_tree_entries(revision)?,
        Side::Worktree => {
            return worktree_side(repo, snapshot, all);
        }
    };
    let mut map = BTreeMap::new();
    for entry in entries {
        map.insert(entry.path, Some(entry.blob_id));
    }
    Ok(DiffSide { entries: map })
}

/// The worktree side of a diff.
///
/// The default is the same scope as `status`: tracked (index) paths only, so
/// untracked and ignored files stay out of `metro diff`. `--all` adds both,
/// re-including the files the status ignore rules would hide.
fn worktree_side(
    repo: &Repository,
    snapshot: &(metro_core::Ref, metro_core::Index),
    all: bool,
) -> Result<DiffSide, CliError> {
    let mut entries = repo.worktree_diff_state()?;
    let index_paths: BTreeSet<String> = snapshot
        .1
        .entries()
        .iter()
        .map(|entry| entry.path.clone())
        .collect();
    if all {
        // `worktree_diff_state` already has the non-ignored untracked files;
        // walking again adds the ignored ones. Symlinks never enter a diff.
        let mut scan = worktree::scan_worktree(repo.root())?;
        worktree::adopt_index_case(&mut scan.files, &index_paths);
        for (path, file) in scan.files {
            if !file.is_symlink {
                entries.entry(path).or_insert(None);
            }
        }
    } else {
        entries.retain(|path, _| index_paths.contains(path));
    }
    Ok(DiffSide { entries })
}

/// Read one side's bytes. Blobs are only read when the ids differ, and
/// worktree files only when the index stat cache could not prove equality.
fn side_bytes(
    repo: &Repository,
    path: &str,
    entry: Option<&Option<ObjectId>>,
    read_total: &mut u64,
) -> Result<Vec<u8>, CliError> {
    match entry {
        None => Ok(Vec::new()),
        Some(Some(id)) => Ok(repo.blob_bytes(*id)?),
        Some(None) => {
            let bytes = repo.worktree_file_bytes(path)?;
            *read_total += bytes.len() as u64;
            if *read_total > MAX_WORKTREE_DIFF_BYTES {
                return Err(CoreError::DiffTooLarge(format!(
                    "working tree exceeds {MAX_WORKTREE_DIFF_BYTES} bytes"
                ))
                .into());
            }
            Ok(bytes)
        }
    }
}

fn union_keys(left: &DiffSide, right: &DiffSide) -> Vec<String> {
    let mut keys: Vec<String> = left
        .entries
        .keys()
        .chain(right.entries.keys())
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

fn matches_filter(path: &str, filter: &str) -> bool {
    if path == filter {
        return true;
    }
    path.strip_prefix(filter)
        .map(|rest| rest.starts_with('/'))
        .unwrap_or(false)
}

fn cmd_index(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let Some(sub) = args.first() else {
        return Err(usage("index requires migrate or rebase"));
    };
    match sub.as_str() {
        "migrate" => cmd_index_migrate(global, &args[1..]),
        "rebase" => cmd_index_rebase(global, &args[1..]),
        other => Err(usage(format!("unknown index action: {other}"))),
    }
}

fn cmd_index_migrate(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut force = false;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--force" => force = true,
            "--json" => json = true,
            value => return Err(usage(format!("unknown index migrate option: {value}"))),
        }
    }
    let repo = global.open()?;
    let report = repo.migrate_index(force)?;
    if json {
        println!(
            "{{\"index\":{{\"backed_up\":{},\"entries\":{},\"base_assumed\":{}}}}}",
            report.backed_up, report.entries, report.base_assumed
        );
    } else {
        println!(
            "index migrated: {} entries (backup: {}, base assumed: {})",
            report.entries, report.backed_up, report.base_assumed
        );
    }
    Ok(EXIT_OK)
}

fn cmd_index_rebase(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut from: Option<String> = None;
    let mut strategy = IndexRebaseStrategy::Abort;
    let mut seen_ours = false;
    let mut seen_theirs = false;
    let mut discard = false;
    let mut json = global.json;
    let mut position = 0;
    while position < args.len() {
        match args[position].as_str() {
            "--from" => {
                position += 1;
                let value = args
                    .get(position)
                    .ok_or_else(|| usage("--from requires a revision"))?;
                from = Some(value.clone());
            }
            "--ours" => {
                seen_ours = true;
                strategy = IndexRebaseStrategy::Ours;
            }
            "--theirs" => {
                seen_theirs = true;
                strategy = IndexRebaseStrategy::Theirs;
            }
            "--discard-staged" => discard = true,
            "--json" => json = true,
            value => return Err(usage(format!("unknown index rebase option: {value}"))),
        }
        position += 1;
    }
    if seen_ours && seen_theirs {
        return Err(usage("--ours and --theirs are mutually exclusive"));
    }
    let repo = global.open()?;
    let report = repo.rebase_index(IndexRebaseOptions {
        from,
        strategy,
        discard_staged: discard,
    })?;
    if json {
        let conflicts = report
            .conflicts
            .iter()
            .map(|path| json_string(path))
            .collect::<Vec<_>>()
            .join(",");
        let resolution = match report.resolution {
            Some(IndexRebaseStrategy::Ours) => "\"ours\"",
            Some(IndexRebaseStrategy::Theirs) => "\"theirs\"",
            Some(IndexRebaseStrategy::Abort) | None => "null",
        };
        println!(
            "{{\"index\":{{\"base\":\"{}\",\"head\":\"{}\",\"entries\":{},\"staged\":{},\"discarded\":{},\"resolution\":{},\"conflicts\":[{}]}}}}",
            report.base.to_hex(),
            report.head.to_hex(),
            report.entries,
            report.staged,
            report.discarded,
            resolution,
            conflicts
        );
    } else if report.discarded {
        println!(
            "index rebuilt from HEAD: {} entries (staged changes were not applied)",
            report.entries
        );
    } else if report.base == report.head && report.staged == 0 {
        println!("index is already up to date ({} entries)", report.entries);
    } else {
        println!(
            "index rebased onto {}: {} entries, {} staged changes carried",
            short_id(report.head),
            report.entries,
            report.staged
        );
        if let Some(resolution) = report.resolution {
            let name = match resolution {
                IndexRebaseStrategy::Ours => "--ours",
                IndexRebaseStrategy::Theirs => "--theirs",
                IndexRebaseStrategy::Abort => "abort",
            };
            println!(
                "  resolved {} conflicts with {}",
                report.conflicts.len(),
                name
            );
        }
    }
    Ok(EXIT_OK)
}

fn cmd_recover(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut to: Option<String> = None;
    let mut list = false;
    let mut limit = 20usize;
    let mut json = global.json;
    let mut position = 0;
    while position < args.len() {
        match args[position].as_str() {
            "--to" => {
                position += 1;
                let value = args
                    .get(position)
                    .ok_or_else(|| usage("--to requires a revision"))?;
                to = Some(value.clone());
            }
            "--list" => list = true,
            "--limit" => {
                position += 1;
                let value = args
                    .get(position)
                    .ok_or_else(|| usage("--limit requires a number"))?;
                limit = value
                    .parse()
                    .map_err(|_| usage("--limit must be a number"))?;
                if !(1..=1000).contains(&limit) {
                    return Err(usage("--limit must be between 1 and 1000"));
                }
            }
            "--json" => json = true,
            value => return Err(usage(format!("unknown recover option: {value}"))),
        }
        position += 1;
    }
    if list && to.is_some() {
        return Err(usage("--list and --to are mutually exclusive"));
    }
    let repo = global.open()?;
    if list {
        let summaries = repo.list_commit_summaries(limit)?;
        if json {
            let rows = summaries
                .iter()
                .map(|summary| {
                    format!(
                        "{{\"id\":\"{}\",\"timestamp\":{},\"author\":{},\"message\":{}}}",
                        summary.id.to_hex(),
                        summary.timestamp_ns / 1_000_000_000,
                        json_string(&summary.author),
                        json_string(&summary.message)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            println!("{{\"commits\":[{rows}]}}");
        } else if summaries.is_empty() {
            println!("no readable commits");
        } else {
            for summary in &summaries {
                println!(
                    "{} {} {:<12} {}",
                    summary.id.to_hex(),
                    format_time(summary.timestamp_ns, summary.tz_offset_min),
                    summary.author,
                    summary.message
                );
            }
        }
        return Ok(EXIT_OK);
    }
    if let Some(revision) = to {
        let target = repo.recover_to(&revision)?;
        if json {
            println!("{{\"recovered\":true,\"head\":\"{}\"}}", target.to_hex());
        } else if !global.quiet {
            println!("recovered ref to {} (worktree unchanged)", short_id(target));
        }
        return Ok(EXIT_OK);
    }
    repo.recover()?;
    if json {
        println!("{{\"recovered\":true}}");
    } else if !global.quiet {
        println!("recovery complete");
    }
    Ok(EXIT_OK)
}

fn cmd_fsck(global: &Global, args: &[String]) -> Result<u8, CliError> {
    let mut rebuild = false;
    let mut prune = false;
    let mut all_lines = false;
    let mut orphans_only = false;
    let mut prune_corrupt = false;
    let mut dry_run = false;
    let mut json = global.json;
    for arg in args {
        match arg.as_str() {
            "--rebuild-index" => rebuild = true,
            "--prune-temp" => prune = true,
            "--all-lines" => all_lines = true,
            "--orphans" => orphans_only = true,
            "--prune-corrupt" => prune_corrupt = true,
            "--dry-run" => dry_run = true,
            "--json" => json = true,
            other => return Err(usage(format!("unknown fsck option: {other}"))),
        }
    }
    if dry_run && !prune_corrupt {
        return Err(usage("--dry-run requires --prune-corrupt"));
    }
    let repo = global.open()?;
    if repo.durability() == Durability::Unsafe {
        eprintln!(
            "warning: durability.mode=unsafe (fsync disabled); fsck still verifies all objects"
        );
    }
    if orphans_only {
        let orphans = repo.orphans()?;
        if json {
            let ids: Vec<String> = orphans
                .iter()
                .map(|id| json_string(&id.to_string()))
                .collect();
            println!("{{\"orphans\":[{}]}}", ids.join(","));
        } else if orphans.is_empty() {
            println!("no orphan objects");
        } else {
            println!("{} orphan object(s)", orphans.len());
            for id in &orphans {
                println!("  {id}");
            }
        }
        return Ok(EXIT_OK);
    }
    if prune {
        let removed = repo.prune_temp_files()?;
        if !global.quiet {
            eprintln!("removed {removed} temp file(s)");
        }
    }
    if rebuild {
        repo.rebuild_index_from_head()?;
        if !global.quiet {
            eprintln!("rebuilt index from HEAD");
        }
    }
    if prune_corrupt {
        let report = repo.prune_corrupt_objects(dry_run)?;
        if !global.quiet {
            eprintln!(
                "corrupt prune: {} candidate(s), {} removed, {} valid unreachable kept, {} packed corrupt{}",
                report.corrupt_unreachable,
                report.removed,
                report.kept_valid,
                report.packed_corrupt,
                if dry_run { " (dry run)" } else { "" }
            );
            if report.skipped_unreadable > 0 {
                eprintln!(
                    "  {} unreadable object(s) skipped",
                    report.skipped_unreadable
                );
            }
        }
    }
    let report = if all_lines {
        repo.fsck_all_lines()?
    } else {
        repo.fsck()?
    };
    if json {
        print_fsck_json(&report);
    } else {
        print_fsck_text(&report);
    }
    if report.ok() {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_INTEGRITY)
    }
}

fn print_fsck_text(report: &FsckReport) {
    for issue in &report.errors {
        println!("error: {} ({})", issue.message, issue.code);
    }
    for warning in &report.warnings {
        println!("warning: {warning}");
    }
    const MAX_LIST: usize = 100;
    for id in report.unreachable.iter().take(MAX_LIST) {
        println!("unreachable: {id}");
    }
    if report.unreachable.len() > MAX_LIST {
        println!(
            "... {} more unreachable object(s)",
            report.unreachable.len() - MAX_LIST
        );
    }
    println!(
        "{} error(s), {} warning(s), {} unreachable object(s)",
        report.errors.len(),
        report.warnings.len(),
        report.unreachable.len()
    );
}

fn print_fsck_json(report: &FsckReport) {
    let errors: Vec<String> = report
        .errors
        .iter()
        .map(|issue| {
            format!(
                "{{\"code\":{},\"message\":{}}}",
                json_string(&issue.code),
                json_string(&issue.message)
            )
        })
        .collect();
    let warnings: Vec<String> = report
        .warnings
        .iter()
        .map(|value| json_string(value))
        .collect();
    let unreachable: Vec<String> = report
        .unreachable
        .iter()
        .map(|id| json_string(&id.to_string()))
        .collect();
    println!(
        "{{\"ok\":{},\"errors\":[{}],\"warnings\":[{}],\"unreachable\":[{}],\"stats\":{{\"objects\":{},\"commits\":{},\"trees\":{},\"chunk_lists\":{},\"blobs\":{},\"header_reads\":{},\"full_hashes\":{}}}}}",
        report.ok(),
        errors.join(","),
        warnings.join(","),
        unreachable.join(","),
        report.stats.objects,
        report.stats.commits,
        report.stats.trees,
        report.stats.chunk_lists,
        report.stats.blobs,
        report.stats.header_reads,
        report.stats.full_hashes
    );
}

fn short_id(id: ObjectId) -> String {
    id.to_hex()[..8].to_owned()
}

fn is_binary(bytes: &[u8]) -> bool {
    let sniff = bytes.len().min(8_000);
    bytes[..sniff].contains(&0) || std::str::from_utf8(bytes).is_err()
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            value if (value as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", value as u32));
            }
            value => out.push(value),
        }
    }
    out.push('"');
    out
}

fn format_time(timestamp_ns: i64, tz_offset_min: i32) -> String {
    let seconds = timestamp_ns.div_euclid(1_000_000_000) + i64::from(tz_offset_min) * 60;
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let sign = if tz_offset_min < 0 { '-' } else { '+' };
    let offset = tz_offset_min.abs();
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{sign}{:02}{:02}",
        remainder / 3_600,
        (remainder % 3_600) / 60,
        remainder % 60,
        offset / 60,
        offset % 60
    )
}

/// Howard Hinnant's civil_from_days.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_epoch() {
        assert_eq!(format_time(0, 0), "1970-01-01T00:00:00+0000");
    }

    #[test]
    fn formats_offset() {
        assert_eq!(format_time(0, 540), "1970-01-01T09:00:00+0900");
    }

    #[test]
    fn escapes_json() {
        assert_eq!(json_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    }

    #[test]
    fn filters_match_directory_prefix() {
        assert!(matches_filter("a/b.txt", "a"));
        assert!(!matches_filter("ab/b.txt", "a"));
        assert!(matches_filter("a/b.txt", "a/b.txt"));
    }

    #[test]
    fn index_rebase_rejects_conflicting_or_incomplete_options() {
        let repo = std::env::temp_dir().to_string_lossy().into_owned();
        let error = run(vec![
            "--repo".to_owned(),
            repo.clone(),
            "index".to_owned(),
            "rebase".to_owned(),
            "--ours".to_owned(),
            "--theirs".to_owned(),
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Usage { .. }));

        let error = run(vec![
            "--repo".to_owned(),
            repo,
            "index".to_owned(),
            "rebase".to_owned(),
            "--from".to_owned(),
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Usage { .. }));
    }

    #[test]
    fn recover_rejects_conflicting_or_incomplete_options() {
        let repo = std::env::temp_dir().to_string_lossy().into_owned();
        let error = run(vec![
            "--repo".to_owned(),
            repo.clone(),
            "recover".to_owned(),
            "--list".to_owned(),
            "--to".to_owned(),
            "HEAD".to_owned(),
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Usage { .. }));

        let error = run(vec![
            "--repo".to_owned(),
            repo.clone(),
            "recover".to_owned(),
            "--to".to_owned(),
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Usage { .. }));

        let error = run(vec![
            "--repo".to_owned(),
            repo,
            "recover".to_owned(),
            "--list".to_owned(),
            "--limit".to_owned(),
            "0".to_owned(),
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Usage { .. }));
    }

    #[test]
    fn fsck_dry_run_requires_prune_corrupt() {
        let repo = std::env::temp_dir().to_string_lossy().into_owned();
        let error = run(vec![
            "--repo".to_owned(),
            repo,
            "fsck".to_owned(),
            "--dry-run".to_owned(),
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Usage { .. }));
    }

    #[test]
    fn capability_decision_grant_and_no_grant_flags() {
        let requested = vec!["worktree.write".to_owned(), "repo.stage".to_owned()];
        assert_eq!(
            capability_decision(
                &requested,
                Some(vec!["worktree.write".to_owned()]),
                false,
                false,
                None,
            )
            .unwrap(),
            CapabilityDecision::Grant(vec!["worktree.write".to_owned()])
        );
        assert_eq!(
            capability_decision(&requested, None, true, false, None).unwrap(),
            CapabilityDecision::InstallWithoutGrant
        );
        assert_eq!(
            capability_decision(&[], None, false, false, None).unwrap(),
            CapabilityDecision::InstallWithoutGrant
        );
        let error = capability_decision(
            &requested,
            Some(vec!["worktree.write".to_owned()]),
            true,
            false,
            None,
        )
        .unwrap_err();
        assert!(error.contains("mutually exclusive"), "{error}");
    }

    #[test]
    fn capability_decision_tty_answers() {
        let requested = vec!["worktree.write".to_owned(), "repo.stage".to_owned()];
        for answer in ["y", "yes", "Y", " YES "] {
            assert_eq!(
                capability_decision(&requested, None, false, true, Some(answer)).unwrap(),
                CapabilityDecision::Grant(requested.clone()),
                "{answer:?}"
            );
        }
        for answer in ["n", "no", "", "maybe"] {
            assert_eq!(
                capability_decision(&requested, None, false, true, Some(answer)).unwrap(),
                CapabilityDecision::InstallWithoutGrant,
                "{answer:?}"
            );
        }
        // EOF on a terminal is a decline, not an error.
        assert_eq!(
            capability_decision(&requested, None, false, true, None).unwrap(),
            CapabilityDecision::InstallWithoutGrant
        );
    }

    #[test]
    fn capability_decision_non_tty_refuses() {
        let requested = vec!["worktree.write".to_owned()];
        let error = capability_decision(&requested, None, false, false, None).unwrap_err();
        assert!(error.contains("--grant"), "{error}");
        assert!(error.contains("--no-grant"), "{error}");
    }
}
