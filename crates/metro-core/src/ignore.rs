//! Repository ignore rules (`.gitignore`, `.metroignore` and the
//! branchline-only `.metrobranch-ignore`).
//!
//! All files are read from every directory. Patterns use the subset of
//! gitignore syntax implemented by [`glob`] plus the gitignore conventions
//! described in `docs/SPEC.md` §8.3:
//!
//! - `#` comments and blank lines
//! - `!` negation (the last matching pattern wins)
//! - a trailing `/` matches directories only
//! - a leading `/` anchors the pattern to the directory holding the file
//! - a pattern without `/` matches a file or directory name at any depth
//! - `*`, `?`, `**`, and `[]` globs
//!
//! `.metroignore` is evaluated after `.gitignore` in the same directory, so it
//! can override `.gitignore`. Deeper files override shallower ones.
//!
//! `.metrobranch-ignore` is only loaded at the root of a branchline checkout
//! (a directory holding `.metro_branchline/branchline.toml`) and is evaluated
//! last at that level, so a branchline can override its own `.metroignore`
//! without affecting central or another branchline.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use glob::{MatchOptions, Pattern};

use crate::branchline::{BRANCHLINE_CONFIG, BRANCHLINE_DIR};
use crate::error::CoreError;

fn match_options() -> MatchOptions {
    MatchOptions {
        // Windows and macOS default to case-insensitive paths, matching
        // Git's `core.ignoreCase` default there.
        case_sensitive: !cfg!(any(windows, target_os = "macos")),
        require_literal_separator: true,
        require_literal_leading_dot: false,
    }
}
#[derive(Clone, Debug, Default)]
pub struct IgnoreRules {
    levels: BTreeMap<String, DirRules>,
    loaded: HashSet<String>,
}

#[derive(Clone, Debug, Default)]
struct DirRules {
    rules: Vec<Rule>,
}

#[derive(Clone, Debug)]
struct Rule {
    pattern: Pattern,
    negated: bool,
    dir_only: bool,
    /// `true` when the pattern contains `/` or was anchored with a leading
    /// `/`; `false` for a bare name matched at any depth.
    path_relative: bool,
}

impl IgnoreRules {
    /// Load `.gitignore`, `.metroignore` (and, at a branchline root,
    /// `.metrobranch-ignore`) from `root/dir`.
    ///
    /// `dir` is a `/`-separated path relative to `root` (`""` for the root).
    pub fn load_level(&mut self, root: &Path, dir: &str) -> Result<(), CoreError> {
        if !self.loaded.insert(dir.to_owned()) {
            return Ok(());
        }
        let mut parsed = Vec::new();
        for name in [".gitignore", ".metroignore"] {
            let path = if dir.is_empty() {
                root.join(name)
            } else {
                root.join(dir).join(name)
            };
            if !path.is_file() {
                continue;
            }
            let text = fs::read_to_string(&path)
                .map_err(|error| CoreError::Ignore(format!("{}: {error}", path.display())))?;
            parse_rules(&text, &path, &mut parsed)?;
        }
        // `.metrobranch-ignore` belongs to the branchline checkout root only.
        // Parse it last so it can negate `.metroignore` entries from the same
        // directory (highest precedence at the branchline level).
        if dir.is_empty() {
            let marker = root.join(BRANCHLINE_DIR).join(BRANCHLINE_CONFIG);
            if marker.is_file() {
                let path = root.join(".metrobranch-ignore");
                if path.is_file() {
                    let text = fs::read_to_string(&path).map_err(|error| {
                        CoreError::Ignore(format!("{}: {error}", path.display()))
                    })?;
                    parse_rules(&text, &path, &mut parsed)?;
                }
            }
        }
        if !parsed.is_empty() {
            self.levels
                .insert(dir.to_owned(), DirRules { rules: parsed });
        }
        Ok(())
    }

