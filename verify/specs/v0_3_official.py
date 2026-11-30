"""v0.3 official trust verification (D31 / OFFICIAL-TRUST.md).

Runs against a debug/test binary so the debug-only `METRO_OFFICIAL_KEYS` and
`METRO_OFFICIAL_ALLOWLIST` overrides can replace the compiled release set.
Every check here is a Headshot-Exam question: a trust bypass is never a
partial-credit failure.
"""

from __future__ import annotations

import json
import platform

from mverify.model import Spec

SPEC = Spec(
    name="v0.3-official",
    version="1.0.0",
    description="official key/allowlist/platform profile, device revoke and official repo.commit",
    pass_line=90.0,
)

OFFICIAL_ADDON = r'''#!/usr/bin/env python3
import json
import os
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def read_message():
    line = sys.stdin.readline()
    if not line:
        return None
    try:
        return json.loads(line)
    except json.JSONDecodeError:
        return None


for line in sys.stdin:
    try:
        message = json.loads(line)
    except json.JSONDecodeError:
        continue
    if message.get("method") == "addon.shutdown":
        sys.exit(0)
    if message.get("type") != "request" or message.get("method") != "addon.run":
        continue
    send({"type": "notification", "method": "addon.progress", "params": {"phase": "started"}})
    args = message.get("params", {}).get("args") or []
    if args and args[0] == "commit":
        staging = os.environ["METRO_ADDON_STAGING"]
        with open(os.path.join(staging, "official.txt"), "w", encoding="utf-8") as handle:
            handle.write("official\n")
        send({
            "type": "request",
            "id": "a-1",
            "method": "repo.apply",
            "params": {
                "changes": [{"op": "put", "path": "official.txt", "staging": "official.txt"}],
                "stage": True,
                "commit": {"message": "official commit"},
            },
        })
        reply = None
        while True:
            incoming = read_message()
            if incoming is None:
                break
            if incoming.get("type") in ("response", "error") and incoming.get("id") == "a-1":
                reply = incoming
                break
        if reply and reply.get("type") == "response":
            send({"type": "response", "id": "m-1", "result": reply.get("result")})
        else:
            error = (reply or {}).get("error") or {
                "code": "INTERNAL_ERROR",
                "message": "no repo.apply response",
            }
            send({"type": "error", "id": "m-1", "error": error})
        continue
    send({"type": "response", "id": "m-1", "result": {"ok": True}})
'''


def host_platform() -> str:
    system = platform.system().lower()
    machine = platform.machine().lower()
    if system == "linux":
        arch = {"x86_64": "x86_64", "amd64": "x86_64", "aarch64": "aarch64", "arm64": "aarch64"}.get(machine)
        return f"linux-{arch or machine}"
    if system == "darwin":
        arch = "aarch64" if machine in ("arm64", "aarch64") else "x86_64"
        return f"macos-{arch}"
    if system == "windows":
        arch = "aarch64" if machine in ("arm64", "aarch64") else "x86_64"
        return f"windows-{arch}"
    return f"{system}-{machine}"


PLATFORM = host_platform()


def setup_key(repo, key_name="official"):
    generated = repo.ok("key", "generate", "--json")
    data = json.loads(generated.out)["generated"]
    key_id = data["key"]
    public = repo.root / data["public"]
    repo.ok("key", "trust", key_id, "--owner", "alice")
    return key_id, public.read_bytes().hex()


def manifest(name, official=True, capabilities=("worktree.write", "repo.stage", "repo.commit")):
    listed = ", ".join(f'"{value}"' for value in capabilities)
    native = "[addon.native]\nofficial = true\n" if official else ""
    return (
        "manifest = 2\n"
        "[package]\n"
        f'name = "{name}"\n'
        'version = "1.0.0"\n'
        "[package.compat]\n"
        'metro = ">=0.1.0,<2.0.0"\n'
        "[addon]\n"
        "api = 2\n"
        'runtime = "exec"\n'
        "[addon.capabilities]\n"
        f"allow = [{listed}]\n"
        f"{native}"
        "[addon.entry]\n"
        f'{PLATFORM} = "addon.py"\n'
    )


def build(repo, key_id, name="official-addon", official=True):
    source = f"src-{name}"
    repo.write(f"{source}/metro.toml", manifest(name, official))
    repo.write(f"{source}/addon.py", OFFICIAL_ADDON)
    archive = f"{name}.maps"
    built = repo.ok("addon", "build", source, "--key", key_id, "--out", archive, "--json")
    data = json.loads(built.out)["package"]
    return archive, data["archive_digest"], data["key_id"]


