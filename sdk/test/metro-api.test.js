import assert from "node:assert/strict";
import test from "node:test";

import { RpcError } from "../dist/index.js";
import { RepoClient, WorktreeClient } from "../dist/metro-api.js";

function mockTransport(implementation) {
  const calls = [];
  return {
    calls,
    async request(method, params) {
      calls.push({ method, params });
      return implementation(method, params);
    },
  };
}

const headResult = { head: "b3:abc", line: "central" };
const commit = {
  id: "c1",
  message: "first",
  author: "alice",
  timestamp: 1795000000,
  parents: [],
  line: "central",
};

test("repo.head sends no params and returns nullable head", async () => {
  const transport = mockTransport(() => ({ ...headResult, future: 1 }));
  const repo = new RepoClient(transport);

  const result = await repo.head();
  assert.deepEqual(transport.calls, [{ method: "repo.head", params: {} }]);
  assert.equal(result.head, "b3:abc");
  assert.equal(result.line, "central");
  assert.equal(result.future, 1);

  const unborn = new RepoClient(mockTransport(() => ({ head: null, line: "central" })));
  assert.equal((await unborn.head()).head, null);
});

test("repo.log forwards pagination and parses pages", async () => {
  const transport = mockTransport(() => ({ items: [commit], next_cursor: "next" }));
  const repo = new RepoClient(transport);

  assert.deepEqual(await repo.log(), { items: [commit], next_cursor: "next" });
  assert.deepEqual(await repo.log({ line: "dev", limit: 10, cursor: null }), {
    items: [commit],
    next_cursor: "next",
  });

  assert.deepEqual(transport.calls, [
    { method: "repo.log", params: {} },
    { method: "repo.log", params: { line: "dev", limit: 10, cursor: null } },
  ]);
});

test("repo.show forwards revision and validates commit metadata", async () => {
  const transport = mockTransport(() => ({
    id: "c1",
    message: "first",
    author: "alice",
    timestamp: 1795000000,
    parents: ["c0"],
    tree: "t1",
    extra: "ignored",
  }));
  const repo = new RepoClient(transport);

  const result = await repo.show({ revision: "HEAD" });
  assert.deepEqual(transport.calls, [{ method: "repo.show", params: { revision: "HEAD" } }]);
  assert.equal(result.tree, "t1");
  assert.equal(result.extra, "ignored");

  assert.throws(() => repo.show(undefined), (error) => error instanceof RpcError);
});

test("repo.status, repo.tags and repo.lines use shared pagination", async () => {
  const results = {
    "repo.status": {
      line: "central",
      head: null,
      clean: false,
      items: [
        {
          path: "src/a.ts",
          staged: "modified",
          unstaged: null,
          untracked: false,
          conflicted: false,
          old_path: null,
        },
      ],
      next_cursor: null,
    },
    "repo.tags": {
      items: [{ name: "v1", target: "c1", timestamp: null, message: null }],
      next_cursor: "abc",
    },
    "repo.lines": {
      items: [{ name: "central", head: "c1", current: true }],
      next_cursor: null,
    },
  };

  const transport = mockTransport((method) => results[method]);
  const repo = new RepoClient(transport);

  assert.equal((await repo.status({ limit: 200 })).line, "central");
  assert.equal((await repo.tags({ cursor: "abc" })).items[0].timestamp, null);
  assert.equal((await repo.lines()).items[0].current, true);

  assert.deepEqual(transport.calls, [
    { method: "repo.status", params: { limit: 200 } },
    { method: "repo.tags", params: { cursor: "abc" } },
    { method: "repo.lines", params: {} },
  ]);
});

test("repo.diff preserves falsy params and parses unified diffs", async () => {
  const transport = mockTransport(() => ({ format: "unified", diff: "diff --git a b" }));
  const repo = new RepoClient(transport);

  const result = await repo.diff();
  assert.deepEqual(transport.calls[0], { method: "repo.diff", params: {} });
  assert.equal(result.format, "unified");

  await repo.diff({ base: "HEAD", target: "index", path: "src/a.ts", context: 0 });
  assert.deepEqual(transport.calls[1], {
    method: "repo.diff",
    params: { base: "HEAD", target: "index", path: "src/a.ts", context: 0 },
  });

  await repo.diff({ base: "c1", target: "commit", to: "c2" });
  assert.deepEqual(transport.calls[2], {
    method: "repo.diff",
    params: { base: "c1", target: "commit", to: "c2" },
  });
  assert.throws(
    () => repo.diff({ target: "commit" }),
    (error) => error instanceof RpcError && error.code === "INVALID_PARAMS",
  );
  assert.throws(
    () => repo.diff({ target: "index", to: "c2" }),
    (error) => error instanceof RpcError && error.code === "INVALID_PARAMS",
  );
});

