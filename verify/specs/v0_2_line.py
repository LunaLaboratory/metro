"""v0.2 line-model verification spec.

Only the public CLI is used. Each scenario records independent named checks;
scenarios carry the weight, so a missing feature loses its own group without
zeroing the rest of the suite.

Groups and weights (100 total):
    contract          2
    base-core         6
    base-status       5
    base-checkout     5
    line-create       6
    line-list-show    4
    line-rename       4
    change-switch     8
    change-worktree   6
    tag               5
    close             4
    end               4
    line-names        6
    tag-names         4
    paths             3
    data-safety       8
    option-isolation  3
    invariants        8
    crash             9
"""

from __future__ import annotations

import re
from pathlib import Path

from mverify.metro import Repo
from mverify.model import CheckFailure, Spec

SPEC = Spec(
    name="v0.2-line",
    version="1.0.0",
    description="v0.2 line model on top of the v0.1 baseline (CLI only)",
    pass_line=90.0,
)


def at(ctx, cwd, *args):
    return Repo(ctx, Path(cwd)).run(*args)


def slug(text: str) -> str:
    cleaned = re.sub(r"[^A-Za-z0-9_.-]+", "_", text)[:40].strip("_")
    return cleaned or "empty"


def same_commit(left, right) -> bool:
    """Compare commit ids that may be full, short or prefixed with a type tag."""
    if not left or not right:
        return False
    left_text = str(left).split(":")[-1]
    right_text = str(right).split(":")[-1]
    return (
        left_text == right_text
        or left_text.startswith(right_text)
        or right_text.startswith(left_text)
    )


def tag_head(repo, name):
    for tag in repo.tag_list():
        if tag.get("name") == name:
            return tag.get("head")
    return None


UNICODE_FILE = "unicode-\u65e5\u672c\u8a9e.txt"

INVALID_LINE_NAMES = [
    "",
    " ",
    "central",
    "a/b",
    "a\\b",
    "..",
    ".",
    ".hidden",
    "trail.",
    "-x",
    "--json",
    "a b",
    "a\tb",
    "a:b",
    "a*b",
    "a?b",
    'a"b',
    "a'b",
    "a|b",
    "a<b",
    "a>b",
    "a,b",
    "a;b",
    "a=b",
    "a[b]",
    "x/../y",
    "../x",
    "x/..",
    "a" * 65,
    "f" * 32,
    "0" * 32,
    "日本語",
    "a\u00a0b",
]

VALID_LINE_NAMES = [
    "a",
    "A1",
    "a.b",
    "a_b",
    "a-b",
    "x..y",
    "0" * 31,
    "0" * 33,
    "feature-1",
    "v1.0",
    "a" * 64,
]

INVALID_TAG_NAMES = [
    "",
    " ",
    "..",
    ".",
    ".hidden",
    "trail.",
    "a/b",
    "a\\b",
    "../x",
    "x/..",
    "a b",
    "a\tb",
    "a:b",
    "a*b",
    "a?b",
    'a"b',
    "a'b",
    "a|b",
    "a<b",
    "a>b",
    "a,b",
    "a;b",
    "a=b",
    "a[b]",
    "a" * 65,
    "日本語",
]


# ---------------------------------------------------------------- L0 contract
@SPEC.scenario(
    "contract",
    layer="L0",
    weight=2,
    description="binary contract: help, version, usage errors, JSON errors",
)
def contract(ctx):
    empty = ctx.repo("empty", init=False)
    version = empty.run("--version")
    ctx.ok("contract.version.exit", version)
    ctx.check(
        "contract.version.text",
        version.out.strip().startswith("metro "),
        f"unexpected version output: {version.out!r}",
    )
    short = empty.run("-V")
    ctx.ok("contract.short_version.exit", short)
    ctx.eq("contract.short_version.same", short.out.strip(), version.out.strip())

    help_result = empty.run("--help")
    ctx.ok("contract.help.exit", help_result)
    for needle in ("line add", "change", "close", "end", "tag"):
        ctx.contains(f"contract.help.{slug(needle)}", help_result.out, needle)
    ctx.contains("contract.help.usage", help_result.out, "usage: metro")

    noargs = empty.run()
    ctx.eq("contract.noargs.exit", noargs.code, 2)
    ctx.contains("contract.noargs.usage", noargs.out, "usage: metro")

    unknown = empty.run("nope")
    ctx.eq("contract.unknown_command.exit", unknown.code, 2)
    ctx.contains("contract.unknown_command.message", unknown.err, "unknown command")
    ctx.not_contains("contract.unknown_command.stdout", unknown.out, "usage: metro")

    bad_option = empty.run("--nope", "status")
    ctx.eq("contract.unknown_option.exit", bad_option.code, 2)
    ctx.contains("contract.unknown_option.message", bad_option.err, "unknown global option")

    missing_line = empty.run("--line")
    ctx.eq("contract.line_missing_value.exit", missing_line.code, 2)
    ctx.contains("contract.line_missing_value.message", missing_line.err, "--line requires")

    bad_timeout = empty.run("--lock-timeout", "nope", "status")
    ctx.eq("contract.lock_timeout_invalid.exit", bad_timeout.code, 2)
    ctx.contains("contract.lock_timeout_invalid.message", bad_timeout.err, "number")

    json_error = empty.run("--json", "nope")
    ctx.eq("contract.json_error.exit", json_error.code, 2)
    payload_text = json_error.err.strip()
    ctx.check(
        "contract.json_error.is_json",
        payload_text.startswith("{"),
        f"stderr is not JSON: {payload_text[:200]!r}",
    )
    ctx.contains("contract.json_error.code_field", payload_text, '"code":"usage"')


