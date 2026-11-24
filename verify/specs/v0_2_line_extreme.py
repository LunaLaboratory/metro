"""v0.2 line model — extreme gate (500 points).

Harder than the normal task suite, but still fair: every check is an observable
behaviour or invariant, and a correct implementation can reach 500/500. There is
no reserved or unreachable score, and no check requires a particular internal
design (file layout, lock implementation, output wording).

Composition:

* six hard scenarios reused from the normal suite (change, data safety,
  invariants, close, end, tag),
* crash at every rename boundary for nine operations,
* fsync error injection,
* concurrent tag / line-add / commit torture,
* the full name and path adversarial matrices,
* a 1k vs 10k scaling and structural gate,
* error-contract checks.

Weights sum to 500.
"""

from __future__ import annotations

import os
import subprocess
import time
from pathlib import Path

from mverify.model import Scenario, Spec
from specs.v0_2_line import (
    INVALID_LINE_NAMES,
    INVALID_TAG_NAMES,
    VALID_LINE_NAMES,
    SPEC as BASE,
    same_commit,
    slug,
)

SPEC = Spec(
    name="v0.2-line-extreme",
    version="1.0.0",
    description="v0.2 line model extreme gate: 500 points, no unreachable checks",
    max_score=500.0,
    pass_line=475.0,
)

REUSED = {
    "change-worktree": 35,
    "data-safety": 45,
    "invariants": 35,
    "close": 15,
    "end": 10,
    "tag": 10,
}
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


