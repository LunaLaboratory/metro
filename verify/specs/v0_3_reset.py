"""v0.3 reset --hard verification spec.

Covers the destructive semantics (HEAD / index / tracked worktree), untracked
preservation, merge refusal and a SIGKILL during the worktree writes.
"""

from __future__ import annotations

from mverify.model import Spec

SPEC = Spec(
    name="v0.3-reset",
    version="1.0.0",
    description="reset --hard semantics, merge refusal and crash recovery",
    pass_line=90.0,
)


def history(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "v1")
    repo.commit_file("b.txt", "b\n", "v1 b")
    v1 = repo.head()
    repo.remove("b.txt")
    repo.write("a.txt", "two\n")
    repo.write("c.txt", "c\n")
    repo.ok("add", ".")
    repo.ok("add", "-A")
    repo.ok("commit", "-m", "v2")
    v2 = repo.head()
    return repo, v1, v2


@SPEC.scenario(
    "reset-hard",
    layer="L3",
    weight=60,
    description="reset --hard restores HEAD, index and tracked files",
)
def reset_hard(ctx):
    repo, v1, v2 = history(ctx, "reset")
    repo.write("a.txt", "dirty\n")
    repo.write("untracked.txt", "keep\n")

    result = repo.run("reset", "--hard", v1)
    ctx.eq("reset.hard.exit", result.code, 0, critical=True)
    ctx.eq("reset.hard.a", repo.read_text("a.txt"), "one\n")
    ctx.eq("reset.hard.b", repo.read_text("b.txt"), "b\n")
    ctx.check("reset.hard.c_removed", not repo.exists("c.txt"), "c.txt survived")
    ctx.eq("reset.hard.untracked", repo.read_text("untracked.txt"), "keep\n")
    ctx.eq("reset.hard.status", repo.status_short(), ["?? untracked.txt"])
    ctx.eq("reset.hard.fsck", repo.run("fsck").code, 0, critical=True)
    head = repo.head()
    ctx.check("reset.hard.head", head == v1, f"{head} != {v1}")

    repo.ok("reset", "--hard", v2)
    ctx.eq("reset.hard.forward.a", repo.read_text("a.txt"), "two\n")
    ctx.check("reset.hard.forward.b_gone", not repo.exists("b.txt"), "b.txt survived")
    ctx.eq("reset.hard.forward.c", repo.read_text("c.txt"), "c\n")
    ctx.eq("reset.hard.forward.untracked", repo.read_text("untracked.txt"), "keep\n")
    ctx.eq("reset.hard.forward.fsck", repo.run("fsck").code, 0)

    # A merge in progress refuses the destructive reset.
    merge = ctx.repo("reset-merge")
    merge.commit_file("m.txt", "base\n", "base")
    merge.ok("line", "add", "feature")
    merge.ok("change", "feature")
    merge.commit_file("m.txt", "feature\n", "feature")
    merge.ok("change", "central", "--force")
    merge.commit_file("m.txt", "central\n", "central")
    conflict = merge.run("merge", "feature")
    ctx.check("reset.merge.conflict", conflict.code != 0, f"exit {conflict.code}")
    refused = merge.run("reset", "--hard", "HEAD")
    ctx.check("reset.merge.refused", refused.code != 0, f"exit {refused.code}")
    ctx.contains("reset.merge.message", refused.out + refused.err, "merge in progress")
    ctx.eq("reset.merge.abort", merge.run("merge", "--abort").code, 0)


@SPEC.scenario(
    "reset-crash",
    layer="L4",
    weight=40,
    requires=("strace",),
    description="SIGKILL during reset --hard leaves a repairable repository",
)
def reset_crash(ctx):
    from mverify import sysprobe

    repo, v1, _v2 = history(ctx, "reset-crash")
    result, trace = repo.run_traced(
        "reset",
        "--hard",
        v1,
        trace_name="reset-kill",
        inject="rename:signal=KILL:when=1",
    )
    ctx.check(
        "reset.crash.killed",
        result.code != 0 and sysprobe.killed(trace),
        f"exit {result.code}",
    )
    ctx.eq("reset.crash.retry", repo.run("reset", "--hard", v1).code, 0, critical=True)
    ctx.eq("reset.crash.a", repo.read_text("a.txt"), "one\n")
    ctx.eq("reset.crash.b", repo.read_text("b.txt"), "b\n")
    ctx.eq("reset.crash.status", repo.status_short(), [])
    ctx.eq("reset.crash.fsck", repo.run("fsck").code, 0, critical=True)
    ctx.eq("reset.crash.fsck_all", repo.run("fsck", "--all-lines").code, 0)