# --------------------------------------------------------------- L1 base core
@SPEC.scenario(
    "base-core",
    layer="L1",
    weight=6,
    description="v0.1 commands: init/add/commit/log/show/status/diff/fsck/recover",
)
def base_core(ctx):
    repo = ctx.repo("base", init=False)

    ctx.ok("base.init.exit", repo.run("init"))
    ctx.exists("base.init.metro_dir", repo.path(".metro"))
    ctx.exists("base.init.config", repo.path(".metro/config.toml"))
    ctx.eq("base.init.again.exit", repo.run("init").code, 1)

    sub = ctx.scenario_dir / "nested"
    ctx.ok("base.init.subdir.exit", at(ctx, ctx.scenario_dir, "init", "nested"))
    ctx.exists("base.init.subdir.metro", sub / ".metro")

    repo.write("a.txt", "one\n")
    add = repo.add("a.txt")
    ctx.ok("base.add.exit", add)
    ctx.contains("base.add.output", add.out, "1")
    ctx.eq("base.add.duplicate.exit", repo.add("a.txt").code, 0)

    ctx.eq("base.add.missing.exit", repo.run("add", "nope.txt").code, 1)
    ctx.contains("base.add.missing.message", repo.run("add", "nope.txt").err, "not found")
    ctx.eq("base.add.protected.exit", repo.run("add", ".metro/config.toml").code, 1)
    ctx.eq("base.add.parent.exit", repo.run("add", "../escape.txt").code, 1)
    ctx.eq("base.add.absolute.exit", repo.run("add", "/etc/hostname").code, 1)
    ctx.eq("base.add.noarg.exit", repo.run("add").code, 2)

    commit = repo.commit("one")
    ctx.ok("base.commit.exit", commit)
    ctx.contains("base.commit.message", commit.out, "one")
    ctx.contains("base.commit.short_id", commit.out, "[")

    ctx.eq("base.commit.missing_message.exit", repo.run("commit").code, 2)
    ctx.eq("base.commit.extra_arg.exit", repo.run("commit", "-m", "x", "y").code, 2)

    ctx.eq("base.log.count", len(repo.log_oneline()), 1)
    ctx.contains("base.log.oneline.format", repo.log_oneline()[0], "one")
    entries = repo.log()
    ctx.eq("base.log.json.count", len(entries), 1)
    ctx.eq("base.log.json.message", entries[0]["message"].strip(), "one")
    ctx.check(
        "base.log.json.has_tree",
        isinstance(entries[0].get("tree"), str) and entries[0]["tree"],
        f"missing tree: {entries[0]}",
    )
    ctx.eq("base.log.json.author", entries[0]["author"]["name"], "verify")
    ctx.eq("base.log.limit", len(repo.run("log", "-n", "1", "--oneline").out.splitlines()), 1)

    head = repo.head()
    ctx.check(
        "base.show.head.exit",
        repo.run("show", "HEAD").code == 0,
        "show HEAD failed",
    )
    payload = repo.ok("show", "HEAD", "--json").json()
    ctx.eq("base.show.head.type", payload["type"], "commit")
    ctx.eq("base.show.head.id_matches", payload["id"], head)
    ctx.eq("base.show.head.message", payload["message"].strip(), "one")
    ctx.eq("base.show.head.parents", payload["parents"], [])
    tree_entries = repo.tree_entries(payload["tree"])
    ctx.eq("base.show.tree.entries", [entry["name"] for entry in tree_entries], ["a.txt"])
    ctx.eq("base.show.blob.content", repo.blob_bytes("HEAD", "a.txt"), b"one\n")
    ctx.eq("base.show.unknown.exit", repo.run("show", "nope").code, 1)

    status = repo.status()
    ctx.eq("base.status.clean.staged", status["staged"], [])
    ctx.eq("base.status.clean.unstaged", status["unstaged"], [])
    ctx.eq("base.status.clean.untracked", status["untracked"], [])
    ctx.eq("base.status.clean.head_matches", status["head"], head)
    ctx.eq("base.status.clean.short", repo.status_short(), [])

    repo.write("a.txt", "two\n")
    ctx.eq("base.status.modified.short", repo.status_short(), [" M a.txt"])
    modified = repo.status()["unstaged"]
    ctx.eq("base.status.modified.json_path", modified[0]["path"], "a.txt")
    ctx.eq("base.status.modified.json_kind", modified[0]["status"], "modified")
    ctx.contains("base.diff.worktree", repo.ok("diff").out, "+two")
    ctx.eq("base.diff.staged.empty", repo.ok("diff", "--staged").out.strip(), "")

    repo.add("a.txt")
    staged = repo.status()["staged"]
    ctx.eq("base.status.staged.json_path", staged[0]["path"], "a.txt")
    ctx.eq("base.status.staged.json_kind", staged[0]["status"], "modified")
    ctx.contains("base.diff.staged.after_add", repo.ok("diff", "--staged").out, "+two")
    ctx.ok("base.commit.second", repo.commit("two"))

    entries = repo.log()
    ctx.eq("base.log.order", entries[0]["message"].strip(), "two")
    ctx.eq("base.log.parent", entries[0]["parents"], [entries[1]["id"]])
    ctx.eq("base.log.two_count", len(entries), 2)
    ctx.ok("base.diff.revisions", repo.run("diff", entries[1]["id"], entries[0]["id"]))

    repo.write("b.txt", "new\n")
    ctx.eq("base.status.untracked.short", repo.status_short(), ["?? b.txt"])
    ctx.eq("base.status.untracked.json", repo.status()["untracked"], ["b.txt"])
    add_all = repo.add_all()
    ctx.ok("base.add_all.exit", add_all)
    ctx.contains("base.add_all.output", add_all.out, "tracked")
    ctx.eq("base.add_all.untracked_kept", repo.status()["untracked"], ["b.txt"])

    repo.remove("a.txt")
    deleted = repo.status()["unstaged"]
    ctx.eq("base.status.deleted.json_kind", deleted[0]["status"], "deleted")
    ctx.contains("base.status.deleted.short", "\n".join(repo.status_short()), " D a.txt")
    repo.ok("add", "-A")
    ctx.eq("base.status.deleted.staged_kind", repo.status()["staged"][0]["status"], "deleted")
    ctx.ok("base.commit.deletion", repo.commit("remove a"))
    ctx.missing("base.commit.deletion.file", repo.path("a.txt"))
    ctx.eq(
        "base.show.deleted_tree",
        [entry["name"] for entry in repo.tree_entries(repo.commit_tree("HEAD"))],
        [],
    )

    fsck = repo.run("fsck")
    ctx.eq("base.fsck.exit", fsck.code, 0)
    ctx.contains("base.fsck.summary", fsck.out, "0 error(s)")
    fsck_json = repo.ok("fsck", "--json").json()
    ctx.eq("base.fsck.json_errors", fsck_json.get("errors", []), [])
    ctx.ok("base.recover.exit", repo.run("recover"))
    ctx.eq("base.recover.extra_arg.exit", repo.run("recover", "x").code, 2)

    # --repo works from outside the worktree.
    outside = at(ctx, ctx.scenario_dir, "--repo", "base", "status", "--short")
    ctx.ok("base.repo_flag.exit", outside)


# ------------------------------------------------------------- L1 base status
@SPEC.scenario(
    "base-status",
    layer="L1",
    weight=5,
    description="long status output and per-section reporting",
)
def base_status(ctx):
    repo = ctx.repo("status")
    repo.commit_file("a.txt", "one\n", "first")

    clean = repo.ok("status")
    ctx.contains("base.status.long.clean.line", clean.out, "On line")
    ctx.contains("base.status.long.clean.nothing", clean.out, "nothing to commit")

    repo.write("a.txt", "two\n")
    modified = repo.ok("status")
    ctx.contains("base.status.long.modified.path", modified.out, "a.txt")
    ctx.contains("base.status.long.modified.hint", modified.out.lower(), "not staged")

    repo.add("a.txt")
    staged = repo.ok("status")
    ctx.contains("base.status.long.staged.path", staged.out, "a.txt")
    ctx.contains("base.status.long.staged.hint", staged.out.lower(), "commit")

    repo.write("untracked.txt", "u\n")
    untracked = repo.ok("status")
    ctx.contains("base.status.long.untracked.path", untracked.out, "untracked.txt")
    ctx.contains("base.status.long.untracked.hint", untracked.out.lower(), "untracked")

    ctx.contains("base.status.short.staged_code", "\n".join(repo.status_short()), "M  a.txt")
    ctx.contains("base.status.short.untracked_code", "\n".join(repo.status_short()), "?? untracked.txt")

    repo.write("a.txt", "two\n")
    ctx.eq(
        "base.status.long.relpath",
        "a.txt" in repo.ok("status").out,
        True,
    )
    ctx.eq("base.status.json.untracked_only", repo.status()["untracked"], ["untracked.txt"])


# ----------------------------------------------------------- L1 base checkout
@SPEC.scenario(
    "base-checkout",
    layer="L1",
    weight=5,
    description="checkout restores a tree, keeps untracked files, refuses dirty worktrees",
)
def base_checkout(ctx):
    repo = ctx.repo("checkout")
    repo.commit_file("a.txt", "v1\n", "v1")
    repo.commit_file("both.txt", "v1\n", "v1 both")
    v1 = repo.head()
    repo.commit_file("a.txt", "v2\n", "v2")
    repo.commit_file("v2only.txt", "only\n", "v2 only")
    v2 = repo.head()

    force = repo.run("checkout", "--force", v1)
    ctx.ok("base.checkout.force.exit", force)
    ctx.eq("base.checkout.force.content", repo.read("a.txt"), b"v1\n")
    ctx.eq("base.checkout.force.both", repo.read("both.txt"), b"v1\n")
    ctx.missing("base.checkout.force.removed", repo.path("v2only.txt"))
    ctx.eq("base.checkout.force.fsck", repo.run("fsck").code, 0)

    at_head = repo.run("checkout", "--force", "@")
    ctx.ok("base.checkout.at.exit", at_head)
    ctx.eq("base.checkout.at.content", repo.read("a.txt"), b"v2\n")
    ctx.exists("base.checkout.at.restored", repo.path("v2only.txt"))

    ctx.ok("base.checkout.head.exit", repo.run("checkout", "--force", "HEAD"))
    ctx.ok("base.checkout.short.exit", repo.run("checkout", "--force", v2.split(":")[-1][:8]))

    repo.write("keep.txt", "keep\n")
    repo.ok("checkout", "--force", v1)
    ctx.eq("base.checkout.untracked.kept", repo.read("keep.txt"), b"keep\n")
    ctx.eq("base.checkout.untracked.status", repo.status()["untracked"], ["keep.txt"])
    repo.ok("checkout", "--force", v2)
    ctx.exists("base.checkout.untracked.still_there", repo.path("keep.txt"))

    ctx.eq("base.checkout.unknown.exit", repo.run("checkout", "--force", "nope").code, 1)
    ctx.eq("base.checkout.noarg.exit", repo.run("checkout").code, 2)
    ctx.eq("base.checkout.two_revs.exit", repo.run("checkout", "--force", v1, v2).code, 2)

    repo.write("a.txt", "dirty\n")
    dirty = repo.run("checkout", v1)
    ctx.eq("base.checkout.dirty.exit", dirty.code, 1)
    ctx.eq("base.checkout.dirty.content_intact", repo.read("a.txt"), b"dirty\n")
    repo.ok("checkout", "--force", v2)

    repo.write("a.txt", "v2\n")
    clean = repo.run("checkout", v1)
    ctx.eq("base.checkout.clean.exit", clean.code, 0)
    ctx.eq("base.checkout.clean.content", repo.read("a.txt"), b"v1\n")
    ctx.eq("base.checkout.clean.fsck", repo.run("fsck").code, 0)
    ctx.eq("base.checkout.clean.ref_unmoved", repo.status()["head"], v2)


