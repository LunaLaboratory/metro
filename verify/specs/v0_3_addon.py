"""v0.3 addon verification spec (D23 P3).

Exercises the public CLI only: `addon list` / `addon run`, the Timetable v0.1
lifecycle, MetroAPI v1 read-only calls and the worktree.read guards.

The fixture addon is a Node script (`runtime = "node"`). Scenarios skip when
`node` is not available.
"""

from __future__ import annotations

import shutil

from mverify.model import Spec

SPEC = Spec(
    name="v0.3-addon",
    version="1.0.0",
    description="addon run, Timetable lifecycle, MetroAPI read-only and worktree guards",
    pass_line=90.0,
)


ADDON_JS = r"""
const readline = require("node:readline");
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
let nextId = 0;
const pending = new Map();
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");

function call(method, params) {
  return new Promise((resolve, reject) => {
    const id = `a-${++nextId}`;
    pending.set(id, { resolve, reject });
    send({ type: "request", id, method, params });
  });
}

rl.on("line", async (line) => {
  if (line === "") return;
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    return;
  }
  if (message.type === "request" && message.method === "addon.run") {
    const args = message.params.args || [];
    if (args[0] === "before-started") {
      send({ type: "response", id: "m-1", result: { ok: true } });
      return;
    }
    send({ type: "notification", method: "addon.progress", params: { phase: "started" } });
    if (args[0] === "bad-json") {
      process.stdout.write("not json\n");
      return;
    }
    if (args[0] === "huge") {
      process.stdout.write("x".repeat(1024 * 1024 + 32) + "\n");
      return;
    }
    try {
      let result;
      if (args[0] === "perm") {
        const result = {};
        try { await call("repo.head", {}); result.repo = "OK"; } catch (error) { result.repo = error.code; }
        try { await call("worktree.read", { path: "tracked.txt" }); result.worktree = "OK"; } catch (error) { result.worktree = error.code; }
        send({ type: "response", id: "m-1", result: { permissions: result } });
        return;
      }
      if (args[0] === "caps") {
        result = {
          api: process.env.METRO_ADDON_API,
          caps: process.env.METRO_ADDON_CAPABILITIES || "",
          staging: Boolean(process.env.METRO_ADDON_STAGING),
        };
      } else if (args[0] === "apply") {
        const fs = require("node:fs");
        fs.writeFileSync(process.env.METRO_ADDON_STAGING + "/applied.txt", "applied\n");
        const applied = await call("repo.apply", {
          changes: [{ op: "put", path: "applied.txt", staging: "applied.txt" }],
          stage: true,
        });
        result = { applied };
      } else if (args[0] === "apply-ops") {
        const fs = require("node:fs");
        fs.writeFileSync(process.env.METRO_ADDON_STAGING + "/new.txt", "new\n");
        const applied = await call("repo.apply", {
          changes: [
            { op: "put", path: "new.txt", staging: "new.txt" },
            { op: "delete", path: "b.txt" },
            { op: "rename", from: "a.txt", to: "moved.txt" },
          ],
          stage: true,
        });
        result = { applied };
      } else if (args[0] === "guards") {
        const paths = ["../outside", "/etc/passwd", ".metro/config.toml", "src", "missing.txt", "tracked.txt"];
        const codes = {};
        for (const path of paths) {
          try {
            const value = await call("worktree.read", { path });
            codes[path] = { code: "OK", data: value.data, truncated: value.truncated };
          } catch (error) {
            codes[path] = { code: error.code };
          }
        }
        result = { codes };
      } else {
        const head = await call("repo.head", {});
        const status = await call("repo.status", { limit: 50 });
        const lines = await call("repo.lines", {});
        const tags = await call("repo.tags", {});
        const read = await call("worktree.read", { path: "tracked.txt", offset: 0, max_bytes: 4 });
        result = { head, status, lines, tags, read, args };
      }
      send({ type: "response", id: "m-1", result });
    } catch (error) {
      send({ type: "error", id: "m-1", error: { code: error.code || "INTERNAL_ERROR", message: String(error.message || error) } });
    }
    return;
  }
  if (message.type === "response" || message.type === "error") {
    const entry = pending.get(message.id);
    if (!entry) return;
    pending.delete(message.id);
    if (message.type === "response") entry.resolve(message.result);
    else entry.reject(message.error);
    return;
  }
  if (message.type === "notification" && message.method === "addon.shutdown") {
    process.exit(0);
  }
});
"""


