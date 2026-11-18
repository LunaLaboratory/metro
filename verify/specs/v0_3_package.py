"""v0.3 package verification spec (D23 P2).

Exercises the public CLI only: build/sign, install, registry, trust, tampering,
dependencies, update and registry path validation.
"""

from __future__ import annotations

from mverify.model import Spec

SPEC = Spec(
    name="v0.3-package",
    version="1.0.0",
    description="signed .maps install registry, trust and dependency checks",
    pass_line=90.0,
)


def setup(ctx):
    repo = ctx.repo("package")
    generated = repo.ok("key", "generate")
    key = generated.out.splitlines()[0].strip().removeprefix("key ")
    repo.ok("key", "trust", key, "--owner", "alice")
    return repo, key


def manifest(name, version, dependencies=None, compat=None):
    text = f'manifest = 1\n[package]\nname = "{name}"\nversion = "{version}"\n'
    if compat:
        text += f'[package.compat]\nmetro = "{compat}"\n'
    if dependencies:
        text += "[package.dependencies]\n"
        for dependency, requirement in dependencies.items():
            text += f'{dependency} = "{requirement}"\n'
    return text


def build(repo, key, name, version, files, dependencies=None, compat=None):
    source = f"src-{name}-{version}"
    repo.write(f"{source}/metro.toml", manifest(name, version, dependencies, compat))
    for path, data in files.items():
        repo.write(f"{source}/{path}", data)
    archive = f"{name}-{version}.maps"
    built = repo.ok("addon", "build", source, "--key", key, "--out", archive, "--json")
    return archive, built.json()["package"]


@SPEC.scenario(
    "install-lifecycle",
    layer="L1",
    weight=55,
    description="build, install, list, show, verify, tamper detection and remove",
)
def install_lifecycle(ctx):
    repo, key = setup(ctx)
    archive, built = build(
        repo,
        key,
        "demo",
        "1.0.0",
        {"a.txt": "one\n", "docs/b.txt": "two\n"},
    )
    ctx.eq("build.exit", repo.run("addon", "build", "src-demo-1.0.0", "--key", key, "--out", "again.maps").code, 0)
    ctx.eq("build.name", built["name"], "demo")
    ctx.eq("build.version", built["version"], "1.0.0")

    installed = repo.run("addon", "install", archive, "--json")
    ctx.eq("install.exit", installed.code, 0, critical=True)
    ctx.eq("install.name", installed.json()["package"]["name"], "demo")
    ctx.eq("install.version", installed.json()["package"]["version"], "1.0.0")
    ctx.check(
        "install.file",
        repo.path(".metro/packages/demo/1.0.0/docs/b.txt").read_text(encoding="utf-8") == "two\n",
        "installed file content differs",
    )
    ctx.check(
        "install.manifest",
        repo.path(".metro/packages/demo/1.0.0/metro.toml").is_file(),
        "manifest is not installed",
    )

    listed = repo.ok("addon", "list", "--all", "--json").json()
    ctx.eq("list.count", len(listed["addons"]), 1)
    ctx.eq("list.name", listed["addons"][0]["name"], "demo")

    shown = repo.ok("addon", "show", "demo", "--json").json()["package"]
    ctx.eq("show.digest", shown["digest"], built["digest"])
    ctx.eq("show.owner", shown["owner"], "alice")

    verify = repo.run("addon", "verify", "demo", "--json")
    ctx.eq("verify.exit", verify.code, 0, critical=True)
    ctx.eq("verify.ok", verify.json()["verification"]["ok"], True)
    archive_verify = repo.run("addon", "verify", archive, "--json")
    ctx.eq("verify.archive.exit", archive_verify.code, 0)
    ctx.eq("verify.archive.ok", archive_verify.json()["verification"]["ok"], True)

    repo.write(".metro/packages/demo/1.0.0/a.txt", "tampered\n")
    tampered = repo.run("addon", "verify", "demo", "--json")
    ctx.eq("verify.tamper.exit", tampered.code, 1, critical=True)
    ctx.eq("verify.tamper.digest", tampered.json()["verification"]["digest_valid"], False)

    repaired = repo.run("addon", "install", archive, "--force")
    ctx.eq("repair.exit", repaired.code, 0, critical=True)
    ctx.eq("repair.verify", repo.run("addon", "verify", "demo").code, 0)

    removed = repo.run("addon", "remove", "demo")
    ctx.eq("remove.exit", removed.code, 0)
    ctx.eq("remove.count", len(repo.ok("addon", "list", "--all", "--json").json()["addons"]), 0)
    ctx.check(
        "remove.directory",
        not repo.path(".metro/packages/demo").exists(),
        "package directory remains after remove",
    )


