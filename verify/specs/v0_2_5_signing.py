"""v0.2.5 signing / policy verification spec.

Only the public CLI is used. Key material is generated into a per-repository
`HOME` so the host's real key directory is never touched.
"""

from __future__ import annotations

from mverify.model import Spec

SPEC = Spec(
    name="v0.2.5-signing",
    version="1.0.0",
    description="Ed25519 commit signing, key trust/revocation and owners policy",
    pass_line=90.0,
)


def signing_env(repo):
    home = repo.path(".keys-home")
    home.mkdir(parents=True, exist_ok=True)
    return {"HOME": str(home), "USERPROFILE": str(home)}


def generate(repo, env):
    result = repo.run("key", "generate", env=env)
    if result.code != 0:
        raise AssertionError(f"key generate failed: {result.err[:200]}")
    first = result.out.splitlines()[0].strip()
    if not first.startswith("key "):
        raise AssertionError(f"unexpected key generate output: {result.out[:200]}")
    return first.split()[1]


def trust(repo, env, key_id, owner):
    return repo.run("key", "trust", key_id, "--owner", owner, env=env)


def sign_commit(repo, env, key_id, path="a.txt", data="one\n", message="signed"):
    repo.write(path, data)
    repo.ok("add", path)
    return repo.run("commit", "-m", message, "--sign", key_id, env=env)


@SPEC.scenario(
    "key-lifecycle",
    layer="L3",
    weight=30,
    description="key generate / list / trust / revoke",
)
def key_lifecycle(ctx):
    repo = ctx.repo("keys")
    env = signing_env(repo)

    first = generate(repo, env)
    second = generate(repo, env)
    ctx.check("key.generate.length", len(first) == 16, first)
    ctx.check("key.generate.distinct", first != second, f"{first} == {second}")
    ctx.check(
        "key.generate.public_file",
        repo.exists(f".metro/keys/{first}.pub"),
        "public key file is missing",
    )

    listed = repo.run("key", "list", "--json", env=env)
    ctx.ok("key.list.exit", listed)
    payload = listed.json()
    keys = {entry["id"]: entry for entry in payload.get("keys", [])}
    ctx.check("key.list.contains", first in keys and second in keys, str(keys))
    ctx.check("key.list.untrusted", not keys[first]["trusted"], str(keys.get(first)))

    trusted = trust(repo, env, first, "alice")
    ctx.ok("key.trust.exit", trusted)
    listed = repo.run("key", "list", "--json", env=env)
    keys = {entry["id"]: entry for entry in listed.json().get("keys", [])}
    ctx.check("key.trust.flag", keys[first]["trusted"], str(keys.get(first)))
    ctx.eq("key.trust.owner", keys[first]["owner"], "alice")

    revoked = repo.run("key", "revoke", first, env=env)
    ctx.ok("key.revoke.exit", revoked)
    listed = repo.run("key", "list", "--json", env=env)
    keys = {entry["id"]: entry for entry in listed.json().get("keys", [])}
    ctx.check("key.revoke.flag", keys[first]["revoked"], str(keys.get(first)))

    ctx.check(
        "key.trust.unknown",
        trust(repo, env, "0011223344556677", "nobody").code != 0,
        "trusting an unknown key must fail",
    )


@SPEC.scenario(
    "signed-commit",
    layer="L3",
    weight=30,
    description="commit --sign writes a v2 commit that verify accepts",
)
def signed_commit(ctx):
    repo = ctx.repo("signed")
    env = signing_env(repo)
    key_id = generate(repo, env)
    ctx.ok("signed.trust", trust(repo, env, key_id, "alice"))

    commit = sign_commit(repo, env, key_id)
    ctx.ok("signed.commit.exit", commit)
    ctx.contains("signed.commit.note", commit.out, "signed")

    verify = repo.run("verify", env=env)
    ctx.ok("signed.verify.exit", verify)
    ctx.contains("signed.verify.line", verify.out, "signed key")

    payload = repo.run("verify", "--json", env=env).json()
    ctx.check("signed.verify.json", payload.get("verify", {}).get("ok") is True, str(payload)[:300])
    commits = payload.get("verify", {}).get("commits", [])
    ctx.check("signed.verify.key", commits and commits[0].get("key") == key_id, str(commits)[:300])
    ctx.check("signed.verify.trusted", commits and commits[0].get("trusted") is True, str(commits)[:300])

    ctx.eq("signed.show", repo.run("show", "HEAD").code, 0)
    ctx.eq("signed.log", repo.run("log", "--oneline").code, 0)
    fsck = repo.run("fsck", env=env)
    ctx.eq("signed.fsck.exit", fsck.code, 0, critical=True)
    ctx.contains("signed.fsck.clean", fsck.out, "0 error(s)")

    history = repo.run("verify", "--all", env=env)
    ctx.ok("signed.history.exit", history)
    ctx.contains("signed.history.line", history.out, "signed")


