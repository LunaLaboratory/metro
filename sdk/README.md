# @neko-makura/metro-addon-sdk

Runtime and TypeScript types for **Metro addons**.

The SDK implements the Addon side of **Timetable v0.1** (stdio JSONL RPC) and
typed clients for **MetroAPI v1** (read-only repository access). It does not
install, cache, reflash, daemonize, or resolve Node versions for addons; those
are Metro responsibilities.

- Timetable: `timetable/0.1`
- MetroAPI: `1`
- Node.js: `>=22 <27`
- ESM only, no runtime dependencies

## Install

```sh
npm install @neko-makura/metro-addon-sdk
```

## Minimal addon

```js
import { defineAddon, serve } from "@neko-makura/metro-addon-sdk";

const addon = defineAddon({
  async handler(ctx) {
    ctx.log.info("starting", ctx.args);

    ctx.progress(10);
    const head = await ctx.repo.head();
    ctx.log.info("head", head.head ?? "(unborn)", head.line);

    ctx.progress(100);
  },
});

await serve(addon.handler);
```

`serve` owns stdin/stdout and the process lifetime. It returns only by ending
the process, so do not call it twice.

**stdout belongs to Timetable.** Never use `console.log`, `process.stdout.write`,
or any library that writes to stdout. Use `ctx.log`, which writes to stderr.
Metro treats any non-Timetable stdout output as a protocol error.

## API

### `serve(handler): Promise<void>`

Starts the stdio session and installs `SIGTERM` / `SIGINT` handlers that
terminate without writing to stdout.

### `defineAddon(definition): definition`

Identity helper for type inference. Currently the definition is
`{ handler: AddonHandler }`.

### `AddonContext`

| Member | Type | Notes |
|---|---|---|
| `args` | `readonly string[]` | `metro addon run <name> -- ...` arguments |
| `repo` | `RepoApi` | `repo.head/log/show/status/diff/diffPage/blob/tags/lines` |
| `worktree` | `WorktreeApi` | `worktree.read` |
| `log` | `Logger` | `debug/info/warn/error`, stderr only |
| `progress(value)` | `(number) => void` | Sends `addon.progress phase:"running"`; 0..100; at most 10/second (excess notifications are dropped) |

### `RpcError`

```ts
class RpcError extends Error {
  readonly code: ErrorCode;
  readonly data?: JsonObject;
}
```

`ErrorCode` is
`METHOD_NOT_FOUND | METHOD_NOT_ALLOWED | INVALID_PARAMS | PERMISSION_DENIED |
NOT_FOUND | RESOURCE_EXHAUSTED | TIMEOUT | SHUTTING_DOWN | STALE_CURSOR |
INTERNAL_ERROR`.

A handler that throws produces an `error` response with `INTERNAL_ERROR` (or
the thrown `RpcError` code). Throwing a `RpcError` lets an addon return its own
method error while keeping the session alive.

## MetroAPI v2 (api = 2)

An addon started with `addon.api = 2` receives `ctx.capabilities` (granted
capability names) and `ctx.staging` (the private staging directory, or `null`).
The SDK accepts `addon.run.params.api` 1 or 2 and exposes typed `repo.apply`
helpers:

```ts
const result = await ctx.repo.apply({
  changes: [{ op: "put", path: "src/a.txt", staging: "a.txt" }],
  stage: true,
});
```

`repo.apply` requires a granted write capability; `repo.commit` is only granted
for official native addons. The SDK does not write files itself: use
`ctx.staging` with your own runtime filesystem calls.

v2 also adds snapshot reads and paged diffs:

```ts
// Read a path at a pinned commit (not the live worktree).
const file = await ctx.repo.blob({ revision: head.head!, path: "src/a.txt" });

// Diff two commits without being affected by worktree edits.
const snapshot = await ctx.repo.diff({ base: previous, target: "commit", to: head.head! });

// Page a large diff.
const page = await ctx.repo.diffPage({ max_bytes: 65536 });
// page.next_cursor is null when complete.
```

`worktree.read`, `repo.status`, and `repo.diff` with `target` `index` /
`worktree` stay **live**; capture `repo.head()` first and use `blob` /
`diff(target: "commit")` when a stable snapshot is required.

