"""v0.3 view / pinned verification spec (D22).

Sparse views only filter worktree materialization and worktree-side status.
HEAD, the index and history must not change. Pins are immutable names kept by
GC (the GC-keep path is covered by core tests because the CLI cannot create an
orphan object).
"""

from __future__ import annotations

from mverify.model import Spec

SPEC = Spec(
    name="v0.3-view",
    version="1.0.0",
    description="sparse views (materialization/status) and immutable pins",
    pass_line=90.0,
)


def full_repo(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("docs/a.txt", "a\n", "base")
    repo.commit_file("src/b.txt", "b\n", "base b")
    return repo


@SPEC.scenario(
    "sparse-view",
    layer="L3",
    weight=70,
    description="view filters materialization and status without touching HEAD/index",
)
def sparse_view(ctx):
    repo = full_repo(ctx, "view")
    head = repo.head()
    log_count = len(repo.log())
    show_before = repo.run("show", "HEAD", "--json").out

    ctx.ok("view.set", repo.run("view", "set", "docs", "docs"))
    ctx.eq("view.apply.exit", repo.run("view", "apply", "docs").code, 0, critical=True)
    ctx.eq("view.apply.head", repo.head(), head)
    ctx.eq("view.apply.show", repo.run("show", "HEAD", "--json").out, show_before)
    ctx.eq("view.apply.log", len(repo.log()), log_count)
    ctx.eq("view.apply.status", repo.status_short(), [])
    ctx.contains("view.list.active", repo.run("view", "list").out, "* docs")

    # An absent out-of-view tracked file is not a deletion.
    repo.remove("src/b.txt")
    ctx.eq("view.outside.missing", repo.status_short(), [])
    repo.write("top.txt", "outside\n")
    repo.write("docs/untracked.txt", "inside\n")
    short = repo.status_short()
    ctx.check("view.untracked.inside", any("docs/untracked.txt" in line for line in short), str(short))
    ctx.check("view.untracked.outside", not any("top.txt" in line for line in short), str(short))

    # In-view deletions are still reported, and apply materializes them.
    repo.remove("docs/a.txt")
    ctx.check(
        "view.inside.deleted",
        any("docs/a.txt" in line for line in repo.status_short()),
        str(repo.status_short()),
    )
    applied = repo.run("view", "apply", "docs", "--json")
    ctx.eq("view.rematerialize.exit", applied.code, 0)
    ctx.check(
        "view.rematerialize.written",
        applied.json().get("view", {}).get("written", 0) >= 1,
        applied.out[:200],
    )
    ctx.eq("view.rematerialize.file", repo.read_text("docs/a.txt"), "a\n")
    ctx.check("view.outside.still_absent", not repo.exists("src/b.txt"), "src/b.txt appeared")

    # checkout and reset honor the active view.
    repo.ok("checkout", "--force", "HEAD")
    ctx.check("view.checkout.outside", not repo.exists("src/b.txt"), "checkout materialized src/b.txt")
    ctx.eq("view.checkout.inside", repo.read_text("docs/a.txt"), "a\n")
    ctx.eq("view.checkout.status", repo.status_short(), ["?? docs/untracked.txt"])
    repo.remove("docs/a.txt")
    repo.ok("reset", "--hard", "HEAD")
    ctx.eq("view.reset.inside", repo.read_text("docs/a.txt"), "a\n")
    ctx.check("view.reset.outside", not repo.exists("src/b.txt"), "reset materialized src/b.txt")
    ctx.eq("view.fsck", repo.run("fsck").code, 0, critical=True)

    # A merge in progress refuses changing the view.
    merge = ctx.repo("view-merge")
    merge.commit_file("m.txt", "base\n", "base")
    merge.ok("line", "add", "feature")
    merge.ok("change", "feature")
    merge.commit_file("m.txt", "feature\n", "feature")
    merge.ok("change", "central", "--force")
    merge.commit_file("m.txt", "central\n", "central")
    ctx.check("view.merge.conflict", merge.run("merge", "feature").code != 0, "merge did not conflict")
    merge.ok("view", "set", "v", "m.txt")
    refused = merge.run("view", "apply", "v")
    ctx.check("view.merge.refused", refused.code != 0, f"exit {refused.code}")
    ctx.contains("view.merge.message", refused.out + refused.err, "merge in progress")
    ctx.eq("view.merge.abort", merge.run("merge", "--abort").code, 0)

    # Clearing the view restores the full worktree and keeps untracked files.
    clear = repo.run("view", "clear")
    ctx.eq("view.clear.exit", clear.code, 0, critical=True)
    ctx.eq("view.clear.outside", repo.read_text("src/b.txt"), "b\n")
    ctx.eq("view.clear.untracked", repo.read_text("top.txt"), "outside\n")
    ctx.eq("view.clear.status_docs", repo.run("fsck").code, 0)


@SPEC.scenario(
    "pinned",
    layer="L2",
    weight=30,
    description="pins are immutable named pointers",
)
def pinned(ctx):
    repo = ctx.repo("pin")
    repo.commit_file("a.txt", "one\n", "base")
    head = repo.head()

    added = repo.run("pin", "add", "base", "HEAD", "--json")
    ctx.eq("pin.add.exit", added.code, 0, critical=True)
    payload = added.json().get("pin", {})
    ctx.eq("pin.add.id", payload.get("id"), head.split(":")[-1] if head else None)
    ctx.eq("pin.add.kind", payload.get("kind"), "commit")

    listed = repo.run("pin", "list", "--json").json().get("pins", [])
    ctx.check("pin.list", any(entry.get("name") == "base" for entry in listed), str(listed)[:200])
    ctx.contains("pin.show", repo.run("pin", "show", "base").out, "commit")
    ctx.check(
        "pin.immutable",
        repo.run("pin", "add", "base", "HEAD").code != 0,
        "a duplicate pin name was accepted",
    )
    ctx.check(
        "pin.unknown",
        repo.run("pin", "show", "missing").code != 0,
        "an unknown pin was accepted",
    )
    ctx.eq("pin.remove.exit", repo.run("pin", "remove", "base").code, 0)
    ctx.check(
        "pin.remove.unknown",
        repo.run("pin", "remove", "base").code != 0,
        "a second remove succeeded",
    )
    ctx.eq("pin.list.empty", repo.run("pin", "list", "--json").json().get("pins"), [])