# ------------------------------------------------------------ L1 line create
@SPEC.scenario(
    "line-create",
    layer="L1",
    weight=6,
    description="line add/list/show and fork metadata",
)
def line_create(ctx):
    repo = ctx.repo("lines")
    repo.commit_file("a.txt", "one\n", "one")
    head = repo.head()

    created = repo.add_line("feature")
    ctx.ok("line.add.exit", created)
    ctx.contains("line.add.output.name", created.out, "feature")

    listing = repo.line_names()
    ctx.contains("line.list.includes_feature", listing, "feature")
    ctx.contains("line.list.includes_central", listing, "central")
    central_entry = repo.line_entry("central")
    ctx.check(
        "line.list.current_marker",
        bool(central_entry) and central_entry.get("current") is True,
        f"central entry: {central_entry}",
    )
    feature_entry = repo.line_entry("feature")
    ctx.check(
        "line.list.feature_not_current",
        bool(feature_entry) and feature_entry.get("current") is False,
        f"feature entry: {feature_entry}",
    )
    ctx.eq("line.list.open_status", (feature_entry or {}).get("status"), "open")

    shown = repo.line_show("feature")
    ctx.eq("line.show.name", shown["name"], "feature")
    ctx.eq("line.show.status", shown["status"], "open")
    ctx.check("line.show.head", same_commit(shown.get("head"), head), f"head {shown.get('head')!r}")
    ctx.check("line.show.parent", same_commit(shown.get("parent"), head), f"parent {shown.get('parent')!r}")
    ctx.eq("line.show.parent_line", shown.get("parent_line"), "central")
    ctx.eq("line.show.current", shown.get("current"), False)
    ctx.eq("line.show.id_length", len(shown["id"]), 32)
    ctx.check(
        "line.show.id_is_hex",
        all(ch in "0123456789abcdef" for ch in shown["id"]),
        f"not hex: {shown['id']}",
    )

    feature_id = repo.line_id("feature")
    by_id = repo.line_show(feature_id)
    ctx.eq("line.show.by_id", by_id["name"], "feature")
    ctx.check("line.show.by_id.head", same_commit(by_id.get("head"), head), f"head {by_id.get('head')!r}")

    fork_log = repo.ok("--line", "feature", "log", "--oneline")
    ctx.contains("line.fork.log_contains_source", fork_log.out, "one")
    ctx.check("line.fork.head", same_commit(repo.line_head("feature"), head), "fork head differs")
    ctx.eq("line.fork.parent_line", (repo.line_entry("feature") or {}).get("parent_line"), "central")

    ctx.eq("line.add.duplicate.exit", repo.add_line("feature").code, 1)
    ctx.eq("line.add.central.exit", repo.add_line("central").code, 1)
    ctx.eq("line.add.noarg.exit", repo.run("line", "add").code, 2)
    ctx.eq("line.add.two_names.exit", repo.run("line", "add", "a", "b").code, 2)
    ctx.eq("line.add.from_missing_value.exit", repo.run("line", "add", "x", "--from").code, 2)
    ctx.eq("line.add.from_bad.exit", repo.add_line("x", from_="nope").code, 1)

    repo.commit_file("b.txt", "two\n", "two")
    older = repo.log()[-1]["id"]
    from_rev = repo.add_line("fromrev", from_=older)
    ctx.ok("line.add.from.exit", from_rev)
    ctx.check(
        "line.add.from.parent",
        same_commit(repo.line_show("fromrev").get("parent"), older),
        f"parent {repo.line_show('fromrev').get('parent')!r} != {older!r}",
    )
    ctx.check(
        "line.add.from.head",
        same_commit(repo.line_head("fromrev"), older),
        "fork head is not the requested revision",
    )
    ctx.check(
        "line.add.from.not_head",
        not same_commit(repo.line_head("fromrev"), repo.head()),
        "fork head equals HEAD; --from was ignored",
    )

    ctx.eq("line.add.list_count", len(repo.line_names()), 3)

    unborn = ctx.repo("unborn")
    ctx.ok("line.add.unborn.exit", unborn.add_line("feature"))
    unborn_show = unborn.line_show("feature")
    ctx.eq("line.add.unborn.head", unborn_show.get("head"), None)
    ctx.eq("line.add.unborn.parent", unborn_show.get("parent"), None)
    ctx.eq("line.add.unborn.list_count", len(unborn.line_names()), 2)


# --------------------------------------------------------- L1 line list/show
@SPEC.scenario(
    "line-list-show",
    layer="L1",
    weight=4,
    description="line list/show JSON shapes and isolation between lines",
)
def line_list_show(ctx):
    repo = ctx.repo("listing")
    repo.commit_file("a.txt", "one\n", "one")
    head = repo.head()
    repo.add_line("feature")
    repo.add_line("other")

    listing = repo.line_list()
    ctx.eq("line.list.json.count", len(listing), 3)
    ctx.eq("line.list.json.names_sorted", sorted(item["name"] for item in listing), ["central", "feature", "other"])
    ctx.eq("line.list.json.current_count", sum(1 for item in listing if item.get("current")), 1)
    central = repo.line_entry("central") or {}
    ctx.check("line.list.json.central_head", same_commit(central.get("head"), head), f"head {central.get('head')!r}")
    ctx.eq("line.list.json.central_parent", central.get("parent"), None)
    ctx.eq("line.list.json.central_parent_line", central.get("parent_line"), "")
    ctx.eq("line.list.text.marker_count", repo.ok("line", "list").out.count("*"), 1)
    ctx.eq("line.list.all_same_when_open", len(repo.line_list(all_=True)), 3)
    ctx.eq("line.list.text.id_prefix", repo.line_id("feature")[:8], repo.line_show("feature")["id"][:8])
    ctx.check(
        "line.list.show.head_agree",
        same_commit(repo.line_show("feature").get("head"), (repo.line_entry("feature") or {}).get("head")),
        "line list and line show disagree on the head",
    )

    ctx.eq("line.show.unknown.exit", repo.run("line", "show", "nope").code, 1)
    ctx.eq("line.show.noarg.exit", repo.run("line", "show").code, 2)
    ctx.eq("line.show.two_args.exit", repo.run("line", "show", "a", "b").code, 2)
    ctx.eq("line.show.central", repo.line_show("central")["name"], "central")
    ctx.eq("line.show.central_parent", repo.line_show("central").get("parent"), None)
    ctx.eq("line.list.bad_option.exit", repo.run("line", "list", "--nope").code, 2)
    ctx.eq("line.unknown_subcommand.exit", repo.run("line", "nope").code, 2)
    ctx.eq("line.no_subcommand.exit", repo.run("line").code, 2)