    /// Whether `path` (relative to the repository root) is ignored.
    ///
    /// `is_dir` must describe the path itself. Parent directories are always
    /// considered, so a file below an ignored directory is ignored too.
    pub fn is_ignored(&self, path: &str, is_dir: bool) -> bool {
        let mut dir = parent_dir(path).to_owned();
        loop {
            if let Some(level) = self.levels.get(&dir) {
                let relative = if dir.is_empty() {
                    path
                } else {
                    // `dir` is a prefix ending before a `/`.
                    &path[dir.len() + 1..]
                };
                if let Some(decision) = level.decision(relative, is_dir) {
                    return decision;
                }
            }
            if dir.is_empty() {
                return false;
            }
            dir = parent_dir(&dir).to_owned();
        }
    }
}

impl DirRules {
    fn decision(&self, relative: &str, is_dir: bool) -> Option<bool> {
        let mut decision = None;
        for rule in &self.rules {
            if rule.matches(relative, is_dir) {
                decision = Some(!rule.negated);
            }
        }
        decision
    }
}

impl Rule {
    fn matches(&self, relative: &str, is_dir: bool) -> bool {
        let candidates: Vec<(&str, bool)> = if self.path_relative {
            path_prefixes(relative, is_dir)
        } else {
            basename_candidates(relative, is_dir)
        };
        candidates.into_iter().any(|(candidate, candidate_is_dir)| {
            (!self.dir_only || candidate_is_dir)
                && self.pattern.matches_with(candidate, match_options())
        })
    }
}

fn parse_rules(text: &str, source: &Path, out: &mut Vec<Rule>) -> Result<(), CoreError> {
    for (index, raw) in text.lines().enumerate() {
        let mut line = raw.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        line = line.strip_prefix(r"\#").unwrap_or(line);

        let mut negated = false;
        if let Some(rest) = line.strip_prefix('!') {
            negated = true;
            line = rest;
        } else if let Some(rest) = line.strip_prefix(r"\!") {
            line = rest;
        }

        let mut dir_only = false;
        if line.ends_with('/') {
            dir_only = true;
            line = line.trim_end_matches('/');
        }
        let anchored = line.starts_with('/');
        if anchored {
            line = &line[1..];
        }
        if line.is_empty() {
            continue;
        }
        let path_relative = anchored || line.contains('/');
        let pattern = Pattern::new(line).map_err(|error| {
            CoreError::Ignore(format!(
                "{}:{}: invalid pattern: {error}",
                source.display(),
                index + 1
            ))
        })?;
        out.push(Rule {
            pattern,
            negated,
            dir_only,
            path_relative,
        });
    }
    Ok(())
}

fn parent_dir(path: &str) -> &str {
    path.rfind('/').map_or("", |index| &path[..index])
}

/// `relative` and each directory prefix, marked as a directory.
fn path_prefixes(path: &str, is_dir: bool) -> Vec<(&str, bool)> {
    let mut prefixes = Vec::new();
    for (index, byte) in path.bytes().enumerate() {
        if byte == b'/' {
            prefixes.push((&path[..index], true));
        }
    }
    prefixes.push((path, is_dir));
    prefixes
}

