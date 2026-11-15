"""v0.3 merge verification spec (D11).

Public CLI only. Covers clean 3-way merge, fast-forward, conflict markers,
abort restoration (including merge-added files), dirty refusal, delete/modify
and binary conflicts.
"""

from __future__ import annotations

from mverify.model import Spec

SPEC = Spec(
    name="v0.3-merge",
    version="1.0.0",
    description="3-way text merge, conflict handling and merge --abort",
    pass_line=90.0,
)


def divergent(ctx, name):
    """Base: a=base, b=base-b. Feature changes a; central changes b."""
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "base\n", "base a")
    repo.commit_file("b.txt", "base-b\n", "base b")
    repo.ok("line", "add", "feature")
    repo.ok("change", "feature")
    repo.commit_file("a.txt", "feature\n", "feature a")
    repo.ok("change", "central", "--force")
    repo.commit_file("b.txt", "central-b\n", "central b")
    return repo


@SPEC.scenario(
    "merge-basic",
    layer="L3",
    weight=50,
    description="clean 3-way merge, fast-forward and up-to-date",
)
def merge_basic(ctx):
    repo = divergent(ctx, "merge-clean")
    repo.write("untracked.txt", "keep me\n")
    merge = repo.run("merge", "feature")
    ctx.eq("merge.clean.exit", merge.code, 0, critical=True)
    ctx.contains("merge.clean.output", merge.out, "merged")
    ctx.eq("merge.clean.a", repo.read_text("a.txt"), "feature\n")
    ctx.eq("merge.clean.b", repo.read_text("b.txt"), "central-b\n")
    ctx.eq("merge.clean.untracked", repo.read_text("untracked.txt"), "keep me\n")
    status = repo.status()
    ctx.check(
        "merge.clean.status",
        status.get("staged") == [] and status.get("unstaged") == [],
        str(status)[:300],
    )
    ctx.eq("merge.clean.fsck", repo.run("fsck").code, 0, critical=True)
    ctx.eq("merge.clean.show", repo.run("show", "HEAD").code, 0)
    ctx.eq("merge.clean.log", repo.run("log", "--oneline").code, 0)
    ctx.check("merge.clean.log.count", len(repo.log()) >= 4, str(len(repo.log())))

    again = repo.run("merge", "feature")
    ctx.eq("merge.uptodate.exit", again.code, 0)
    ctx.contains("merge.uptodate.output", again.out, "already up to date")

    fast = ctx.repo("merge-ff")
    fast.commit_file("a.txt", "base\n", "base")
    fast.ok("line", "add", "feature")
    fast.ok("change", "feature")
    fast.commit_file("c.txt", "feature only\n", "feature")
    fast.ok("change", "central", "--force")
    ff = fast.run("merge", "feature")
    ctx.eq("merge.ff.exit", ff.code, 0, critical=True)
    ctx.contains("merge.ff.output", ff.out, "fast-forward")
    ctx.eq("merge.ff.file", fast.read_text("c.txt"), "feature only\n")
    ctx.eq("merge.ff.fsck", fast.run("fsck").code, 0)


@SPEC.scenario(
    "merge-conflict",
    layer="L2",
    weight=50,
    description="conflict markers, abort restoration, dirty refusal and binary/delete conflicts",
)
def merge_conflict(ctx):
    repo = ctx.repo("merge-conflict")
    repo.commit_file("a.txt", "base\n", "base")
    repo.ok("line", "add", "feature")
    repo.ok("change", "feature")
    repo.commit_file("a.txt", "feature\n", "feature")
    repo.commit_file("added.txt", "from feature\n", "feature add")
    repo.ok("change", "central", "--force")
    repo.remove("added.txt")
    repo.commit_file("a.txt", "central\n", "central")

    merge = repo.run("merge", "feature")
    ctx.check("conflict.exit", merge.code != 0, f"exit {merge.code}")
    ctx.contains("conflict.output", merge.out, "conflict")
    text = repo.read_text("a.txt")
    ctx.contains("conflict.marker.start", text, "<<<<<<< HEAD")
    ctx.contains("conflict.marker.middle", text, "=======")
    ctx.contains("conflict.marker.end", text, ">>>>>>> ")
    ctx.eq("conflict.added.written", repo.read_text("added.txt"), "from feature\n")
    ctx.eq("conflict.fsck", repo.run("fsck").code, 0)

    abort = repo.run("merge", "--abort")
    ctx.eq("conflict.abort.exit", abort.code, 0, critical=True)
    ctx.eq("conflict.abort.restored", repo.read_text("a.txt"), "central\n")
    ctx.check(
        "conflict.abort.removed-added",
        not repo.exists("added.txt"),
        "abort left a file added by the merge",
    )
    ctx.eq("conflict.abort.status", repo.status_short(), [])
    ctx.eq("conflict.abort.fsck", repo.run("fsck").code, 0)
    ctx.check(
        "conflict.abort.no-state",
        repo.run("merge", "--abort").code != 0,
        "a second abort unexpectedly succeeded",
    )

    dirty = divergent(ctx, "merge-dirty")
    dirty.write("a.txt", "dirty\n")
    refused = dirty.run("merge", "feature")
    ctx.check("conflict.dirty.exit", refused.code != 0, f"exit {refused.code}")
    ctx.contains("conflict.dirty.message", refused.out + refused.err, "working tree")
    ctx.eq("conflict.dirty.kept", dirty.read_text("a.txt"), "dirty\n")

    delete_modify = ctx.repo("merge-delete-modify")
    delete_modify.commit_file("d.txt", "base\n", "base")
    delete_modify.ok("line", "add", "feature")
    delete_modify.ok("change", "feature")
    delete_modify.remove("d.txt")
    delete_modify.ok("add", "-A")
    delete_modify.ok("commit", "-m", "delete d")
    delete_modify.ok("change", "central", "--force")
    delete_modify.commit_file("d.txt", "central\n", "modify d")
    dm = delete_modify.run("merge", "feature")
    ctx.check("conflict.delete-modify.exit", dm.code != 0, f"exit {dm.code}")
    ctx.eq("conflict.delete-modify.kept", delete_modify.read_text("d.txt"), "central\n")

    binary = ctx.repo("merge-binary")
    binary.write("bin.dat", b"\x00base")
    binary.ok("add", "bin.dat")
    binary.ok("commit", "-m", "base")
    binary.ok("line", "add", "feature")
    binary.ok("change", "feature")
    binary.write("bin.dat", b"\x00feature")
    binary.ok("add", "bin.dat")
    binary.ok("commit", "-m", "feature")
    binary.ok("change", "central", "--force")
    binary.write("bin.dat", b"\x00central")
    binary.ok("add", "bin.dat")
    binary.ok("commit", "-m", "central")
    bm = binary.run("merge", "feature")
    ctx.check("conflict.binary.exit", bm.code != 0, f"exit {bm.code}")
    data = binary.read("bin.dat")
    ctx.check("conflict.binary.kept", data == b"\x00central", repr(data[:32]))
    ctx.check(
        "conflict.binary.no-markers",
        b"<<<<<<<" not in data,
        "binary conflict was written with text markers",
    )