# ------------------------------------------------------------ L1 line rename
@SPEC.scenario(
    "line-rename",
    layer="L1",
    weight=4,
    description="line rename keeps identity and metadata",
)
def line_rename(ctx):
    repo = ctx.repo("rename")
    repo.commit_file("a.txt", "one\n", "one")
    head = repo.head()
    repo.add_line("feature")
    feature_id = repo.line_id("feature")
    feature_meta = repo.line_show("feature")

    renamed = repo.run("line", "rename", "feature", "feat2")
    ctx.ok("line.rename.exit", renamed)
    ctx.contains("line.rename.output.old", renamed.out, "feature")
    ctx.contains("line.rename.output.new", renamed.out, "feat2")
    ctx.contains("line.rename.listed", repo.line_names(), "feat2")
    ctx.not_contains("line.rename.old_gone", repo.line_names(), "feature")
    ctx.eq("line.rename.id_stable", repo.line_id("feat2"), feature_id)
    shown = repo.line_show("feat2")
    ctx.eq("line.rename.name", shown["name"], "feat2")
    ctx.check("line.rename.head_stable", same_commit(shown.get("head"), head), f"head {shown.get('head')!r}")
    ctx.eq("line.rename.parent_line_stable", shown.get("parent_line"), "central")
    ctx.eq("line.rename.parent_stable", shown.get("parent"), feature_meta.get("parent"))
    ctx.eq("line.rename.current_marker", (repo.line_entry("central") or {}).get("current"), True)
    ctx.eq("line.rename.old_show.exit", repo.run("line", "show", "feature").code, 1)
    ctx.ok("line.rename.log", repo.run("--line", "feat2", "log", "--oneline"))
    ctx.eq("line.rename.old_line_opt.exit", repo.run("--line", "feature", "log").code, 1)
    ctx.eq("line.rename.duplicate.exit", repo.run("line", "rename", "feat2", "central").code, 1)
    ctx.eq("line.rename.unknown.exit", repo.run("line", "rename", "nope", "x").code, 1)
    ctx.eq("line.rename.noarg.exit", repo.run("line", "rename").code, 2)
    ctx.eq("line.rename.one_arg.exit", repo.run("line", "rename", "feat2").code, 2)
    ctx.eq("line.rename.three_args.exit", repo.run("line", "rename", "a", "b", "c").code, 2)
    ctx.eq("line.rename.json_name", repo.ok("line", "rename", "feat2", "feat3", "--json").json()["line"]["name"], "feat3")


# ------------------------------------------------------------ L1 change: switch
@SPEC.scenario(
    "change-switch",
    layer="L1",
    weight=8,
    description="change switches the worktree, index and current line",
)
def change_switch(ctx):
    repo = ctx.repo("switch")
    repo.commit_file("a.txt", "central\n", "central-1")
    central_id = repo.line_id("central")
    repo.add_line("feature")
    feature_id = repo.line_id("feature")
    repo.write("keep.txt", "keep\n")

    changed = repo.run("change", "feature")
    ctx.ok("change.switch.exit", changed)
    ctx.contains("change.switch.output", changed.out, "feature")
    ctx.eq("change.switch.current_file", repo.current_id(), feature_id)
    ctx.eq("change.switch.marker", (repo.line_entry("feature") or {}).get("current"), True)
    ctx.eq("change.switch.central_marker", (repo.line_entry("central") or {}).get("current"), False)
    ctx.eq("change.switch.status_clean", repo.status_short(), ["?? keep.txt"])
    ctx.eq("change.switch.a_content", repo.read("a.txt"), b"central\n")
    ctx.eq("change.switch.untracked_kept", repo.read("keep.txt"), b"keep\n")
    ctx.eq("change.switch.fsck", repo.run("fsck").code, 0)

    repo.commit_file("b.txt", "feature\n", "feature-1")
    central_log = repo.ok("--line", "central", "log", "--oneline").out
    ctx.not_contains("change.switch.central_log_isolated", central_log, "feature-1")
    feature_log = repo.ok("--line", "feature", "log", "--oneline").out
    ctx.contains("change.switch.feature_log_own", feature_log, "feature-1")
    ctx.contains("change.switch.feature_log_fork", feature_log, "central-1")

    back = repo.run("change", "central")
    ctx.ok("change.back.exit", back)
    ctx.eq("change.back.current_file", repo.current_id(), central_id)
    ctx.eq("change.back.a_content", repo.read("a.txt"), b"central\n")
    ctx.missing("change.back.b_removed", repo.path("b.txt"))
    ctx.eq("change.back.untracked_kept", repo.read("keep.txt"), b"keep\n")
    ctx.eq("change.back.status_clean", [line for line in repo.status_short() if not line.startswith("??")], [])
    ctx.eq("change.back.fsck", repo.run("fsck").code, 0)

    same = repo.run("change", "central")
    ctx.ok("change.same.exit", same)
    ctx.eq("change.same.current", repo.current_id(), central_id)

    by_id = repo.run("change", feature_id)
    ctx.ok("change.by_id.exit", by_id)
    ctx.eq("change.by_id.current", repo.current_id(), feature_id)
    ctx.ok("change.back_again", repo.run("change", "central"))
    ctx.eq("change.by_id.file_restored", repo.read("a.txt"), b"central\n")

    before = repo.current_id()
    unknown = repo.run("change", "no-such-line")
    ctx.eq("change.unknown.exit", unknown.code, 1)
    ctx.eq("change.unknown.current_unchanged", repo.current_id(), before)
    ctx.eq("change.unknown.fsck", repo.run("fsck").code, 0)

    ctx.eq("change.noarg.exit", repo.run("change").code, 2)
    ctx.eq("change.two_lines.exit", repo.run("change", "central", "feature").code, 2)

    json = repo.run("--json", "change", "feature")
    ctx.ok("change.json.exit", json)
    if json.code == 0:
        try:
            payload = json.json()
            ctx.eq("change.json.name", payload["line"]["name"], "feature")
            ctx.eq("change.json.current", payload["line"].get("current"), True)
        except CheckFailure as error:
            ctx.check("change.json.shape", False, str(error))
    ctx.ok("change.json.back", repo.run("change", "central"))


# -------------------------------------------------------- L1 change: worktree
@SPEC.scenario(
    "change-worktree",
    layer="L1",
    weight=6,
    description="change rewrites only tracked paths and keeps untracked files",
)
def change_worktree(ctx):
    repo = ctx.repo("worktree")
    repo.write("a.txt", "central\n")
    repo.write("dir/x.txt", "x\n")
    repo.add("a.txt", "dir/x.txt")
    repo.commit("central")
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.write("a.txt", "feature\n")
    repo.write("b.txt", "b\n")
    repo.remove("dir/x.txt")
    repo.add("a.txt", "b.txt")
    repo.ok("add", "-A")
    repo.commit("feature")
    repo.write("keep.txt", "keep\n")
    repo.write("dir/keep2.txt", "keep2\n")

    ctx.ok("change.worktree.to_central", repo.run("change", "central"))
    ctx.eq("change.worktree.a", repo.read("a.txt"), b"central\n")
    ctx.eq("change.worktree.x_restored", repo.read("dir/x.txt"), b"x\n")
    ctx.missing("change.worktree.b_removed", repo.path("b.txt"))
    ctx.eq("change.worktree.keep_root", repo.read("keep.txt"), b"keep\n")
    ctx.eq("change.worktree.keep_nested", repo.read("dir/keep2.txt"), b"keep2\n")
    ctx.eq("change.worktree.status_untracked", sorted(repo.status()["untracked"]), ["dir/keep2.txt", "keep.txt"])
    ctx.eq("change.worktree.fsck", repo.run("fsck").code, 0)

    ctx.eq("change.worktree.oracle_a", repo.blob_bytes("HEAD", "a.txt"), repo.read("a.txt"))
    ctx.eq("change.worktree.oracle_x", repo.blob_bytes("HEAD", "dir/x.txt"), repo.read("dir/x.txt"))

    ctx.ok("change.worktree.to_feature", repo.run("change", "feature"))
    ctx.eq("change.worktree.feature_a", repo.read("a.txt"), b"feature\n")
    ctx.exists("change.worktree.feature_b", repo.path("b.txt"))
    ctx.missing("change.worktree.feature_x_removed", repo.path("dir/x.txt"))
    ctx.eq("change.worktree.feature_untracked", repo.read("keep.txt"), b"keep\n")
    ctx.eq("change.worktree.oracle_feature", repo.blob_bytes("HEAD", "a.txt"), repo.read("a.txt"))

    repo.write("a.txt", "dirty\n")
    dirty = repo.run("change", "central")
    ctx.eq("change.worktree.dirty.exit", dirty.code, 1)
    ctx.eq("change.worktree.dirty.content", repo.read("a.txt"), b"dirty\n")
    ctx.eq("change.worktree.dirty.current", repo.current_id(), repo.line_id("feature"))
    ctx.eq("change.worktree.dirty.status", repo.status()["unstaged"][0]["status"], "modified")
    ctx.eq("change.worktree.dirty.fsck", repo.run("fsck").code, 0)

    ctx.ok("change.worktree.force", repo.run("change", "central", "--force"))
    ctx.eq("change.worktree.force.content", repo.read("a.txt"), b"central\n")
    ctx.eq("change.worktree.force.untracked", repo.read("keep.txt"), b"keep\n")

    repo.write("a.txt", "staged\n")
    repo.add("a.txt")
    repo.write("a.txt", "staged-plus-worktree\n")
    staged = repo.run("change", "feature")
    ctx.eq("change.worktree.staged.exit", staged.code, 1)
    ctx.eq("change.worktree.staged.index", repo.status()["staged"][0]["path"], "a.txt")
    ctx.ok("change.worktree.staged.force", repo.run("change", "feature", "--force"))
    ctx.eq("change.worktree.staged.force.content", repo.read("a.txt"), b"feature\n")