/// The basename of `path` and of every parent directory.
fn basename_candidates(path: &str, is_dir: bool) -> Vec<(&str, bool)> {
    path_prefixes(path, is_dir)
        .into_iter()
        .map(|(candidate, candidate_is_dir)| {
            let name = candidate
                .rfind('/')
                .map_or(candidate, |index| &candidate[index + 1..]);
            (name, candidate_is_dir)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules_from(root: &Path, text: &str) -> (IgnoreRules, std::path::PathBuf) {
        let dir = root.join("ignore-test");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(".gitignore");
        fs::write(&file, text).unwrap();
        let mut rules = IgnoreRules::default();
        rules.load_level(root, "ignore-test").unwrap();
        (rules, dir)
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "metro-ignore-{tag}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn matches_names_directories_and_negation() {
        let root = temp_root("basic");
        let (rules, _) = rules_from(
            &root,
            "# comment\ntarget/\n*.log\n!keep.log\n/build/out\n**/tmp/*.bin\n",
        );
        assert!(rules.is_ignored("ignore-test/target", true));
        assert!(rules.is_ignored("ignore-test/target/x", false));
        assert!(rules.is_ignored("ignore-test/a/debug.log", false));
        assert!(!rules.is_ignored("ignore-test/a/keep.log", false));
        assert!(rules.is_ignored("ignore-test/build/out", true));
        assert!(!rules.is_ignored("ignore-test/a/build/out", true));
        assert!(rules.is_ignored("ignore-test/a/tmp/x.bin", false));
        assert!(!rules.is_ignored("ignore-test/a/b.txt", false));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deeper_rules_override_shallower_ones() {
        let root = temp_root("nested");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        fs::write(root.join("sub/.metroignore"), "!important.log\n").unwrap();
        let mut rules = IgnoreRules::default();
        rules.load_level(&root, "").unwrap();
        rules.load_level(&root, "sub").unwrap();
        assert!(rules.is_ignored("debug.log", false));
        assert!(!rules.is_ignored("sub/important.log", false));
        assert!(rules.is_ignored("sub/debug.log", false));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metroignore_overrides_gitignore_in_the_same_directory() {
        let root = temp_root("precedence");
        let dir = root.join("repo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        fs::write(dir.join(".metroignore"), "!keep.log\n").unwrap();
        let mut rules = IgnoreRules::default();
        rules.load_level(&root, "repo").unwrap();
        assert!(rules.is_ignored("repo/a.log", false));
        assert!(!rules.is_ignored("repo/keep.log", false));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metrobranch_ignore_applies_only_at_a_branchline_root() {
        let root = temp_root("branchignore");
        let branch = root.join("branch");
        fs::create_dir_all(branch.join(".metro_branchline")).unwrap();
        fs::write(
            branch.join(".metro_branchline/branchline.toml"),
            b"repo = \"../..\"\nline_id = \"00\"\nname = \"feat\"\n",
        )
        .unwrap();
        fs::write(branch.join(".metroignore"), "*.log\n").unwrap();
        fs::write(branch.join(".metrobranch-ignore"), "!keep.log\n").unwrap();

        let mut rules = IgnoreRules::default();
        rules.load_level(&branch, "").unwrap();
        assert!(rules.is_ignored("debug.log", false));
        assert!(!rules.is_ignored("keep.log", false));

        // A plain repository ignores the branchline-only file.
        let plain = root.join("plain");
        fs::create_dir_all(&plain).unwrap();
        fs::write(plain.join(".metroignore"), "*.log\n").unwrap();
        fs::write(plain.join(".metrobranch-ignore"), "!keep.log\n").unwrap();
        let mut plain_rules = IgnoreRules::default();
        plain_rules.load_level(&plain, "").unwrap();
        assert!(plain_rules.is_ignored("keep.log", false));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metrobranch_ignore_is_not_loaded_below_the_branchline_root() {
        let root = temp_root("branchignore-nested");
        let branch = root.join("branch");
        fs::create_dir_all(branch.join(".metro_branchline")).unwrap();
        fs::write(
            branch.join(".metro_branchline/branchline.toml"),
            b"repo = \"../..\"\nline_id = \"00\"\nname = \"feat\"\n",
        )
        .unwrap();
        fs::create_dir_all(branch.join("sub")).unwrap();
        fs::write(branch.join("sub/.metrobranch-ignore"), "*.tmp\n").unwrap();

        let mut rules = IgnoreRules::default();
        rules.load_level(&branch, "").unwrap();
        rules.load_level(&branch, "sub").unwrap();
        assert!(!rules.is_ignored("sub/a.tmp", false));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn double_star_matches_zero_or_more_directories() {
        let root = temp_root("doublestar");
        let dir = root.join("repo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".gitignore"), "**/*.tmp\ngenerated/**\n").unwrap();
        let mut rules = IgnoreRules::default();
        rules.load_level(&root, "repo").unwrap();
        assert!(rules.is_ignored("repo/a.tmp", false));
        assert!(rules.is_ignored("repo/deep/a.tmp", false));
        assert!(rules.is_ignored("repo/generated/a.rs", false));
        assert!(!rules.is_ignored("repo/generated", true));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_invalid_patterns() {
        let root = temp_root("invalid");
        let dir = root.join("repo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".gitignore"), "[unterminated\n").unwrap();
        let mut rules = IgnoreRules::default();
        assert!(matches!(
            rules.load_level(&root, "repo"),
            Err(CoreError::Ignore(_))
        ));
        fs::remove_dir_all(root).unwrap();
    }
}
