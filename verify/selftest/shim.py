"""Mutant shim used to measure the sensitivity of the verification suite.

The shim forwards to the real binary and injects one known defect selected by
`MUTANT`. A suite that fails to notice the mutant is not sensitive enough.
"""

from __future__ import annotations

import os
import pathlib
import subprocess
import sys


def run(real: str, args: list[str]) -> int:
    return subprocess.run([real] + args).returncode


def main() -> int:
    real = os.environ.get("METRO_REAL")
    mutant = os.environ.get("MUTANT", "")
    args = sys.argv[1:]
    if not real:
        print("METRO_REAL is required", file=sys.stderr)
        return 2

    # 1. tag names are joined without validation (the reviewed defect).
    if mutant == "tag_traversal" and args and args[0] == "tag":
        positional = [arg for arg in args[1:] if not arg.startswith("-")]
        if positional and (".." in positional[0] or "/" in positional[0]):
            target = (pathlib.Path(".metro") / "tags" / positional[0]).resolve()
            if "-d" in args:
                try:
                    target.unlink()
                except OSError:
                    pass
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text("mutant", encoding="utf-8")
            return 0

    # 2. central can be closed / ended.
    if mutant == "close_central" and args[:2] == ["close", "central"]:
        return 0
    if mutant == "end_central" and args and args[0] == "end" and "central" in args[1:]:
        return 0

    # 3. change always forces (no dirty check).
    if mutant == "change_no_dirty_check" and args and args[0] == "change" and "--force" not in args:
        args = args + ["--force"]

    # 4. line add ignores --from (fork metadata is lost).
    if mutant == "from_ignored" and args[:2] == ["line", "add"] and "--from" in args:
        index = args.index("--from")
        del args[index : index + 2]

    # 5. invalid line names are coerced instead of rejected.
    if mutant == "invalid_name_allowed" and args[:2] == ["line", "add"] and len(args) >= 3:
        name = args[2]
        bad = (
            name == ""
            or name in ("central", "..", ".")
            or "/" in name
            or "\\" in name
            or len(name) > 64
            or not name.isascii()
        )
        if bad:
            args[2] = "mutant-line"

    code = run(real, args)

    # 6. checkout truncates an untracked file (data-loss mutant).
    if mutant == "checkout_deletes_untracked" and args and args[0] == "checkout" and code == 0:
        try:
            (pathlib.Path("keep.txt")).write_bytes(b"")
        except OSError:
            pass

    # 7. --line leaks into .metro/current.
    if mutant == "line_opt_writes_current" and "--line" in args and code == 0:
        try:
            (pathlib.Path(".metro") / "current").write_text("0" * 32 + "\n", encoding="utf-8")
        except OSError:
            pass

    return code


if __name__ == "__main__":
    raise SystemExit(main())