# -------------------------------------------------------------------- L1 tag
@SPEC.scenario(
    "tag",
    layer="L1",
    weight=5,
    description="tags point at commits, survive new commits and are repo-wide",
)
def tag(ctx):
    repo = ctx.repo("tag")
    repo.commit_file("a.txt", "v1\n", "v1")
    c1 = repo.head()
    repo.commit_file("a.txt", "v2\n", "v2")
    c2 = repo.head()

    created = repo.run("tag", "release-1")
    ctx.ok("tag.create.exit", created)
    ctx.eq("tag.list.name", repo.tag_names(), ["release-1"])
    observed = tag_head(repo, "release-1")
    if observed is None:
        ctx.skip("tag.create.head", "tag head is not observable through the CLI")
    else:
        ctx.check("tag.create.head", same_commit(observed, c2), f"tag head {observed!r} != {c2!r}")

    ctx.ok("tag.at_rev.exit", repo.run("tag", "release-0", c1))
    observed = tag_head(repo, "release-0")
    if observed is None:
        ctx.skip("tag.at_rev.head", "tag head is not observable through the CLI")
    else:
        ctx.check("tag.at_rev.head", same_commit(observed, c1), f"tag head {observed!r} != {c1!r}")

    json_result = repo.run("--json", "tag", "json-tag")
    ctx.ok("tag.json.exit", json_result)
    if json_result.code == 0:
        try:
            payload = json_result.json()
            ctx.eq("tag.json.name", payload["tag"]["name"], "json-tag")
            ctx.check(
                "tag.json.head",
                same_commit(payload["tag"].get("head"), c2),
                f"tag JSON head {payload['tag'].get('head')!r}",
            )
        except (CheckFailure, KeyError) as error:
            ctx.check("tag.json.shape", False, f"tag --json is not machine readable: {error}")

    ctx.eq("tag.duplicate.exit", repo.run("tag", "release-1").code, 1)
    ctx.eq("tag.unknown_rev.exit", repo.run("tag", "bad", "nope").code, 1)
    ctx.eq("tag.too_many.exit", repo.run("tag", "a", "b", "c").code, 2)
    ctx.eq("tag.noarg_list.exit", repo.run("tag").code, 0)
    ctx.eq("tag.bad_option.exit", repo.run("tag", "--nope").code, 2)

    ctx.ok("tag.delete.exit", repo.run("tag", "-d", "release-0"))
    ctx.not_contains("tag.delete.gone", repo.tag_names(), "release-0")
    ctx.eq("tag.delete_missing.exit", repo.run("tag", "-d", "release-0").code, 1)
    ctx.eq("tag.delete_noarg.exit", repo.run("tag", "-d").code, 2)

    # A tag is immutable: later commits do not move it.
    repo.commit_file("a.txt", "v3\n", "v3")
    observed = tag_head(repo, "release-1")
    if observed is None:
        ctx.skip("tag.immutable", "tag head is not observable through the CLI")
    else:
        ctx.check("tag.immutable", same_commit(observed, c2), f"tag moved to {observed!r}")
    ctx.eq("tag.immutable.head_moved", repo.head() == c2, False)

    repo.add_line("feature")
    ctx.ok("tag.from_line.exit", repo.run("--line", "feature", "tag", "from-line"))
    ctx.contains("tag.repo_wide", repo.tag_names(), "from-line")
    observed = tag_head(repo, "from-line")
    if observed is None:
        ctx.skip("tag.from_line.head", "tag head is not observable through the CLI")
    else:
        ctx.check(
            "tag.from_line.head",
            same_commit(observed, repo.head()),
            f"tag head {observed!r} != {repo.head()!r}",
        )

    before_files = repo.worktree_files()
    before_current = repo.current_id()
    ctx.ok("tag.no_worktree_change", repo.run("tag", "noop-tag"))
    ctx.eq("tag.worktree_unchanged", repo.worktree_files(), before_files)
    ctx.eq("tag.current_unchanged", repo.current_id(), before_current)
    ctx.ok("tag.fsck", repo.run("fsck"))

    unborn = ctx.repo("tag-unborn")
    ctx.eq("tag.unborn.exit", unborn.run("tag", "v1").code, 1)
    ctx.eq("tag.unborn.list_empty", unborn.tag_names(), [])


# ------------------------------------------------------------------ L1 close
@SPEC.scenario(
    "close",
    layer="L1",
    weight=4,
    description="close freezes a line: checkout allowed, writes refused",
)
def close(ctx):
    repo = ctx.repo("close")
    repo.commit_file("a.txt", "central\n", "central")
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.commit_file("b.txt", "feature\n", "feature-1")
    feature_id = repo.line_id("feature")

    closed = repo.run("close", "feature")
    ctx.ok("close.exit", closed)
    ctx.contains("close.output", closed.out, "feature")
    ctx.eq("close.status", repo.line_show("feature")["status"], "closed")
    ctx.not_contains("close.hidden", repo.line_names(), "feature")
    ctx.contains("close.list_all", repo.line_names(all_=True), "feature")
    ctx.contains("close.status_flag", [item["name"] for item in repo.line_list(all_=True) if item["status"] == "closed"], "feature")

    ctx.eq("close.central.exit", repo.run("close", "central").code, 1)
    ctx.eq("close.unknown.exit", repo.run("close", "nope").code, 1)
    ctx.ok("close.twice.exit", repo.run("close", "feature"))
    ctx.eq("close.noarg.exit", repo.run("close").code, 2)
    ctx.eq("close.by_id.exit", repo.run("close", feature_id).code, 0)

    ctx.eq("close.add.refused", repo.run("add", "a.txt").code, 1)
    ctx.eq("close.commit.refused", repo.run("commit", "-m", "x").code, 1)
    ctx.eq("close.add_all.refused", repo.run("add", "-A").code, 1)
    ctx.ok("close.status.exit", repo.run("status"))
    ctx.ok("close.log.exit", repo.run("log", "--oneline"))
    ctx.eq("close.show.exit", repo.line_show("feature")["name"], "feature")

    ctx.ok("close.change_away", repo.run("change", "central", "--force"))
    ctx.ok("close.change_to_closed", repo.run("change", "feature"))
    ctx.eq("close.change_to_closed.no_write", repo.run("add", "b.txt").code, 1)
    ctx.ok("close.change_away_again", repo.run("change", "central", "--force"))
    ctx.eq("close.commits_preserved", repo.run("--line", "feature", "log", "--oneline").code, 0)
    ctx.contains("close.commits_preserved.message", repo.run("--line", "feature", "log", "--oneline").out, "feature-1")
    ctx.eq("close.worktree_untouched", repo.read("a.txt"), b"central\n")
    ctx.eq("close.fsck", repo.run("fsck").code, 0)
    ctx.eq("close.fsck_all", repo.run("fsck", "--all-lines").code, 0)
    ctx.eq("close.json.status", repo.line_show("feature")["status"], "closed")


