#!/usr/bin/env python3
"""V4 write-boundary check.

`metro-core` must not grow new direct repo/worktree writes. This checker scans
production code (the `#[cfg(test)]` tail is ignored) and compares the number of
direct-write calls per (file, pattern) against a checked-in baseline.

A new call, or a new file/pattern pair, fails the check. Removing calls is
allowed and reported so the baseline can shrink as V5 moves writes into VRW.

Usage:
    python3 scripts/check-write-boundary.py
    python3 scripts/check-write-boundary.py --update
    python3 scripts/check-write-boundary.py --self-test
"""

from __future__ import annotations

import argparse
import hashlib
import re
import sys
import tempfile
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "crates/metro-core/src"
BASELINE = ROOT / "scripts" / "write-boundary-allowlist.txt"

# Direct-write APIs that V5 must remove or route through metro-vrw.
PATTERNS = {
    "fs_write": r"\b(?:std::)?fs::write\s*\(",
    "fs_remove_file": r"\b(?:std::)?fs::remove_file\s*\(",
    "fs_remove_dir": r"\b(?:std::)?fs::remove_dir\s*\(",
    "fs_remove_dir_all": r"\b(?:std::)?fs::remove_dir_all\s*\(",
    "fs_rename": r"\b(?:std::)?fs::rename\s*\(",
    "fs_create_dir": r"\b(?:std::)?fs::create_dir\s*\(",
    "fs_create_dir_all": r"\b(?:std::)?fs::create_dir_all\s*\(",
    "fs_copy": r"\b(?:std::)?fs::copy\s*\(",
    "fs_hard_link": r"\b(?:std::)?fs::hard_link\s*\(",
    "fs_set_permissions": r"\b(?:std::)?fs::set_permissions\s*\(",
    "open_options": r"\bOpenOptions::new\s*\(",
    "file_options": r"\bFile::options\s*\(",
    "atomic_write": r"\batomic_write\s*\(",
    "atomic_write_with": r"\batomic_write_with\s*\(",
    "atomic_replace": r"\batomic_replace\s*\(",
    "atomic_replace_with": r"\batomic_replace_with\s*\(",
    "index_write_with": r"\.write_with\s*\(",
    "file_create": r"\bFile::create\s*\(",
}

# A fault-injection CLI, not a production write path.
SKIP_PATHS = {
    "crates/metro-core/src/bin/metro-boundary.rs",
}


def production_lines(path: Path) -> list[str]:
    """Return the file's production lines, stopping at `#[cfg(test)]`."""
    lines = path.read_text(encoding="utf-8").splitlines()
    for index, line in enumerate(lines):
        if line.startswith("#[cfg(test)]"):
            return lines[:index]
    return lines


def line_signature(line: str) -> str:
    """Stable fingerprint of a normalized production line.

    Whitespace-only movement is ignored; changing the call arguments or moving
    the call to a different file/pattern produces a new key.
    """
    normalized = " ".join(line.strip().split())
    return hashlib.sha256(normalized.encode("utf-8")).hexdigest()[:16]


def scan(src: Path, root: Path) -> Counter[tuple[str, str, str]]:
    counts: Counter[tuple[str, str, str]] = Counter()
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        if rel in SKIP_PATHS:
            continue
        for line in production_lines(path):
            for name, pattern in PATTERNS.items():
                if re.search(pattern, line):
                    counts[(rel, name, line_signature(line))] += 1
    return counts


def read_baseline(path: Path) -> Counter[tuple[str, str, str]]:
    counts: Counter[tuple[str, str, str]] = Counter()
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) < 4:
            raise SystemExit(
                f"invalid baseline line (expected path pattern signature count): {raw!r}"
            )
        file, pattern, signature, count = parts[0], parts[1], parts[2], parts[3]
        counts[(file, pattern, signature)] = int(count)
    return counts