def setup(ctx):
    repo = ctx.repo("addon")
    generated = repo.ok("key", "generate")
    key = generated.out.splitlines()[0].strip().removeprefix("key ")
    repo.ok("key", "trust", key, "--owner", "alice")
    return repo, key


def addon_manifest(name="smoke-addon", permissions=("repo.read", "worktree.read")):
    listed = ", ".join(f'"{value}"' for value in permissions)
    return (
        "manifest = 1\n"
        "[package]\n"
        f'name = "{name}"\n'
        'version = "1.0.0"\n'
        "[package.compat]\n"
        'metro = ">=0.1.0,<2.0.0"\n'
        "[addon]\n"
        "api = 1\n"
        'runtime = "node"\n'
        f"permissions = [{listed}]\n"
        "[addon.entry]\n"
        'any = "addon.js"\n'
    )


def build_addon(repo, key, name="smoke-addon", permissions=("repo.read", "worktree.read")):
    source = f"src-{name}"
    repo.write(f"{source}/metro.toml", addon_manifest(name, permissions))
    repo.write(f"{source}/addon.js", ADDON_JS)
    archive = f"{name}.maps"
    repo.ok("addon", "build", source, "--key", key, "--out", archive)
    return archive


def install_addon(ctx, repo, key, name="smoke-addon", permissions=("repo.read", "worktree.read")):
    archive = build_addon(repo, key, name, permissions)
    installed = repo.run("addon", "install", archive, "--json")
    ctx.eq("install.exit", installed.code, 0, critical=True)
    return installed


