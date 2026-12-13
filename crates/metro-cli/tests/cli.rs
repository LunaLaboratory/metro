use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "metro-cli-test-{}-{}",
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

fn metro(dir: &TestDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(args)
        .current_dir(dir.path())
        .output()
        .unwrap()
}

fn metro_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn metro_env(dir: &TestDir, args: &[&str], envs: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_metro"));
    command.args(args).current_dir(dir.path());
    for (name, value) in envs {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn metro_at(dir: &Path, args: &[&str], envs: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_metro"));
    command.args(args).current_dir(dir);
    for (name, value) in envs {
        command.env(name, value);
    }
    command.output().unwrap()
}

/// The first line of `key generate` / `key import` is `key <id>`.
fn generated_key(output: &Output) -> String {
    stdout(output)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .strip_prefix("key ")
        .unwrap_or_default()
        .to_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn copy_dir_recursive(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &destination);
        } else {
            fs::copy(&path, &destination).unwrap();
        }
    }
}

#[test]
fn full_local_workflow() {
    let dir = TestDir::new();
    let output = metro(&dir, &["init"]);
    assert!(output.status.success(), "{}", stderr(&output));

    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/b.txt"), b"b\n").unwrap();

    let output = metro(&dir, &["add", "."]);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = metro(&dir, &["status", "--short"]);
    let text = stdout(&output);
    assert!(text.contains("A  a.txt"), "{text}");
    assert!(text.contains("A  src/b.txt"), "{text}");

    let output = metro(&dir, &["commit", "-m", "first"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("first"));

    let output = metro(&dir, &["status"]);
    assert!(stdout(&output).contains("nothing to commit, working tree clean"));

    fs::write(dir.path().join("a.txt"), b"two\n").unwrap();
    let output = metro(&dir, &["status", "--short"]);
    assert!(stdout(&output).contains(" M a.txt"));

    let output = metro(&dir, &["diff"]);
    let text = stdout(&output);
    assert!(text.contains("--- index/a.txt"), "{text}");
    assert!(text.contains("-one"), "{text}");
    assert!(text.contains("+two"), "{text}");

    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "second"]).status.success());

    let output = metro(&dir, &["log", "--oneline"]);
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].ends_with("second"));
    let first = lines[1].split(' ').next().unwrap().to_owned();

    let output = metro(&dir, &["checkout", &first]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "one\n"
    );

    let output = metro(&dir, &["fsck"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("0 error(s)"));
}

#[test]
fn add_resolves_paths_relative_to_the_current_directory() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("root.txt"), b"root\n").unwrap();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub/file.txt"), b"sub\n").unwrap();

    let output = metro_in(&dir.path().join("sub"), &["add", "."]);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = metro(&dir, &["status", "--short"]);
    let text = stdout(&output);
    assert!(text.contains("A  sub/file.txt"), "{text}");
    assert!(!text.contains("A  root.txt"), "{text}");
    assert!(text.contains("?? root.txt"), "{text}");
}

