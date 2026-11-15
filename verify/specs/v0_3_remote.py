"""v0.3 remote verification spec (D12).

Uses the local `file://` transport (child `metro serve --stdio`), which shares
the protocol, signature checks and ref updates with the SSH transport. The
verification harness shares one HOME, so the signing key is available to every
clone; public keys still have to be copied and trusted explicitly (the remote's
trust store is never imported automatically).
"""

from __future__ import annotations

from mverify.metro import Repo
from mverify.model import Spec

SPEC = Spec(
    name="v0.3-remote",
    version="1.0.0",
    description="clone / fetch / push / pull over the remote protocol",
    pass_line=90.0,
)

OWNER = "alice"


def new_clone(ctx, name):
    """Create an empty directory (no init) for `metro clone`."""
    return Repo(ctx, ctx.scenario_dir / name)


def clone_into(ctx, origin, name):
    target = new_clone(ctx, name)
    url = f"file://{origin.root.as_posix()}"
    result = target.run("clone", url, str(target.root))
    return target, result


def share_key(origin, clone, key_id):
    data = origin.read(f".metro/keys/{key_id}.pub")
    clone.write(f".metro/keys/{key_id}.pub", data)
    clone.ok("key", "trust", key_id, "--owner", OWNER)


def signed_commit(repo, key_id, path, data, message):
    repo.write(path, data)
    repo.ok("add", path)
    return repo.run("commit", "-m", message, "--sign", key_id)


def make_origin(ctx, name="origin"):
    origin = ctx.repo(name)
    generated = origin.run("key", "generate")
    if generated.code != 0:
        raise AssertionError(f"key generate failed: {generated.err[:200]}")
    key_id = generated.out.splitlines()[0].split()[1]
    origin.ok("key", "trust", key_id, "--owner", OWNER)
    signed_commit(origin, key_id, "a.txt", "one\n", "base")
    return origin, key_id


@SPEC.scenario(
    "clone-and-fetch",
    layer="L3",
    weight=40,
    description="clone contents and fetch remote updates into a tracking ref",
)
def clone_and_fetch(ctx):
    origin, key_id = make_origin(ctx)
    clone, cloned = clone_into(ctx, origin, "clone1")
    ctx.eq("remote.clone.exit", cloned.code, 0, critical=True)
    ctx.eq("remote.clone.a", clone.read_text("a.txt"), "one\n")
    ctx.eq("remote.clone.status", clone.status_short(), [])
    ctx.eq("remote.clone.fsck", clone.run("fsck").code, 0, critical=True)
    listed = clone.run("remote", "list")
    ctx.ok("remote.list.exit", listed)
    ctx.contains("remote.list.url", listed.out, "origin")

    signed_commit(origin, key_id, "a.txt", "two\n", "second")
    fetched = clone.run("fetch", "--json")
    ctx.eq("remote.fetch.exit", fetched.code, 0, critical=True)
    payload = fetched.json().get("fetch", {})
    ctx.check("remote.fetch.objects", payload.get("objects", 0) >= 4, str(payload)[:200])
    ctx.check("remote.fetch.written", payload.get("written", 0) > 0, str(payload)[:200])
    ctx.eq(
        "remote.fetch.local_untouched",
        clone.read_text("a.txt"),
        "one\n",
    )

    again = clone.run("fetch", "--json").json().get("fetch", {})
    ctx.eq("remote.fetch.idempotent", again.get("written"), 0)


@SPEC.scenario(
    "push",
    layer="L2",
    weight=35,
    description="push requires signatures and only fast-forwards",
)
def push(ctx):
    origin, key_id = make_origin(ctx, "push-origin")
    clone, _ = clone_into(ctx, origin, "push-clone")
    share_key(origin, clone, key_id)

    # Unsigned commits are refused by the receiver even when policy is `warn`.
    clone.write("a.txt", "unsigned\n")
    clone.ok("add", "a.txt")
    clone.ok("commit", "-m", "unsigned")
    rejected = clone.run("push")
    ctx.check("remote.push.unsigned.exit", rejected.code != 0, f"exit {rejected.code}")
    ctx.contains("remote.push.unsigned.message", rejected.out + rejected.err, "unsigned")

    # A fresh clone, signed commit, fast-forward push.
    clone2, _ = clone_into(ctx, origin, "push-clone2")
    share_key(origin, clone2, key_id)
    pushed = signed_commit(clone2, key_id, "a.txt", "signed\n", "signed push")
    ctx.ok("remote.push.commit.exit", pushed)
    result = clone2.run("push")
    ctx.eq("remote.push.exit", result.code, 0, critical=True)
    ctx.contains("remote.push.output", result.out, "pushed")
    verify = origin.run("verify")
    ctx.eq("remote.push.remote_verify", verify.code, 0, critical=True)
    ctx.contains("remote.push.remote_line", verify.out, "signed")

    # A clone that is behind cannot fast-forward the remote.
    stale, _ = clone_into(ctx, origin, "push-stale")
    share_key(origin, stale, key_id)
    origin.ok("checkout", "--force", "HEAD")
    signed_commit(origin, key_id, "b.txt", "origin moved\n", "origin move")
    signed_commit(stale, key_id, "c.txt", "stale\n", "stale")
    stale_push = stale.run("push")
    ctx.check(
        "remote.push.non_ff.exit",
        stale_push.code != 0,
        f"exit {stale_push.code}",
    )
    ctx.contains(
        "remote.push.non_ff.message",
        stale_push.out + stale_push.err,
        "fast-forward",
    )


@SPEC.scenario(
    "pull",
    layer="L3",
    weight=25,
    description="pull fast-forwards or merges after verifying the remote head",
)
def pull(ctx):
    origin, key_id = make_origin(ctx, "pull-origin")
    clone, _ = clone_into(ctx, origin, "pull-clone")
    share_key(origin, clone, key_id)

    origin.ok("checkout", "--force", "HEAD")
    signed_commit(origin, key_id, "a.txt", "origin two\n", "origin two")
    pulled = clone.run("pull")
    ctx.eq("remote.pull.ff.exit", pulled.code, 0, critical=True)
    ctx.contains("remote.pull.ff.output", pulled.out, "fast-forward")
    ctx.eq("remote.pull.ff.file", clone.read_text("a.txt"), "origin two\n")
    ctx.eq("remote.pull.ff.fsck", clone.run("fsck").code, 0, critical=True)

    # Diverge on the same file: pull must stop with a conflict, then abort.
    origin.ok("checkout", "--force", "HEAD")
    signed_commit(origin, key_id, "a.txt", "origin three\n", "origin three")
    signed_commit(clone, key_id, "a.txt", "clone three\n", "clone three")
    conflict = clone.run("pull")
    ctx.check("remote.pull.conflict.exit", conflict.code != 0, f"exit {conflict.code}")
    ctx.contains("remote.pull.conflict.marker", clone.read_text("a.txt"), "<<<<<<< HEAD")
    abort = clone.run("merge", "--abort")
    ctx.eq("remote.pull.abort.exit", abort.code, 0, critical=True)
    ctx.eq("remote.pull.abort.file", clone.read_text("a.txt"), "clone three\n")
    ctx.eq("remote.pull.abort.fsck", clone.run("fsck").code, 0)