@SPEC.scenario(
    "list-lifecycle",
    layer="L1",
    weight=20,
    description="addon list shows only addon packages and follows install/remove",
)
def list_lifecycle(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    empty = repo.run("addon", "list", "--json")
    ctx.eq("empty.exit", empty.code, 0)
    ctx.eq("empty.items", empty.json()["addons"], [])

    install_addon(ctx, repo, key)
    data_manifest = 'manifest = 1\n[package]\nname = "data-pkg"\nversion = "1.0.0"\n'
    repo.write("src-data/metro.toml", data_manifest)
    repo.write("src-data/readme.txt", "data\n")
    repo.ok("addon", "build", "src-data", "--key", key, "--out", "data.maps")
    ctx.eq("data.install", repo.run("addon", "install", "data.maps").code, 0)

    listed = repo.ok("addon", "list", "--json").json()["addons"]
    ctx.eq("list.count", len(listed), 1)
    ctx.eq("list.name", listed[0]["name"], "smoke-addon")
    ctx.eq("list.api", listed[0]["api"], 1)
    ctx.eq("list.permissions", listed[0]["permissions"], ["repo.read", "worktree.read"])

    ctx.eq("remove.exit", repo.run("addon", "remove", "smoke-addon").code, 0)
    ctx.eq("after.remove", repo.ok("addon", "list", "--json").json()["addons"], [])


@SPEC.scenario(
    "run-readonly",
    layer="L1",
    weight=40,
    description="addon run: started notification, repo.* results, worktree.read and args",
)
def run_readonly(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    repo.write("tracked.txt", "head\n")
    repo.ok("add", "tracked.txt")
    repo.ok("commit", "-m", "base")
    install_addon(ctx, repo, key)
    repo.ok("add", "src-smoke-addon", "smoke-addon.maps")
    repo.ok("commit", "-m", "addon package")

    ran = repo.run("addon", "run", "smoke-addon", "--json", "--", "read")
    ctx.eq("run.exit", ran.code, 0, critical=True)
    body = ran.json()
    result = body["result"]
    ctx.eq("run.ok", result.get("ok"), None)
    ctx.check(
        "run.head",
        isinstance(result["head"]["head"], str) and result["head"]["head"].startswith("b3:"),
        f"unexpected head: {result['head']!r}",
    )
    ctx.eq("run.line", result["head"]["line"], "central")
    ctx.eq("run.status.clean", result["status"]["clean"], True)
    ctx.eq("run.status.items", result["status"]["items"], [])
    ctx.check(
        "run.lines",
        any(item["name"] == "central" and item["current"] for item in result["lines"]["items"]),
        f"central line missing: {result['lines']!r}",
    )
    ctx.eq("run.tags", result["tags"]["items"], [])
    ctx.eq("run.read.data", result["read"]["data"], "aGVhZA==")
    ctx.eq("run.read.bytes", result["read"]["bytes_read"], 4)
    ctx.eq("run.read.total", result["read"]["total_bytes"], 5)
    ctx.eq("run.read.truncated", result["read"]["truncated"], True)
    ctx.eq("run.args", result["args"], ["read"])

    stderr = repo.run("addon", "run", "smoke-addon", "--json")
    ctx.eq("run.noargs.exit", stderr.code, 0)


@SPEC.scenario(
    "worktree-guards",
    layer="L2",
    weight=25,
    description="worktree.read rejects traversal, absolute paths, .metro and directories",
)
def worktree_guards(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    repo.write("tracked.txt", "head\n")
    repo.write("src/a.txt", "a\n")
    repo.ok("add", "tracked.txt", "src/a.txt")
    repo.ok("commit", "-m", "base")
    install_addon(ctx, repo, key)

    ran = repo.run("addon", "run", "smoke-addon", "--json", "--", "guards")
    ctx.eq("guards.exit", ran.code, 0, critical=True)
    codes = ran.json()["result"]["codes"]
    ctx.eq("guard.traversal", codes["../outside"]["code"], "INVALID_PARAMS", critical=True)
    ctx.eq("guard.absolute", codes["/etc/passwd"]["code"], "INVALID_PARAMS", critical=True)
    ctx.eq("guard.metro", codes[".metro/config.toml"]["code"], "INVALID_PARAMS", critical=True)
    ctx.eq("guard.directory", codes["src"]["code"], "INVALID_PARAMS")
    ctx.eq("guard.missing", codes["missing.txt"]["code"], "NOT_FOUND")
    ctx.eq("guard.ok", codes["tracked.txt"]["code"], "OK")
    ctx.check(
        "guard.no-leak",
        "config" not in str(codes.get(".metro/config.toml", {})),
        "a rejected .metro read leaked content",
    )


@SPEC.scenario(
    "protocol-errors",
    layer="L2",
    weight=15,
    description="invalid JSON, missing started and oversized frames fail without damage",
)
def protocol_errors(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    repo.write("tracked.txt", "head\n")
    repo.ok("add", "tracked.txt")
    repo.ok("commit", "-m", "base")
    install_addon(ctx, repo, key)

    for mode in ("bad-json", "before-started", "huge"):
        ran = repo.run("addon", "run", "smoke-addon", "--json", "--", mode)
        ctx.check(f"{mode}.fails", ran.code != 0, f"addon run should fail for {mode}")
    ctx.eq("protocol.fsck", repo.run("fsck").code, 0, critical=True)


def addon_manifest_v2(name="cap-addon", capabilities=("worktree.write", "repo.stage")):
    listed = ", ".join(f'"{value}"' for value in capabilities)
    return (
        "manifest = 2\n"
        "[package]\n"
        f'name = "{name}"\n'
        'version = "1.0.0"\n'
        "[package.compat]\n"
        'metro = ">=0.1.0,<2.0.0"\n'
        "[addon]\n"
        "api = 2\n"
        'runtime = "node"\n'
        "[addon.capabilities]\n"
        f"allow = [{listed}]\n"
        "[addon.entry]\n"
        'any = "addon.js"\n'
    )


def build_addon_v2(repo, key, name="cap-addon"):
    source = f"src-{name}"
    repo.write(f"{source}/metro.toml", addon_manifest_v2(name))
    repo.write(f"{source}/addon.js", ADDON_JS)
    archive = f"{name}.maps"
    repo.ok("addon", "build", source, "--key", key, "--out", archive)
    return archive


@SPEC.scenario(
    "repo-apply",
    layer="L2",
    weight=15,
    description="repo.apply put+stage and addon apply --rollback",
)
def repo_apply(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    repo.write("base.txt", "base\n")
    repo.ok("add", "base.txt")
    repo.ok("commit", "-m", "base")
    repo.write(
        "src-apply/metro.toml",
        addon_manifest_v2("apply-addon", ("worktree.write", "repo.stage")),
    )
    repo.write("src-apply/addon.js", ADDON_JS)
    repo.ok("addon", "build", "src-apply", "--key", key, "--out", "apply-addon.maps")
    installed = repo.run(
        "addon",
        "install",
        "apply-addon.maps",
        "--grant",
        "worktree.write,repo.stage",
    )
    ctx.eq("apply.install", installed.code, 0, critical=True)

    ran = repo.run("addon", "run", "apply-addon", "--json", "--", "apply")
    ctx.eq("apply.run.exit", ran.code, 0, critical=True)
    applied = ran.json()["result"]["applied"]
    ctx.eq("apply.changed", applied["changed"], ["applied.txt"])
    ctx.eq("apply.staged", applied["staged"], True)
    ctx.check(
        "apply.file",
        repo.path("applied.txt").read_text(encoding="utf-8") == "applied\n",
        "applied.txt content differs",
        headshot=True,
    )
    status = repo.ok("status", "--json").json()
    ctx.check(
        "apply.status",
        any(item["path"] == "applied.txt" and item["status"] == "added" for item in status["staged"]),
        f"applied.txt is not staged: {status}",
    )

    rolled = repo.run("addon", "apply", "--rollback", applied["txid"])
    ctx.eq("apply.rollback.exit", rolled.code, 0, critical=True)
    ctx.check(
        "apply.rollback.file",
        not repo.path("applied.txt").exists(),
        "rollback did not remove the added file",
        headshot=True,
    )


@SPEC.scenario(
    "repo-apply-ops",
    layer="L2",
    weight=15,
    description="repo.apply put/delete/rename and rollback restores every file",
)
def repo_apply_ops(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    repo.write("a.txt", "a\n")
    repo.write("b.txt", "b\n")
    repo.ok("add", "a.txt", "b.txt")
    repo.ok("commit", "-m", "base")
    repo.write(
        "src-ops/metro.toml",
        addon_manifest_v2(
            "ops-addon",
            ("worktree.write", "worktree.delete", "repo.stage"),
        ),
    )
    repo.write("src-ops/addon.js", ADDON_JS)
    repo.ok("addon", "build", "src-ops", "--key", key, "--out", "ops-addon.maps")
    installed = repo.run(
        "addon",
        "install",
        "ops-addon.maps",
        "--grant",
        "worktree.write,worktree.delete,repo.stage",
    )
    ctx.eq("ops.install", installed.code, 0, headshot=True)

    ran = repo.run("addon", "run", "ops-addon", "--json", "--", "apply-ops")
    ctx.eq("ops.run.exit", ran.code, 0, headshot=True)
    applied = ran.json()["result"]["applied"]
    ctx.eq(
        "ops.changed",
        sorted(applied["changed"]),
        ["a.txt", "b.txt", "moved.txt", "new.txt"],
        headshot=True,
    )
    ctx.eq("ops.staged", applied["staged"], True, headshot=True)
    ctx.missing("ops.a.removed", repo.path("a.txt"), headshot=True)
    ctx.missing("ops.b.removed", repo.path("b.txt"), headshot=True)
    ctx.file("ops.moved", repo.path("moved.txt"), "a\n", headshot=True)
    ctx.file("ops.new", repo.path("new.txt"), "new\n", headshot=True)

    rolled = repo.run("addon", "apply", "--rollback", applied["txid"])
    ctx.eq("ops.rollback.exit", rolled.code, 0, headshot=True)
    ctx.file("ops.rollback.a", repo.path("a.txt"), "a\n", headshot=True)
    ctx.file("ops.rollback.b", repo.path("b.txt"), "b\n", headshot=True)
    ctx.missing("ops.rollback.moved", repo.path("moved.txt"), headshot=True)
    ctx.missing("ops.rollback.new", repo.path("new.txt"), headshot=True)


@SPEC.scenario(
    "capability-grant",
    layer="L2",
    weight=10,
    description="manifest=2 capabilities require a matching grant; revoke disables run",
)
def capability_grant(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    repo.write("tracked.txt", "head\n")
    repo.ok("add", "tracked.txt")
    repo.ok("commit", "-m", "base")
    archive = build_addon_v2(repo, key)
    installed = repo.run("addon", "install", archive, "--no-grant")
    ctx.eq("grant.install", installed.code, 0, critical=True)

    listed = repo.ok("addon", "list", "--json").json()["addons"]
    item = next((entry for entry in listed if entry["name"] == "cap-addon"), None)
    ctx.check("grant.listed", item is not None, "cap-addon is not listed")
    if item:
        ctx.eq("grant.state.none", item["grant_state"], "none")
        ctx.eq("grant.requested", item["capabilities_requested"], ["worktree.write", "repo.stage"])

    denied = repo.run("addon", "run", "cap-addon", "--", "caps")
    ctx.bad("grant.denied", denied)

    granted = repo.run(
        "addon", "grant", "cap-addon", "--capabilities", "worktree.write,repo.stage"
    )
    ctx.eq("grant.exit", granted.code, 0, critical=True)
    ran = repo.run("addon", "run", "cap-addon", "--json", "--", "caps")
    ctx.eq("grant.run.exit", ran.code, 0, critical=True)
    result = ran.json()["result"]
    ctx.eq("grant.api", result["api"], "2")
    ctx.eq("grant.caps", result["caps"], "worktree.write,repo.stage")
    ctx.eq("grant.staging", result["staging"], True)

    ctx.eq("grant.revoke", repo.run("addon", "revoke", "cap-addon").code, 0)
    ctx.bad("grant.revoked.run", repo.run("addon", "run", "cap-addon", "--", "caps"))


@SPEC.scenario(
    "permissions",
    layer="L2",
    weight=10,
    description="unknown permissions are rejected; unknown and data packages cannot run",
)
def permissions(ctx):
    if shutil.which("node") is None:
        ctx.skip("node.available", "node is not available")
        return
    repo, key = setup(ctx)
    repo.write("src-bad/metro.toml", addon_manifest("bad-addon", ("repo.read", "repo.write")))
    repo.write("src-bad/addon.js", ADDON_JS)
    built = repo.run("addon", "build", "src-bad", "--key", key, "--out", "bad.maps")
    ctx.bad("bad-permission.build", built)

    install_addon(ctx, repo, key)
    repo.write(
        "src-data/metro.toml",
        'manifest = 1\n[package]\nname = "data-pkg"\nversion = "1.0.0"\n',
    )
    repo.write("src-data/readme.txt", "data\n")
    repo.ok("addon", "build", "src-data", "--key", key, "--out", "data.maps")
    repo.ok("addon", "install", "data.maps")

    perm_archive = build_addon(repo, key, "perm-addon", ("repo.read",))
    ctx.eq("perm.install", repo.run("addon", "install", perm_archive).code, 0)
    ran = repo.run("addon", "run", "perm-addon", "--json", "--", "perm")
    ctx.eq("perm.exit", ran.code, 0, critical=True)
    codes = ran.json()["result"]["permissions"]
    ctx.eq("perm.repo", codes["repo"], "OK")
    ctx.eq("perm.worktree", codes["worktree"], "PERMISSION_DENIED", critical=True)

    ctx.bad("unknown.run", repo.run("addon", "run", "missing-addon"))
    ctx.bad("data.run", repo.run("addon", "run", "data-pkg"))