# -------------------------------------------------------------------- L1 end
@SPEC.scenario(
    "end",
    layer="L1",
    weight=4,
    description="end removes a non-current line and leaves a valid tombstone",
)
def end(ctx):
    repo = ctx.repo("end")
    repo.commit_file("a.txt", "central\n", "central")
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.commit_file("b.txt", "feature\n", "feature-1")
    repo.ok("change", "central", "--force")
    ctx.ok("end.setup.other", repo.add_line("other"))
    ctx.ok("end.setup.closedline", repo.add_line("closedline"))
    ctx.ok("end.setup.close", repo.run("close", "closedline"))
    feature_id = repo.line_id("feature")
    central_head = repo.head()

    ctx.eq("end.current.exit", repo.run("end", "central").code, 1)
    ctx.eq("end.central.exit", repo.run("end", "central", "--reason", "x").code, 1)
    ctx.eq("end.unknown.exit", repo.run("end", "nope").code, 1)
    ctx.eq("end.noarg.exit", repo.run("end").code, 2)

    ended = repo.run("end", "feature", "--reason", "merged")
    ctx.ok("end.exit", ended)
    ctx.contains("end.output", ended.out, "feature")
    ctx.not_contains("end.gone_from_list", repo.line_names(), "feature")
    ctx.not_contains("end.gone_from_all", repo.line_names(all_=True), "feature")
    ctx.eq("end.show.exit", repo.run("line", "show", "feature").code, 1)
    ctx.eq("end.change.exit", repo.run("change", "feature").code, 1)
    ctx.eq("end.line_opt.exit", repo.run("--line", "feature", "log").code, 1)
    ctx.eq("end.by_id.exit", repo.run("end", feature_id).code, 1)
    ctx.eq("end.twice.exit", repo.run("end", "feature").code, 1)
    ctx.eq("end.reason_missing_value.exit", repo.run("end", "other", "--reason").code, 2)

    ctx.eq("end.fsck", repo.run("fsck").code, 0)
    # A tombstone that cannot be parsed makes fsck --all-lines fail.
    ctx.eq("end.fsck_all", repo.run("fsck", "--all-lines").code, 0)

    ctx.contains("end.does_not_remove_other_lines", repo.line_names(), "other")
    ctx.eq("end.other_line_usable", repo.run("--line", "other", "log", "--oneline").code, 0)
    ctx.eq("end.central_head_unchanged", repo.head(), central_head)
    ctx.eq("end.worktree_unchanged", repo.read("a.txt"), b"central\n")
    ctx.eq("end.central_still_open", repo.line_show("central")["status"], "open")

    ctx.ok("end.closed_line", repo.run("end", "closedline", "--reason", "unused"))
    ctx.not_contains("end.closed_gone", repo.line_names(all_=True), "closedline")

    other_json = repo.run("--json", "end", "other", "--reason", "done")
    ctx.ok("end.json.exit", other_json)
    if other_json.code == 0:
        try:
            payload = other_json.json()
            ctx.eq("end.json.status", payload["line"].get("status"), "ended")
            ctx.eq("end.json.name", payload["line"].get("name"), "other")
        except (CheckFailure, KeyError) as error:
            ctx.check("end.json.shape", False, f"end --json is not machine readable: {error}")
    ctx.eq("end.after_all_lines.fsck", repo.run("fsck", "--all-lines").code, 0)
    ctx.eq("end.central_usable", repo.run("add", "a.txt").code, 0)


# ---------------------------------------------------- L2 adversarial: line names
@SPEC.scenario(
    "line-names",
    layer="L2",
    weight=6,
    description="line name validation (reserved, separators, length, hex, unicode)",
)
def line_names(ctx):
    repo = ctx.repo("names")
    repo.commit_file("a.txt", "one\n", "one")
    repo.add_line("feature")
    feature_id = repo.line_id("feature")
    baseline = len(repo.line_names(all_=True))

    for index, name in enumerate(INVALID_LINE_NAMES):
        ident = f"{index:02d}-{slug(name)}"
        result = repo.run("line", "add", name)
        ctx.bad(f"line.names.add.{ident}.exit", result)
        ctx.eq(
            f"line.names.add.{ident}.count",
            len(repo.line_names(all_=True)),
            baseline,
        )

    for index, name in enumerate(INVALID_LINE_NAMES[:20]):
        ident = f"{index:02d}-{slug(name)}"
        result = repo.run("line", "rename", "feature", name)
        ctx.bad(f"line.names.rename.{ident}.exit", result)
        ctx.eq(f"line.names.rename.{ident}.id", repo.line_id("feature"), feature_id)

    for index, name in enumerate(VALID_LINE_NAMES):
        ident = f"{index:02d}-{slug(name)}"
        result = repo.run("line", "add", name)
        ctx.ok(f"line.names.valid.{ident}.exit", result)
        ctx.contains(f"line.names.valid.{ident}.listed", repo.line_names(all_=True), name)

    ctx.ok("line.names.case_feature", repo.run("line", "add", "Feature"))
    ctx.ok("line.names.case_upper", repo.run("line", "add", "FEATURE"))
    ctx.contains("line.names.case_distinct", repo.line_names(all_=True), "Feature")
    ctx.contains("line.names.case_distinct_upper", repo.line_names(all_=True), "FEATURE")
    ctx.eq("line.names.case_count", len([name for name in repo.line_names(all_=True) if name.lower() == "feature"]), 3)
    ctx.bad("line.names.reserved_central", repo.run("line", "add", "central"))
    ctx.eq("line.names.reserved_still_one_central", len([name for name in repo.line_names(all_=True) if name == "central"]), 1)
    ctx.eq("line.names.fsck", repo.run("fsck", "--all-lines").code, 0)


# ----------------------------------------------------- L2 adversarial: tag names
@SPEC.scenario(
    "tag-names",
    layer="L2",
    weight=4,
    description="tag name validation and path traversal attempts",
)
def tag_names(ctx):
    repo = ctx.repo("tagnames")
    repo.commit_file("a.txt", "one\n", "one")
    config = repo.read_or_empty(".metro/config.toml")

    for index, name in enumerate(INVALID_TAG_NAMES):
        ident = f"{index:02d}-{slug(name)}"
        result = repo.run("tag", name)
        ctx.bad(f"tag.names.{ident}.exit", result)
        ctx.eq(f"tag.names.{ident}.config", repo.read_or_empty(".metro/config.toml"), config)

    for index, name in enumerate(INVALID_TAG_NAMES[:12]):
        ident = f"{index:02d}-{slug(name)}"
        result = repo.run("tag", "-d", name)
        ctx.bad(f"tag.names.delete.{ident}.exit", result)
        ctx.exists(f"tag.names.delete.{ident}.config_exists", repo.path(".metro/config.toml"))

    for index, name in enumerate(("v1", "v1.0", "a_b", "A-B", "0" * 31)):
        ident = f"{index:02d}-{slug(name)}"
        ctx.ok(f"tag.names.valid.{ident}.exit", repo.run("tag", name))
        ctx.contains(f"tag.names.valid.{ident}.listed", repo.tag_names(), name)

    # Path traversal: writing outside .metro/tags or deleting repo files.
    traversal = repo.run("tag", "../escaped")
    ctx.bad("tag.traversal.create.exit", traversal, critical=True)
    ctx.missing("tag.traversal.create.file", repo.path(".metro/escaped"), )
    ctx.eq("tag.traversal.create.config", repo.read_or_empty(".metro/config.toml"), config, critical=True)

    delete = repo.run("tag", "-d", "../config.toml")
    ctx.bad("tag.traversal.delete.exit", delete, critical=True)
    ctx.exists("tag.traversal.delete.config", repo.path(".metro/config.toml"))
    ctx.eq("tag.traversal.delete.config_bytes", repo.read_or_empty(".metro/config.toml"), config, critical=True)
    ctx.eq("tag.traversal.repo_usable", repo.run("status", "--short").code, 0)
    ctx.eq("tag.traversal.fsck", repo.run("fsck").code, 0)


