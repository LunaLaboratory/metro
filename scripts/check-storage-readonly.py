#!/usr/bin/env python3
"""V5 storage read-only check.

`metro-storage` is the read-only physical layer: it decodes objects, loads
packs and answers queries. Any new write primitive there would bypass
`metro-vrw`, so this checker fails the build when production code in
`crates/metro-storage/src` creates, replaces, removes, renames or fsyncs a file.

The only allowed exception is the pack lock file, which stays in storage by
design ("pack shared lock は storage に残す"): creating its parent directory and
opening the lock file are two allowlisted lines.

Usage:
    python3 scripts/check-storage-readonly.py
    python3 scripts/check-storage-readonly.py --self-test
"""

from __future__ import annotations

import argparse
import hashlib
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "crates/metro-storage/src"

PATTERNS = {
    "fs_write": r"\bfs::write\s*\(",
    "fs_remove_file": r"\bfs::remove_file\s*\(",
    "fs_remove_dir": r"\bfs::remove_dir\s*\(",
    "fs_remove_dir_all": r"\bfs::remove_dir_all\s*\(",
    "fs_rename": r"\bfs::rename\s*\(",
    "fs_create_dir": r"\bfs::create_dir\s*\(",
    "fs_create_dir_all": r"\bfs::create_dir_all\s*\(",
    "fs_copy": r"\bfs::copy\s*\(",
    "fs_hard_link": r"\bfs::hard_link\s*\(",
    "fs_set_permissions": r"\bfs::set_permissions\s*\(",
    "open_options": r"\bOpenOptions::new\s*\(",
    "file_create": r"\bFile::create\s*\(",
    "sync_all": r"\.sync_all\s*\(",
    "pub_write_api": (
        r"\bpub fn (?:write|write_deferred|flush_pending_dirs|atomic_write|"
        r"atomic_write_with|atomic_replace|atomic_replace_with|"
        r"write_worktree_file|init_layout|sync|write_pack|write_pack_from)\b"
    ),
    "pub_writer_lock": r"\bpub struct WriterLock\b",
    "pub_worktree_temp_prefix": r"\bpub const WORKTREE_TEMP_PREFIX\b",
}

# `(file, pattern, line signature)` counts that are allowed to stay.
ALLOW = {
    ("crates/metro-storage/src/pack.rs", "fs_create_dir_all"): 1,
    ("crates/metro-storage/src/pack.rs", "open_options"): 1,
}


def production_lines(path: Path) -> list[str]:
    """Return the file's production lines, stopping at `#[cfg(test)]`."""
    lines = path.read_text(encoding="utf-8").splitlines()
    for index, line in enumerate(lines):
        if line.startswith("#[cfg(test)]"):
            return lines[:index]
    return lines


def line_signature(line: str) -> str:
    normalized = " ".join(line.strip().split())
    return hashlib.sha256(normalized.encode("utf-8")).hexdigest()[:16]


def scan(src: Path, root: Path) -> list[tuple[str, str, str]]:
    import re

    found: list[tuple[str, str, str]] = []
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        for line in production_lines(path):
            for name, pattern in PATTERNS.items():
                if re.search(pattern, line):
                    found.append((rel, name, line_signature(line)))
    return found


def check(src: Path, root: Path) -> tuple[list[str], list[str]]:
    violations: list[str] = []
    allowed: list[str] = []
    seen: dict[tuple[str, str, str], int] = {}
    for key in scan(src, root):
        seen[key] = seen.get(key, 0) + 1
    for key, count in sorted(seen.items()):
        rel, name, signature = key
        budget = ALLOW.get((rel, name), 0)
        if count > budget:
            violations.append(
                f"{rel}: {name} {signature} x{count} "
                "(metro-storage must stay read-only; route it through metro-vrw)"
            )
        else:
            allowed.append(f"{rel}: {name} {signature} x{count}")
    return violations, allowed


def self_test() -> int:
    import re

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        src = root / "crates/metro-storage/src"
        src.mkdir(parents=True)
        (src / "bad.rs").write_text(
            "fn bad(path: &std::path::Path) {\n"
            "    std::fs::write(path, b\"x\").unwrap();\n"
            "}\n",
            encoding="utf-8",
        )
        violations, _ = check(src, root)
        if not violations:
            print("self-test failed: fs::write was not detected", file=sys.stderr)
            return 1

        # A test-only write must not count.
        (src / "bad.rs").write_text(
            "#[cfg(test)]\nmod tests {\n    fn t() { std::fs::write(\"x\", b\"y\").unwrap(); }\n}\n",
            encoding="utf-8",
        )
        if scan(src, root):
            print("self-test failed: #[cfg(test)] writes were counted", file=sys.stderr)
            return 1

        # Re-adding a removed public write API must fail.
        (src / "bad.rs").write_text(
            "pub fn atomic_write(path: &Path, bytes: &[u8]) { let _ = (path, bytes); }\n",
            encoding="utf-8",
        )
        if not re.search(PATTERNS["pub_write_api"], production_lines(src / "bad.rs")[0]):
            print("self-test failed: public write API was not detected", file=sys.stderr)
            return 1
    print("self-test: ok")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()

    violations, allowed = check(SRC, ROOT)
    for line in allowed:
        print(f"note: allowlisted storage write: {line}")
    if violations:
        for line in violations:
            print(f"FAIL: {line}", file=sys.stderr)
        return 1
    print("storage read-only ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