def write_fixtures(repo, key_id, public_key, digest, *, platforms=None, allowlist=None):
    keys = repo.root / "official-keys.toml"
    keys.write_text(
        "[[keys]]\n"
        f'key_id = "{key_id}"\n'
        f'public_key = "{public_key}"\n'
        "not_before = 0\n"
        'status = "active"\n',
        encoding="utf-8",
    )
    allow = repo.root / "official-allowlist.toml"
    if allowlist is None:
        platform_list = ", ".join(f'"{item}"' for item in (platforms or [PLATFORM]))
        allowlist = (
            "version = 1\n"
            "[[addons]]\n"
            'name = "official-addon"\n'
            'version = "1.0.0"\n'
            f'digest = "{digest}"\n'
            f"platforms = [{platform_list}]\n"
        )
    allow.write_text(allowlist, encoding="utf-8")
    device = repo.root / "device.toml"
    return {
        "METRO_OFFICIAL_KEYS": str(keys),
        "METRO_OFFICIAL_ALLOWLIST": str(allow),
        "METRO_DEVICE_CONFIG": str(device),
    }


def official_json(result):
    return json.loads(result.out)["official"]


@SPEC.scenario(
    "positive-profile",
    layer="L2",
    weight=20,
    description="official key + digest + platform passes and is visible",
)
def positive_profile(ctx):
    repo = ctx.repo("positive")
    key_id, public_key = setup_key(repo)
    archive, digest, built_key = build(repo, key_id)
    env = write_fixtures(repo, key_id, public_key, digest)

    verified = repo.run("official", "verify", archive, "--json", env=env)
    status = official_json(verified)
    ctx.eq("official.positive.exit", verified.code, 0, headshot=True)
    ctx.eq("official.positive.profile", status["official"], True, headshot=True)
    ctx.eq("official.positive.key_found", status["key_found"], True, headshot=True)
    ctx.eq("official.positive.digest", status["digest_allowed"], True, headshot=True)
    ctx.eq("official.positive.platform", status["platform_covered"], True, headshot=True)
    ctx.eq("official.positive.built_key", built_key, key_id, headshot=True)

    listed = repo.run("official", "list", "--json", env=env)
    keys = json.loads(listed.out)["keys"]
    ctx.eq("official.list.exit", listed.code, 0, headshot=True)
    ctx.eq("official.list.status", keys[0]["status"], "active", headshot=True)
    allow = json.loads(repo.run("official", "allowlist", "--json", env=env).out)
    ctx.eq("official.allowlist.digest", allow["addons"][0]["digest"], digest, headshot=True)


@SPEC.scenario(
    "negative-key",
    layer="L2",
    weight=15,
    description="a signer outside the official key set is rejected",
)
def negative_key(ctx):
    repo = ctx.repo("negative-key")
    key_id, public_key = setup_key(repo)
    archive, digest, _ = build(repo, key_id)
    other_id, other_public = setup_key(repo, "other")
    env = write_fixtures(repo, other_id, other_public, digest)
    verified = repo.run("official", "verify", archive, "--json", env=env)
    status = official_json(verified)
    ctx.eq("official.badkey.exit", verified.code, 1, headshot=True)
    ctx.eq("official.badkey.official", status["official"], False, headshot=True)
    ctx.eq("official.badkey.key_found", status["key_found"], False, headshot=True)


@SPEC.scenario(
    "negative-digest",
    layer="L2",
    weight=10,
    description="an allowlist entry with a different digest is rejected",
)
def negative_digest(ctx):
    repo = ctx.repo("negative-digest")
    key_id, public_key = setup_key(repo)
    archive, digest, _ = build(repo, key_id)
    env = write_fixtures(repo, key_id, public_key, "0" * 64)
    verified = repo.run("official", "verify", archive, "--json", env=env)
    status = official_json(verified)
    ctx.eq("official.baddigest.exit", verified.code, 1, headshot=True)
    ctx.eq("official.baddigest.official", status["official"], False, headshot=True)
    ctx.eq("official.baddigest.digest", status["digest_allowed"], False, headshot=True)


@SPEC.scenario(
    "negative-platform",
    layer="L2",
    weight=10,
    description="an allowlist entry without the host platform is rejected",
)
def negative_platform(ctx):
    repo = ctx.repo("negative-platform")
    key_id, public_key = setup_key(repo)
    archive, digest, _ = build(repo, key_id)
    foreign = "windows-x86_64" if PLATFORM != "windows-x86_64" else "linux-x86_64"
    env = write_fixtures(repo, key_id, public_key, digest, platforms=[foreign])
    verified = repo.run("official", "verify", archive, "--json", env=env)
    status = official_json(verified)
    ctx.eq("official.badplatform.exit", verified.code, 1, headshot=True)
    ctx.eq("official.badplatform.official", status["official"], False, headshot=True)
    ctx.eq("official.badplatform.platform", status["platform_covered"], False, headshot=True)