def write_baseline(path: Path, counts: Counter[tuple[str, str, str]]) -> None:
    lines = [
        "# V4 write boundary baseline.",
        "#",
        "# Each line is: <path> <pattern> <line signature> <count>",
        "# The signature is a prefix of sha256(normalized line), so a new call",
        "# in a different location is a violation even when the total count is",
        "# unchanged. These are known direct writes that V5 (metro-storage",
        "# read-only) must remove or route through metro-vrw. Do not add entries",
        "# for new code: shrink this file instead.",
        "",
    ]
    for (file, pattern, signature), count in sorted(counts.items()):
        lines.append(f"{file} {pattern} {signature} {count}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def compare(
    current: Counter[tuple[str, str, str]],
    baseline: Counter[tuple[str, str, str]],
) -> tuple[list[str], list[str]]:
    violations: list[str] = []
    shrunk: list[str] = []
    for key, expected in sorted(baseline.items()):
        actual = current.get(key, 0)
        if actual > expected:
            violations.append(
                f"{key[0]}: {key[1]} {key[2]} grew {expected} -> {actual} "
                "(route it through metro-vrw)"
            )
        elif actual < expected:
            shrunk.append(f"{key[0]}: {key[1]} {key[2]} shrank {expected} -> {actual}")
    for key, actual in sorted(current.items()):
        if key not in baseline:
            violations.append(
                f"{key[0]}: new direct write {key[1]} ({key[2]}, {actual} call(s)) "
                "(route it through metro-vrw or document an exception)"
            )
    return violations, shrunk


def self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="metro-boundary-") as tmp:
        root = Path(tmp)
        src = root / "crates/metro-core/src"
        src.mkdir(parents=True)
        (src / "clean.rs").write_text("fn clean() {}\n", encoding="utf-8")
        (src / "bad.rs").write_text(
            "fn bad(path: &std::path::Path) {\n"
            "    std::fs::write(path, b\"x\").unwrap();\n"
            "}\n",
            encoding="utf-8",
        )
        counts = scan(src, root)
        baseline: Counter[tuple[str, str, str]] = Counter()
        violations, _ = compare(counts, baseline)
        if not violations:
            print("self-test failed: injected fs::write was not detected", file=sys.stderr)
            return 1
        # The test tail must be ignored: a write inside `#[cfg(test)]` is fine.
        (src / "bad.rs").write_text(
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn t() { std::fs::write(\"x\", b\"y\").unwrap(); }\n"
            "}\n",
            encoding="utf-8",
        )
        counts = scan(src, root)
        if counts:
            print("self-test failed: #[cfg(test)] writes were counted", file=sys.stderr)
            return 1
        # A replacement at a different location with the same count must still
        # fail: the signature is part of the baseline key.
        (src / "bad.rs").write_text(
            "fn first(path: &std::path::Path) {\n"
            "    std::fs::write(path, b\"x\").unwrap();\n"
            "}\n",
            encoding="utf-8",
        )
        counts = scan(src, root)
        if compare(counts, counts)[0]:
            print("self-test failed: baseline should match itself", file=sys.stderr)
            return 1
        (src / "bad.rs").write_text(
            "fn second(path: &std::path::Path) {\n"
            "    std::fs::write(path, b\"different\").unwrap();\n"
            "}\n",
            encoding="utf-8",
        )
        counts = scan(src, root)
        baseline = Counter(
            {
                (
                    "crates/metro-core/src/bad.rs",
                    "fs_write",
                    line_signature('    std::fs::write(path, b"x").unwrap();'),
                ): 1
            }
        )
        if not compare(counts, baseline)[0]:
            print("self-test failed: net-zero replacement was not detected", file=sys.stderr)
            return 1
    print("self-test: ok")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--update", action="store_true", help="rewrite the baseline")
    parser.add_argument("--self-test", action="store_true", help="check the checker")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()

    current = scan(SRC, ROOT)
    if args.update:
        write_baseline(BASELINE, current)
        print(f"updated {BASELINE.relative_to(ROOT)} ({sum(current.values())} calls)")
        return 0

    baseline = read_baseline(BASELINE)
    violations, shrunk = compare(current, baseline)
    for line in shrunk:
        print(f"note: {line}")
    if violations:
        print("\nV4 write boundary violations:", file=sys.stderr)
        for line in violations:
            print(f"  - {line}", file=sys.stderr)
        return 1
    print(
        f"write boundary ok ({sum(current.values())} baseline direct writes)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