@SPEC.scenario(
    "trust-and-revocation",
    layer="L2",
    weight=20,
    description="untrusted and revoked keys are rejected",
)
def trust_and_revocation(ctx):
    repo = ctx.repo("trust")
    env = signing_env(repo)
    key_id = generate(repo, env)

    untrusted = sign_commit(repo, env, key_id, path="u.txt", data="u\n", message="untrusted")
    ctx.ok("trust.commit.exit", untrusted)
    verify = repo.run("verify", env=env)
    ctx.check("trust.untrusted.rejected", verify.code != 0, f"exit {verify.code}: {verify.out[:200]}")
    ctx.contains("trust.untrusted.message", verify.out + verify.err, "not trusted")

    ctx.ok("trust.register", trust(repo, env, key_id, "alice"))
    ctx.eq("trust.trusted.accepted", repo.run("verify", env=env).code, 0)

    ctx.ok("trust.revoke", repo.run("key", "revoke", key_id, env=env))
    revoked = repo.run("verify", env=env)
    ctx.check("trust.revoked.rejected", revoked.code != 0, f"exit {revoked.code}")
    ctx.contains("trust.revoked.message", revoked.out + revoked.err, "revoked")

    ctx.check(
        "trust.unknown-key",
        repo.run("commit", "-m", "x", "--sign", "0011223344556677", env=env).code != 0,
        "signing with an unknown key id must fail",
    )


@SPEC.scenario(
    "policy",
    layer="L2",
    weight=10,
    description="owners policy: wrong signer, strict mode and unsigned commits",
)
def policy(ctx):
    repo = ctx.repo("policy")
    env = signing_env(repo)
    alice = generate(repo, env)
    bob = generate(repo, env)
    ctx.ok("policy.trust.alice", trust(repo, env, alice, "alice"))
    ctx.ok("policy.trust.bob", trust(repo, env, bob, "bob"))
    repo.write(
        "owners.toml",
        f"[owners.alice]\nkey = \"{alice}\"\npaths = [\"src/\"]\n\n"
        f"[owners.bob]\nkey = \"{bob}\"\npaths = [\"src/\"]\n",
    )
    repo.write(
        "policy.toml",
        "[policy]\nmode = \"strict\"\nrequire_signature = true\n\n"
        "[policy.paths.\"src/\"]\nowners = [\"alice\"]\n",
    )

    repo.write("src/a.txt", "a\n")
    repo.ok("add", "src/a.txt")
    # strict policy is enforced at commit time: bob is not the src/ owner.
    wrong = repo.run("commit", "-m", "bob", "--sign", bob, env=env)
    ctx.check("policy.wrong-owner.commit_rejected", wrong.code != 0, f"exit {wrong.code}")
    ctx.contains("policy.wrong-owner.message", wrong.out + wrong.err, "src/")

    repo.write("src/b.txt", "b\n")
    repo.ok("add", "src/b.txt")
    ctx.ok("policy.alice.commit", repo.run("commit", "-m", "alice", "--sign", alice, env=env))
    ctx.eq("policy.owner.accepted", repo.run("verify", env=env).code, 0)
    ctx.eq("policy.fsck", repo.run("fsck", env=env).code, 0, critical=True)

    # strict + required signature: an unsigned commit is refused at commit time.
    repo.write("src/c.txt", "c\n")
    repo.ok("add", "src/c.txt")
    unsigned = repo.run("commit", "-m", "unsigned")
    ctx.check(
        "policy.unsigned.commit_rejected",
        unsigned.code != 0,
        "strict mode accepted an unsigned commit",
    )
    ctx.contains(
        "policy.unsigned.message",
        unsigned.out + unsigned.err,
        "not signed",
    )
    ctx.eq("policy.unsigned.verify_clean", repo.run("verify", env=env).code, 0)
    ctx.eq("policy.unsigned.fsck", repo.run("fsck", env=env).code, 0, critical=True)

    warn = ctx.repo("policy-warn")
    warn.write("policy.toml", "[policy]\nmode = \"warn\"\nrequire_signature = true\n")
    warn.write("a.txt", "one\n")
    warn.ok("add", "a.txt")
    warn.ok("commit", "-m", "unsigned")
    warned = warn.run("verify", env=signing_env(warn))
    ctx.eq("policy.warn.exit", warned.code, 0)
    ctx.contains("policy.warn.status", warned.out, "warning")
    ctx.contains("policy.warn.unsigned", warned.out, "unsigned")


@SPEC.scenario(
    "audit-chain",
    layer="L2",
    weight=10,
    description="audit log hash chain: tampering fails fsck, a partial tail is repaired",
)
def audit_chain(ctx):
    repo = ctx.repo("audit")
    repo.commit_file("a.txt", "one\n", "one")
    repo.commit_file("a.txt", "two\n", "two")
    path = ".metro/audit/log.jsonl"
    log = repo.read_text(path)
    ctx.check("audit.records", log.count('"hash":"') >= 2, log[:200])

    clean = repo.run("fsck")
    ctx.eq("audit.clean.exit", clean.code, 0, critical=True)
    ctx.contains("audit.clean.no-error", clean.out, "0 error(s)")

    tampered = log.replace('"action":"commit"', '"action":"tampered"', 1)
    ctx.check("audit.tamper.changed", tampered != log, "audit record was not rewritten")
    repo.write(path, tampered)
    rejected = repo.run("fsck")
    ctx.check("audit.tamper.rejected", rejected.code != 0, f"exit {rejected.code}")
    ctx.contains("audit.tamper.message", rejected.out + rejected.err, "audit")

    # Restore a clean log, then append an incomplete record: fsck warns but the
    # next commit repairs the tail and keeps the chain valid.
    repo.write(path, log)
    repo.write(path, log + '{"ts":1')
    partial = repo.run("fsck")
    ctx.eq("audit.partial.exit", partial.code, 0)
    ctx.contains("audit.partial.warning", partial.out, "incomplete")
    repo.write("b.txt", "three\n")
    repo.ok("add", "b.txt")
    repo.ok("commit", "-m", "after partial")
    healed = repo.run("fsck")
    ctx.eq("audit.healed.exit", healed.code, 0, critical=True)
    ctx.contains("audit.healed.chained", repo.read_text(path), '"hash":"')

