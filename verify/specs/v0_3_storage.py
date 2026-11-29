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


# ------------------------------------------------------------ helpers
def pack_paths(repo):
    return [
        path
        for path in repo.metro_paths()
        if path.startswith("packs/")
        and (path.endswith(".pack") or path.endswith(".idx") or path.endswith(".index"))
    ]


def central_index_path(repo):
    return f"lines/{repo.line_id('central')}/index"


def object_path(object_id):
    hex_id = str(object_id).split(":")[-1]
    return f"objects/{hex_id[:2]}/{hex_id[2:]}"


def packed_repo(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    repo.commit_file("b.txt", "two\n", "two")
    repo.commit_file("a.txt", "three\n", "three")
    repo.ok("gc", "--pack")
    repo.ok("gc", "--prune-packed")
    return repo


# ------------------------------------------------------------ L3 pack CLI
@SPEC.scenario(
    "pack-cli",
    layer="L3",
    weight=30,
    description="gc --pack / --prune-packed / --compact contract and idempotence",
)
def pack_cli(ctx):
    repo = ctx.repo("pack-cli")
    repo.commit_file("a.txt", "one\n", "one")
    repo.commit_file("b.txt", "two\n", "two")

    dry = repo.run("gc", "--pack", "--dry-run")
    ctx.ok("pack.dry_run.exit", dry)
    ctx.eq("pack.dry_run.no_pack", pack_paths(repo), [])

    first = repo.run("gc", "--pack")
    ctx.ok("pack.create.exit", first)
    ctx.check("pack.create.pack", any(path.endswith(".pack") for path in pack_paths(repo)), "no pack written")
    ctx.check("pack.create.index", any(not path.endswith(".pack") for path in pack_paths(repo)), "no pack index")
    packs = sorted(path for path in pack_paths(repo) if path.endswith(".pack"))
    ctx.ok("pack.idempotent.exit", repo.run("gc", "--pack"))
    ctx.eq("pack.idempotent.count", sorted(path for path in pack_paths(repo) if path.endswith(".pack")), packs)

    ctx.eq("pack.read.log", repo.run("log", "--oneline").code, 0)
    ctx.eq("pack.read.show", repo.run("show", "HEAD").code, 0)
    ctx.eq("pack.read.checkout", repo.run("checkout", "--force", "HEAD").code, 0)
    ctx.eq("pack.read.fsck", repo.run("fsck").code, 0)
    ctx.eq("pack.read.fsck_all", repo.run("fsck", "--all-lines").code, 0)

    loose_before = len(
        [
            p
            for p in repo.metro_paths()
            if p.startswith("objects/") and not p.startswith("objects/tmp/")
        ]
    )
    prune = repo.run("gc", "--prune-packed")
    ctx.ok("pack.prune.exit", prune)
    loose_after = len(
        [
            p
            for p in repo.metro_paths()
            if p.startswith("objects/") and not p.startswith("objects/tmp/")
        ]
    )
    ctx.check("pack.prune.removed", loose_after < loose_before, f"loose {loose_before} -> {loose_after}")
    ctx.ok("pack.prune.idempotent", repo.run("gc", "--prune-packed"))
    ctx.eq("pack.prune.fsck", repo.run("fsck").code, 0)
    ctx.eq("pack.prune.log", repo.run("log", "--oneline").code, 0)

    ctx.eq("pack.conflict.exit", repo.run("gc", "--pack", "--compact").code, 2)
    ctx.eq("pack.compact.single.exit", repo.run("gc", "--compact").code, 0)
    ctx.ok("pack.compact.dry_run", repo.run("gc", "--compact", "--dry-run"))


@SPEC.scenario(
    "gc-roots",
    layer="L3",
    weight=40,
    description="GC keeps objects reachable from lines, tags and tombstones",
)
def gc_roots(ctx):
    repo = ctx.repo("gc-roots")
    repo.commit_file("a.txt", "one\n", "one")
    c0 = repo.head()
    ctx.ok("roots.tag.exit", repo.run("tag", "keep", c0))
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.commit_file("b.txt", "feature\n", "feature")
    c1 = repo.head()
    ctx.ok("roots.tag_feature.exit", repo.run("tag", "feature-tag", c1))
    repo.ok("change", "central", "--force")
    ctx.ok("roots.end.exit", repo.run("end", "feature", "--reason", "done"))

    dry = repo.run("gc", "--dry-run")
    ctx.ok("roots.dry.exit", dry)
    ctx.contains("roots.dry.zero", dry.out, "unreachable 0")

    gc = repo.run("gc")
    ctx.ok("roots.gc.exit", gc)
    ctx.eq("roots.central.kept", repo.run("show", c0).code, 0)
    ctx.eq("roots.tagged.kept", repo.run("show", c1).code, 0)
    ctx.eq("roots.tag.list", repo.run("tag").code, 0)
    ctx.eq("roots.fsck", repo.run("fsck", "--all-lines").code, 0, critical=True)
    ctx.eq("roots.log", repo.run("log", "--oneline").code, 0)
    ctx.eq("roots.status", repo.run("status", "--short").code, 0)

    # An object staged but never committed is a GC root; after a mixed reset it
    # becomes unreachable and can be removed.
    repo.write("orphan.txt", "orphan\n")
    repo.ok("add", "orphan.txt")
    dry = repo.run("gc", "--dry-run")
    ctx.ok("roots.staged.dry", dry)
    ctx.contains("roots.staged.kept", dry.out, "unreachable 0")
    # `fsck --all-lines` must use the same keep-set as `gc` (BUG-0012): a
    # staged blob is reachable for both.
    staged_fsck = repo.run("fsck", "--all-lines")
    ctx.ok("roots.staged.fsck.exit", staged_fsck)
    ctx.contains("roots.staged.fsck_agrees", staged_fsck.out, "0 unreachable object(s)")
    repo.ok("reset", "--mixed", "HEAD")
    before = len(repo.metro_paths())
    dry = repo.run("gc", "--dry-run")
    ctx.ok("roots.orphan.dry", dry)
    ctx.check("roots.orphan.reported", "unreachable 1" in dry.out, dry.out[:200])
    orphan_fsck = repo.run("fsck", "--all-lines")
    ctx.ok("roots.orphan.fsck.exit", orphan_fsck)
    ctx.contains("roots.orphan.fsck_agrees", orphan_fsck.out, "1 unreachable object(s)")
    # Orphan detection is read-only and uses the same Reachability as GC.
    pairs = repo.run("fsck", "--orphans", "--json")
    ctx.ok("roots.orphan.detect.exit", pairs)
    dry_json = repo.run("gc", "--dry-run", "--json")
    ctx.ok("roots.orphan.dry_json", dry_json)
    ctx.eq(
        "roots.orphan.detect_matches_gc",
        pairs.json().get("orphans"),
        dry_json.json().get("gc", {}).get("unreachable"),
    )
    ctx.eq("roots.orphan.detect_no_delete", repo.run("fsck", "--all-lines").code, 0)
    ctx.ok("roots.orphan.gc", repo.run("gc", "--prune-now", "--force"))
    after = len(repo.metro_paths())
    ctx.check("roots.orphan.removed", after < before, f"objects {before} -> {after}")
    ctx.eq("roots.orphan.fsck", repo.run("fsck", "--all-lines").code, 0)

    # A pending index.next is a root, and an unreadable one stops GC: it may be
    # the only reference to staged objects (D19).
    line_id = repo.current_id()
    pending = f".metro/lines/{line_id}/index.next"
    repo.write(pending, b"not an index file\n")
    before = len(repo.metro_paths())
    refused = repo.run("gc", "--prune-now", "--force")
    ctx.check(
        "roots.indexnext.corrupt.refused",
        refused.code != 0,
        f"gc exited {refused.code}: {refused.out[:200]}",
    )
    ctx.eq("roots.indexnext.corrupt.kept", len(repo.metro_paths()), before)
    ctx.check(
        "roots.indexnext.corrupt.fsck",
        repo.run("fsck", "--all-lines").code != 0,
        "fsck accepted a corrupt index.next",
    )
    repo.remove(pending)
    ctx.eq(
        "roots.indexnext.recovered",
        repo.run("gc", "--prune-now", "--force").code,
        0,
    )
    ctx.eq("roots.indexnext.recovered.fsck", repo.run("fsck", "--all-lines").code, 0)


@SPEC.scenario(
    "gc-packed",
    layer="L3",
    weight=35,
    description="Reachability GC drops unreachable packed objects and keeps the rest",
)
def gc_packed(ctx):
    repo = ctx.repo("gc-packed")
    repo.commit_file("a.txt", "one\n", "one")
    # An object staged then unstaged is loose and unreachable; packing keeps a
    # copy in a pack so the repack path (not just loose deletion) is exercised.
    repo.write("orphan.txt", "orphan\n")
    repo.ok("add", "orphan.txt")
    repo.ok("reset", "--mixed", "HEAD")
    ctx.ok("gcp.pack.exit", repo.run("gc", "--pack"))
    packs_before = [path for path in pack_paths(repo) if path.endswith(".pack")]
    ctx.check("gcp.pack.created", len(packs_before) == 1, f"packs {packs_before}")
    loose_before = len(
        [path for path in repo.metro_paths() if path.startswith("objects/")]
    )

    dry = repo.run("gc", "--dry-run")
    ctx.ok("gcp.dry.exit", dry)
    ctx.contains("gcp.dry.packed_candidate", dry.out, "unreachable 1 (loose 1, packed 1)")
    ctx.eq(
        "gcp.dry.no_delete",
        len([path for path in repo.metro_paths() if path.startswith("objects/")]),
        loose_before,
    )

    gc = repo.run("gc", "--prune-now", "--force")
    ctx.ok("gcp.gc.exit", gc)
    ctx.eq("gcp.fsck", repo.run("fsck", "--all-lines").code, 0, critical=True)
    ctx.eq("gcp.head.kept", repo.run("show", "HEAD").code, 0)
    ctx.eq("gcp.log", repo.run("log", "--oneline").code, 0)
    ctx.eq("gcp.status", repo.run("status", "--short").code, 0)
    ctx.contains("gcp.clean", repo.run("gc", "--dry-run").out, "unreachable 0")
    packs_after = [path for path in pack_paths(repo) if path.endswith(".pack")]
    ctx.check(
        "gcp.repacked",
        len(packs_after) == 1 and packs_after != packs_before,
        f"packs {packs_before} -> {packs_after}",
    )
    ctx.ok("gcp.idempotent", repo.run("gc", "--prune-now", "--force"))
    ctx.eq("gcp.fsck_after_rerun", repo.run("fsck", "--all-lines").code, 0)


@SPEC.scenario(
    "corruption",
    layer="L2",
    weight=50,
    description="damaged pack / ref / index / object / config is detected, never a panic",
)
def corruption(ctx):
    cases = []

    repo = packed_repo(ctx, "corrupt-pack")
    pack, index = next((p for p in pack_paths(repo) if p.endswith(".pack")), None), next(
        (p for p in pack_paths(repo) if p.endswith(".idx")), None
    )
    if pack:
        cases.append(("pack_truncated", repo, pack, "truncate"))
    if index:
        cases.append(("pack_index_garbage", repo, index, "garbage"))

    deleted = packed_repo(ctx, "corrupt-pack-deleted")
    pack = next((p for p in pack_paths(deleted) if p.endswith(".pack")), None)
    if pack:
        cases.append(("pack_deleted", deleted, pack, "delete"))

    ref_repo = ctx.repo("corrupt-ref")
    ref_repo.commit_file("a.txt", "one\n", "one")
    cases.append(("ref_garbage", ref_repo, f"refs/lines/{ref_repo.line_id('central')}", "garbage"))
    ref_deleted = ctx.repo("corrupt-ref-deleted")
    ref_deleted.commit_file("a.txt", "one\n", "one")
    cases.append(
        ("ref_deleted", ref_deleted, f"refs/lines/{ref_deleted.line_id('central')}", "delete")
    )

    obj_repo = ctx.repo("corrupt-object")
    obj_repo.commit_file("a.txt", "one\n", "one")
    cases.append(("object_deleted", obj_repo, object_path(obj_repo.head()), "delete"))
    obj_flipped = ctx.repo("corrupt-object-flipped")
    obj_flipped.commit_file("a.txt", "one\n", "one")
    cases.append(("object_flipped", obj_flipped, object_path(obj_flipped.head()), "flip"))

    idx_repo = ctx.repo("corrupt-index")
    idx_repo.commit_file("a.txt", "one\n", "one")
    cases.append(("index_flipped", idx_repo, central_index_path(idx_repo), "flip"))

    config_repo = ctx.repo("corrupt-config")
    config_repo.commit_file("a.txt", "one\n", "one")
    cases.append(("config_garbage", config_repo, "config.toml", "garbage"))

    for label, repo, relative, damage in cases:
        target = repo.path(".metro/" + relative)
        try:
            if damage == "delete":
                target.unlink()
            elif damage == "truncate":
                data = target.read_bytes()
                target.write_bytes(data[: max(1, len(data) // 3)])
            elif damage == "flip":
                data = bytearray(target.read_bytes())
                if data:
                    data[len(data) // 2] ^= 0xFF
                target.write_bytes(bytes(data))
            else:
                target.write_bytes(b"garbage")
        except OSError:
            pass
        fsck = repo.run("fsck")
        ctx.check(f"corrupt.{label}.fsck", fsck.code != 0, f"fsck accepted damage (exit {fsck.code})")
        ctx.check(
            f"corrupt.{label}.no_panic",
            "panicked" not in fsck.err and "RUST_BACKTRACE" not in fsck.err,
            fsck.err[:200],
        )

    rebuild = ctx.repo("corrupt-index-rebuild")
    rebuild.commit_file("a.txt", "one\n", "one")
    rebuild.remove(".metro/" + central_index_path(rebuild))
    ctx.eq("corrupt.rebuild.exit", rebuild.run("fsck", "--rebuild-index").code, 0)
    ctx.eq("corrupt.rebuild.status", rebuild.status_short(), [])
    ctx.eq("corrupt.rebuild.fsck", rebuild.run("fsck").code, 0)


@SPEC.scenario(
    "crash-gc",
    layer="L4",
    weight=40,
    requires=("strace",),
    description="SIGKILL during pack / prune / compact leaves a usable repository",
)
def crash_gc(ctx):
    from mverify import sysprobe

    def check_kill(label, repo, argv, inject, fsck_argv=("fsck",)):
        result, trace = repo.run_traced(*argv, trace_name=label, inject=inject)
        ctx.check(f"xgc.{label}.killed", result.code != 0 and sysprobe.killed(trace), f"exit {result.code}")
        ctx.eq(f"xgc.{label}.fsck", repo.run(*fsck_argv).code, 0, critical=True)
        ctx.ok(f"xgc.{label}.log", repo.run("log", "--oneline"))

    for when in (1, 2):
        repo = ctx.repo(f"xgc-pack-{when}")
        repo.commit_file("a.txt", "one\n", "one")
        repo.commit_file("a.txt", "two\n", "two")
        check_kill(f"pack-{when}", repo, ["gc", "--pack"], f"rename:signal=KILL:when={when}")
        ctx.ok(f"xgc.pack-{when}.retry", repo.run("gc", "--pack"))

    for when in (1,):
        repo = ctx.repo(f"xgc-prune-{when}")
        repo.commit_file("a.txt", "one\n", "one")
        repo.commit_file("a.txt", "two\n", "two")
        repo.ok("gc", "--pack")
        check_kill(f"prune-{when}", repo, ["gc", "--prune-packed"], f"unlink:signal=KILL:when={when}")
        ctx.ok(f"xgc.prune-{when}.retry", repo.run("gc", "--prune-packed"))

    # Plain `gc` (reachability deletion) is idempotent across SIGKILL: a
    # missing object is `NotFound`, and the keep-set is re-derived on retry.
    for when in (1,):
        repo = ctx.repo(f"xgc-plain-{when}")
        repo.commit_file("a.txt", "one\n", "one")
        repo.write("orphan.txt", "orphan\n")
        repo.ok("add", "orphan.txt")
        repo.ok("reset", "--mixed", "HEAD")
        check_kill(
            f"plain-{when}",
            repo,
            ["gc", "--prune-now", "--force"],
            f"unlink:signal=KILL:when={when}",
        )
        ctx.ok(
            f"xgc.plain-{when}.retry",
            repo.run("gc", "--prune-now", "--force"),
        )
        ctx.contains(
            f"xgc.plain-{when}.clean",
            repo.run("gc", "--dry-run").out,
            "unreachable 0",
        )
        ctx.eq(
            f"xgc.plain-{when}.fsck_all",
            repo.run("fsck", "--all-lines").code,
            0,
            critical=True,
        )

    # G8: repack publish / retire boundaries. A kill after the pack rename but
    # before the index is published leaves an index-less pack; a kill during
    # retirement leaves duplicate packs. Both must stay readable and fsck-clean,
    # and a rerun must finish the job.
    def packed_orphan_repo(name):
        repo = ctx.repo(name)
        repo.commit_file("a.txt", "one\n", "one")
        repo.write("orphan.txt", "orphan\n")
        repo.ok("add", "orphan.txt")
        repo.ok("reset", "--mixed", "HEAD")
        repo.ok("gc", "--pack")
        repo.ok("gc", "--prune-packed")
        return repo

    repo = packed_orphan_repo("xgc-repack-publish")
    check_kill(
        "repack-publish",
        repo,
        ["gc", "--prune-now", "--force"],
        "rename:signal=KILL:when=2",
    )
    ctx.eq("xgc.repack-publish.head", repo.run("show", "HEAD").code, 0)
    ctx.ok(
        "xgc.repack-publish.retry",
        repo.run("gc", "--prune-now", "--force"),
    )
    ctx.contains(
        "xgc.repack-publish.clean",
        repo.run("gc", "--dry-run").out,
        "unreachable 0",
    )
    ctx.eq(
        "xgc.repack-publish.fsck_all",
        repo.run("fsck", "--all-lines").code,
        0,
        critical=True,
    )

    repo = packed_orphan_repo("xgc-repack-retire")
    check_kill(
        "repack-retire",
        repo,
        ["gc", "--prune-now", "--force"],
        "unlink:signal=KILL:when=1",
    )
    ctx.eq("xgc.repack-retire.head", repo.run("show", "HEAD").code, 0)
    ctx.ok(
        "xgc.repack-retire.retry",
        repo.run("gc", "--prune-now", "--force"),
    )
    ctx.contains(
        "xgc.repack-retire.clean",
        repo.run("gc", "--dry-run").out,
        "unreachable 0",
    )
    ctx.eq(
        "xgc.repack-retire.fsck_all",
        repo.run("fsck", "--all-lines").code,
        0,
        critical=True,
    )

    for when in (1, 2):
        repo = ctx.repo(f"xgc-compact-{when}")
        repo.commit_file("a.txt", "one\n", "one")
        repo.ok("gc", "--pack")
        repo.commit_file("b.txt", "two\n", "two")
        repo.ok("gc", "--pack")
        check_kill(f"compact-{when}", repo, ["gc", "--compact"], f"rename:signal=KILL:when={when}")
        ctx.ok(f"xgc.compact-{when}.retry", repo.run("gc", "--compact"))


@SPEC.scenario(
    "large-chunk",
    layer="L3",
    weight=20,
    description="files at the chunk threshold round-trip through pack and prune",
)
def large_chunk(ctx):
    import random

    repo = ctx.repo("large-chunk")
    payloads = {}
    for index in range(3):
        payload = random.Random(100 + index).randbytes(2 * 1024 * 1024)
        payloads[f"big{index}.bin"] = payload
        repo.write(f"big{index}.bin", payload)
    repo.ok("add", ".")
    repo.ok("commit", "-m", "large")

    entries = {entry["name"]: entry for entry in repo.tree_entries(repo.commit_tree("HEAD"))}
    for index in range(3):
        name = f"big{index}.bin"
        ctx.eq(f"large.tree.{index}.kind", entries[name]["kind"], "chunklist")
    ctx.eq("large.fsck", repo.run("fsck").code, 0)
    repo.write("big0.bin", b"changed")
    ctx.ok("large.checkout", repo.run("checkout", "--force", "HEAD"))
    ctx.eq("large.restore", repo.read("big0.bin"), payloads["big0.bin"])

    ctx.ok("large.pack", repo.run("gc", "--pack"))
    ctx.ok("large.prune", repo.run("gc", "--prune-packed"))
    ctx.eq("large.pack.fsck", repo.run("fsck").code, 0)
    ctx.ok("large.pack.checkout", repo.run("checkout", "--force", "HEAD"))
    ctx.eq("large.pack.restore", repo.read("big1.bin"), payloads["big1.bin"])
    ctx.eq("large.pack.fsck_all", repo.run("fsck", "--all-lines").code, 0, critical=True)




