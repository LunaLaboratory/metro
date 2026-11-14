"""v0.1 baseline verification spec (~300 checks).

The v0.1 surface predates lines/pack/GC, so this spec covers the commands that
exist in the v0.1 task: init, add, commit, status, log, show, diff, checkout,
reset, fsck, recover. It reuses the v0.1 scenarios from the v0.2 suite (which
are pure v0.1 behaviour) and adds matrices for the parts that were only lightly
covered: error contract, status combinations, paths, JSON, reset, diff,
recovery and concurrent staging.

No check requires line/tag/pack support; a correct v0.1 implementation can reach
100/100.
"""

from __future__ import annotations

import subprocess
import time

from mverify.model import Scenario, Spec
from specs.v0_2_line import SPEC as BASE

SPEC = Spec(
    name="v0.1-base",
    version="1.0.0",
    description="v0.1 baseline: CLI, worktree, index, history and recovery",
    max_score=100.0,
    pass_line=90.0,
)

REUSED = {"base-core": 25, "base-status": 8, "base-checkout": 7}
for source in BASE.scenarios:
    if source.id in REUSED:
        SPEC.scenarios.append(
            Scenario(
                id=source.id,
                group=source.group,
                layer=source.layer,
                weight=REUSED[source.id],
                description=source.description,
                fn=source.fn,
                requires=source.requires,
            )
        )


