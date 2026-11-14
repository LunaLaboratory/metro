"""v0.3 storage and performance verification spec.

These checks assert *how* the repository performs I/O (batched directory
fsync, one write per file) and that a process kill at a persistence boundary
never corrupts the repository. They target the v0.3 tree; a v0.2 candidate is
not expected to pass them, which is why they live in their own spec.
"""

from __future__ import annotations

from mverify.model import Spec

SPEC = Spec(
    name="v0.3-storage",
    version="1.0.0",
    description="pack/checkout durability, syscall shape and crash recovery",
    pass_line=90.0,
)

# ---------------------------------------------------------- L3 structure
@SPEC.scenario(
    "structure",
    layer="L3",
    weight=40,
    requires=("strace",),
    description="syscall shape: one write per file, batched directory fsync",
)
def structure(ctx):
    from mverify import sysprobe

    repo = ctx.repo("struct")
    files = 60
    dirs = 6
    for index in range(files):
        repo.write(f"d{index % dirs}/f{index}.txt", "v1\n")
    repo.ok("add", ".")
    repo.ok("commit", "-m", "v1")
    for index in range(files):
        repo.write(f"d{index % dirs}/f{index}.txt", "v2\n")
    repo.ok("add", ".")
    repo.ok("commit", "-m", "v2")
    v1 = repo.log()[1]["id"]

    checkout, trace = repo.run_traced("checkout", "--force", v1, trace_name="checkout")
    counts = sysprobe.counts(trace)
    renames = counts.get("rename", 0) + counts.get("renameat", 0) + counts.get("renameat2", 0)
    syncs = counts.get("fsync", 0) + counts.get("fdatasync", 0)
    ctx.ok("structure.checkout.exit", checkout)
    ctx.check(
        "structure.checkout.renames",
        files <= renames <= files * 3,
        f"rename count {renames} for {files} files",
    )
    ctx.check(
        "structure.checkout.fsync_batched",
        dirs <= syncs <= dirs * 2 + 6,
        f"fsync count {syncs} for {dirs} directories",
    )
    ctx.eq(
        "structure.checkout.no_unlink",
        counts.get("unlink", 0) + counts.get("unlinkat", 0),
        0,
    )

    status, status_trace = repo.run_traced("status", "--short", trace_name="status")
    status_counts = sysprobe.counts(status_trace)
    stats = status_counts.get("statx", 0) + status_counts.get("newfstatat", 0)
    ctx.ok("structure.status.exit", status)
    ctx.check(
        "structure.status.one_stat_per_file",
        files <= stats <= files * 4 + 200,
        f"stat count {stats} for {files} files",
    )

    repo.write("new.txt", "new\n")
    repo.ok("add", "new.txt")
    commit, commit_trace = repo.run_traced("commit", "-m", "traced", trace_name="commit")
    commit_counts = sysprobe.counts(commit_trace)
    commit_renames = (
        commit_counts.get("rename", 0)
        + commit_counts.get("renameat", 0)
        + commit_counts.get("renameat2", 0)
    )
    commit_syncs = commit_counts.get("fsync", 0) + commit_counts.get("fdatasync", 0)
    ctx.ok("structure.commit.exit", commit)
    ctx.check(
        "structure.commit.renames",
        3 <= commit_renames <= 20,
        f"commit rename count {commit_renames}",
    )
    ctx.check(
        "structure.commit.fsync_bounded",
        commit_syncs <= 30,
        f"commit fsync count {commit_syncs}",
    )
    leftovers = [
        path
        for path in repo.metro_paths()
        if path.endswith(".tmp") or ".tmp/" in path or path.endswith(".next")
    ]
    ctx.eq("structure.no_temp_leftovers", leftovers, [])