@SPEC.scenario(
    "trust-and-tamper",
    layer="L2",
    weight=30,
    description="unknown key, untrusted key, tampered tar, key id swap and alg swap",
)
def trust_and_tamper(ctx):
    repo, key = setup(ctx)
    archive, built = build(repo, key, "demo", "1.0.0", {"a.txt": "one\n"})
    ctx.eq("trust.install", repo.run("addon", "install", archive).code, 0, critical=True)

    other = repo.ok("key", "generate").out.splitlines()[0].strip().removeprefix("key ")
    untrusted_archive, _ = build(repo, other, "other", "1.0.0", {"a.txt": "other\n"})
    untrusted = repo.run("addon", "install", untrusted_archive)
    ctx.check("trust.untrusted.install", untrusted.code != 0, untrusted.err[:200])
    untrusted_verify = repo.run("addon", "verify", untrusted_archive, "--json")
    ctx.eq("trust.untrusted.verify.exit", untrusted_verify.code, 1)
    ctx.eq("trust.untrusted.verify.ok", untrusted_verify.json()["verification"]["ok"], False)
    ctx.eq(
        "trust.untrusted.not_installed",
        len(repo.ok("addon", "list", "--all", "--json").json()["addons"]),
        1,
    )

    data = bytearray(repo.path(archive).read_bytes())
    data[512] ^= 0x01
    repo.path("tampered.maps").write_bytes(bytes(data))
    tampered = repo.run("addon", "verify", "tampered.maps", "--json")
    ctx.eq("tamper.tar.verify.exit", tampered.code, 1, critical=True)
    ctx.eq("tamper.tar.signature", tampered.json()["verification"]["signature_valid"], False)
    ctx.check(
        "tamper.tar.install",
        repo.run("addon", "install", "tampered.maps").code != 0,
        "tampered archive was installed",
    )

    swapped = bytearray(repo.path(archive).read_bytes())
    footer = len(swapped) - 76
    swapped[footer + 2 : footer + 10] = bytes.fromhex(other)
    repo.path("swapped.maps").write_bytes(bytes(swapped))
    key_swap = repo.run("addon", "verify", "swapped.maps", "--json")
    ctx.eq("tamper.keyid.exit", key_swap.code, 1, critical=True)
    ctx.eq("tamper.keyid.signature", key_swap.json()["verification"]["signature_valid"], False)

    alg = bytearray(repo.path(archive).read_bytes())
    alg[len(alg) - 76 + 1] = 2
    repo.path("alg.maps").write_bytes(bytes(alg))
    ctx.check("tamper.alg.verify", repo.run("addon", "verify", "alg.maps").code != 0, "alg swap accepted")
    ctx.check("tamper.alg.install", repo.run("addon", "install", "alg.maps").code != 0, "alg swap installed")

    ctx.eq(
        "tamper.original.intact",
        repo.run("addon", "verify", "demo").code,
        0,
    )
    ctx.eq("tamper.digest", built["digest"], repo.ok("addon", "show", "demo", "--json").json()["package"]["digest"])


@SPEC.scenario(
    "dependencies-and-update",
    layer="L3",
    weight=15,
    description="dependency existence/version, cycles, remove protection, update and registry paths",
)
def dependencies_and_update(ctx):
    repo, key = setup(ctx)
    base, _ = build(repo, key, "base", "1.0.0", {"base.txt": "base\n"})
    ctx.eq("deps.base.install", repo.run("addon", "install", base).code, 0)

    app, _ = build(
        repo,
        key,
        "app",
        "1.0.0",
        {"app.txt": "app\n"},
        dependencies={"base": "^1"},
    )
    ctx.eq("deps.app.install", repo.run("addon", "install", app).code, 0)
    ctx.eq("deps.app.verify", repo.run("addon", "verify", "app").code, 0)

    missing, _ = build(
        repo,
        key,
        "missing",
        "1.0.0",
        {"missing.txt": "missing\n"},
        dependencies={"nope": "^1"},
    )
    ctx.check("deps.missing", repo.run("addon", "install", missing).code != 0, "missing dependency accepted")

    wrong, _ = build(
        repo,
        key,
        "wrong",
        "1.0.0",
        {"wrong.txt": "wrong\n"},
        dependencies={"base": "^2"},
    )
    ctx.check("deps.version", repo.run("addon", "install", wrong).code != 0, "version mismatch accepted")

    cycle, _ = build(
        repo,
        key,
        "base",
        "2.0.0",
        {"base.txt": "v2\n"},
        dependencies={"app": "^1"},
    )
    ctx.check(
        "deps.cycle",
        repo.run("addon", "install", cycle, "--update").code != 0,
        "dependency cycle accepted",
    )
    ctx.eq("deps.cycle.kept", repo.ok("addon", "show", "base", "--json").json()["package"]["version"], "1.0.0")

    ctx.check(
        "deps.remove.blocked",
        repo.run("addon", "remove", "base").code != 0,
        "dependent package was removed",
    )
    ctx.eq("deps.remove.force", repo.run("addon", "remove", "base", "--force").code, 0)
    broken = repo.run("addon", "verify", "app", "--json")
    ctx.eq("deps.broken.exit", broken.code, 1)
    ctx.eq("deps.broken.ok", broken.json()["verification"]["dependencies_ok"], False)

    tool, _ = build(repo, key, "tool", "1.0.0", {"tool.txt": "one\n"})
    ctx.eq("update.v1", repo.run("addon", "install", tool).code, 0)
    tool2, _ = build(repo, key, "tool", "2.0.0", {"tool.txt": "two\n"})
    ctx.check("update.required", repo.run("addon", "install", tool2).code != 0, "update was implicit")
    ctx.eq("update.install", repo.run("addon", "install", tool2, "--update").code, 0)
    ctx.eq("update.version", repo.ok("addon", "show", "tool", "--json").json()["package"]["version"], "2.0.0")
    ctx.check(
        "update.old_gone",
        not repo.path(".metro/packages/tool/1.0.0").exists(),
        "old version directory remains",
    )

    repo.write(
        ".metro/packages/installed.toml",
        'version = 1\n\n[packages."../escape"]\nversion = "1.0.0"\n'
        f'digest = "{"0" * 64}"\nkey_id = "{"0" * 16}"\nsignature = "{"0" * 128}"\n',
    )
    ctx.check("registry.traversal", repo.run("addon", "list", "--all").code != 0, "malicious registry accepted")
    ctx.check(
        "registry.outside",
        not repo.path("../escape").exists(),
        "registry traversal touched the parent directory",
    )