def spawn(ctx, repo, *args):
    return subprocess.Popen(
        [str(ctx.config.binary), *[str(arg) for arg in args]],
        cwd=str(repo.root),
        env=ctx.config.env(),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def fresh(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    return repo


@SPEC.scenario(
    "v01-errors",
    layer="L1",
    weight=10,
    description="usage and domain error contract",
)
def v01_errors(ctx):
    repo = fresh(ctx, "errors")
    repo.write("dir/x.txt", "x\n")

    usage = [
        ("init", ["init", "a", "b"]),
        ("add.none", ["add"]),
        ("add.mixed", ["add", "-A", "a.txt"]),
        ("commit.none", ["commit"]),
        ("commit.missing_msg", ["commit", "-m"]),
        ("commit.extra", ["commit", "-m", "x", "y"]),
        ("status.option", ["status", "--nope"]),
        ("log.option", ["log", "--nope"]),
        ("log.bad_n", ["log", "-n", "x"]),
        ("show.none", ["show"]),
        ("show.two", ["show", "a", "b"]),
        ("diff.three", ["diff", "a", "b", "c"]),
        ("diff.staged_rev", ["diff", "--staged", "HEAD"]),
        ("checkout.none", ["checkout"]),
        ("checkout.two", ["checkout", "a", "b"]),
        ("reset.none", ["reset"]),
        ("reset.mode_missing", ["reset", "HEAD"]),
        ("reset.hard", ["reset", "--hard", "HEAD"]),
        ("fsck.option", ["fsck", "--nope"]),
        ("recover.arg", ["recover", "x"]),
        ("unknown", ["nope"]),
        ("global", ["--nope", "status"]),
    ]
    for label, argv in usage:
        ctx.eq(f"v01.errors.{label}", repo.run(*argv).code, 2)

    ctx.eq("v01.errors.add.missing", repo.run("add", "nope.txt").code, 1)
    ctx.eq("v01.errors.show.unknown", repo.run("show", "nope").code, 1)
    ctx.eq("v01.errors.checkout.unknown", repo.run("checkout", "--force", "nope").code, 1)
    ctx.eq("v01.errors.reset.unknown", repo.run("reset", "--soft", "nope").code, 1)
    ctx.eq("v01.errors.commit.empty", repo.run("commit", "-m", "empty").code, 1)

    json_error = repo.run("--json", "nope")
    ctx.eq("v01.errors.json.exit", json_error.code, 2)
    ctx.contains("v01.errors.json.code", json_error.err, '"code":"usage"')


@SPEC.scenario(
    "v01-status",
    layer="L1",
    weight=8,
    description="status combinations: staged, unstaged, deleted, untracked",
)
def v01_status(ctx):
    repo = fresh(ctx, "status-matrix")
    repo.write("tracked.txt", "tracked\n")
    repo.add("tracked.txt")
    repo.commit("tracked")

    repo.write("new.txt", "new\n")
    ctx.contains("v01.status.untracked.short", repo.ok("status", "--short").out, "?? new.txt")
    ctx.eq("v01.status.untracked.json", repo.status()["untracked"], ["new.txt"])
    repo.add("new.txt")
    ctx.contains("v01.status.added.short", repo.ok("status", "--short").out, "A  new.txt")
    ctx.eq("v01.status.added.kind", repo.status()["staged"][0]["status"], "added")
    repo.commit("new")

    repo.write("tracked.txt", "changed\n")
    ctx.contains("v01.status.modified.short", repo.ok("status", "--short").out, " M tracked.txt")
    ctx.eq("v01.status.modified.kind", repo.status()["unstaged"][0]["status"], "modified")
    repo.add("tracked.txt")
    ctx.contains("v01.status.staged.short", repo.ok("status", "--short").out, "M  tracked.txt")
    repo.commit("changed")

    repo.remove("tracked.txt")
    ctx.contains("v01.status.deleted.short", repo.ok("status", "--short").out, " D tracked.txt")
    ctx.eq("v01.status.deleted.kind", repo.status()["unstaged"][0]["status"], "deleted")
    repo.add("-A")
    ctx.contains("v01.status.deleted.staged", repo.ok("status", "--short").out, "D  tracked.txt")
    ctx.eq("v01.status.deleted.staged_kind", repo.status()["staged"][0]["status"], "deleted")
    repo.commit("delete")

    repo.write("nested/deep/file.txt", "deep\n")
    ctx.eq("v01.status.nested.untracked", repo.status()["untracked"], ["nested/deep/file.txt"])
    repo.add(".")
    ctx.contains("v01.status.nested.added", repo.ok("status", "--short").out, "A  nested/deep/file.txt")
    repo.commit("nested")

    repo.write("extra.txt", "e\n")
    first = repo.ok("status", "--short").out
    second = repo.ok("status", "--short").out
    ctx.eq("v01.status.stable", second, first)
    ctx.eq("v01.status.json.staged", repo.status()["staged"], [])
    ctx.eq("v01.status.json.unstaged", repo.status()["unstaged"], [])
    ctx.contains("v01.status.long.untracked", repo.ok("status").out, "extra.txt")
    ctx.not_contains("v01.status.hides_metro", repo.ok("status", "--short").out, ".metro")
    ctx.eq("v01.status.fsck", repo.run("fsck").code, 0)


@SPEC.scenario(
    "v01-paths",
    layer="L2",
    weight=10,
    description="path handling: spaces, unicode, deep paths and invalid input",
)
def v01_paths(ctx):
    repo = fresh(ctx, "paths")
    names = [
        "with space.txt",
        "dash-name.txt",
        "dot.file.txt",
        "unicode-\u65e5\u672c\u8a9e.txt",
        "a" * 200 + ".txt",
        "deep/a/b/c/d/e/f.txt",
    ]
    for index, name in enumerate(names):
        repo.write(name, f"content {index}\n")
        ctx.ok(f"v01.paths.add.{index}", repo.add(name))
    ctx.ok("v01.paths.commit", repo.commit("paths"))
    for index, name in enumerate(names):
        ctx.eq(f"v01.paths.oracle.{index}", repo.blob_bytes("HEAD", name), f"content {index}\n".encode())
    ctx.ok("v01.paths.checkout", repo.run("checkout", "--force", "HEAD"))
    for index, name in enumerate(names):
        ctx.eq(f"v01.paths.restore.{index}", repo.read(name), f"content {index}\n".encode())

    for index, bad in enumerate(("../escape.txt", "/etc/hostname", ".metro/config.toml", "a/../../b.txt")):
        ctx.bad(f"v01.paths.invalid.add.{index}", repo.run("add", bad))
    ctx.bad("v01.paths.invalid.show", repo.run("show", "../x"))
    ctx.bad("v01.paths.invalid.checkout", repo.run("checkout", "--force", "../x"))
    ctx.eq("v01.paths.fsck", repo.run("fsck").code, 0)


@SPEC.scenario(
    "v01-json",
    layer="L1",
    weight=8,
    description="machine-readable output of the v0.1 commands",
)
def v01_json(ctx):
    repo = ctx.repo("json-base", init=False)
    ctx.eq("v01.json.init.exit", repo.run("--json", "init").code, 0)
    repo.write("a.txt", "one\n")
    add = repo.run("--json", "add", "a.txt")
    ctx.ok("v01.json.add.exit", add)
    ctx.eq("v01.json.add.staged", add.json()["staged"], 1)
    commit = repo.run("--json", "commit", "-m", "one")
    ctx.ok("v01.json.commit.exit", commit)
    commit_id = commit.json().get("commit", "").split(":")[-1]
    ctx.check(
        "v01.json.commit.id",
        len(commit_id) == 64 and all(ch in "0123456789abcdef" for ch in commit_id),
        f"commit JSON id: {commit_id!r}",
    )
    status = repo.run("--json", "status").json()
    ctx.eq("v01.json.status.staged", status["staged"], [])
    ctx.eq("v01.json.status.unstaged", status["unstaged"], [])
    ctx.eq("v01.json.status.untracked", status["untracked"], [])
    log = repo.run("--json", "log").json()
    ctx.eq("v01.json.log.count", len(log["commits"]), 1)
    ctx.eq("v01.json.log.message", log["commits"][0]["message"].strip(), "one")
    show = repo.run("--json", "show", "HEAD").json()
    ctx.eq("v01.json.show.type", show["type"], "commit")
    ctx.eq("v01.json.show.id", show["id"], log["commits"][0]["id"])
    tree = repo.run("--json", "show", show["tree"]).json()
    ctx.eq("v01.json.tree.type", tree["type"], "tree")
    ctx.eq("v01.json.tree.entries", [entry["name"] for entry in tree["entries"]], ["a.txt"])
    repo.write("a.txt", "two\n")
    ctx.eq("v01.json.status.modified", repo.run("--json", "status").json()["unstaged"][0]["status"], "modified")
    checkout = repo.run("--json", "checkout", "--force", "HEAD")
    ctx.ok("v01.json.checkout.exit", checkout)
    ctx.eq("v01.json.checkout.field", checkout.json().get("checkout"), "HEAD")
    ctx.eq("v01.json.fsck.errors", repo.run("--json", "fsck").json()["errors"], [])
    ctx.eq("v01.json.reset.exit", repo.run("--json", "reset", "--mixed", "HEAD").code, 0)


@SPEC.scenario(
    "v01-reset",
    layer="L1",
    weight=8,
    description="reset --soft / --mixed keep the expected index and history",
)
def v01_reset(ctx):
    repo = ctx.repo("reset")
    repo.commit_file("a.txt", "one\n", "one")
    repo.commit_file("a.txt", "two\n", "two")
    head = repo.head()
    repo.commit_file("a.txt", "three\n", "three")

    ctx.ok("v01.reset.soft.exit", repo.run("reset", "--soft", head))
    ctx.eq("v01.reset.soft.head", repo.head(), head)
    ctx.eq("v01.reset.soft.content", repo.read("a.txt"), b"three\n")
    ctx.eq("v01.reset.soft.staged", repo.status()["staged"][0]["path"], "a.txt")
    ctx.eq("v01.reset.soft.log", len(repo.log()), 2)

    ctx.ok("v01.reset.mixed.exit", repo.run("reset", "--mixed", head))
    ctx.eq("v01.reset.mixed.head", repo.head(), head)
    ctx.eq("v01.reset.mixed.unstaged", repo.status()["unstaged"][0]["path"], "a.txt")
    ctx.eq("v01.reset.mixed.log", len(repo.log()), 2)
    ctx.ok("v01.reset.mixed.cleanup", repo.run("checkout", "--force", head))
    ctx.eq("v01.reset.mixed.fsck", repo.run("fsck").code, 0)

    ctx.ok("v01.reset.short", repo.run("reset", "--soft", head.split(":")[-1][:8]))
    ctx.ok("v01.reset.at", repo.run("reset", "--soft", "@"))
    ctx.eq("v01.reset.at.head", repo.head(), head)


@SPEC.scenario(
    "v01-diff",
    layer="L1",
    weight=8,
    description="diff between index, worktree and revisions",
)
def v01_diff(ctx):
    repo = ctx.repo("diff")
    repo.commit_file("a.txt", "one\n", "one")
    repo.commit_file("b.txt", "b\n", "b")
    first = repo.head()
    repo.commit_file("a.txt", "two\n", "two")
    second = repo.head()

    ctx.eq("v01.diff.clean", repo.ok("diff").out.strip(), "")
    ctx.eq("v01.diff.clean.staged", repo.ok("diff", "--staged").out.strip(), "")
    repo.write("a.txt", "three\n")
    ctx.contains("v01.diff.worktree", repo.ok("diff").out, "+three")
    ctx.contains("v01.diff.worktree.old", repo.ok("diff").out, "-two")
    repo.add("a.txt")
    ctx.contains("v01.diff.staged", repo.ok("diff", "--staged").out, "+three")
    ctx.eq("v01.diff.staged.worktree_clean", repo.ok("diff").out.strip(), "")
    ctx.contains("v01.diff.revisions", repo.ok("diff", first, second).out, "+two")
    ctx.contains("v01.diff.filter.path", repo.ok("diff", "--staged", "--", "a.txt").out, "a.txt")
    ctx.not_contains("v01.diff.filter.excludes", repo.ok("diff", "--staged", "--", "a.txt").out, "b.txt")
    repo.write("bin.dat", b"\x00\x01\x02\x03")
    repo.add("bin.dat")
    repo.commit("binary")
    repo.write("bin.dat", b"\x00\x01\x02\x04")
    ctx.ok("v01.diff.binary.exit", repo.run("diff"))
    ctx.eq("v01.diff.fsck", repo.run("fsck").code, 0)


@SPEC.scenario(
    "v01-log-show",
    layer="L1",
    weight=6,
    description="log ordering, limits and show object types",
)
def v01_log_show(ctx):
    repo = ctx.repo("log")
    repo.commit_file("a.txt", "1\n", "one")
    repo.commit_file("a.txt", "2\n", "two")
    repo.commit_file("a.txt", "3\n", "three")
    entries = repo.log()
    ctx.eq("v01.log.count", len(entries), 3)
    ctx.eq("v01.log.newest", entries[0]["message"].strip(), "three")
    ctx.eq("v01.log.parent", entries[0]["parents"], [entries[1]["id"]])
    ctx.eq("v01.log.oneline.count", len(repo.log_oneline()), 3)
    ctx.eq("v01.log.limit", len(repo.run("log", "-n", "2", "--oneline").out.splitlines()), 2)
    ctx.eq("v01.log.limit.one", len(repo.run("log", "-n", "1", "--oneline").out.splitlines()), 1)
    ctx.eq("v01.log.zero", repo.run("log", "-n", "0", "--oneline").out.strip(), "")
    ctx.contains("v01.show.commit", repo.ok("show", "HEAD").out, "commit ")
    tree = repo.commit_tree("HEAD")
    ctx.contains("v01.show.tree", repo.ok("show", tree).out, "tree")
    ctx.eq("v01.show.blob", repo.blob_bytes("HEAD", "a.txt"), b"3\n")
    ctx.eq(
        "v01.show.parent",
        repo.ok("show", entries[1]["id"], "--json").json()["parents"],
        [entries[2]["id"]],
    )


@SPEC.scenario(
    "v01-recovery",
    layer="L3",
    weight=8,
    description="index rebuild, temp pruning and recover on a healthy repo",
)
def v01_recovery(ctx):
    repo = ctx.repo("recovery")
    repo.commit_file("a.txt", "one\n", "one")
    index_paths = [path for path in repo.metro_paths() if path.endswith("/index")]
    ctx.check("v01.recovery.index_found", bool(index_paths), "no index file in .metro")
    if index_paths:
        repo.remove(".metro/" + index_paths[0])
        ctx.eq("v01.recovery.rebuild.exit", repo.run("fsck", "--rebuild-index").code, 0)
        ctx.eq("v01.recovery.rebuild.status", repo.status_short(), [])
        ctx.eq("v01.recovery.rebuild.fsck", repo.run("fsck").code, 0)

    repo.write(".metro/objects/tmp/stale.tmp", "x")
    prune = repo.run("fsck", "--prune-temp")
    ctx.eq("v01.recovery.prune.exit", prune.code, 0)
    ctx.missing("v01.recovery.prune.removed", repo.path(".metro/objects/tmp/stale.tmp"))
    ctx.ok("v01.recovery.recover", repo.run("recover"))
    ctx.eq("v01.recovery.recover.fsck", repo.run("fsck").code, 0)
    ctx.eq("v01.recovery.recover.status", repo.status_short(), [])

    unborn = ctx.repo("recovery-unborn")
    ctx.eq("v01.recovery.unborn.fsck", unborn.run("fsck").code, 0)
    ctx.eq("v01.recovery.unborn.rebuild", unborn.run("fsck", "--rebuild-index").code, 0)
    ctx.eq("v01.recovery.unborn.status", unborn.status_short(), [])


@SPEC.scenario(
    "v01-large",
    layer="L3",
    weight=4,
    description="binary and large-ish files round-trip through add/commit/checkout",
)
def v01_large(ctx):
    repo = ctx.repo("large")
    import random

    payload = random.Random(7).randbytes(256 * 1024)
    repo.write("big.bin", payload)
    ctx.ok("v01.large.add", repo.add("big.bin"))
    ctx.ok("v01.large.commit", repo.commit("big"))
    id_ = repo.head()
    repo.write("big.bin", b"changed")
    ctx.ok("v01.large.checkout", repo.run("checkout", "--force", id_))
    ctx.eq("v01.large.content", repo.read("big.bin"), payload)
    ctx.eq("v01.large.fsck", repo.run("fsck").code, 0)
    ctx.eq("v01.large.status", repo.status_short(), [])


@SPEC.scenario(
    "v01-concurrency",
    layer="L3",
    weight=5,
    description="concurrent staging and status from four processes",
)
def v01_concurrency(ctx):
    repo = ctx.repo("concurrency")
    repo.commit_file("base.txt", "base\n", "base")
    for index in range(4):
        repo.write(f"f{index}.txt", f"{index}\n")
    procs = [spawn(ctx, repo, "add", f"f{index}.txt") for index in range(4)]
    codes = [proc.wait(timeout=60) for proc in procs]
    for index, code in enumerate(codes):
        ctx.eq(f"v01.concurrency.add.{index}", code, 0)
    ctx.ok("v01.concurrency.commit", repo.commit("concurrent"))
    ctx.eq(
        "v01.concurrency.staged_all",
        sorted(entry["path"] for entry in repo.status()["staged"]),
        [],
    )
    ctx.ok("v01.concurrency.log", repo.run("log", "--oneline"))
    for index in range(4):
        procs = [spawn(ctx, repo, "status", "--short") for _ in range(2)]
        codes = [proc.wait(timeout=60) for proc in procs]
        ctx.eq(f"v01.concurrency.status.{index}", codes, [0, 0])
    ctx.eq("v01.concurrency.fsck", repo.run("fsck").code, 0, critical=True)