@SPEC.scenario(
    "fail-closed",
    layer="L2",
    weight=10,
    description="empty key set and corrupt allowlist fail closed",
)
def fail_closed(ctx):
    repo = ctx.repo("fail-closed")
    key_id, public_key = setup_key(repo)
    archive, digest, _ = build(repo, key_id)
    env = write_fixtures(repo, key_id, public_key, digest)
    empty_keys = repo.root / "empty-keys.toml"
    empty_keys.write_text("keys = []\n", encoding="utf-8")
    empty_env = {**env, "METRO_OFFICIAL_KEYS": str(empty_keys)}
    verified = repo.run("official", "verify", archive, "--json", env=empty_env)
    status = official_json(verified)
    ctx.eq("official.empty.exit", verified.code, 1, headshot=True)
    ctx.eq("official.empty.official", status["official"], False, headshot=True)

    corrupt = repo.root / "corrupt-allowlist.toml"
    corrupt.write_text("version = 1\n[[addons]]\n", encoding="utf-8")
    corrupt_env = {**env, "METRO_OFFICIAL_ALLOWLIST": str(corrupt)}
    verified = repo.run("official", "verify", archive, "--json", env=corrupt_env)
    status = official_json(verified)
    ctx.eq("official.corrupt.exit", verified.code, 1, headshot=True)
    ctx.eq("official.corrupt.official", status["official"], False, headshot=True)
    ctx.check(
        "official.corrupt.issue",
        bool(status["issues"]),
        "expected an allowlist issue",
        headshot=True,
    )


@SPEC.scenario(
    "device-revoke",
    layer="L2",
    weight=15,
    description="official revoke persists and disables the key on this device",
)
def device_revoke(ctx):
    repo = ctx.repo("revoke")
    key_id, public_key = setup_key(repo)
    archive, digest, _ = build(repo, key_id)
    env = write_fixtures(repo, key_id, public_key, digest)
    before = repo.run("official", "verify", archive, "--json", env=env)
    ctx.eq("official.revoke.before", official_json(before)["official"], True, headshot=True)

    revoked = repo.run("official", "revoke", key_id, "--reason", "test", "--yes", "--json", env=env)
    ctx.eq("official.revoke.exit", revoked.code, 0, headshot=True)
    ctx.eq("official.revoke.already", json.loads(revoked.out)["revoked"]["already"], False, headshot=True)
    again = repo.run("official", "revoke", key_id, "--yes", "--json", env=env)
    ctx.eq("official.revoke.idempotent", json.loads(again.out)["revoked"]["already"], True, headshot=True)

    after = repo.run("official", "verify", archive, "--json", env=env)
    status = official_json(after)
    ctx.eq("official.revoke.official", status["official"], False, headshot=True)
    ctx.eq("official.revoke.flag", status["key_revoked"], True, headshot=True)

    listed = json.loads(repo.run("official", "list", "--json", env=env).out)["keys"]
    ctx.eq("official.revoke.list", listed[0]["status"], "revoked", headshot=True)
    device = (repo.root / "device.toml").read_text(encoding="utf-8")
    ctx.contains("official.revoke.persisted", device, key_id, headshot=True)


@SPEC.scenario(
    "official-repo-commit",
    layer="L2",
    weight=20,
    description="repo.commit grant/apply succeeds only for an official addon",
)
def official_repo_commit(ctx):
    repo = ctx.repo("commit")
    key_id, public_key = setup_key(repo)
    archive, digest, _ = build(repo, key_id)
    env = write_fixtures(repo, key_id, public_key, digest)
    repo.write("base.txt", "base\n")
    repo.ok("add", "base.txt")
    repo.ok("commit", "-m", "base")

    installed = repo.run("addon", "install", archive, "--no-grant", "--json", env=env)
    ctx.eq("official.commit.install", installed.code, 0, headshot=True)
    granted = repo.run(
        "addon", "grant", "official-addon",
        "--capabilities", "worktree.write,repo.stage,repo.commit",
        "--json", env=env,
    )
    ctx.eq("official.commit.grant", granted.code, 0, headshot=True)
    ran = repo.run("addon", "run", "official-addon", "--json", "--", "commit", env=env)
    ctx.eq("official.commit.run", ran.code, 0, headshot=True)
    applied = json.loads(ran.out)["result"]
    ctx.eq("official.commit.changed", applied["changed"], ["official.txt"], headshot=True)
    ctx.eq("official.commit.staged", applied["staged"], True, headshot=True)
    ctx.eq("official.commit.head", repo.run("show", "HEAD").code, 0, headshot=True)
    ctx.contains("official.commit.file", repo.read("official.txt").decode(), "official", headshot=True)

    # The same addon with a non-official key must not obtain repo.commit.
    non_key, non_public = setup_key(repo, "non-official")
    non_archive, non_digest, _ = build(repo, non_key, name="non-official-addon", official=False)
    non_env = write_fixtures(repo, non_key, non_public, non_digest)
    non_install = repo.run("addon", "install", non_archive, "--no-grant", "--json", env=non_env)
    ctx.eq("official.commit.nonofficial.install", non_install.code, 0, headshot=True)
    denied = repo.run(
        "addon", "grant", "non-official-addon",
        "--capabilities", "worktree.write,repo.stage,repo.commit",
        "--json", env=non_env,
    )
    ctx.bad("official.commit.nonofficial.denied", denied, headshot=True)