def repo_commit(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    repo.write("b.txt", "two\n")
    repo.add("b.txt")
    return repo, ["commit", "-m", "crash"], ["fsck"]


def repo_add(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    repo.write("b.txt", "two\n")
    return repo, ["add", "b.txt"], ["fsck"]


def repo_change(ctx, name):
    repo = ctx.repo(name)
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
    return repo, ["change", "feature"], ["fsck"]


def repo_checkout(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "v1\n", "v1")
    repo.commit_file("b.txt", "v1\n", "v1")
    first = repo.head()
    repo.commit_file("a.txt", "v2\n", "v2")
    repo.commit_file("b.txt", "v2\n", "v2")
    return repo, ["checkout", "--force", first], ["fsck"]


def repo_line(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    return repo, ["line", "add", "feature"], ["fsck", "--all-lines"]


def repo_tag(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    return repo, ["tag", "crash-tag"], ["fsck"]


def repo_close(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    repo.add_line("feature")
    return repo, ["close", "feature"], ["fsck", "--all-lines"]


def repo_end(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    repo.add_line("feature")
    return repo, ["end", "feature", "--reason", "crash"], ["fsck", "--all-lines"]


def repo_gc(ctx, name):
    repo = ctx.repo(name)
    repo.commit_file("a.txt", "one\n", "one")
    repo.commit_file("a.txt", "two\n", "two")
    return repo, ["gc", "--pack"], ["fsck"]


@SPEC.scenario(
    "x-crash",
    layer="L4",
    weight=90,
    requires=("strace",),
    description="SIGKILL at every rename boundary of nine operations",
)
def x_crash(ctx):
    from mverify import sysprobe

    cases = [
        ("commit", 4, repo_commit),
        ("add", 2, repo_add),
        ("change", 2, repo_change),
        ("checkout", 2, repo_checkout),
        ("line-add", 3, repo_line),
        ("tag", 1, repo_tag),
        ("close", 1, repo_close),
        ("end", 1, repo_end),
        ("gc-pack", 2, repo_gc),
    ]
    for op, boundaries, setup in cases:
        if op == "gc-pack" and not ctx.has_gc():
            for n in range(1, boundaries + 1):
                for check in ("killed", "fsck", "usable"):
                    ctx.skip(f"x.crash.{op}.{n}.{check}", "gc is not supported")
            continue
        for n in range(1, boundaries + 1):
            repo, argv, fsck = setup(ctx, f"{op}-{n}")
            result, trace = repo.run_traced(
                *argv,
                trace_name=f"{op}-{n}",
                inject=f"rename:signal=KILL:when={n}",
            )
            ctx.check(
                f"x.crash.{op}.{n}.killed",
                result.code != 0 and sysprobe.killed(trace),
                f"{op} was not killed at rename {n} (exit {result.code})",
            )
            ctx.eq(f"x.crash.{op}.{n}.fsck", repo.run(*fsck).code, 0, critical=True)
            ctx.ok(f"x.crash.{op}.{n}.usable", repo.run("status", "--short"))


@SPEC.scenario(
    "x-eio",
    layer="L4",
    weight=30,
    requires=("strace",),
    description="fsync EIO must never corrupt the repository",
)
def x_eio(ctx):
    cases = [
        ("commit", repo_commit),
        ("change", repo_change),
        ("checkout", repo_checkout),
        ("line-add", repo_line),
    ]
    for op, setup in cases:
        for when in (1, 2):
            repo, argv, fsck = setup(ctx, f"{op}-eio-{when}")
            result, _ = repo.run_traced(
                *argv,
                trace_name=f"{op}-eio-{when}",
                inject=f"fsync:error=EIO:when={when}",
            )
            ctx.eq(f"x.eio.{op}.{when}.fsck", repo.run(*fsck).code, 0, critical=True)
            ctx.ok(f"x.eio.{op}.{when}.usable", repo.run("status", "--short"))
            if result.code != 0:
                ctx.ok(f"x.eio.{op}.{when}.recoverable", repo.run("recover"))
            else:
                ctx.skip(
                    f"x.eio.{op}.{when}.recoverable",
                    "the implementation does not propagate the injected error",
                )


@SPEC.scenario(
    "x-concurrency",
    layer="L2",
    weight=80,
    description="concurrent tag / line-add / commit from eight processes",
)
def x_concurrency(ctx):
    repo = ctx.repo("concurrency")
    repo.commit_file("a.txt", "one\n", "one")
    repo.add_line("line0")
    repo.add_line("line1")
    repo.add_line("line2")
    repo.add_line("line3")

    for round_index in range(5):
        procs = [spawn(ctx, repo, "tag", f"t{round_index}-{index}") for index in range(8)]
        codes = [proc.wait(timeout=60) for proc in procs]
        for index, code in enumerate(codes):
            ctx.eq(f"x.concurrency.tag.r{round_index}.{index}", code, 0)
    ctx.eq("x.concurrency.tag.count", len(repo.tag_names()), 40)
    ctx.eq("x.concurrency.tag.fsck", repo.run("fsck").code, 0, critical=True)

    procs = [spawn(ctx, repo, "line", "add", f"c{index}") for index in range(8)]
    codes = [proc.wait(timeout=60) for proc in procs]
    for index, code in enumerate(codes):
        ctx.eq(f"x.concurrency.line_add.{index}", code, 0)
    ctx.eq("x.concurrency.line_add.count", len(repo.line_names(all_=True)), 13)
    ctx.eq("x.concurrency.line_add.fsck", repo.run("fsck", "--all-lines").code, 0, critical=True)

    for index in range(4):
        repo.write(f"f{index}.txt", f"{index}\n")
        repo.ok("--line", f"line{index}", "add", f"f{index}.txt")
    procs = [spawn(ctx, repo, "--line", f"line{index}", "commit", "-m", f"c{index}") for index in range(4)]
    codes = [proc.wait(timeout=60) for proc in procs]
    for index, code in enumerate(codes):
        ctx.eq(f"x.concurrency.commit.{index}", code, 0)
        ctx.contains(
            f"x.concurrency.commit.log.{index}",
            repo.ok("--line", f"line{index}", "log", "--oneline").out,
            f"c{index}",
        )
    ctx.eq("x.concurrency.commit.fsck", repo.run("fsck", "--all-lines").code, 0, critical=True)


@SPEC.scenario(
    "x-adversarial",
    layer="L2",
    weight=60,
    description="full line/tag name matrices and reserved names",
)
def x_adversarial(ctx):
    repo = ctx.repo("adversarial")
    repo.commit_file("a.txt", "one\n", "one")
    repo.add_line("feature")
    feature_id = repo.line_id("feature")
    baseline = len(repo.line_names(all_=True))

    for index, name in enumerate(INVALID_LINE_NAMES):
        ident = f"{index:02d}-{slug(name)}"
        ctx.bad(f"x.names.line.add.{ident}", repo.run("line", "add", name))
        ctx.eq(f"x.names.line.count.{ident}", len(repo.line_names(all_=True)), baseline)
    for index, name in enumerate(INVALID_LINE_NAMES[:15]):
        ident = f"{index:02d}-{slug(name)}"
        ctx.bad(f"x.names.line.rename.{ident}", repo.run("line", "rename", "feature", name))
        ctx.eq(f"x.names.line.rename_id.{ident}", repo.line_id("feature"), feature_id)
    for index, name in enumerate(VALID_LINE_NAMES):
        ident = f"{index:02d}-{slug(name)}"
        ctx.ok(f"x.names.line.valid.{ident}", repo.run("line", "add", name))

    config = repo.read_or_empty(".metro/config.toml")
    for index, name in enumerate(INVALID_TAG_NAMES):
        ident = f"{index:02d}-{slug(name)}"
        ctx.bad(f"x.names.tag.{ident}", repo.run("tag", name))
        ctx.eq(f"x.names.tag.config.{ident}", repo.read_or_empty(".metro/config.toml"), config)


@SPEC.scenario(
    "x-errors",
    layer="L1",
    weight=20,
    description="error contract: exit codes and state after rejected operations",
)
def x_errors(ctx):
    repo = ctx.repo("errors")
    repo.commit_file("a.txt", "one\n", "one")
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.commit_file("b.txt", "b\n", "feature")
    repo.ok("change", "central", "--force")

    ctx.eq("x.errors.change_unknown", repo.run("change", "nope").code, 1)
    ctx.eq("x.errors.show_unknown", repo.run("line", "show", "nope").code, 1)
    ctx.eq("x.errors.rename_unknown", repo.run("line", "rename", "nope", "x").code, 1)
    ctx.eq("x.errors.end_unknown", repo.run("end", "nope").code, 1)
    ctx.eq("x.errors.tag_duplicate", repo.run("line", "add", "dup").code, 0)
    ctx.eq("x.errors.tag_duplicate.repeat", repo.run("line", "add", "dup").code, 1)
    ctx.eq("x.errors.tag_unknown_rev", repo.run("tag", "t", "nope").code, 1)
    ctx.eq("x.errors.tag_delete_missing", repo.run("tag", "-d", "nope").code, 1)
    ctx.eq("x.errors.close_central", repo.run("close", "central").code, 1)
    ctx.eq("x.errors.end_central", repo.run("end", "central").code, 1)
    ctx.eq("x.errors.change_noarg", repo.run("change").code, 2)
    ctx.eq("x.errors.line_noarg", repo.run("line", "add").code, 2)
    ctx.eq("x.errors.usage_unknown", repo.run("nope").code, 2)
    ctx.eq("x.errors.lock_timeout", repo.run("--lock-timeout", "nope", "status").code, 2)
    ctx.eq("x.errors.central_open", repo.line_show("central")["status"], "open")
    ctx.eq("x.errors.central_usable", repo.run("status", "--short").code, 0)
    ctx.eq("x.errors.fsck", repo.run("fsck", "--all-lines").code, 0, critical=True)


@SPEC.scenario(
    "x-scale",
    layer="L3",
    weight=70,
    description="1k vs 10k scaling, content oracle and structural budgets",
)
def x_scale(ctx):
    one_k = ctx.repo("scale-1k")
    for index in range(1000):
        one_k.write(f"d{index // 100}/f{index}.txt", f"one {index}\n")
    start = time.perf_counter()
    one_k.ok("add", ".")
    add_1k = time.perf_counter() - start
    one_k.ok("commit", "-m", "1k")

    ten_k = ctx.repo("scale-10k")
    for index in range(10000):
        ten_k.write(f"d{index // 100}/f{index}.txt", f"one {index}\n")
    start = time.perf_counter()
    ten_k.ok("add", ".", timeout=90)
    add_10k = time.perf_counter() - start
    ten_k.ok("commit", "-m", "10k", timeout=90)

    start = time.perf_counter()
    status = ten_k.status_short()
    status_10k = time.perf_counter() - start
    ctx.eq("x.scale.status_clean", status, [])

    v1 = ten_k.head()
    for index in range(10000):
        ten_k.write(f"d{index // 100}/f{index}.txt", f"two {index}\n")
    ten_k.ok("add", ".", timeout=90)
    ten_k.ok("commit", "-m", "10k v2", timeout=90)
    start = time.perf_counter()
    ten_k.ok("checkout", "--force", v1, timeout=90)
    checkout_10k = time.perf_counter() - start
    start = time.perf_counter()
    fsck = ten_k.run("fsck", "--all-lines", timeout=90)
    fsck_10k = time.perf_counter() - start

    ctx.check("x.scale.add_1k", add_1k < 30.0, f"1k add took {add_1k:.1f}s")
    ctx.check("x.scale.add_10k", add_10k < 60.0, f"10k add took {add_10k:.1f}s")
    ctx.check(
        "x.scale.add_ratio",
        add_1k > 0 and add_10k / add_1k < 40.0,
        f"10k/1k add ratio {add_10k / max(add_1k, 1e-9):.1f} (quadratic would be ~100)",
    )
    ctx.check("x.scale.status", status_10k < 5.0, f"10k status took {status_10k:.2f}s")
    ctx.check("x.scale.checkout", checkout_10k < 30.0, f"10k checkout took {checkout_10k:.2f}s")
    ctx.eq("x.scale.fsck", fsck.code, 0, critical=True)
    ctx.check("x.scale.fsck_time", fsck_10k < 20.0, f"10k fsck took {fsck_10k:.2f}s")

    ctx.eq("x.scale.oracle.0", ten_k.blob_bytes("HEAD", "d0/f0.txt"), b"two 0\n")
    ctx.eq("x.scale.oracle.99", ten_k.blob_bytes("HEAD", "d0/f99.txt"), b"two 99\n")
    ctx.eq("x.scale.oracle.9999", ten_k.blob_bytes("HEAD", "d99/f9999.txt"), b"two 9999\n")
    ctx.ok(
        "x.scale.checkout_head",
        ten_k.run("checkout", "--force", "@", timeout=90),
    )
    ctx.eq("x.scale.status_after", ten_k.status_short(), [])
    ctx.eq(
        "x.scale.fsck_all",
        ten_k.run("fsck", "--all-lines", timeout=90).code,
        0,
        critical=True,
    )

    leftovers = [
        path
        for path in ten_k.metro_paths()
        if path.endswith(".tmp") or path.endswith(".next")
    ]
    ctx.eq("x.scale.temp_leftovers", leftovers, [])