#[test]
fn rejects_non_finite_lock_timeout() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let output = metro(&dir, &["--lock-timeout", "inf", "status"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
}

#[test]
fn recover_command_succeeds() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let output = metro(&dir, &["recover"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn json_init_and_add_are_machine_readable() {
    let dir = TestDir::new();
    let output = metro(&dir, &["--json", "init"]);
    assert!(stdout(&output).contains("\"initialized\":true"));
    fs::write(dir.path().join("a.txt"), b"a\n").unwrap();
    let output = metro(&dir, &["--json", "add", "."]);
    assert!(stdout(&output).contains("\"staged\":1"));
}

#[test]
fn init_durability_unsafe_is_explicit_and_visible() {
    let dir = TestDir::new();
    let output = metro(&dir, &["--json", "init", "--durability", "unsafe"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("\"durability\":\"unsafe\""));
    assert!(stderr(&output).contains("warning: durability.mode=unsafe"));

    fs::write(dir.path().join("a.txt"), b"a\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    let commit = metro(&dir, &["commit", "-m", "unsafe"]);
    assert!(commit.status.success(), "{}", stderr(&commit));
    assert!(stderr(&commit).contains("durability.mode=unsafe"));

    let status = metro(&dir, &["status", "--json"]);
    assert!(stdout(&status).contains("\"durability\":\"unsafe\""));

    let bad = metro(&dir, &["init", "--durability", "fast"]);
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn init_warns_when_dot_git_is_present() {
    let dir = TestDir::new();
    fs::create_dir_all(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".git/config"), b"x").unwrap();
    let output = metro(&dir, &["init"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("warning: .git found"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn add_force_includes_ignored_path_and_never_stages_dot_git() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    fs::create_dir_all(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".git/config"), b"token").unwrap();
    fs::write(dir.path().join(".gitignore"), b"*.log\n").unwrap();
    fs::write(dir.path().join("debug.log"), b"x").unwrap();

    let all = metro(&dir, &["add", "."]);
    assert!(all.status.success(), "{}", stderr(&all));
    let rejected = metro(&dir, &["add", "debug.log"]);
    assert_eq!(rejected.status.code(), Some(1));
    assert!(
        stderr(&rejected).contains("use add --force"),
        "{}",
        stderr(&rejected)
    );

    let forced = metro(&dir, &["add", "--force", "debug.log"]);
    assert!(forced.status.success(), "{}", stderr(&forced));
    let status = metro(&dir, &["status", "--short"]);
    let text = stdout(&status);
    assert!(text.contains("A  debug.log"), "{text}");
    assert!(!text.contains(".git/config"), "{text}");
}

#[test]
fn unsafe_add_skips_file_fsync() {
    for (mode, expect_fsync) in [("critical", true), ("unsafe", false)] {
        let dir = TestDir::new();
        assert!(metro(&dir, &["init", "--durability", mode])
            .status
            .success());
        fs::write(dir.path().join("a.txt"), b"a\n").unwrap();
        fs::write(dir.path().join("b.txt"), b"b\n").unwrap();
        fs::write(dir.path().join("c.txt"), b"c\n").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_metro"))
            .args(["add", "."])
            .env("METRO_PROFILE", "1")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        let text = stderr(&output);
        let line = text
            .lines()
            .find(|line| line.starts_with("[count] file_fsync:"))
            .unwrap_or_else(|| panic!("missing file_fsync counter: {text}"));
        let count: u64 = line.split(':').nth(1).unwrap().trim().parse().unwrap();
        if expect_fsync {
            assert!(count > 0, "critical add did not fsync: {text}");
        } else {
            assert_eq!(count, 0, "unsafe add fsynced: {text}");
        }
    }
}

#[test]
fn checkout_force_overwrites_staged_changes() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "first"]);

    fs::write(dir.path().join("a.txt"), b"staged\n").unwrap();
    metro(&dir, &["add", "a.txt"]);

    let output = metro(&dir, &["checkout", "HEAD"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("staged changes"));

    let output = metro(&dir, &["checkout", "--force", "HEAD"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "one\n"
    );
}

#[test]
fn usage_errors_exit_two() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let output = metro(&dir, &["reset", "--bogus", "HEAD"]);
    assert_eq!(output.status.code(), Some(2));
    let output = metro(&dir, &["nonesuch"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn argument_errors_print_short_usage() {
    let dir = TestDir::new();
    let output = metro(&dir, &["commit"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = stderr(&output);
    assert!(text.contains("metro: commit requires -m <msg>"), "{text}");
    assert!(text.contains("usage: metro commit -m <msg>"), "{text}");
    assert!(
        !text.contains("commands:"),
        "must not dump the full help: {text}"
    );
    assert!(text.lines().count() <= 4, "{text}");
}

#[test]
fn runtime_errors_exit_one_without_usage() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    let output = metro(&dir, &["addon", "run", "missing-addon"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stderr(&output);
    assert!(text.starts_with("metro: "), "{text}");
    assert!(text.contains("neither installed nor cached"), "{text}");
    assert!(!text.contains("usage:"), "{text}");
    assert!(!text.contains("commands:"), "{text}");
}

#[test]
fn help_subcommand_prints_short_usage() {
    let dir = TestDir::new();
    let output = metro(&dir, &["help", "clone"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output).trim(),
        "usage: metro clone <url> <dir> [--line <name>]"
    );
    let missing = metro(&dir, &["help", "nonesuch"]);
    assert_eq!(missing.status.code(), Some(1), "{}", stderr(&missing));
    assert!(!stderr(&missing).contains("usage:"), "{}", stderr(&missing));

    let branchline = metro(&dir, &["help", "line", "branchline"]);
    assert!(branchline.status.success(), "{}", stderr(&branchline));
    assert!(
        stdout(&branchline).contains("add|list|remove|copy|adopt"),
        "{}",
        stdout(&branchline)
    );
}

#[test]
fn short_usage_lists_shipped_v1_1_flags() {
    let dir = TestDir::new();
    for (command, expected) in [
        ("commit", "--amend"),
        ("diff", "--all"),
        ("gc", "--prune-now"),
        ("gc", "--grace-days"),
        ("gc", "--force"),
        ("gc", "--sidelines"),
        ("key", "import"),
        ("key", "--pub"),
        ("pull", "--sign"),
        ("fsck", "--prune-corrupt"),
    ] {
        let output = metro(&dir, &["help", command]);
        assert!(output.status.success(), "{}", stderr(&output));
        let text = stdout(&output);
        assert!(text.contains(expected), "metro help {command}: {text}");
    }
}

#[test]
fn json_errors_are_structured() {
    let dir = TestDir::new();
    let output = metro(&dir, &["--json", "status"]);
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(error.contains("\"error\":"), "{error}");
    assert!(error.contains("\"code\":\"error\""), "{error}");
    assert!(error.contains("\"retryable\":false"), "{error}");
}

#[test]
fn verbose_flags_are_accepted() {
    let dir = TestDir::new();
    let output = metro(&dir, &["-vv", "init"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn json_status_is_machine_readable() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    let output = metro(&dir, &["status", "--json"]);
    let text = stdout(&output);
    assert!(text.contains("\"line\":\"central\""), "{text}");
    assert!(text.contains("\"path\":\"a.txt\""), "{text}");
    assert!(text.contains("\"status\":\"added\""), "{text}");
}

#[test]
fn checkout_refuses_to_overwrite_dirty_tracked_file() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "first"]);
    let output = metro(&dir, &["log", "--oneline"]);
    let first = stdout(&output)
        .lines()
        .next()
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_owned();

    fs::write(dir.path().join("a.txt"), b"two\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "second"]);
    fs::write(dir.path().join("a.txt"), b"dirty\n").unwrap();

    let output = metro(&dir, &["checkout", &first]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("local changes would be overwritten"));
}

#[cfg(unix)]
fn non_utf8_arg() -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(vec![0xff, 0xfe])
}

#[cfg(windows)]
fn non_utf8_arg() -> std::ffi::OsString {
    use std::os::windows::ffi::OsStringExt;
    std::ffi::OsString::from_wide(&[0xd800])
}

#[test]
fn non_utf8_argv_is_rejected_without_panic() {
    let dir = TestDir::new();
    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .arg(non_utf8_arg())
        .current_dir(dir.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("path is not valid UTF-8"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn line_add_and_select_a_line() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);

    let output = metro(&dir, &["line", "add", "feature"]);
    assert!(output.status.success(), "{}", stderr(&output));

    fs::write(dir.path().join("b.txt"), b"two\n").unwrap();
    let output = metro(&dir, &["--line", "feature", "add", "b.txt"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = metro(&dir, &["--line", "feature", "commit", "-m", "second"]);
    assert!(output.status.success(), "{}", stderr(&output));

    // The central line still has only its first commit.
    let output = metro(&dir, &["log", "--oneline"]);
    assert_eq!(stdout(&output).lines().count(), 1);

    let output = metro(&dir, &["line", "list", "--all"]);
    let text = stdout(&output);
    assert!(text.contains("feature"), "{text}");
    assert!(text.contains("central"), "{text}");
}

#[test]
fn line_rename_and_show_json() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let output = metro(&dir, &["line", "add", "feature", "--json"]);
    assert!(
        stdout(&output).contains("\"name\":\"feature\""),
        "{}",
        stdout(&output)
    );

    let output = metro(&dir, &["line", "rename", "feature", "feature-2"]);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = metro(&dir, &["line", "show", "feature-2", "--json"]);
    let text = stdout(&output);
    assert!(text.contains("\"name\":\"feature-2\""), "{text}");
    assert!(text.contains("\"status\":\"open\""), "{text}");
}

#[test]
fn line_list_all_and_show_include_ended_lines() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);

    let added = metro(&dir, &["line", "add", "feature", "--json"]);
    assert!(added.status.success(), "{}", stderr(&added));
    let added: serde_json::Value = serde_json::from_slice(&added.stdout).unwrap();
    let id = added["line"]["id"].as_str().unwrap().to_owned();

    let ended = metro(
        &dir,
        &["line", "end", "feature", "--reason", "done", "--json"],
    );
    assert!(ended.status.success(), "{}", stderr(&ended));

    // The default list keeps hiding ended lines.
    let default_output = metro(&dir, &["line", "list", "--json"]);
    let default_text = stdout(&default_output);
    let default: serde_json::Value = serde_json::from_slice(&default_output.stdout).unwrap();
    assert!(
        !default["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line["id"] == id.as_str()),
        "{default_text}"
    );

    let all = metro(&dir, &["line", "list", "--all", "--json"]);
    assert!(all.status.success(), "{}", stderr(&all));
    let all: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    let ended_line = all["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["id"] == id.as_str())
        .expect("ended line in --all");
    assert_eq!(ended_line["status"], "ended");
    assert_eq!(ended_line["name"], "feature");
    assert_eq!(ended_line["reason"], "done");
    assert!(ended_line["ended_ns"].as_i64().is_some());
    assert!(ended_line["head"].as_str().is_some());

    // `line show` resolves an ended line by name and by id.
    for spec in ["feature", id.as_str()] {
        let shown = metro(&dir, &["line", "show", spec, "--json"]);
        assert!(shown.status.success(), "{}", stderr(&shown));
        let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
        assert_eq!(shown["line"]["id"], id.as_str());
        assert_eq!(shown["line"]["status"], "ended");
        assert_eq!(shown["line"]["reason"], "done");
    }
}

#[test]
fn metro_line_env_selects_a_line() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    metro(&dir, &["line", "add", "feature"]);

    fs::write(dir.path().join("b.txt"), b"two\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["add", "b.txt"])
        .env("METRO_LINE", "feature")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["commit", "-m", "second"])
        .env("METRO_LINE", "feature")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));

    // A flag wins over the environment variable.
    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["--line", "central", "log", "--oneline"])
        .env("METRO_LINE", "feature")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(stdout(&output).lines().count(), 1);
}

#[test]
fn change_switches_lines_and_preserves_untracked() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    metro(&dir, &["line", "add", "feature"]);

    let output = metro(&dir, &["change", "feature"]);
    assert!(output.status.success(), "{}", stderr(&output));

    fs::write(dir.path().join("b.txt"), b"two\n").unwrap();
    metro(&dir, &["add", "b.txt"]);
    metro(&dir, &["commit", "-m", "second"]);

    let output = metro(&dir, &["change", "central"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!dir.path().join("b.txt").exists());
    assert!(dir.path().join("a.txt").exists());

    // Untracked files survive a line switch.
    fs::write(dir.path().join("u.txt"), b"untracked\n").unwrap();
    let output = metro(&dir, &["change", "feature"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(dir.path().join("u.txt").exists());
    assert!(dir.path().join("b.txt").exists());

    // A closed line rejects new commits.
    metro(&dir, &["change", "central"]);
    let output = metro(&dir, &["close", "feature"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = metro(&dir, &["--line", "feature", "commit", "-m", "nope"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("closed"), "{}", stderr(&output));
}

#[test]
fn end_line_removes_it_from_list() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    metro(&dir, &["line", "add", "feature"]);
    let output = metro(&dir, &["end", "feature", "--reason", "done"]);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = metro(&dir, &["line", "show", "feature"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("status:      ended"),
        "{}",
        stdout(&output)
    );
    let output = metro(&dir, &["line", "list"]);
    assert!(!stdout(&output).contains("feature"), "{}", stdout(&output));
    let output = metro(&dir, &["end", "central"]);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn tag_create_list_and_delete() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);

    let output = metro(&dir, &["tag", "v0.1", "--json"]);
    assert!(
        stdout(&output).contains("\"name\":\"v0.1\""),
        "{}",
        stdout(&output)
    );

    let output = metro(&dir, &["tag"]);
    assert!(stdout(&output).contains("v0.1"), "{}", stdout(&output));

    let output = metro(&dir, &["tag", "-d", "v0.1"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = metro(&dir, &["tag", "--json"]);
    assert!(
        stdout(&output).contains("\"tags\":[]"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn fsck_all_lines_is_clean_after_tag_and_end() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    metro(&dir, &["tag", "v0.1"]);
    metro(&dir, &["line", "add", "feature"]);
    assert!(metro(&dir, &["end", "feature"]).status.success());

    let output = metro(&dir, &["fsck", "--all-lines"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert!(
        stdout(&output).contains("0 error(s)"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn branchline_commands_run_from_the_external_checkout() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);

    let output = metro(&dir, &["line", "branchline", "add", "feat"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let branch = dir.path().join(".metro").join("branches").join("feat");
    assert!(branch.join("a.txt").is_file());

    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["status"])
        .current_dir(&branch)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("On line feat"),
        "{}",
        stdout(&output)
    );
    let json = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["status", "--json"])
        .current_dir(&branch)
        .output()
        .unwrap();
    assert!(
        stdout(&json).contains("\"line\":\"feat\""),
        "{}",
        stdout(&json)
    );

    fs::write(branch.join("b.txt"), b"two\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["add", "b.txt"])
        .current_dir(&branch)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["commit", "-m", "second"])
        .current_dir(&branch)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("[feat "), "{}", stdout(&output));

    let output = Command::new(env!("CARGO_BIN_EXE_metro"))
        .args(["log", "--oneline"])
        .current_dir(&branch)
        .output()
        .unwrap();
    assert_eq!(stdout(&output).lines().count(), 2);

    let output = metro(&dir, &["line", "branchline", "list"]);
    assert!(stdout(&output).contains("feat"), "{}", stdout(&output));
}

fn helper_copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            helper_copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn branchline_copy_and_adopt_register_new_lines() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub/s.txt"), b"sub\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "second"]);
    assert!(metro(&dir, &["migrate"]).status.success());
    assert!(metro(&dir, &["line", "sideline", "add", "sub"])
        .status
        .success());
    let added = metro(&dir, &["line", "branchline", "add", "feat"]);
    assert!(added.status.success(), "{}", stderr(&added));

    let copy = metro(&dir, &["line", "branchline", "copy", "feat", "feat-copy"]);
    assert!(copy.status.success(), "{}", stderr(&copy));
    let copy_dir = dir.path().join(".metro").join("branches").join("feat-copy");
    assert!(copy_dir.join("a.txt").is_file());
    let registry = copy_dir.join(".metro_branchline").join("sidelines.toml");
    assert!(registry.is_file());
    let registry_text = fs::read_to_string(&registry).unwrap();
    assert!(registry_text.contains("central_id"), "{registry_text}");
    let config_text =
        fs::read_to_string(copy_dir.join(".metro_branchline/branchline.toml")).unwrap();
    assert!(
        config_text.contains("name = \"feat-copy\""),
        "{config_text}"
    );

    let status = metro_in(&copy_dir, &["status"]);
    assert!(status.status.success(), "{}", stderr(&status));
    assert!(
        stdout(&status).contains("On line feat-copy"),
        "{}",
        stdout(&status)
    );

    let listed = metro(&dir, &["line", "branchline", "list", "--json"]);
    let listed = stdout(&listed);
    assert!(listed.contains("\"feat\""), "{listed}");
    assert!(listed.contains("\"feat-copy\""), "{listed}");

    let again = metro(&dir, &["line", "branchline", "copy", "feat", "feat-copy"]);
    assert_eq!(again.status.code(), Some(1), "{}", stderr(&again));
    let unknown = metro(&dir, &["line", "branchline", "copy", "nope", "other"]);
    assert_eq!(unknown.status.code(), Some(1), "{}", stderr(&unknown));

    // A raw copy (OS copy) is adopted with a fresh line id.
    let adopt_dir = dir
        .path()
        .join(".metro")
        .join("branches")
        .join("feat-adopt");
    helper_copy_tree(
        &dir.path().join(".metro").join("branches").join("feat"),
        &adopt_dir,
    );
    let feat_config = fs::read_to_string(
        dir.path()
            .join(".metro/branches/feat/.metro_branchline/branchline.toml"),
    )
    .unwrap();
    let adopt = metro(&dir, &["line", "branchline", "adopt", "feat-adopt"]);
    assert!(adopt.status.success(), "{}", stderr(&adopt));
    let adopt_config =
        fs::read_to_string(adopt_dir.join(".metro_branchline/branchline.toml")).unwrap();
    assert!(
        adopt_config.contains("name = \"feat-adopt\""),
        "{adopt_config}"
    );
    let line_id = |text: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix("line_id = "))
            .map(|value| value.trim().trim_matches('"').to_owned())
            .unwrap()
    };
    assert_ne!(line_id(&feat_config), line_id(&adopt_config));

    let adopt_from_inside_dir = dir
        .path()
        .join(".metro")
        .join("branches")
        .join("feat-adopt-inside");
    helper_copy_tree(
        &dir.path().join(".metro").join("branches").join("feat"),
        &adopt_from_inside_dir,
    );
    let inside = metro_in(
        &adopt_from_inside_dir,
        &["line", "branchline", "adopt", "feat-adopt-inside"],
    );
    assert!(inside.status.success(), "{}", stderr(&inside));

    let repeated = metro(&dir, &["line", "branchline", "adopt", "feat-adopt"]);
    assert_eq!(repeated.status.code(), Some(1), "{}", stderr(&repeated));

    let plain = dir.path().join(".metro").join("branches").join("plain");
    fs::create_dir_all(&plain).unwrap();
    let not_branchline = metro(&dir, &["line", "branchline", "adopt", "plain"]);
    assert_eq!(not_branchline.status.code(), Some(1));
    assert!(
        stderr(&not_branchline).contains("not a branchline"),
        "{}",
        stderr(&not_branchline)
    );
}

#[test]
fn branchline_copy_rejects_usage_errors() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let output = metro(&dir, &["line", "branchline", "copy", "only-one"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("branchline copy <src> <dst-name|path>"),
        "{}",
        stderr(&output)
    );
    let output = metro(&dir, &["line", "branchline", "adopt"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
}

#[test]
fn fsck_all_lines_resolves_branchline_fork_sidelines() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub").join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "first"]);
    metro(&dir, &["migrate"]);

    assert!(metro(&dir, &["line", "sideline", "add", "sub"])
        .status
        .success());
    let added = metro(&dir, &["line", "branchline", "add", "feat"]);
    assert!(added.status.success(), "{}", stderr(&added));
    let checkout = dir.path().join(".metro").join("branches").join("feat");

    // The branchline mounts the forked sideline, not the central one. `fsck
    // --all-lines` must resolve it in the branchline checkout instead of the
    // central registry.
    let output = metro(&dir, &["fsck", "--all-lines"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert!(
        stdout(&output).contains("0 error(s)"),
        "{}",
        stdout(&output)
    );

    // The fork checkout is still the branchline sideline, not the central one.
    assert!(checkout
        .join("sub")
        .join(".metro_sideline")
        .join("config.toml")
        .is_file());
}

#[test]
fn migrate_reports_format_v2() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);

    let output = metro(&dir, &["migrate", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"format_version\":2"),
        "{}",
        stdout(&output)
    );

    let output = metro(&dir, &["migrate"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn branchline_end_trashes_the_checkout() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    assert!(metro(&dir, &["line", "branchline", "add", "feat"])
        .status
        .success());
    let checkout = dir.path().join(".metro").join("branches").join("feat");
    assert!(checkout.join(".metro_branchline").is_dir());

    let output = metro(&dir, &["line", "end", "feat", "--force", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"status\":\"ended\""),
        "{}",
        stdout(&output)
    );
    assert!(!checkout.exists());
    let listed = metro(&dir, &["line", "branchline", "list", "--json"]);
    assert!(
        stdout(&listed).contains("\"branchlines\":[]"),
        "{}",
        stdout(&listed)
    );
}

#[test]
fn line_sideline_import_requires_a_pack() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let output = metro(&dir, &["line", "sideline", "import", "sub"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));

    let missing = dir.path().join("no-such-pack");
    let output = metro(
        &dir,
        &[
            "line",
            "sideline",
            "import",
            "sub",
            "--from",
            missing.to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stderr(&output).contains("pack.toml"), "{}", stderr(&output));
}

#[test]
fn sideline_add_and_list() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub").join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "first"]);

    let output = metro(&dir, &["line", "sideline", "add", "sub", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"path\":\"sub\""),
        "{}",
        stdout(&output)
    );
    assert!(dir
        .path()
        .join("sub")
        .join(".metro_sideline")
        .join("config.toml")
        .is_file());

    let output = metro(&dir, &["line", "sideline", "list", "--json"]);
    assert!(
        stdout(&output).contains("\"sidelines\":["),
        "{}",
        stdout(&output)
    );

    let output = metro(&dir, &["status", "--short"]);
    assert!(
        !stdout(&output).contains(".metro_sideline"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn sideline_merge_up_to_date_succeeds() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub").join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "first"]);
    assert!(metro(&dir, &["line", "sideline", "add", "sub"])
        .status
        .success());

    let output = metro(&dir, &["line", "sideline", "merge", "sub", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"path\":\"sub\""),
        "{}",
        stdout(&output)
    );
}

#[test]
fn sideline_merge_records_merged_into_for_a_fork() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub").join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "first"]);

    let added = metro(&dir, &["line", "sideline", "add", "sub", "--json"]);
    assert!(added.status.success(), "{}", stderr(&added));
    let base: serde_json::Value = serde_json::from_slice(&added.stdout).unwrap();
    let base_id = base["sideline"]["id"].as_str().unwrap().to_owned();

    // Import a copy of the pack under a composite fork id.
    let fork_id = format!("{}-{base_id}", "ab".repeat(16));
    let pack = dir.path().join(".metro").join("sidelines").join(&base_id);
    let fork_pack = dir.path().join("fork-pack");
    copy_dir_recursive(&pack, &fork_pack);
    let meta_path = fork_pack.join("pack.toml");
    let text = fs::read_to_string(&meta_path).unwrap();
    let updated = text.replace(
        &format!("sideline_id = \"{base_id}\""),
        &format!("sideline_id = \"{fork_id}\""),
    );
    assert_ne!(updated, text, "pack.toml did not name the sideline id");
    fs::write(&meta_path, updated).unwrap();

    let imported = metro(
        &dir,
        &[
            "line",
            "sideline",
            "import",
            "fork",
            "--from",
            fork_pack.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(imported.status.success(), "{}", stderr(&imported));

    let merged = metro(&dir, &["line", "sideline", "merge", "fork", "--json"]);
    assert!(merged.status.success(), "{}", stderr(&merged));

    let listed = metro(&dir, &["line", "sideline", "list", "--json"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    let body: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let fork = body["sidelines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == fork_id.as_str())
        .expect("fork sideline in list");
    assert_eq!(fork["merged_into"], base_id.as_str());
}

#[test]
fn merge_fast_forwards_and_clean_three_way() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"base\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "base"]);
    metro(&dir, &["line", "add", "feature"]);
    metro(&dir, &["change", "feature"]);

    fs::write(dir.path().join("a.txt"), b"feature\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "feature"]);
    metro(&dir, &["change", "central", "--force"]);

    fs::write(dir.path().join("b.txt"), b"central\n").unwrap();
    metro(&dir, &["add", "b.txt"]);
    metro(&dir, &["commit", "-m", "central"]);

    let merge = metro(&dir, &["merge", "feature"]);
    assert!(merge.status.success(), "{}", stderr(&merge));
    assert!(stdout(&merge).contains("merged"), "{}", stdout(&merge));
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "feature\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("b.txt")).unwrap(),
        "central\n"
    );
    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));

    // Fast-forward in a fresh repository: central has not moved since the base.
    let ff = TestDir::new();
    metro(&ff, &["init"]);
    fs::write(ff.path().join("a.txt"), b"base\n").unwrap();
    metro(&ff, &["add", "a.txt"]);
    metro(&ff, &["commit", "-m", "base"]);
    metro(&ff, &["line", "add", "feature"]);
    metro(&ff, &["change", "feature"]);
    fs::write(ff.path().join("c.txt"), b"feature two\n").unwrap();
    metro(&ff, &["add", "c.txt"]);
    metro(&ff, &["commit", "-m", "feature two"]);
    metro(&ff, &["change", "central", "--force"]);
    let fast = metro(&ff, &["merge", "feature"]);
    assert!(fast.status.success(), "{}", stderr(&fast));
    assert!(stdout(&fast).contains("fast-forward"), "{}", stdout(&fast));
    assert_eq!(
        fs::read_to_string(ff.path().join("c.txt")).unwrap(),
        "feature two\n"
    );
}

#[test]
fn merge_conflict_then_abort() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"base\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "base"]);
    metro(&dir, &["line", "add", "feature"]);
    metro(&dir, &["change", "feature"]);
    fs::write(dir.path().join("a.txt"), b"feature\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "feature"]);
    metro(&dir, &["change", "central", "--force"]);
    fs::write(dir.path().join("a.txt"), b"central\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "central"]);

    let merge = metro(&dir, &["merge", "feature"]);
    assert!(!merge.status.success(), "conflict must exit non-zero");
    assert!(stdout(&merge).contains("conflict"), "{}", stdout(&merge));
    let merged = fs::read_to_string(dir.path().join("a.txt")).unwrap();
    assert!(merged.contains("<<<<<<< HEAD"), "{merged}");

    let abort = metro(&dir, &["merge", "--abort"]);
    assert!(abort.status.success(), "{}", stderr(&abort));
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "central\n"
    );
    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn merge_continue_after_resolving_conflicts() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"base\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "base"]);
    metro(&dir, &["line", "add", "feature"]);
    metro(&dir, &["change", "feature"]);
    fs::write(dir.path().join("a.txt"), b"feature\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "feature"]);
    metro(&dir, &["change", "central", "--force"]);
    fs::write(dir.path().join("a.txt"), b"central\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "central"]);

    let merge = metro(&dir, &["merge", "feature"]);
    assert!(!merge.status.success(), "conflict must exit non-zero");
    assert!(stdout(&merge).contains("conflict"), "{}", stdout(&merge));

    // `--continue` is a usage error combined with a revision or `--abort`.
    let with_rev = metro(&dir, &["merge", "--continue", "feature"]);
    assert_eq!(with_rev.status.code(), Some(2), "{}", stderr(&with_rev));
    assert!(
        stderr(&with_rev).contains("--continue"),
        "{}",
        stderr(&with_rev)
    );
    let with_abort = metro(&dir, &["merge", "--continue", "--abort"]);
    assert_eq!(with_abort.status.code(), Some(2), "{}", stderr(&with_abort));

    // While the conflict markers are still staged, `--continue` refuses.
    let early = metro(&dir, &["merge", "--continue"]);
    assert!(!early.status.success(), "{}", stdout(&early));
    assert!(
        stderr(&early).contains("unresolved merge conflict"),
        "{}",
        stderr(&early)
    );

    fs::write(dir.path().join("a.txt"), b"resolved\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    let cont = metro(
        &dir,
        &["merge", "--continue", "-m", "resolved merge", "--json"],
    );
    assert_eq!(cont.status.code(), Some(0), "{}", stderr(&cont));
    let value: serde_json::Value = serde_json::from_slice(&cont.stdout).unwrap();
    assert_eq!(value["merge"]["continued"], true, "{value}");
    let commit = value["merge"]["commit"]
        .as_str()
        .expect("continued merge reports its commit");
    assert_eq!(
        commit.strip_prefix("b3:").map(str::len),
        Some(64),
        "{commit}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "resolved\n"
    );

    let log = metro(&dir, &["log", "--oneline"]);
    assert!(log.status.success(), "{}", stderr(&log));
    let first = stdout(&log).lines().next().unwrap_or_default().to_owned();
    assert!(first.contains("resolved merge"), "{first}");

    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));

    // The merge state was cleared by the continued commit.
    let again = metro(&dir, &["merge", "--continue"]);
    assert!(!again.status.success());
    assert!(
        stderr(&again).contains("no merge in progress"),
        "{}",
        stderr(&again)
    );
}

#[test]
fn merge_refuses_a_dirty_worktree() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"base\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "base"]);
    metro(&dir, &["line", "add", "feature"]);
    metro(&dir, &["change", "feature"]);
    fs::write(dir.path().join("b.txt"), b"feature\n").unwrap();
    metro(&dir, &["add", "b.txt"]);
    metro(&dir, &["commit", "-m", "feature"]);
    metro(&dir, &["change", "central", "--force"]);
    fs::write(dir.path().join("a.txt"), b"dirty\n").unwrap();

    let merge = metro(&dir, &["merge", "feature"]);
    assert!(!merge.status.success());
    assert!(
        stderr(&merge).contains("working tree"),
        "{}",
        stderr(&merge)
    );
}

#[test]
fn reset_hard_restores_worktree_and_keeps_untracked() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "v1"]);
    fs::write(dir.path().join("a.txt"), b"two\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "v2"]);
    let log = metro(&dir, &["log", "--oneline"]);
    let v1 = stdout(&log)
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    fs::write(dir.path().join("a.txt"), b"dirty\n").unwrap();
    fs::write(dir.path().join("untracked.txt"), b"keep\n").unwrap();

    let reset = metro(&dir, &["reset", "--hard", &v1]);
    assert!(reset.status.success(), "{}", stderr(&reset));
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "one\n"
    );
    assert!(dir.path().join("untracked.txt").is_file());
    assert_eq!(metro(&dir, &["status", "--short"]).status.code(), Some(0));
    assert!(stdout(&metro(&dir, &["status", "--short"])).contains("?? untracked.txt"));
    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn sparse_view_hides_and_materializes_paths() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("docs/a.txt"), b"a\n").unwrap();
    fs::write(dir.path().join("src/b.txt"), b"b\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "base"]);
    let head_before = stdout(&metro(&dir, &["show", "HEAD", "--json"]));

    assert!(metro(&dir, &["view", "set", "docs", "docs"])
        .status
        .success());
    let apply = metro(&dir, &["view", "apply", "docs"]);
    assert!(apply.status.success(), "{}", stderr(&apply));
    assert_eq!(stdout(&metro(&dir, &["status", "--short"])), "");
    assert_eq!(
        stdout(&metro(&dir, &["show", "HEAD", "--json"])),
        head_before
    );
    assert!(stdout(&metro(&dir, &["view", "list"])).contains("* docs"));

    // Out-of-view tracked files may be absent; status must not call it deleted.
    fs::remove_file(dir.path().join("src/b.txt")).unwrap();
    assert_eq!(stdout(&metro(&dir, &["status", "--short"])), "");
    fs::write(dir.path().join("top.txt"), b"outside\n").unwrap();
    fs::write(dir.path().join("docs/untracked.txt"), b"inside\n").unwrap();
    let short = stdout(&metro(&dir, &["status", "--short"]));
    assert!(short.contains("?? docs/untracked.txt"), "{short}");
    assert!(!short.contains("top.txt"), "{short}");

    fs::write(dir.path().join("docs/a.txt"), b"dirty\n").unwrap();
    let short = stdout(&metro(&dir, &["status", "--short"]));
    assert!(short.contains("docs/a.txt"), "{short}");

    let clear = metro(&dir, &["view", "clear"]);
    assert!(clear.status.success(), "{}", stderr(&clear));
    assert_eq!(
        fs::read_to_string(dir.path().join("src/b.txt")).unwrap(),
        "b\n"
    );
    assert!(dir.path().join("top.txt").is_file());
    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn pin_add_list_show_remove() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "base"]);

    let add = metro(&dir, &["pin", "add", "base", "HEAD"]);
    assert!(add.status.success(), "{}", stderr(&add));
    assert!(stdout(&metro(&dir, &["pin", "list"])).contains("base"));
    assert!(stdout(&metro(&dir, &["pin", "show", "base"])).contains("commit"));
    assert!(!metro(&dir, &["pin", "add", "base", "HEAD"])
        .status
        .success());
    assert!(!metro(&dir, &["pin", "show", "missing"]).status.success());
    let remove = metro(&dir, &["pin", "remove", "base"]);
    assert!(remove.status.success(), "{}", stderr(&remove));
    assert!(!metro(&dir, &["pin", "remove", "base"]).status.success());
}

#[test]
fn branchline_remove_keeps_the_line_and_history() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "base"]);
    let added = metro(&dir, &["line", "branchline", "add", "feature"]);
    assert!(added.status.success(), "{}", stderr(&added));
    let branch = dir.path().join(".metro/branches/feature");
    fs::write(branch.join("branch.txt"), b"branch\n").unwrap();
    assert!(metro_in(&branch, &["add", "branch.txt"]).status.success());
    assert!(metro_in(&branch, &["commit", "-m", "branch"])
        .status
        .success());

    let remove = metro(&dir, &["line", "branchline", "remove", "feature"]);
    assert!(remove.status.success(), "{}", stderr(&remove));
    assert!(!branch.exists());
    let listed = stdout(&metro(&dir, &["line", "list", "--all"]));
    assert!(listed.contains("feature"), "{listed}");
    assert_eq!(stdout(&metro(&dir, &["line", "branchline", "list"])), "");
    let fsck = metro(&dir, &["fsck", "--all-lines"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

fn package_manifest(name: &str, version: &str) -> String {
    format!(
        "manifest = 1\n[package]\nname = \"{name}\"\nversion = \"{version}\"\n[addon]\napi = 1\nruntime = \"exec\"\n[addon.entry]\nlinux-x86_64 = \"bin/demo\"\n"
    )
}

fn build_package(secret_path: &Path, manifest: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let secret: [u8; 32] = fs::read(secret_path).unwrap().try_into().unwrap();
    let key = metro_sign::KeyPair::from_secret(secret).unwrap();
    let key_id: [u8; 8] = blake3::hash(key.public_bytes()).as_bytes()[..8]
        .try_into()
        .unwrap();
    let manifest = metro_package::Manifest::parse(manifest).unwrap();
    let mut writer = metro_package::PackageWriter::new(manifest).unwrap();
    for (path, data) in files {
        writer.add_file(*path, *data).unwrap();
    }
    let tar = writer.tar().unwrap();
    let digest = blake3::hash(&tar);
    let placeholder = metro_package::SignatureBlock::new(key_id, [0u8; 64]);
    let message = metro_package::signing_message(digest.as_bytes(), &placeholder);
    let signature = key.sign(&message).unwrap();
    writer
        .write(metro_package::SignatureBlock::new(key_id, signature))
        .unwrap()
}

#[test]
fn package_install_verify_and_remove() {
    let dir = TestDir::new();
    let init = metro(&dir, &["init"]);
    assert!(init.status.success(), "{}", stderr(&init));
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let device_config = home.join("device.toml");
    let envs = [
        ("HOME", home.as_path()),
        ("USERPROFILE", home.as_path()),
        ("METRO_DEVICE_CONFIG", device_config.as_path()),
    ];

    let generated = metro_env(&dir, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let text = stdout(&generated);
    let id = text
        .lines()
        .next()
        .unwrap()
        .trim()
        .strip_prefix("key ")
        .unwrap()
        .to_owned();
    let secret_path = PathBuf::from(
        text.lines()
            .find(|line| line.starts_with("secret "))
            .unwrap()
            .trim_start_matches("secret ")
            .trim_end_matches(" (0600)"),
    );
    let trusted = metro_env(&dir, &["key", "trust", &id, "--owner", "alice"], &envs);
    assert!(trusted.status.success(), "{}", stderr(&trusted));

    let archive = dir.path().join("demo.maps");
    fs::write(
        &archive,
        build_package(
            &secret_path,
            &package_manifest("demo", "1.0.0"),
            &[("bin/demo", b"#!/bin/sh\necho demo\n")],
        ),
    )
    .unwrap();
    let installed = metro(&dir, &["addon", "install", archive.to_str().unwrap()]);
    assert!(installed.status.success(), "{}", stderr(&installed));
    assert!(stdout(&installed).contains("installed demo 1.0.0"));

    let list = metro(&dir, &["addon", "list", "--json"]);
    assert!(list.status.success(), "{}", stderr(&list));
    assert!(stdout(&list).contains("\"name\":\"demo\""));

    let verify = metro(&dir, &["addon", "verify", "demo"]);
    assert!(verify.status.success(), "{}", stdout(&verify));
    assert!(stdout(&verify).contains("result ok"));
    let verify_json = metro(&dir, &["addon", "verify", "demo", "--json"]);
    assert!(verify_json.status.success());
    assert!(stdout(&verify_json).contains("\"ok\":true"));

    let installed_file = dir.path().join(".metro/packages/demo/1.0.0/bin/demo");
    fs::write(&installed_file, b"tampered").unwrap();
    let modified = metro(&dir, &["addon", "verify", "demo"]);
    assert!(!modified.status.success());
    assert!(stdout(&modified).contains("digest_valid=false"));

    let repaired = metro(
        &dir,
        &["addon", "install", archive.to_str().unwrap(), "--force"],
    );
    assert!(repaired.status.success(), "{}", stderr(&repaired));
    assert!(metro(&dir, &["addon", "verify", "demo"]).status.success());

    let show = metro(&dir, &["addon", "show", "demo", "--json"]);
    assert!(show.status.success(), "{}", stderr(&show));
    assert!(stdout(&show).contains("\"addon\":{\"api\":1"));
    assert!(stdout(&show).contains("\"owner\":\"alice\""));

    // A second key exists but is not trusted: install and verify must reject it.
    let other = metro_env(&dir, &["key", "generate"], &envs);
    assert!(other.status.success(), "{}", stderr(&other));
    let other_text = stdout(&other);
    let other_secret = PathBuf::from(
        other_text
            .lines()
            .find(|line| line.starts_with("secret "))
            .unwrap()
            .trim_start_matches("secret ")
            .trim_end_matches(" (0600)"),
    );
    let untrusted_archive = dir.path().join("other.maps");
    fs::write(
        &untrusted_archive,
        build_package(
            &other_secret,
            &package_manifest("other", "1.0.0"),
            &[("bin/demo", b"#!/bin/sh\necho other\n")],
        ),
    )
    .unwrap();
    let rejected = metro(
        &dir,
        &["addon", "install", untrusted_archive.to_str().unwrap()],
    );
    assert!(!rejected.status.success());
    assert!(
        stderr(&rejected).contains("not trusted"),
        "{}",
        stderr(&rejected)
    );
    let untrusted_verify = metro(
        &dir,
        &[
            "addon",
            "verify",
            untrusted_archive.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(!untrusted_verify.status.success());
    assert!(stdout(&untrusted_verify).contains("\"ok\":false"));

    let removed = metro(&dir, &["addon", "remove", "demo"]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    let list = metro(&dir, &["addon", "list", "--json"]);
    assert!(stdout(&list).contains("\"addons\":[]"));
}

#[test]
fn recover_list_prints_commit_timestamp_not_epoch() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "first"]).status.success());

    let output = metro(&dir, &["recover", "--list"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("first"), "{text}");
    assert!(!text.contains("1970-01-01"), "{text}");
}

#[test]
fn remote_cli_is_enabled() {
    let dir = TestDir::new();
    let help = metro(&dir, &["--help"]);
    assert!(help.status.success(), "{}", stderr(&help));
    assert!(stdout(&help).contains("remote add"), "{}", stdout(&help));
    assert!(stdout(&help).contains("clone <url>"), "{}", stdout(&help));

    assert!(metro(&dir, &["init"]).status.success());
    let output = metro(&dir, &["remote", "list"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("no remotes"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn addon_install_rejects_urls_and_points_at_cache_reflash() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    for url in [
        "https://example.invalid/demo.maps",
        "http://example.invalid/demo.maps",
    ] {
        let output = metro(&dir, &["addon", "install", url]);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        let text = stderr(&output);
        assert!(text.contains("local .maps files only"), "{text}");
        assert!(text.contains("addon cache reflash --fetch"), "{text}");
        assert!(!text.contains("usage:"), "{text}");
    }
}

#[test]
fn addon_cache_load_list_unload_and_reflash_stub() {
    let dir = TestDir::new();
    let init = metro(&dir, &["init"]);
    assert!(init.status.success(), "{}", stderr(&init));
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let device_config = home.join("device.toml");
    let envs = [
        ("HOME", home.as_path()),
        ("USERPROFILE", home.as_path()),
        ("METRO_DEVICE_CONFIG", device_config.as_path()),
    ];
    let generated = metro_env(&dir, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let id = stdout(&generated)
        .lines()
        .next()
        .unwrap()
        .trim()
        .strip_prefix("key ")
        .unwrap()
        .to_owned();
    let secret_path = PathBuf::from(
        stdout(&generated)
            .lines()
            .find(|line| line.starts_with("secret "))
            .unwrap()
            .trim_start_matches("secret ")
            .trim_end_matches(" (0600)"),
    );
    let trusted = metro_env(&dir, &["key", "trust", &id, "--owner", "alice"], &envs);
    assert!(trusted.status.success(), "{}", stderr(&trusted));

    let archive = dir.path().join("demo.maps");
    fs::write(
        &archive,
        build_package(
            &secret_path,
            &package_manifest("demo", "1.0.0"),
            &[("bin/demo", b"#!/bin/sh\necho demo\n")],
        ),
    )
    .unwrap();
    let loaded = metro_env(
        &dir,
        &["addon", "cache", "load", archive.to_str().unwrap()],
        &envs,
    );
    assert!(loaded.status.success(), "{}", stderr(&loaded));
    assert!(stdout(&loaded).contains("cached demo 1.0.0"));

    let listed = metro_env(&dir, &["addon", "cache", "list", "--json"], &envs);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(stdout(&listed).contains("\"name\":\"demo\""));
    let cache_root = dir.path().join(".metro/cache/addons");
    let entry = fs::read_dir(&cache_root)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| entry.file_name() != ".staging" && entry.file_type().unwrap().is_dir())
        .expect("cache entry");
    assert!(entry.path().join("bin/demo").is_file());

    let unloaded = metro_env(&dir, &["addon", "cache", "unload", "demo"], &envs);
    assert!(unloaded.status.success(), "{}", stderr(&unloaded));
    let listed = metro_env(&dir, &["addon", "cache", "list", "--json"], &envs);
    assert!(stdout(&listed).contains("\"cache\":[]"));

    let reflash = metro_env(
        &dir,
        &["addon", "cache", "reflash", "demo@latest", "--json"],
        &envs,
    );
    assert_eq!(reflash.status.code(), Some(1));
    assert!(
        stdout(&reflash).contains("\"status\":\"network-disabled\""),
        "{}",
        stdout(&reflash)
    );
    assert!(
        stdout(&reflash).contains("network addon fetch is disabled"),
        "{}",
        stdout(&reflash)
    );
}

#[test]
fn signed_commit_and_verify() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let device_config = home.join("device.toml");
    let envs = [
        ("HOME", home.as_path()),
        ("USERPROFILE", home.as_path()),
        ("METRO_DEVICE_CONFIG", device_config.as_path()),
    ];
    let generated = metro_env(&dir, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let text = stdout(&generated);
    let id = text
        .lines()
        .next()
        .unwrap()
        .trim()
        .strip_prefix("key ")
        .unwrap()
        .to_owned();
    let trusted = metro_env(&dir, &["key", "trust", &id, "--owner", "alice"], &envs);
    assert!(trusted.status.success(), "{}", stderr(&trusted));

    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    let commit = metro_env(&dir, &["commit", "-m", "signed", "--sign", &id], &envs);
    assert!(commit.status.success(), "{}", stderr(&commit));
    assert!(stdout(&commit).contains("(signed "), "{}", stdout(&commit));

    let verify = metro(&dir, &["verify"]);
    assert!(verify.status.success(), "{}", stderr(&verify));
    assert!(stdout(&verify).contains("signed key"));
    let verify_json = metro(&dir, &["verify", "--json"]);
    assert!(verify_json.status.success());
    assert!(stdout(&verify_json).contains("\"ok\":true"));
    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
    assert!(stdout(&fsck).contains("0 error(s)"));
}

#[test]
fn key_import_and_trust_pub() {
    let root = TestDir::new();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&target).unwrap();
    assert!(metro_in(&source, &["init"]).status.success());
    assert!(metro_in(&target, &["init"]).status.success());

    let home = root.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let device = root.path().join("device.toml");
    let envs = [
        ("HOME", home.as_path()),
        ("USERPROFILE", home.as_path()),
        ("METRO_DEVICE_CONFIG", device.as_path()),
    ];

    let generated = metro_at(&source, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let id = generated_key(&generated);
    assert_eq!(id.len(), 16);
    let public = source.join(".metro").join("keys").join(format!("{id}.pub"));
    assert!(public.is_file());

    // Re-importing the identical public key is a no-op.
    let again = metro_at(&source, &["key", "import", public.to_str().unwrap()], &envs);
    assert!(again.status.success(), "{}", stderr(&again));
    assert_eq!(generated_key(&again), id);
    assert!(
        stdout(&again).contains("already imported"),
        "{}",
        stdout(&again)
    );

    // Import into a second repository: `.metro/keys/<id>.pub` is created.
    let imported = metro_in(&target, &["key", "import", public.to_str().unwrap()]);
    assert!(imported.status.success(), "{}", stderr(&imported));
    assert_eq!(generated_key(&imported), id);
    let copied = target.join(".metro").join("keys").join(format!("{id}.pub"));
    assert_eq!(fs::read(&copied).unwrap(), fs::read(&public).unwrap());

    // `trust --pub` imports and trusts in one step (owner defaults to the id).
    let trusted = metro_in(
        &target,
        &["key", "trust", &id, "--pub", public.to_str().unwrap()],
    );
    assert!(trusted.status.success(), "{}", stderr(&trusted));
    assert!(
        stdout(&trusted).contains(&format!("trusted {id}")),
        "{}",
        stdout(&trusted)
    );
    let list = metro_in(&target, &["key", "list", "--json"]);
    assert!(list.status.success(), "{}", stderr(&list));
    assert!(
        stdout(&list).contains(&format!(
            "\"id\":\"{id}\",\"owner\":\"{id}\",\"trusted\":true"
        )),
        "{}",
        stdout(&list)
    );

    // An id that does not match the file is refused.
    let wrong = metro_in(
        &target,
        &[
            "key",
            "trust",
            "0123456789abcdef",
            "--pub",
            public.to_str().unwrap(),
        ],
    );
    assert!(!wrong.status.success(), "{}", stdout(&wrong));
    assert!(
        stderr(&wrong).contains("0123456789abcdef"),
        "{}",
        stderr(&wrong)
    );
}

#[test]
fn official_revoke_requires_confirmation_and_yes_skips_it() {
    let dir = TestDir::new();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let device = dir.path().join("device.toml");
    let envs = [
        ("HOME", home.as_path()),
        ("USERPROFILE", home.as_path()),
        ("METRO_DEVICE_CONFIG", device.as_path()),
    ];
    let key_id = "0123456789abcdef";

    // stdin is not a terminal here, so the confirmation cannot be answered.
    let refused = metro_env(&dir, &["official", "revoke", key_id], &envs);
    assert_eq!(refused.status.code(), Some(1), "{}", stderr(&refused));
    assert!(stderr(&refused).contains("--yes"), "{}", stderr(&refused));
    assert!(
        !device.exists(),
        "refused revoke must not write the device config"
    );

    let confirmed = metro_env(
        &dir,
        &["official", "revoke", key_id, "--yes", "--json"],
        &envs,
    );
    assert_eq!(confirmed.status.code(), Some(0), "{}", stderr(&confirmed));
    assert!(
        stdout(&confirmed).contains("\"already\":false"),
        "{}",
        stdout(&confirmed)
    );

    let again = metro_env(
        &dir,
        &["official", "revoke", key_id, "--yes", "--json"],
        &envs,
    );
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert!(
        stdout(&again).contains("\"already\":true"),
        "{}",
        stdout(&again)
    );
    assert!(device.is_file(), "confirmed revoke must persist");
}

#[test]
fn pull_sign_creates_a_verified_merge_commit() {
    let root = TestDir::new();
    let remote = root.path().join("remote");
    fs::create_dir_all(&remote).unwrap();
    let remote_home = root.path().join("home-remote");
    fs::create_dir_all(&remote_home).unwrap();
    let remote_device = root.path().join("device-remote.toml");
    let remote_env = [
        ("HOME", remote_home.as_path()),
        ("USERPROFILE", remote_home.as_path()),
        ("METRO_DEVICE_CONFIG", remote_device.as_path()),
    ];

    assert!(metro_in(&remote, &["init"]).status.success());
    let generated = metro_at(&remote, &["key", "generate"], &remote_env);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let remote_key = generated_key(&generated);
    let trusted = metro_at(
        &remote,
        &["key", "trust", &remote_key, "--owner", "alice"],
        &remote_env,
    );
    assert!(trusted.status.success(), "{}", stderr(&trusted));
    let remote_public = remote
        .join(".metro")
        .join("keys")
        .join(format!("{remote_key}.pub"));

    fs::write(remote.join("a.txt"), b"one\n").unwrap();
    assert!(metro_in(&remote, &["add", "a.txt"]).status.success());
    let commit = metro_at(
        &remote,
        &["commit", "-m", "initial", "--sign", &remote_key],
        &remote_env,
    );
    assert!(commit.status.success(), "{}", stderr(&commit));

    // Clone over the local transport using an absolute forward-slash URL.
    let url = remote.to_string_lossy().replace('\\', "/");
    let cloned = metro_in(root.path(), &["clone", &url, "clone"]);
    assert!(cloned.status.success(), "{}", stderr(&cloned));
    let client = root.path().join("clone");

    let client_home = root.path().join("home-client");
    fs::create_dir_all(&client_home).unwrap();
    let client_device = root.path().join("device-client.toml");
    let client_env = [
        ("HOME", client_home.as_path()),
        ("USERPROFILE", client_home.as_path()),
        ("METRO_DEVICE_CONFIG", client_device.as_path()),
    ];
    let generated = metro_at(&client, &["key", "generate"], &client_env);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let client_key = generated_key(&generated);
    let trusted = metro_at(
        &client,
        &["key", "trust", &client_key, "--owner", "bob"],
        &client_env,
    );
    assert!(trusted.status.success(), "{}", stderr(&trusted));

    // Diverge locally so the pull needs a real merge commit to sign.
    fs::write(client.join("b.txt"), b"two\n").unwrap();
    assert!(metro_in(&client, &["add", "b.txt"]).status.success());
    let local = metro_in(&client, &["commit", "-m", "local change"]);
    assert!(local.status.success(), "{}", stderr(&local));

    // Advance the remote.
    fs::write(remote.join("c.txt"), b"three\n").unwrap();
    assert!(metro_in(&remote, &["add", "c.txt"]).status.success());
    let commit = metro_at(
        &remote,
        &["commit", "-m", "remote change", "--sign", &remote_key],
        &remote_env,
    );
    assert!(commit.status.success(), "{}", stderr(&commit));

    // The incoming head's key is unknown locally: pull rejects it and points
    // at `metro key import`.
    let rejected = metro_at(&client, &["pull"], &client_env);
    assert!(!rejected.status.success());
    assert!(
        stderr(&rejected).contains("metro key import"),
        "{}",
        stderr(&rejected)
    );

    // Import and trust the remote key, then pull with a signature.
    let imported = metro_in(&client, &["key", "import", remote_public.to_str().unwrap()]);
    assert!(imported.status.success(), "{}", stderr(&imported));
    assert_eq!(generated_key(&imported), remote_key);
    let trusted = metro_at(
        &client,
        &["key", "trust", &remote_key, "--owner", "alice"],
        &client_env,
    );
    assert!(trusted.status.success(), "{}", stderr(&trusted));

    let pulled = metro_at(&client, &["pull", "--sign", &client_key], &client_env);
    assert!(pulled.status.success(), "{}", stderr(&pulled));
    assert!(
        stdout(&pulled).contains(&format!("(signed {client_key})")),
        "{}",
        stdout(&pulled)
    );

    let verify = metro_in(&client, &["verify", "--all"]);
    assert!(verify.status.success(), "{}", stderr(&verify));
    assert!(
        stdout(&verify).contains(&format!("signed key {client_key}")),
        "{}",
        stdout(&verify)
    );
    assert!(!stdout(&verify).contains("hint:"), "{}", stdout(&verify));
    let fsck = metro_in(&client, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn verify_reports_unsigned_commits_and_policy() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(
        dir.path().join("policy.toml"),
        b"[policy]\nmode = \"warn\"\nrequire_signature = true\n",
    )
    .unwrap();
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "unsigned"]);

    let verify = metro(&dir, &["verify"]);
    assert!(
        verify.status.success(),
        "warn mode must not fail: {}",
        stderr(&verify)
    );
    assert!(stdout(&verify).contains("warning"), "{}", stdout(&verify));
    assert!(stdout(&verify).contains("unsigned"), "{}", stdout(&verify));

    fs::write(
        dir.path().join("policy.toml"),
        b"[policy]\nmode = \"strict\"\nrequire_signature = true\n",
    )
    .unwrap();
    let strict = metro(&dir, &["verify"]);
    assert!(!strict.status.success(), "strict mode must fail");
    assert!(stdout(&strict).contains("error"), "{}", stdout(&strict));
}

#[test]
fn strict_policy_rejects_unsigned_and_untrusted_commits() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let device_config = home.join("device.toml");
    let envs = [
        ("HOME", home.as_path()),
        ("USERPROFILE", home.as_path()),
        ("METRO_DEVICE_CONFIG", device_config.as_path()),
    ];

    let generated = metro_env(&dir, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let alice = generated_key(&generated);
    let trusted = metro_env(&dir, &["key", "trust", &alice, "--owner", "alice"], &envs);
    assert!(trusted.status.success(), "{}", stderr(&trusted));
    let generated = metro_env(&dir, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let bob = generated_key(&generated);

    // Same policy/owners format as the signing.rs `write_policy` helper.
    fs::write(
        dir.path().join("owners.toml"),
        format!("[owners.alice]\nkey = \"{alice}\"\npaths = [\"src/\"]\n"),
    )
    .unwrap();
    fs::write(
        dir.path().join("policy.toml"),
        b"[policy]\nmode = \"strict\"\nrequire_signature = true\n\n[policy.paths.\"src/\"]\nowners = [\"alice\"]\n",
    )
    .unwrap();

    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "src/a.txt"]);

    // Unsigned commits are refused at exit 1 before anything is recorded.
    let mut command = Command::new(env!("CARGO_BIN_EXE_metro"));
    command
        .args(["commit", "-m", "unsigned"])
        .current_dir(dir.path())
        .env_remove("METRO_SIGNING_KEY");
    for (name, value) in envs {
        command.env(name, value);
    }
    let unsigned = command.output().unwrap();
    assert_eq!(unsigned.status.code(), Some(1), "{}", stderr(&unsigned));
    assert!(
        stderr(&unsigned).contains("policy strict"),
        "{}",
        stderr(&unsigned)
    );
    assert!(
        stderr(&unsigned).contains("not signed"),
        "{}",
        stderr(&unsigned)
    );

    // A known but untrusted signer is refused.
    let untrusted = metro_env(&dir, &["commit", "-m", "bob", "--sign", &bob], &envs);
    assert_eq!(untrusted.status.code(), Some(1), "{}", stderr(&untrusted));
    assert!(
        stderr(&untrusted).contains("not trusted"),
        "{}",
        stderr(&untrusted)
    );

    // A trusted signer who does not own the protected path is refused.
    let trusted_bob = metro_env(&dir, &["key", "trust", &bob, "--owner", "bob"], &envs);
    assert!(trusted_bob.status.success(), "{}", stderr(&trusted_bob));
    let wrong_owner = metro_env(&dir, &["commit", "-m", "bob", "--sign", &bob], &envs);
    assert_eq!(
        wrong_owner.status.code(),
        Some(1),
        "{}",
        stderr(&wrong_owner)
    );
    assert!(
        stderr(&wrong_owner).contains("must be signed by"),
        "{}",
        stderr(&wrong_owner)
    );

    // The trusted owner key commits successfully and verifies cleanly.
    let committed = metro_env(
        &dir,
        &["commit", "-m", "alice change", "--sign", &alice],
        &envs,
    );
    assert!(committed.status.success(), "{}", stderr(&committed));
    assert!(
        stdout(&committed).contains(&format!("(signed {alice})")),
        "{}",
        stdout(&committed)
    );
    let verify = metro(&dir, &["verify"]);
    assert!(verify.status.success(), "{}", stderr(&verify));

    // The strict check also covers `--amend`.
    fs::write(dir.path().join("src/a.txt"), b"two\n").unwrap();
    metro(&dir, &["add", "src/a.txt"]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_metro"));
    command
        .args(["commit", "--amend", "-m", "unsigned amend"])
        .current_dir(dir.path())
        .env_remove("METRO_SIGNING_KEY");
    for (name, value) in envs {
        command.env(name, value);
    }
    let unsigned_amend = command.output().unwrap();
    assert_eq!(
        unsigned_amend.status.code(),
        Some(1),
        "{}",
        stderr(&unsigned_amend)
    );
    let log = metro(&dir, &["log", "--oneline"]);
    assert!(stdout(&log).contains("alice change"), "{}", stdout(&log));
    let amended = metro_env(
        &dir,
        &["commit", "--amend", "-m", "alice amended", "--sign", &alice],
        &envs,
    );
    assert!(amended.status.success(), "{}", stderr(&amended));
    let log = metro(&dir, &["log", "--oneline"]);
    assert!(stdout(&log).contains("alice amended"), "{}", stdout(&log));
}

#[test]
fn gc_dry_run_and_delete() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);

    let output = metro(&dir, &["gc", "--dry-run", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"dry_run\":true"),
        "{}",
        stdout(&output)
    );

    let output = metro(&dir, &["gc"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn gc_sidelines_dry_run_reports_and_deletes_nothing() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub").join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "."]);
    metro(&dir, &["commit", "-m", "first"]);
    let output = metro(&dir, &["line", "sideline", "add", "sub"]);
    assert!(output.status.success(), "{}", stderr(&output));

    // Make one object in the sideline store unreachable. The CLI has no
    // nested-repository entry point, so the fixture uses the core API.
    let nested = metro_core::Repository::open_named(
        dir.path().join("sub"),
        metro_core::sideline::SIDELINE_DIR,
    )
    .unwrap();
    let base = nested.head().unwrap();
    fs::write(dir.path().join("sub").join("b.txt"), b"orphan\n").unwrap();
    nested.add_paths(&["b.txt".to_owned()]).unwrap();
    let orphan = nested.commit("orphan").unwrap();
    nested.reset_hard(&base.to_hex()).unwrap();

    let output = metro(&dir, &["gc", "--sidelines", "--dry-run", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"gc_sidelines\":{\"sidelines\":["), "{body}");
    assert!(body.contains("\"dry_run\":true"), "{body}");
    assert!(body.contains("\"removed\":0"), "{body}");
    assert!(body.contains(&orphan.to_hex()), "{body}");
    assert!(
        nested.store().exists(orphan),
        "gc --sidelines --dry-run deleted an object"
    );

    let output = metro(&dir, &["gc", "--sidelines"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        !nested.store().exists(orphan),
        "gc --sidelines kept an unreachable object"
    );

    for options in [
        vec!["--pack"],
        vec!["--prune-packed"],
        vec!["--compact"],
        vec!["--prune-now"],
        vec!["--grace-days", "3"],
        vec!["--force"],
    ] {
        let mut args = vec!["gc", "--sidelines"];
        args.extend(options.iter().copied());
        let output = metro(&dir, &args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "--sidelines {options:?}: {}",
            stderr(&output)
        );
        let text = stderr(&output);
        assert!(text.contains("--sidelines"), "{text}");
        assert!(text.contains(options[0]), "--sidelines {options:?}: {text}");
    }
}

#[test]
fn gc_defaults_to_report_only_and_prune_now_honours_grace() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    fs::write(dir.path().join("a.txt"), b"two\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "second"]);
    // Stage a file and drop it from the index again: its blob is now
    // unreachable (no commit points at it).
    fs::write(dir.path().join("orphan.txt"), b"orphan\n").unwrap();
    metro(&dir, &["add", "orphan.txt"]);
    let output = metro(&dir, &["reset", "--mixed", "HEAD"]);
    assert!(output.status.success(), "{}", stderr(&output));

    // Default is report-only: nothing deleted, a hint points at --prune-now.
    let output = metro(&dir, &["gc"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("metro gc --prune-now"),
        "{}",
        stdout(&output)
    );

    let output = metro(&dir, &["gc", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"removed\":0"), "{body}");
    assert!(body.contains("\"prune\":false"), "{body}");
    assert!(body.contains("\"loose_unreachable\":1"), "{body}");

    // --prune-now without --force keeps the freshly written object.
    let output = metro(&dir, &["gc", "--prune-now", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"removed\":0"), "{body}");
    assert!(body.contains("\"kept_loose\":1"), "{body}");
    assert!(body.contains("\"prune\":true"), "{body}");

    // --prune-now --force ignores age and removes it.
    let output = metro(&dir, &["gc", "--prune-now", "--force", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"removed_loose\":1"), "{body}");
    assert!(body.contains("\"kept_loose\":0"), "{body}");

    let output = metro(&dir, &["fsck"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = metro(&dir, &["log"]);
    assert!(output.status.success(), "{}", stderr(&output));

    // --force is only meaningful with --prune-now.
    let output = metro(&dir, &["gc", "--force"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
}

#[test]
fn gc_prune_packed_removes_loose_duplicates() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    metro(&dir, &["gc", "--pack"]);

    let output = metro(&dir, &["gc", "--prune-packed", "--dry-run", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"dry_run\":true"),
        "{}",
        stdout(&output)
    );
    assert!(
        stdout(&output).contains("\"removed\":0"),
        "{}",
        stdout(&output)
    );

    let output = metro(&dir, &["gc", "--prune-packed", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"removed\":"), "{body}");
    assert!(!body.contains("\"removed\":0"), "{body}");

    let objects = fs::read_dir(dir.path().join(".metro/objects"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| fs::read_dir(entry.path()).unwrap().count())
        .sum::<usize>();
    assert_eq!(objects, 0, "loose copies should be gone");

    let output = metro(&dir, &["fsck"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = metro(&dir, &["log"]);
    assert!(output.status.success(), "{}", stderr(&output));

    // Safe to repeat.
    let output = metro(&dir, &["gc", "--prune-packed"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("removed 0"), "{}", stdout(&output));
}

#[test]
fn gc_pack_delta_writes_a_v2_pack_and_reads_after_prune() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let mut state = 0x1234_5678_9abc_def0u64;
    let base: Vec<u8> = (0..16 * 1024)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as u8
        })
        .collect();
    let mut changed = base.clone();
    for byte in &mut changed[100..300] {
        *byte ^= 0x5a;
    }
    fs::write(dir.path().join("big.bin"), &base).unwrap();
    metro(&dir, &["add", "big.bin"]);
    metro(&dir, &["commit", "-m", "one"]);
    fs::write(dir.path().join("big.bin"), &changed).unwrap();
    metro(&dir, &["add", "big.bin"]);
    metro(&dir, &["commit", "-m", "two"]);

    let without_pack = metro(&dir, &["gc", "--delta"]);
    assert_eq!(without_pack.status.code(), Some(2));

    let output = metro(&dir, &["gc", "--pack", "--delta", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("\"delta\":true"),
        "{}",
        stdout(&output)
    );

    let prune = metro(&dir, &["gc", "--prune-packed"]);
    assert!(prune.status.success(), "{}", stderr(&prune));
    let status = metro(&dir, &["status", "--short"]);
    assert!(status.status.success(), "{}", stderr(&status));
    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));

    // A second delta pack exists; `gc --compact` must keep v2 instead of
    // silently downgrading to v1.
    fs::write(dir.path().join("other.bin"), &base).unwrap();
    metro(&dir, &["add", "other.bin"]);
    metro(&dir, &["commit", "-m", "three"]);
    let second = metro(&dir, &["gc", "--pack", "--delta", "--json"]);
    assert!(second.status.success(), "{}", stderr(&second));

    let compact = metro(&dir, &["gc", "--compact", "--json"]);
    assert!(compact.status.success(), "{}", stderr(&compact));
    assert!(
        stdout(&compact).contains("\"delta\":true"),
        "{}",
        stdout(&compact)
    );
    let packs: Vec<_> = fs::read_dir(dir.path().join(".metro/packs"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .collect();
    assert_eq!(packs.len(), 1, "{packs:?}");
    let header = fs::read(&packs[0]).unwrap();
    let version = u32::from_le_bytes(header[9..13].try_into().unwrap());
    assert_eq!(version, 2, "compact wrote pack v{version}");
    let fsck = metro(&dir, &["fsck"]);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn gc_rejects_pack_and_prune_packed_together() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    let output = metro(&dir, &["gc", "--pack", "--prune-packed"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("separate runs"),
        "{}",
        stderr(&output)
    );
    let output = metro(&dir, &["gc", "--compact", "--pack"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("separate runs"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn gc_compact_merges_packs_into_one() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);
    metro(&dir, &["gc", "--pack"]);

    fs::write(dir.path().join("b.txt"), b"two\n").unwrap();
    metro(&dir, &["add", "b.txt"]);
    metro(&dir, &["commit", "-m", "second"]);
    metro(&dir, &["gc", "--pack"]);

    let packs = dir.path().join(".metro/packs");
    let count_packs = || {
        fs::read_dir(&packs)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("pack"))
            .count()
    };
    assert_eq!(count_packs(), 2);

    let output = metro(&dir, &["gc", "--compact", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"old_packs\":2"), "{body}");
    assert_eq!(count_packs(), 1);

    let output = metro(&dir, &["fsck"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = metro(&dir, &["log", "--oneline"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("second"), "{}", stdout(&output));

    // No-op with a single pack.
    let output = metro(&dir, &["gc", "--compact"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("nothing to compact"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn gc_pack_publishes_a_pack_and_keeps_loose_objects() {
    let dir = TestDir::new();
    metro(&dir, &["init"]);
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    metro(&dir, &["add", "a.txt"]);
    metro(&dir, &["commit", "-m", "first"]);

    let output = metro(&dir, &["gc", "--pack", "--json"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"packed_objects\":"), "{body}");
    assert!(body.contains("\"dry_run\":false"), "{body}");

    let packs = dir.path().join(".metro/packs");
    let pack_file = fs::read_dir(&packs)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with("pack-") && name.ends_with(".pack"))
        .expect("a pack file is published");
    assert!(packs
        .join(pack_file.trim_end_matches(".pack"))
        .with_extension("idx")
        .is_file());

    // Loose objects are still there after packing.
    let loose = fs::read_dir(dir.path().join(".metro/objects"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .count();
    assert!(loose > 0);

    let output = metro(&dir, &["fsck"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn addon_list_and_run_node_addon() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let dir = TestDir::new();
    let init = metro(&dir, &["init"]);
    assert!(init.status.success(), "{}", stderr(&init));
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let device_config = home.join("device.toml");
    let envs = [
        ("HOME", home.as_path()),
        ("USERPROFILE", home.as_path()),
        ("METRO_DEVICE_CONFIG", device_config.as_path()),
    ];
    let generated = metro_env(&dir, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let text = stdout(&generated);
    let id = text
        .lines()
        .next()
        .unwrap()
        .trim()
        .strip_prefix("key ")
        .unwrap()
        .to_owned();
    assert!(
        metro_env(&dir, &["key", "trust", &id, "--owner", "alice"], &envs)
            .status
            .success()
    );

    fs::write(dir.path().join("tracked.txt"), b"head\n").unwrap();
    assert!(metro(&dir, &["add", "tracked.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "base"]).status.success());

    let source = dir.path().join("smoke");
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(
        source.join("metro.toml"),
        "manifest = 1\n[package]\nname = \"smoke-addon\"\nversion = \"1.0.0\"\n[addon]\napi = 1\nruntime = \"node\"\npermissions = [\"repo.read\"]\n[addon.entry]\nany = \"bin/addon.js\"\n",
    )
    .unwrap();
    fs::write(
        source.join("bin/addon.js"),
        r#"
const readline = require("node:readline");
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
process.stderr.write("diagnostic\n");
rl.on("line", (line) => {
  if (line === "") return;
  const message = JSON.parse(line);
  if (message.type === "request" && message.method === "addon.run") {
    send({ type: "notification", method: "addon.progress", params: { phase: "started" } });
    send({ type: "request", id: "a-1", method: "repo.head", params: {} });
    return;
  }
  if (message.type === "response" && message.id === "a-1") {
    send({ type: "response", id: "m-1", result: { ok: true, head: message.result.head, line: message.result.line } });
    return;
  }
  if (message.type === "notification" && message.method === "addon.shutdown") {
    process.exit(0);
  }
});
"#,
    )
    .unwrap();

    let archive = dir.path().join("smoke.maps");
    let built = metro_env(
        &dir,
        &[
            "addon",
            "build",
            "smoke",
            "--key",
            &id,
            "--out",
            archive.to_str().unwrap(),
        ],
        &envs,
    );
    assert!(built.status.success(), "{}", stderr(&built));

    let direct = metro_env(
        &dir,
        &["addon", "run", archive.to_str().unwrap(), "--json"],
        &envs,
    );
    assert!(direct.status.success(), "{}", stderr(&direct));
    assert!(
        stdout(&direct).contains("\"ok\":true"),
        "{}",
        stdout(&direct)
    );

    // Without an install, `addon run` must fall back to the verified cache.
    let cached = metro_env(
        &dir,
        &["addon", "cache", "load", archive.to_str().unwrap()],
        &envs,
    );
    assert!(cached.status.success(), "{}", stderr(&cached));
    let cached_run = metro_env(&dir, &["addon", "run", "smoke-addon", "--json"], &envs);
    assert!(cached_run.status.success(), "{}", stderr(&cached_run));
    assert!(
        stdout(&cached_run).contains("\"ok\":true"),
        "{}",
        stdout(&cached_run)
    );

    let installed = metro_env(
        &dir,
        &["addon", "install", archive.to_str().unwrap()],
        &envs,
    );
    assert!(installed.status.success(), "{}", stderr(&installed));

    let listed = metro(&dir, &["addon", "list", "--json"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    let body = stdout(&listed);
    assert!(body.contains("\"name\":\"smoke-addon\""), "{body}");
    assert!(body.contains("\"api\":1"), "{body}");

    let ran = metro_env(&dir, &["addon", "run", "smoke-addon", "--json"], &envs);
    assert!(ran.status.success(), "{}", stderr(&ran));
    let body = stdout(&ran);
    assert!(body.contains("\"ok\":true"), "{body}");
    assert!(body.contains("\"head\":\"b3:"), "{body}");
    assert!(body.contains("\"line\":\"central\""), "{body}");
    assert!(!body.contains("diagnostic"), "{body}");

    let unknown = metro(&dir, &["addon", "run", "nope"]);
    assert!(!unknown.status.success());
    let data = metro(&dir, &["addon", "list"]);
    assert!(data.status.success());
}

#[test]
fn config_get_and_set_durability_mode() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());

    let plain = metro(&dir, &["config", "get", "durability.mode"]);
    assert!(plain.status.success(), "{}", stderr(&plain));
    assert_eq!(stdout(&plain).trim(), "critical");

    let json = metro(&dir, &["config", "get", "durability.mode", "--json"]);
    assert!(json.status.success(), "{}", stderr(&json));
    assert_eq!(
        stdout(&json).trim(),
        "{\"key\":\"durability.mode\",\"value\":\"critical\"}"
    );

    // unsafe needs an explicit --yes and must not write on refusal.
    let refused = metro(&dir, &["config", "set", "durability.mode", "unsafe"]);
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert!(
        stderr(&refused).contains("requires --yes"),
        "{}",
        stderr(&refused)
    );
    let still = metro(&dir, &["config", "get", "durability.mode"]);
    assert_eq!(stdout(&still).trim(), "critical");

    let unsafe_set = metro(
        &dir,
        &["config", "set", "durability.mode", "unsafe", "--yes"],
    );
    assert!(unsafe_set.status.success(), "{}", stderr(&unsafe_set));
    assert!(
        stderr(&unsafe_set).contains("warning: durability.mode=unsafe"),
        "{}",
        stderr(&unsafe_set)
    );
    let mode = metro(&dir, &["config", "get", "durability.mode"]);
    assert_eq!(stdout(&mode).trim(), "unsafe");
    let status = metro(&dir, &["status", "--json"]);
    assert!(
        stdout(&status).contains("\"durability\":\"unsafe\""),
        "{}",
        stdout(&status)
    );

    // critical is immediate and needs no --yes.
    let critical_set = metro(&dir, &["config", "set", "durability.mode", "critical"]);
    assert!(critical_set.status.success(), "{}", stderr(&critical_set));
    assert!(!stderr(&critical_set).contains("warning: durability.mode=unsafe"));
    let mode = metro(&dir, &["config", "get", "durability.mode", "--json"]);
    assert_eq!(
        stdout(&mode).trim(),
        "{\"key\":\"durability.mode\",\"value\":\"critical\"}"
    );

    // Invalid invocations are usage errors and leave the config untouched.
    for args in [
        vec!["config", "get", "core.max_object_size"],
        vec!["config", "get"],
        vec!["config", "get", "durability.mode", "extra"],
        vec!["config", "set", "durability.mode"],
        vec!["config", "set", "durability.mode", "fast"],
        vec!["config", "set", "core.max_object_size", "1"],
        vec![
            "config",
            "set",
            "durability.mode",
            "unsafe",
            "extra",
            "--yes",
        ],
        vec!["config", "set", "durability.mode", "critical", "--bogus"],
    ] {
        let output = metro(&dir, &args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "args={args:?} stderr={}",
            stderr(&output)
        );
        let mode = metro(&dir, &["config", "get", "durability.mode"]);
        assert_eq!(stdout(&mode).trim(), "critical", "args={args:?}");
    }
}

#[test]
fn addon_v2_repo_apply_and_rollback() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let envs = [("HOME", home.as_path()), ("USERPROFILE", home.as_path())];
    let generated = metro_env(&dir, &["key", "generate"], &envs);
    let id = stdout(&generated)
        .lines()
        .next()
        .unwrap()
        .trim()
        .strip_prefix("key ")
        .unwrap()
        .to_owned();
    assert!(
        metro_env(&dir, &["key", "trust", &id, "--owner", "alice"], &envs)
            .status
            .success()
    );
    fs::write(dir.path().join("base.txt"), b"base\n").unwrap();
    assert!(metro(&dir, &["add", "base.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "base"]).status.success());

    let source = dir.path().join("apply-addon");
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(
        source.join("metro.toml"),
        "manifest = 2\n[package]\nname = \"apply-addon\"\nversion = \"1.0.0\"\n[package.compat]\nmetro = \">=0.1.0,<2.0.0\"\n[addon]\napi = 2\nruntime = \"node\"\n[addon.capabilities]\nallow = [\"worktree.write\", \"repo.stage\"]\n[addon.entry]\nany = \"bin/addon.js\"\n",
    )
    .unwrap();
    fs::write(
        source.join("bin/addon.js"),
        r#"
const fs = require("node:fs");
const readline = require("node:readline");
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
rl.on("line", (line) => {
  if (line === "") return;
  const message = JSON.parse(line);
  if (message.type === "request" && message.method === "addon.run") {
    send({ type: "notification", method: "addon.progress", params: { phase: "started" } });
    fs.writeFileSync(process.env.METRO_ADDON_STAGING + "/new.txt", "hello\n");
    send({ type: "request", id: "a-1", method: "repo.apply", params: {
      changes: [{ op: "put", path: "new.txt", staging: "new.txt" }],
      stage: true,
    } });
    return;
  }
  if (message.type === "response" && message.id === "a-1") {
    send({ type: "response", id: "m-1", result: {
      ok: true,
      txid: message.result.txid,
      changed: message.result.changed,
      staged: message.result.staged,
    } });
    return;
  }
  if (message.type === "error" && message.id === "a-1") {
    send({ type: "error", id: "m-1", error: message.error });
    return;
  }
  if (message.type === "notification" && message.method === "addon.shutdown") process.exit(0);
});
"#,
    )
    .unwrap();
    let archive = dir.path().join("apply-addon.maps");
    assert!(metro_env(
        &dir,
        &[
            "addon",
            "build",
            "apply-addon",
            "--key",
            &id,
            "--out",
            archive.to_str().unwrap()
        ],
        &envs
    )
    .status
    .success());
    assert!(
        metro_env(
            &dir,
            &[
                "addon",
                "install",
                archive.to_str().unwrap(),
                "--grant",
                "worktree.write,repo.stage"
            ],
            &envs
        )
        .status
        .success(),
        "install failed"
    );

    let ran = metro_env(&dir, &["addon", "run", "apply-addon", "--json"], &envs);
    assert!(ran.status.success(), "{}", stderr(&ran));
    let body = stdout(&ran);
    assert!(body.contains("\"ok\":true"), "{body}");
    assert_eq!(
        fs::read_to_string(dir.path().join("new.txt")).unwrap(),
        "hello\n"
    );
    let status = stdout(&metro(&dir, &["status", "--json"]));
    assert!(status.contains("\"path\":\"new.txt\""), "{status}");
    assert!(status.contains("\"status\":\"added\""), "{status}");
    let txid = body
        .split("\"txid\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap()
        .to_owned();

    let rolled = metro(&dir, &["addon", "apply", "--rollback", &txid]);
    assert!(rolled.status.success(), "{}", stderr(&rolled));
    assert!(!dir.path().join("new.txt").exists());
}

#[test]
fn addon_v2_capabilities_require_a_matching_grant() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let envs = [("HOME", home.as_path()), ("USERPROFILE", home.as_path())];
    let generated = metro_env(&dir, &["key", "generate"], &envs);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let text = stdout(&generated);
    let id = text
        .lines()
        .next()
        .unwrap()
        .trim()
        .strip_prefix("key ")
        .unwrap()
        .to_owned();
    assert!(
        metro_env(&dir, &["key", "trust", &id, "--owner", "alice"], &envs)
            .status
            .success()
    );
    fs::write(dir.path().join("a.txt"), b"head\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "base"]).status.success());

    let source = dir.path().join("cap-addon");
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(
        source.join("metro.toml"),
        "manifest = 2\n[package]\nname = \"cap-addon\"\nversion = \"1.0.0\"\n[package.compat]\nmetro = \">=0.1.0,<2.0.0\"\n[addon]\napi = 2\nruntime = \"node\"\n[addon.capabilities]\nallow = [\"worktree.write\", \"repo.stage\"]\n[addon.entry]\nany = \"bin/addon.js\"\n",
    )
    .unwrap();
    fs::write(
        source.join("bin/addon.js"),
        r#"
const readline = require("node:readline");
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
rl.on("line", (line) => {
  if (line === "") return;
  const message = JSON.parse(line);
  if (message.type === "request" && message.method === "addon.run") {
    send({ type: "notification", method: "addon.progress", params: { phase: "started" } });
    send({ type: "request", id: "a-1", method: "repo.head", params: {} });
    return;
  }
  if (message.type === "response" && message.id === "a-1") {
    send({ type: "response", id: "m-1", result: {
      ok: true,
      api: process.env.METRO_ADDON_API,
      caps: process.env.METRO_ADDON_CAPABILITIES || "",
      staging: Boolean(process.env.METRO_ADDON_STAGING),
      head: message.result.head,
    } });
    return;
  }
  if (message.type === "notification" && message.method === "addon.shutdown") process.exit(0);
});
"#,
    )
    .unwrap();
    let archive = dir.path().join("cap-addon.maps");
    let built = metro_env(
        &dir,
        &[
            "addon",
            "build",
            "cap-addon",
            "--key",
            &id,
            "--out",
            archive.to_str().unwrap(),
        ],
        &envs,
    );
    assert!(built.status.success(), "{}", stderr(&built));

    // Capabilities without an explicit grant decision are refused non-interactively.
    let undecided = metro_env(
        &dir,
        &["addon", "install", archive.to_str().unwrap()],
        &envs,
    );
    assert!(!undecided.status.success());
    assert!(
        stderr(&undecided).contains("--grant"),
        "{}",
        stderr(&undecided)
    );

    let installed = metro_env(
        &dir,
        &["addon", "install", archive.to_str().unwrap(), "--no-grant"],
        &envs,
    );
    assert!(installed.status.success(), "{}", stderr(&installed));
    let listed = metro_env(&dir, &["addon", "list", "--json"], &envs);
    let body = stdout(&listed);
    assert!(body.contains("\"grant_state\":\"none\""), "{body}");
    assert!(
        body.contains("\"capabilities_requested\":[\"worktree.write\",\"repo.stage\"]"),
        "{body}"
    );

    let refused = metro_env(&dir, &["addon", "run", "cap-addon"], &envs);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("no grant"),
        "{}",
        stderr(&refused)
    );

    let bad_grant = metro_env(
        &dir,
        &[
            "addon",
            "grant",
            "cap-addon",
            "--capabilities",
            "repo.commit",
        ],
        &envs,
    );
    assert!(!bad_grant.status.success());

    let granted = metro_env(
        &dir,
        &[
            "addon",
            "grant",
            "cap-addon",
            "--capabilities",
            "worktree.write,repo.stage",
        ],
        &envs,
    );
    assert!(granted.status.success(), "{}", stderr(&granted));
    let listed = metro_env(&dir, &["addon", "list", "--json"], &envs);
    assert!(
        stdout(&listed).contains("\"grant_state\":\"granted\""),
        "{}",
        stdout(&listed)
    );

    let ran = metro_env(&dir, &["addon", "run", "cap-addon", "--json"], &envs);
    assert!(ran.status.success(), "{}", stderr(&ran));
    let body = stdout(&ran);
    assert!(body.contains("\"api\":\"2\""), "{body}");
    assert!(
        body.contains("\"caps\":\"worktree.write,repo.stage\""),
        "{body}"
    );
    assert!(body.contains("\"staging\":true"), "{body}");
    assert!(body.contains("\"head\":\"b3:"), "{body}");

    assert!(metro_env(
        &dir,
        &[
            "addon",
            "revoke",
            "cap-addon",
            "--capability",
            "worktree.write"
        ],
        &envs
    )
    .status
    .success());
    let ran = metro_env(&dir, &["addon", "run", "cap-addon", "--json"], &envs);
    assert!(ran.status.success(), "{}", stderr(&ran));
    assert!(
        stdout(&ran).contains("\"caps\":\"repo.stage\""),
        "{}",
        stdout(&ran)
    );

    assert!(metro_env(&dir, &["addon", "revoke", "cap-addon"], &envs)
        .status
        .success());
    let revoked = metro_env(&dir, &["addon", "run", "cap-addon"], &envs);
    assert!(!revoked.status.success());
    assert!(stderr(&revoked).contains("revoked"), "{}", stderr(&revoked));
}

#[test]
fn log_accepts_parent_revisions_and_ranges() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    for (path, contents, message) in [
        ("a.txt", "one\n", "first"),
        ("a.txt", "two\n", "second"),
        ("a.txt", "three\n", "third"),
    ] {
        fs::write(dir.path().join(path), contents.as_bytes()).unwrap();
        assert!(metro(&dir, &["add", path]).status.success());
        let commit = metro(&dir, &["commit", "-m", message]);
        assert!(commit.status.success(), "{}", stderr(&commit));
    }

    let log = metro(&dir, &["log", "--oneline"]);
    assert!(log.status.success(), "{}", stderr(&log));
    let text = stdout(&log);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    let first = lines[2].split_whitespace().next().unwrap().to_owned();

    let parent = metro(&dir, &["log", "--oneline", "HEAD~1"]);
    assert!(parent.status.success(), "{}", stderr(&parent));
    let text = stdout(&parent);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].ends_with("second"), "{text}");
    assert!(lines[1].ends_with("first"), "{text}");

    let carets = metro(&dir, &["log", "--oneline", "-n", "1", "HEAD^"]);
    assert!(carets.status.success(), "{}", stderr(&carets));
    assert!(stdout(&carets).contains("second"), "{}", stdout(&carets));

    let root = metro(&dir, &["log", "--oneline", "HEAD~2"]);
    assert!(root.status.success(), "{}", stderr(&root));
    assert_eq!(stdout(&root).lines().count(), 1, "{}", stdout(&root));
    assert!(stdout(&root).contains("first"), "{}", stdout(&root));

    let range = metro(&dir, &["log", "--oneline", &format!("{first}..HEAD")]);
    assert!(range.status.success(), "{}", stderr(&range));
    let text = stdout(&range);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].ends_with("third"), "{text}");
    assert!(lines[1].ends_with("second"), "{text}");

    let limited = metro(
        &dir,
        &["log", "--oneline", "-n", "1", &format!("{first}..HEAD")],
    );
    assert!(limited.status.success(), "{}", stderr(&limited));
    assert_eq!(stdout(&limited).lines().count(), 1, "{}", stdout(&limited));
    assert!(stdout(&limited).contains("third"), "{}", stdout(&limited));

    let show = metro(&dir, &["show", "HEAD~1"]);
    assert!(show.status.success(), "{}", stderr(&show));
    assert!(stdout(&show).contains("second"), "{}", stdout(&show));

    let diff = metro(&dir, &["diff", &format!("{first}..HEAD")]);
    assert!(diff.status.success(), "{}", stderr(&diff));
    let text = stdout(&diff);
    assert!(text.contains("-one"), "{text}");
    assert!(text.contains("+three"), "{text}");

    let missing = metro(&dir, &["log", "--oneline", "HEAD~9"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("revision not found"),
        "{}",
        stderr(&missing)
    );
    assert!(stderr(&missing).contains("HEAD~9"), "{}", stderr(&missing));
}

#[test]
fn commit_amend_replaces_head_without_growing_history() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "first"]).status.success());
    fs::write(dir.path().join("a.txt"), b"two\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "second"]).status.success());

    fs::write(dir.path().join("b.txt"), b"staged\n").unwrap();
    assert!(metro(&dir, &["add", "b.txt"]).status.success());

    let amended = metro(&dir, &["commit", "--amend", "-m", "second amended"]);
    assert!(amended.status.success(), "{}", stderr(&amended));
    assert!(
        stdout(&amended).contains("second amended"),
        "{}",
        stdout(&amended)
    );

    let log = metro(&dir, &["log", "--oneline"]);
    assert!(log.status.success(), "{}", stderr(&log));
    let text = stdout(&log);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].ends_with("second amended"), "{text}");
    assert!(lines[1].ends_with("first"), "{text}");

    // The amended commit's tree is the staged index: b.txt is committed and
    // the worktree/index/HEAD agree.
    let status = metro(&dir, &["status", "--short"]);
    assert!(status.status.success(), "{}", stderr(&status));
    assert!(stdout(&status).trim().is_empty(), "{}", stdout(&status));
    let show = metro(&dir, &["show", "HEAD"]);
    assert!(show.status.success(), "{}", stderr(&show));
    assert!(
        stdout(&show).contains("second amended"),
        "{}",
        stdout(&show)
    );
}

#[test]
fn commit_amend_refuses_an_unborn_head() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    let output = metro(&dir, &["commit", "--amend", "-m", "nothing"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("head is unborn"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn diff_staged_compares_the_index_with_a_revision() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "first"]).status.success());
    assert!(metro(&dir, &["tag", "v1"]).status.success());
    fs::write(dir.path().join("a.txt"), b"two\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());
    assert!(metro(&dir, &["commit", "-m", "second"]).status.success());
    // Stage a third version without committing it.
    fs::write(dir.path().join("a.txt"), b"three\n").unwrap();
    assert!(metro(&dir, &["add", "a.txt"]).status.success());

    let head = metro(&dir, &["diff", "--staged"]);
    assert!(head.status.success(), "{}", stderr(&head));
    let text = stdout(&head);
    assert!(text.contains("--- HEAD/a.txt"), "{text}");
    assert!(text.contains("-two"), "{text}");
    assert!(text.contains("+three"), "{text}");

    let tagged = metro(&dir, &["diff", "--staged", "v1"]);
    assert!(tagged.status.success(), "{}", stderr(&tagged));
    let text = stdout(&tagged);
    assert!(text.contains("--- v1/a.txt"), "{text}");
    assert!(text.contains("-one"), "{text}");
    assert!(text.contains("+three"), "{text}");
    assert!(
        !text.contains("-two"),
        "staged diff must compare the index with v1, not HEAD: {text}"
    );

    let bad = metro(&dir, &["diff", "--staged", "v1", "HEAD"]);
    assert_eq!(bad.status.code(), Some(2), "{}", stderr(&bad));
    let text = stderr(&bad);
    assert!(text.contains("--staged"), "{text}");
    assert!(text.contains("two revisions"), "{text}");
}

#[test]
fn diff_hides_untracked_and_ignored_files_by_default() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    fs::write(dir.path().join("tracked.txt"), b"one\n").unwrap();
    assert!(metro(&dir, &["add", "."]).status.success());
    assert!(metro(&dir, &["commit", "-m", "first"]).status.success());

    fs::write(dir.path().join(".gitignore"), b"*.log\n").unwrap();
    fs::write(dir.path().join("debug.log"), b"ignored\n").unwrap();
    fs::write(dir.path().join("new.txt"), b"new\n").unwrap();
    fs::write(dir.path().join("tracked.txt"), b"two\n").unwrap();

    let output = metro(&dir, &["diff"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("-one"), "{text}");
    assert!(text.contains("+two"), "{text}");
    assert!(!text.contains("new.txt"), "{text}");
    assert!(!text.contains("debug.log"), "{text}");

    let output = metro(&dir, &["diff", "--all"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("-one"), "{text}");
    assert!(text.contains("worktree/new.txt"), "{text}");
    assert!(text.contains("worktree/debug.log"), "{text}");
    assert!(text.contains("+new"), "{text}");
    assert!(text.contains("+ignored"), "{text}");
}

#[test]
fn checkout_prints_head_hint_but_json_does_not() {
    let dir = TestDir::new();
    assert!(metro(&dir, &["init"]).status.success());
    fs::write(dir.path().join("a.txt"), b"one\n").unwrap();
    assert!(metro(&dir, &["add", "."]).status.success());
    assert!(metro(&dir, &["commit", "-m", "first"]).status.success());
    fs::write(dir.path().join("a.txt"), b"two\n").unwrap();
    assert!(metro(&dir, &["add", "."]).status.success());
    assert!(metro(&dir, &["commit", "-m", "second"]).status.success());

    let output = metro(&dir, &["log", "--oneline"]);
    let first = stdout(&output)
        .lines()
        .nth(1)
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_owned();

    let output = metro(&dir, &["checkout", &first]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("note: HEAD is unchanged"), "{text}");
    assert!(text.contains("metro checkout HEAD"), "{text}");

    // Checkout updates the index, so returning to HEAD needs --force here.
    let output = metro(&dir, &["checkout", "--force", "HEAD"]);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = metro(&dir, &["--json", "checkout", &first]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("\"checkout\""), "{text}");
    assert!(!text.contains("note:"), "{text}");
}