## MetroAPI v1All methods return Promises. Result fields documented in
`docs/METRO-API.md` are typed; unknown fields returned by a newer Metro are
preserved but ignored by the SDK's own validation.

```ts
const head = await ctx.repo.head();          // { head: string | null; line: string }
const page = await ctx.repo.log({            // { items: CommitEntry[]; next_cursor: string | null }
  line: "central",
  limit: 50,
  cursor: null,
});
const commit = await ctx.repo.show({ revision: "HEAD" });
const status = await ctx.repo.status({ limit: 50 });
const diff = await ctx.repo.diff({ base: "HEAD", target: "worktree", context: 3 });
const tags = await ctx.repo.tags();
const lines = await ctx.repo.lines();
const file = await ctx.worktree.read({ path: "src/main.rs", offset: 0, max_bytes: 65536 });
```

Pagination uses `limit` (1..200, default 50) and an opaque `cursor`.
`worktree.read` returns Base64 `data` with `offset`, `bytes_read`,
`total_bytes`, and `truncated`.

## Protocol behaviour

- UTF-8 JSONL on stdio, LF terminator; CRLF is rejected; empty lines are
  ignored on receive.
- One message is at most 1 MiB (excluding LF).
- `type` is required; ids are strings with `m-` (Metro) or `a-` (Addon)
  prefixes and at most 64 UTF-8 bytes.
- Request, response, error, and notification envelopes only. `params`,
  `result`, and `error` are objects; `error.data` is an object when present.
- No ACK and no cancellation.
- Notifications accepted from Metro: `addon.shutdown` with empty params.
  Notifications sent to Metro: `addon.progress` with
  `phase: "started" | "running"`.
- Unknown notifications, duplicate in-flight ids, unknown response ids,
  invalid JSON, and oversize frames are protocol errors: the SDK writes a
  diagnostic to stderr and exits without a response.
- Method errors are returned as `error` frames and the session continues.
- At most 64 outstanding requests per direction; the outgoing queue holds 256
  frames. Overflow yields `RESOURCE_EXHAUSTED`.

### Lifecycle

1. Metro sends `addon.run` with `{ api: 1, protocol: "timetable/0.1", args }`.
2. The SDK sends exactly one
   `{"type":"notification","method":"addon.progress","params":{"phase":"started"}}`
   before invoking the handler.
3. The handler runs. It may call `repo.*` / `worktree.read` while
   `addon.run` is pending; the input loop keeps reading.
4. On success the SDK responds `{"ok":true}`, otherwise it sends an `error`
   frame.
5. Metro sends `addon.shutdown`. The SDK stops new work, rejects pending
   Addon-originated requests and answers an in-flight `addon.run` with
   `SHUTTING_DOWN`, then exits. Metro kills the process if it takes longer
   than 2 seconds.

`SIGTERM`/`SIGINT` drop queued output and exit without writing to stdout.

## Constraints

The SDK source (`src/` and `dist/`) does not import `child_process`, `net`, or
`fs`. It uses only `node:stream` types, JSON, `TextDecoder`, and the `Buffer`
API available in Node 22.

Addons are trusted code running as Metro's child process. This package is not
a sandbox.

## Development

```sh
npm install
npm run build          # tsc -> dist/index.js + dist/index.d.ts
npm test               # node:test, includes pack/install smoke test
npm pack               # inspect the tarball
```

The `npm test` suite covers:

- framing (invalid JSON, CRLF, BOM, >1 MiB, duplicate keys, unknown types)
- lifecycle (`addon.run`, exactly one `started`, handler completion)
- Metro callbacks while `addon.run` is pending
- unknown method / unknown id / duplicate id / handler exception
- shutdown, EOF, and a SIGTERM path
- progress rate limiting (10/second)
- stdout hygiene (only JSON frames)
- MetroAPI result validation and error propagation
- `npm pack` contents plus install into a temporary project and execution of
  the packaged example against a mock Metro

The suite was verified on Node 22.23.5, 24.19.0, and 26.13.1 (all 46 tests
pass on each).

## License

No license is declared for this package yet. Do not redistribute it without
permission from the repository owner.