test("repo.blob reads a commit path with paging", async () => {
  const result = {
    revision: "b3:c1",
    path: "src/a.ts",
    blob: "b3:b1",
    offset: 3,
    data: "SGVsbG8=",
    bytes_read: 5,
    total_bytes: 8,
    truncated: true,
  };
  const transport = mockTransport(() => result);
  const repo = new RepoClient(transport);

  const value = await repo.blob({ revision: "HEAD", path: "src/a.ts" });
  assert.equal(value.blob, "b3:b1");
  assert.deepEqual(transport.calls[0], {
    method: "repo.blob",
    params: { revision: "HEAD", path: "src/a.ts" },
  });

  await repo.blob({ revision: "HEAD", path: "src/a.ts", offset: 3, max_bytes: 5 });
  assert.deepEqual(transport.calls[1], {
    method: "repo.blob",
    params: { revision: "HEAD", path: "src/a.ts", offset: 3, max_bytes: 5 },
  });

  assert.throws(
    () => repo.blob({ revision: "HEAD" }),
    (error) => error instanceof RpcError && error.code === "INVALID_PARAMS",
  );
});

test("repo.diffPage forwards paging and cursor", async () => {
  const result = {
    format: "unified",
    diff: "diff --git a b",
    bytes: 16,
    truncated: true,
    next_cursor: "m1.diff.abc.16",
  };
  const transport = mockTransport(() => result);
  const repo = new RepoClient(transport);

  const first = await repo.diffPage({ max_bytes: 16 });
  assert.equal(first.next_cursor, "m1.diff.abc.16");
  assert.deepEqual(transport.calls[0], {
    method: "repo.diff_page",
    params: { max_bytes: 16 },
  });

  await repo.diffPage({
    base: "c1",
    target: "commit",
    to: "c2",
    cursor: "m1.diff.abc.16",
  });
  assert.deepEqual(transport.calls[1], {
    method: "repo.diff_page",
    params: { base: "c1", target: "commit", to: "c2", cursor: "m1.diff.abc.16" },
  });
});

test("worktree.read forwards offset and max_bytes and parses Base64 metadata", async () => {
  const transport = mockTransport(() => ({
    path: "src/a.ts",
    offset: 0,
    data: "SGVsbG8=",
    bytes_read: 5,
    total_bytes: 5,
    truncated: false,
  }));
  const worktree = new WorktreeClient(transport);

  const result = await worktree.read({ path: "src/a.ts" });
  assert.equal(result.data, "SGVsbG8=");
  assert.deepEqual(transport.calls[0], {
    method: "worktree.read",
    params: { path: "src/a.ts" },
  });

  await worktree.read({ path: "src/a.ts", offset: 0, max_bytes: 1 });
  assert.deepEqual(transport.calls[1], {
    method: "worktree.read",
    params: { path: "src/a.ts", offset: 0, max_bytes: 1 },
  });

  assert.throws(() => worktree.read(undefined), (error) => error instanceof RpcError);
});

test("malformed results are rejected with INTERNAL_ERROR", async () => {
  const cases = [
    async () => new RepoClient(mockTransport(() => ({ head: 1, line: "x" }))).head(),
    async () => new RepoClient(mockTransport(() => ({ items: [{}], next_cursor: null }))).tags(),
    async () =>
      new RepoClient(
        mockTransport(() => ({
          line: "x",
          head: null,
          clean: true,
          items: [
            {
              path: "a",
              staged: "weird",
              unstaged: null,
              untracked: false,
              conflicted: false,
              old_path: null,
            },
          ],
          next_cursor: null,
        })),
      ).status(),
    async () =>
      new WorktreeClient(
        mockTransport(() => ({
          path: "a",
          offset: 0,
          data: "",
          bytes_read: 0,
          total_bytes: 0,
        })),
      ).read({ path: "a" }),
  ];

  for (const invoke of cases) {
    await assert.rejects(invoke, (error) => {
      assert.ok(error instanceof RpcError);
      assert.equal(error.code, "INTERNAL_ERROR");
      assert.match(error.message, /Malformed MetroAPI result/);
      return true;
    });
  }
});

test("MetroAPI errors propagate unchanged", async () => {
  const failure = new RpcError("STALE_CURSOR", "snapshot expired", { reason: "gc" });
  const repo = new RepoClient({
    async request() {
      throw failure;
    },
  });

  await assert.rejects(repo.log({ cursor: "old" }), (error) => {
    assert.equal(error, failure);
    assert.equal(error.code, "STALE_CURSOR");
    assert.deepEqual(error.data, { reason: "gc" });
    return true;
  });
});