# ------------------------------------------------------------- L4 crash
@SPEC.scenario(
    "crash",
    layer="L4",
    weight=60,
    requires=("strace",),
    description="process kill and I/O error at persistence boundaries",
)
def crash(ctx):
    from mverify import sysprobe

    # --- commit, killed at the first persistence boundary
    repo = ctx.repo("crash-commit")
    repo.commit_file("a.txt", "one\n", "one")
    before = len(repo.log())
    repo.write("b.txt", "two\n")
    repo.ok("add", "b.txt")
    killed, trace = repo.run_traced(
        "commit",
        "-m",
        "crash",
        trace_name="commit-kill-1",
        inject="rename:signal=KILL:when=1",
    )
    ctx.check(
        "crash.commit.killed",
        killed.code != 0 and sysprobe.killed(trace),
        f"commit was not killed: exit {killed.code}",
    )
    ctx.eq("crash.commit.fsck", repo.run("fsck").code, 0, critical=True)
    landed = len(repo.log())
    ctx.check(
        "crash.commit.atomic",
        landed in (before, before + 1),
        f"log has {landed} commits, expected {before} or {before + 1}",
    )
    if landed == before:
        ctx.ok("crash.commit.retry", repo.commit("crash"))
    else:
        ctx.ok("crash.commit.retry.noop", repo.run("status", "--short"))
    ctx.eq("crash.commit.final_fsck", repo.run("fsck").code, 0)

    # --- commit, killed after some renames
    repo = ctx.repo("crash-commit-2")
    repo.commit_file("a.txt", "one\n", "one")
    before = len(repo.log())
    repo.write("b.txt", "two\n")
    repo.ok("add", "b.txt")
    killed, trace = repo.run_traced(
        "commit",
        "-m",
        "crash",
        trace_name="commit-kill-2",
        inject="rename:signal=KILL:when=2",
    )
    ctx.check("crash.commit2.killed", killed.code != 0 and sysprobe.killed(trace), f"exit {killed.code}")
    ctx.eq("crash.commit2.fsck", repo.run("fsck").code, 0, critical=True)
    landed = len(repo.log())
    ctx.check("crash.commit2.atomic", landed in (before, before + 1), f"log {landed}")
    if landed == before:
        ctx.ok("crash.commit2.retry", repo.commit("crash"))
    ctx.eq("crash.commit2.final_fsck", repo.run("fsck").code, 0)

    # --- I/O error on fsync must fail the command, not corrupt the repository
    repo = ctx.repo("crash-eio")
    repo.commit_file("a.txt", "one\n", "one")
    before = len(repo.log())
    repo.write("b.txt", "two\n")
    repo.ok("add", "b.txt")
    failed, _ = repo.run_traced(
        "commit",
        "-m",
        "eio",
        trace_name="commit-eio",
        inject="fsync:error=EIO:when=1",
    )
    ctx.check("crash.eio.exit", failed.code != 0, f"commit ignored fsync EIO (exit {failed.code})")
    ctx.eq("crash.eio.fsck", repo.run("fsck").code, 0, critical=True)
    ctx.check("crash.eio.atomic", len(repo.log()) in (before, before + 1), "log moved unexpectedly")
    ctx.eq("crash.eio.usable", repo.run("status", "--short").code, 0)

    # --- change, killed mid-checkout
    repo = ctx.repo("crash-change")
    repo.write("a.txt", "central\n")
    repo.write("b.txt", "central\n")
    repo.add("a.txt", "b.txt")
    repo.commit("central")
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.write("a.txt", "feature\n")
    repo.write("b.txt", "feature\n")
    repo.add("a.txt", "b.txt")
    repo.commit("feature")
    repo.ok("change", "central", "--force")
    repo.write("keep.txt", "keep\n")
    killed, trace = repo.run_traced(
        "change",
        "feature",
        trace_name="change-kill",
        inject="rename:signal=KILL:when=2",
    )
    ctx.check("crash.change.killed", killed.code != 0 and sysprobe.killed(trace), f"exit {killed.code}")
    ctx.eq("crash.change.fsck", repo.run("fsck").code, 0, critical=True)
    after_crash = repo.status_short()
    ctx.check(
        "crash.change.temp_hidden",
        not any(".tmp" in line for line in after_crash),
        f"checkout temp file leaked into status: {after_crash}",
    )
    ctx.check(
        "crash.change.partial",
        " M a.txt" in after_crash,
        f"worktree was not partially updated: {after_crash}",
    )
    ctx.ok("crash.change.retry", repo.run("change", "feature", "--force"))
    ctx.eq("crash.change.content", repo.read("a.txt"), b"feature\n")
    ctx.eq("crash.change.untracked", repo.read("keep.txt"), b"keep\n")
    ctx.eq("crash.change.status", repo.status_short(), ["?? keep.txt"])
    ctx.ok("crash.change.prune_exit", repo.run("fsck", "--prune-temp"))
    leftovers = [
        path
        for path in repo.root.rglob("*")
        if path.is_file() and path.name.startswith(".metro-tmp-")
    ]
    ctx.eq("crash.change.temp_pruned", leftovers, [])

    # --- checkout, killed after some renames
    repo = ctx.repo("crash-checkout")
    repo.commit_file("a.txt", "v1\n", "v1")
    repo.commit_file("b.txt", "v1\n", "v1")
    v1 = repo.head()
    repo.commit_file("a.txt", "v2\n", "v2")
    repo.commit_file("b.txt", "v2\n", "v2")
    repo.write("keep.txt", "keep\n")
    killed, trace = repo.run_traced(
        "checkout",
        "--force",
        v1,
        trace_name="checkout-kill",
        inject="rename:signal=KILL:when=2",
    )
    ctx.check("crash.checkout.killed", killed.code != 0 and sysprobe.killed(trace), f"exit {killed.code}")
    ctx.eq("crash.checkout.fsck", repo.run("fsck").code, 0, critical=True)
    ctx.ok("crash.checkout.retry", repo.run("checkout", "--force", v1))
    ctx.eq("crash.checkout.content", repo.read("a.txt"), b"v1\n")
    ctx.eq("crash.checkout.untracked", repo.read("keep.txt"), b"keep\n")

    # --- gc --pack, killed before the pack lands (v0.3+ binaries only)
    if ctx.has_gc():
        repo = ctx.repo("crash-gc")
        repo.commit_file("a.txt", "one\n", "one")
        repo.commit_file("a.txt", "two\n", "two")
        killed, trace = repo.run_traced(
            "gc",
            "--pack",
            trace_name="gc-kill",
            inject="rename:signal=KILL:when=1",
        )
        ctx.check("crash.gc.killed", killed.code != 0 and sysprobe.killed(trace), f"exit {killed.code}")
        ctx.eq("crash.gc.fsck", repo.run("fsck").code, 0, critical=True)
        ctx.ok("crash.gc.log", repo.run("log", "--oneline"))
        ctx.ok("crash.gc.retry", repo.run("gc", "--pack"))
    else:
        for name in ("killed", "fsck", "log", "retry"):
            ctx.skip(f"crash.gc.{name}", "gc is not supported by this binary")