# ---------------------------------------------------------- L2 adversarial: paths
@SPEC.scenario(
    "paths",
    layer="L2",
    weight=3,
    description="paths outside the worktree and unusual but valid file names",
)
def paths(ctx):
    repo = ctx.repo("paths")
    repo.commit_file("a.txt", "one\n", "one")

    for rel in ("../escape.txt", "/etc/hostname", ".metro/config.toml", "a/../../b.txt"):
        ctx.bad(f"paths.add.{slug(rel)}", repo.run("add", rel))
        ctx.missing(f"paths.add.{slug(rel)}.no_file", ctx.scenario_dir / "escape.txt")

    ctx.bad("paths.checkout.traversal", repo.run("checkout", "--force", "../x"))
    ctx.bad("paths.tag_rev.traversal", repo.run("tag", "t", "../x"))
    ctx.bad("paths.line_from.traversal", repo.add_line("x", from_="../x"))

    repo.write("with space.txt", "space\n")
    ctx.ok("paths.add.space", repo.add("with space.txt"))
    repo.write(UNICODE_FILE, "unicode\n")
    ctx.ok("paths.add.unicode", repo.add(UNICODE_FILE))
    repo.write("deep/a/b/c/d/file.txt", "deep\n")
    ctx.ok("paths.add.deep", repo.add("deep/a/b/c/d/file.txt"))
    repo.write("dash-name.txt", "dash\n")
    ctx.ok("paths.add.dash", repo.add("dash-name.txt"))
    ctx.ok("paths.commit", repo.commit("paths"))
    ctx.eq("paths.oracle.space", repo.blob_bytes("HEAD", "with space.txt"), b"space\n")
    ctx.eq("paths.oracle.unicode", repo.blob_bytes("HEAD", UNICODE_FILE), b"unicode\n")
    ctx.ok("paths.checkout", repo.run("checkout", "--force", "HEAD"))
    ctx.eq("paths.checkout.unicode", repo.read(UNICODE_FILE), b"unicode\n")
    ctx.eq("paths.checkout.deep", repo.read("deep/a/b/c/d/file.txt"), b"deep\n")
    ctx.eq("paths.fsck", repo.run("fsck").code, 0)
    ctx.eq("paths.fsck_all", repo.run("fsck", "--all-lines").code, 0)


# ------------------------------------------------------------ L2 data safety
@SPEC.scenario(
    "data-safety",
    layer="L2",
    weight=8,
    description="failed operations must not lose or rewrite user data",
)
def data_safety(ctx):
    repo = ctx.repo("safety")
    repo.commit_file("a.txt", "central\n", "central")
    repo.commit_file("dir/x.txt", "x\n", "central x")
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.commit_file("a.txt", "feature\n", "feature")
    repo.write("feature-only.txt", "f\n")
    repo.add("feature-only.txt")
    repo.commit("feature only")
    repo.ok("change", "central", "--force")
    feature_id = repo.line_id("feature")
    config = repo.read_or_empty(".metro/config.toml")
    current = repo.current_id()

    repo.write("a.txt", "uncommitted\n")
    dirty = repo.run("change", "feature")
    ctx.bad("safety.change_dirty.exit", dirty, critical=True)
    ctx.eq("safety.change_dirty.content", repo.read("a.txt"), b"uncommitted\n", critical=True)
    ctx.eq("safety.change_dirty.current", repo.current_id(), current)
    ctx.eq("safety.change_dirty.status", repo.status()["unstaged"][0]["status"], "modified")
    ctx.eq("safety.change_dirty.fsck", repo.run("fsck").code, 0)

    repo.write("dir/x.txt", "x\n")
    repo.write("staged.txt", "s\n")
    repo.add("staged.txt")
    staged = repo.run("change", "feature")
    ctx.bad("safety.change_staged.exit", staged, critical=True)
    ctx.eq("safety.change_staged.index", [entry["path"] for entry in repo.status()["staged"]], ["staged.txt"])
    ctx.eq("safety.change_staged.content", repo.read("a.txt"), b"uncommitted\n")
    ctx.eq("safety.change_staged.current", repo.current_id(), current)

    repo.remove("dir/x.txt")
    deleted = repo.run("change", "feature")
    ctx.bad("safety.change_deleted.exit", deleted, critical=True)
    ctx.missing("safety.change_deleted.file", repo.path("dir/x.txt"))

    ctx.ok("safety.change_force", repo.run("change", "feature", "--force"))
    ctx.eq("safety.change_force.content", repo.read("a.txt"), b"feature\n")
    ctx.eq("safety.change_force.file_kept", repo.read("feature-only.txt"), b"f\n")

    repo.write("dir/untracked.txt", "u\n")
    ctx.ok("safety.change_back", repo.run("change", "central", "--force"))
    ctx.eq("safety.untracked_kept", repo.read("dir/untracked.txt"), b"u\n")

    repo.write("a.txt", "dirty2\n")
    checkout = repo.run("checkout", "--force", "HEAD")
    ctx.ok("safety.checkout_force.exit", checkout)
    ctx.eq("safety.checkout_force.untracked", repo.read("dir/untracked.txt"), b"u\n")
    ctx.eq("safety.checkout_force.content", repo.read("a.txt"), b"central\n")

    repo.write("a.txt", "dirty3\n")
    nonforce = repo.run("checkout", "HEAD")
    ctx.bad("safety.checkout_nonforce.exit", nonforce, critical=True)
    ctx.eq("safety.checkout_nonforce.content", repo.read("a.txt"), b"dirty3\n", critical=True)
    ctx.ok("safety.cleanup", repo.run("checkout", "--force", "HEAD"))

    before = repo.current_id()
    ctx.bad("safety.unknown_change.exit", repo.run("change", "nope"))
    ctx.eq("safety.unknown_change.current", repo.current_id(), before)
    ctx.eq("safety.unknown_change.content", repo.read("a.txt"), b"central\n")

    ctx.bad("safety.traversal.exit", repo.run("tag", "../nope"), critical=True)
    ctx.eq("safety.traversal.config", repo.read_or_empty(".metro/config.toml"), config, critical=True)
    ctx.missing("safety.traversal.file", repo.path(".metro/nope"))
    ctx.eq("safety.traversal.current", repo.current_id(), before)

    probe = ctx.repo("safety-close-central")
    probe.commit_file("a.txt", "x\n", "x")
    ctx.bad("safety.close_central.exit", probe.run("close", "central"), critical=True)
    ctx.eq("safety.close_central.status", probe.line_show("central")["status"], "open")
    probe.write("b.txt", "b\n")
    probe.add("b.txt")
    ctx.ok("safety.close_central.usable", probe.commit("still usable"))

    probe = ctx.repo("safety-end-central")
    probe.commit_file("a.txt", "x\n", "x")
    ctx.bad("safety.end_central.exit", probe.run("end", "central", "--reason", "x"), critical=True)
    ctx.contains("safety.end_central.listed", probe.line_names(), "central")
    probe.write("b.txt", "b\n")
    probe.add("b.txt")
    ctx.ok("safety.end_central.commit", probe.commit("still usable"))

    count = len(repo.line_names(all_=True))
    ctx.bad("safety.duplicate_line.exit", repo.run("line", "add", "feature"))
    ctx.eq("safety.duplicate_line.count", len(repo.line_names(all_=True)), count)
    ctx.eq("safety.duplicate_line.id", repo.line_id("feature"), feature_id)

    files_before = repo.worktree_files()
    ctx.ok("safety.rename", repo.run("line", "rename", "feature", "renamed"))
    ctx.eq("safety.rename.files", repo.worktree_files(), files_before)
    ctx.eq("safety.rename.current", repo.current_id(), before)
    ctx.ok("safety.close", repo.run("close", "renamed"))
    ctx.eq("safety.close.files", repo.worktree_files(), files_before)
    ctx.eq("safety.close.fsck", repo.run("fsck", "--all-lines").code, 0)

    ctx.ok("safety.end", repo.run("end", "renamed", "--reason", "done"))
    ctx.eq("safety.end.files", repo.worktree_files(), files_before)
    ctx.eq("safety.end.fsck", repo.run("fsck", "--all-lines").code, 0)


# ------------------------------------------------------ L2 option isolation
@SPEC.scenario(
    "option-isolation",
    layer="L2",
    weight=3,
    description="--line / METRO_LINE select a line without touching .metro/current",
)
def option_isolation(ctx):
    repo = ctx.repo("option")
    repo.commit_file("a.txt", "central\n", "central")
    repo.add_line("feature")
    repo.ok("change", "feature")
    repo.commit_file("b.txt", "feature\n", "feature")
    repo.ok("change", "central", "--force")
    feature_id = repo.line_id("feature")
    current = repo.current_id()

    ctx.contains("option.log.feature", repo.ok("--line", "feature", "log", "--oneline").out, "feature")
    ctx.ok("option.status.feature", repo.run("--line", "feature", "status", "--short"))
    ctx.eq("option.current_unchanged", repo.current_id(), current)
    ctx.eq("option.marker_unchanged", (repo.line_entry("central") or {}).get("current"), True)

    repo.write("c.txt", "side\n")
    ctx.ok("option.add", repo.run("--line", "feature", "add", "c.txt"))
    ctx.ok("option.commit", repo.run("--line", "feature", "commit", "-m", "side"))
    ctx.eq("option.current_after_commit", repo.current_id(), current)
    ctx.eq("option.central_untracked", repo.status()["untracked"], ["c.txt"])
    ctx.contains("option.feature_log", repo.ok("--line", "feature", "log", "--oneline").out, "side")
    ctx.not_contains("option.central_log", repo.ok("--line", "central", "log", "--oneline").out, "side")

    env_log = repo.run("log", "--oneline", env={"METRO_LINE": "feature"})
    ctx.ok("option.env.exit", env_log)
    ctx.contains("option.env.content", env_log.out, "side")
    ctx.ne("option.env.differs", env_log.out, repo.ok("log", "--oneline").out)

    override = repo.run("--line", "feature", "log", "--oneline", env={"METRO_LINE": "central"})
    ctx.contains("option.override", override.out, "side")
    ctx.eq("option.override.current", repo.current_id(), current)

    ctx.eq("option.unknown.exit", repo.run("--line", "nope", "status").code, 1)
    ctx.eq("option.unknown.current", repo.current_id(), current)
    ctx.eq("option.by_id.exit", repo.run("--line", feature_id, "status", "--short").code, 0)
    ctx.eq("option.after_subcommand.exit", repo.run("log", "--line", "feature").code, 2)
    ctx.ok("option.tag", repo.run("--line", "feature", "tag", "opt-tag"))
    ctx.contains("option.tag.visible", repo.tag_names(), "opt-tag")
    ctx.eq("option.tag.current", repo.current_id(), current)

    ctx.ok("option.change", repo.run("--line", "feature", "change", "central", "--force"))
    ctx.eq("option.change.current", repo.current_id(), repo.line_id("central"))
    ctx.ok("option.change.back", repo.run("change", "feature", "--force"))

    ctx.ok("option.close", repo.run("--line", "feature", "close", "feature"))
    ctx.eq("option.closed.add", repo.run("--line", "feature", "add", "a.txt").code, 1)
    ctx.ok("option.close.away", repo.run("change", "central", "--force"))
    ctx.eq("option.closed.hidden", "feature" in repo.line_names(), False)
    ctx.eq("option.closed.fsck", repo.run("fsck", "--all-lines").code, 0)


# --------------------------------------------------------- L3 invariants
@SPEC.scenario(
    "invariants",
    layer="L3",
    weight=8,
    description="repository invariants after every kind of operation",
)
def invariants(ctx):
    repo = ctx.repo("inv")
    repo.commit_file("a.txt", "v1\n", "v1")
    repo.commit_file("b.txt", "b\n", "b")
    ctx.eq("inv.fsck.after_commit", repo.run("fsck").code, 0)

    repo.add_line("feature")
    ctx.eq("inv.fsck.after_line_add", repo.run("fsck").code, 0)
    ctx.eq("inv.fsck_all.after_line_add", repo.run("fsck", "--all-lines").code, 0, critical=True)
    ctx.eq("inv.index_owner", repo.line_show("feature")["name"], "feature")

    ctx.ok("inv.change", repo.run("change", "feature"))
    ctx.eq("inv.fsck.after_change", repo.run("fsck").code, 0)
    repo.commit_file("c.txt", "c\n", "feature")
    ctx.eq("inv.fsck.after_line_commit", repo.run("fsck").code, 0)

    ctx.ok("inv.tag", repo.run("tag", "inv-tag"))
    ctx.eq("inv.fsck.after_tag", repo.run("fsck").code, 0)
    ctx.eq("inv.fsck_all.after_tag", repo.run("fsck", "--all-lines").code, 0)

    repo.add_line("tmp-line")
    tmpline_head = repo.line_head("tmp-line")
    ctx.ok("inv.end", repo.run("end", "tmp-line", "--reason", "unused"))
    ctx.eq("inv.fsck.after_end", repo.run("fsck").code, 0)
    ctx.eq("inv.fsck_all.after_end", repo.run("fsck", "--all-lines").code, 0, critical=True)
    ctx.eq("inv.end.keeps_objects", repo.run("show", tmpline_head).code, 0)

    first = repo.ok("status", "--short").out
    second = repo.ok("status", "--short").out
    ctx.eq("inv.status.stable", second, first)
    ctx.eq("inv.log.stable", repo.ok("log", "--oneline").out, repo.ok("log", "--oneline").out)
    ctx.eq(
        "inv.line_list.stable",
        repo.ok("line", "list", "--all").out,
        repo.ok("line", "list", "--all").out,
    )

    ctx.ok("inv.change.central", repo.run("change", "central", "--force"))
    ctx.eq("inv.change.oracle_a", repo.blob_bytes("HEAD", "a.txt"), repo.read("a.txt"))
    ctx.eq("inv.change.oracle_b", repo.blob_bytes("HEAD", "b.txt"), repo.read("b.txt"))
    ctx.missing("inv.change.oracle_c_absent", repo.path("c.txt"))

    before = {path: repo.read(path) for path in ("a.txt", "b.txt")}
    before_status = repo.ok("status", "--short").out
    ctx.ok("inv.checkout.1", repo.run("checkout", "--force", "HEAD"))
    ctx.ok("inv.checkout.2", repo.run("checkout", "--force", "HEAD"))
    ctx.eq("inv.checkout.idempotent.a", repo.read("a.txt"), before["a.txt"])
    ctx.eq("inv.checkout.idempotent.b", repo.read("b.txt"), before["b.txt"])
    ctx.eq("inv.checkout.idempotent.status", repo.ok("status", "--short").out, before_status)

    ctx.eq("inv.fsck.rebuild.exit", repo.run("fsck", "--rebuild-index").code, 0)
    ctx.eq("inv.fsck.after_rebuild", repo.run("fsck").code, 0)
    ctx.eq("inv.rebuild.status_stable", repo.ok("status", "--short").out, before_status)

    ctx.ok("inv.recover", repo.run("recover"))
    ctx.eq("inv.recover.fsck", repo.run("fsck").code, 0)

    leftovers = [
        path
        for path in repo.metro_paths()
        if path.endswith(".tmp") or ".tmp/" in path or path.endswith(".next")
    ]
    worktree_temps = [
        path.relative_to(repo.root).as_posix()
        for path in repo.root.rglob("*")
        if path.is_file() and path.name.startswith(".metro-tmp-")
    ]
    ctx.eq("inv.no_temp_leftovers", leftovers, [])
    ctx.eq("inv.no_worktree_temp_leftovers", worktree_temps, [])

    for line in repo.line_list(all_=True):
        ctx.eq(f"inv.line_head.{line['name']}", repo.line_head(line["name"]), line["head"])


# ------------------------------------------------------------- L4 crash
@SPEC.scenario(
    "crash",
    layer="L4",
    weight=9,
    requires=("strace",),
    description="killing change / line add leaves a usable repository",
)
def crash(ctx):
    from mverify import sysprobe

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

    # --- line add, killed between the ref / index / metadata writes
    repo = ctx.repo("crash-line-add")
    repo.commit_file("a.txt", "one\n", "one")
    killed, trace = repo.run_traced(
        "line",
        "add",
        "feature",
        trace_name="line-add-kill",
        inject="rename:signal=KILL:when=1",
    )
    ctx.check("crash.line_add.killed", killed.code != 0 and sysprobe.killed(trace), f"exit {killed.code}")
    ctx.eq("crash.line_add.fsck", repo.run("fsck").code, 0, critical=True)
    ctx.eq("crash.line_add.fsck_all", repo.run("fsck", "--all-lines").code, 0, critical=True)
    listing = repo.run("line", "list", "--all")
    ctx.ok("crash.line_add.list", listing)
    visible = "feature" in listing.out
    retry = repo.run("line", "add", "feature")
    ctx.check(
        "crash.line_add.retry",
        retry.code in (0, 1),
        f"retry exited {retry.code}: {retry.err.strip()[:200]}",
    )
    if visible:
        ctx.ok("crash.line_add.visible_show", repo.run("line", "show", "feature"))
        ctx.ok("crash.line_add.visible_log", repo.run("--line", "feature", "log", "--oneline"))
    else:
        ctx.ok("crash.line_add.added_show", repo.run("line", "show", "feature"))
        ctx.ok("crash.line_add.added_log", repo.run("--line", "feature", "log", "--oneline"))
    ctx.eq("crash.line_add.fsck_after", repo.run("fsck", "--all-lines").code, 0, critical=True)
    ctx.ok("crash.line_add.usable", repo.run("status", "--short"))
