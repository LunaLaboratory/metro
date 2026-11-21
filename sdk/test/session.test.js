import assert from "node:assert/strict";
import test from "node:test";

import { RpcError } from "../dist/index.js";
import { createHarness } from "./helpers/harness.js";
import { assertJsonFrameLines } from "./helpers/mock-metro.js";

const PROTOCOL = "timetable/0.1";

function runFrame(id = "m-1", args = []) {
  return {
    type: "request",
    id,
    method: "addon.run",
    params: { api: 1, protocol: PROTOCOL, args },
  };
}

function shutdownFrame() {
  return { type: "notification", method: "addon.shutdown", params: {} };
}

async function flushMicrotasks() {
  await new Promise((resolve) => setImmediate(resolve));
}

test("addon.run sends started once before the handler, then Response", async () => {
  let rawAtHandlerStart = "";
  let handlerRan = false;

  const harness = createHarness(async () => {
    handlerRan = true;
    rawAtHandlerStart = harness.rawStdout();
  });

  harness.send(runFrame());

  const started = await harness.nextFrame();
  assert.equal(started.type, "notification");
  assert.equal(started.method, "addon.progress");
  assert.deepEqual(started.params, { phase: "started" });

  const response = await harness.nextFrame();
  assert.equal(response.type, "response");
  assert.equal(response.id, "m-1");
  assert.deepEqual(response.result, { ok: true });
  assert.equal(handlerRan, true);
  assert.match(rawAtHandlerStart, /"phase":"started"/);

  harness.send(shutdownFrame());
  assert.equal(await harness.waitClose(), 0);
});

test("handler can call repo.head and receives the mock response", async () => {
  let seen;
  const harness = createHarness(async (ctx) => {
    seen = await ctx.repo.head();
  });

  harness.send(runFrame());
  assert.equal((await harness.nextFrame()).params.phase, "started");

  const request = await harness.nextFrame();
  assert.equal(request.type, "request");
  assert.equal(request.id, "a-1");
  assert.equal(request.method, "repo.head");
  assert.deepEqual(request.params, {});

  harness.send({
    type: "response",
    id: request.id,
    result: { head: "b3:abc", line: "central", future_field: true },
  });

  const response = await harness.nextFrame();
  assert.equal(response.type, "response");
  assert.equal(response.id, "m-1");
  assert.deepEqual(seen, { head: "b3:abc", line: "central", future_field: true });

  harness.send(shutdownFrame());
  assert.equal(await harness.waitClose(), 0);
});

test("ctx.args is passed through and frozen", async () => {
  let args;
  const harness = createHarness(async (ctx) => {
    args = ctx.args;
  });

  harness.send(runFrame("m-1", ["one", "two"]));
  await harness.nextFrame(); // started
  const response = await harness.nextFrame();
  assert.equal(response.type, "response");
  assert.deepEqual(args, ["one", "two"]);
  assert.ok(Object.isFrozen(args));

  harness.send(shutdownFrame());
  await harness.waitClose();
});

test("invalid JSON terminates with a stderr diagnostic and no stdout", async () => {
  const harness = createHarness(async () => {});
  harness.sendRaw("this is not json\n");

  assert.equal(await harness.waitClose(), 1);
  assert.match(harness.stderr(), /PROTOCOL_INVALID_JSON/);
  assert.equal(harness.rawStdout(), "");
});

test("CRLF frames are rejected", async () => {
  const harness = createHarness(async () => {});
  harness.sendRaw(`${JSON.stringify(runFrame())}\r\n`);

  assert.equal(await harness.waitClose(), 1);
  assert.match(harness.stderr(), /PROTOCOL_INVALID_MESSAGE/);
  assert.equal(harness.rawStdout(), "");
});

test("frames over 1 MiB are rejected", async () => {
  const harness = createHarness(async () => {});
  harness.sendRaw("x".repeat(1024 * 1024 + 1));

  assert.equal(await harness.waitClose(), 1);
  assert.match(harness.stderr(), /PROTOCOL_TOO_LARGE/);
  assert.equal(harness.rawStdout(), "");
});

test("unknown request id is a protocol error", async () => {
  const harness = createHarness(async () => {});
  harness.send({ type: "response", id: "a-99", result: {} });

  assert.equal(await harness.waitClose(), 1);
  assert.match(harness.stderr(), /PROTOCOL_UNKNOWN_ID/);
  assert.equal(harness.rawStdout(), "");
});

test("duplicate in-flight request id is a protocol error", async () => {
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  const harness = createHarness(async () => {
    await gate;
  });

  harness.send(runFrame("m-1"));
  assert.equal((await harness.nextFrame()).params.phase, "started");

  harness.send(runFrame("m-1"));
  assert.equal(await harness.waitClose(), 1);
  assert.match(harness.stderr(), /PROTOCOL_DUPLICATE_ID/);

  release();
  await flushMicrotasks();
});

test("a second addon.run with a different id is a protocol error", async () => {
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  const harness = createHarness(async () => {
    await gate;
  });

  harness.send(runFrame("m-1"));
  await harness.nextFrame(); // started
  harness.send(runFrame("m-2"));

  assert.equal(await harness.waitClose(), 1);
  assert.match(harness.stderr(), /addon\.run was already received/);

  release();
  await flushMicrotasks();
});

test("unknown method before addon.run returns METHOD_NOT_ALLOWED and continues", async () => {
  const harness = createHarness(async () => {});
  harness.send({ type: "request", id: "m-1", method: "repo.head", params: {} });

  const error = await harness.nextFrame();
  assert.equal(error.type, "error");
  assert.equal(error.id, "m-1");
  assert.equal(error.error.code, "METHOD_NOT_ALLOWED");

  harness.endInput();
  assert.equal(await harness.waitClose(), 0);
});

test("unknown method after addon.run returns METHOD_NOT_FOUND and continues", async () => {
  const harness = createHarness(async () => {});

  harness.send(runFrame());
  await harness.nextFrame(); // started
  await harness.nextFrame(); // response

  harness.send({ type: "request", id: "m-2", method: "repo.nope", params: {} });
  const error = await harness.nextFrame();
  assert.equal(error.type, "error");
  assert.equal(error.id, "m-2");
  assert.equal(error.error.code, "METHOD_NOT_FOUND");

  harness.send(shutdownFrame());
  assert.equal(await harness.waitClose(), 0);
});

test("api 2 is accepted and exposes granted capabilities and staging", async () => {
  const previousCaps = process.env.METRO_ADDON_CAPABILITIES;
  const previousStaging = process.env.METRO_ADDON_STAGING;
  process.env.METRO_ADDON_CAPABILITIES = "worktree.write,repo.stage";
  process.env.METRO_ADDON_STAGING = "/tmp/metro-staging-test";

  try {
    let seen;
    const harness = createHarness(async (ctx) => {
      seen = {
        capabilities: [...ctx.capabilities],
        staging: ctx.staging,
      };
    });

    harness.send({
      type: "request",
      id: "m-1",
      method: "addon.run",
      params: { api: 2, protocol: PROTOCOL, args: [] },
    });

    const started = await harness.nextFrame();
    assert.equal(started.type, "notification");
    assert.deepEqual(started.params, { phase: "started" });

    const response = await harness.nextFrame();
    assert.equal(response.type, "response");
    assert.deepEqual(seen, {
      capabilities: ["worktree.write", "repo.stage"],
      staging: "/tmp/metro-staging-test",
    });

    harness.send(shutdownFrame());
    assert.equal(await harness.waitClose(), 0);
  } finally {
    if (previousCaps === undefined) delete process.env.METRO_ADDON_CAPABILITIES;
    else process.env.METRO_ADDON_CAPABILITIES = previousCaps;
    if (previousStaging === undefined) delete process.env.METRO_ADDON_STAGING;
    else process.env.METRO_ADDON_STAGING = previousStaging;
  }
});

test("invalid addon.run params return INVALID_PARAMS without started", async () => {
  const harness = createHarness(async () => {});

  harness.send({
    type: "request",
    id: "m-1",
    method: "addon.run",
    params: { api: 3, protocol: PROTOCOL, args: [] },
  });

  const error = await harness.nextFrame();
  assert.equal(error.type, "error");
  assert.equal(error.error.code, "INVALID_PARAMS");

  harness.endInput();
  assert.equal(await harness.waitClose(), 0);
});

test("handler exceptions become an INTERNAL_ERROR response and the session continues", async () => {
  const harness = createHarness(async () => {
    throw new Error("boom");
  });

  harness.send(runFrame());
  assert.equal((await harness.nextFrame()).params.phase, "started");

  const error = await harness.nextFrame();
  assert.equal(error.type, "error");
  assert.equal(error.id, "m-1");
  assert.equal(error.error.code, "INTERNAL_ERROR");
  assert.match(error.error.message, /boom/);

  harness.endInput();
  assert.equal(await harness.waitClose(), 0);
});

test("handler RpcError codes and data are preserved in the error frame", async () => {
  const harness = createHarness(async () => {
    throw new RpcError("NOT_FOUND", "missing revision", { revision: "HEAD~9" });
  });

  harness.send(runFrame());
  await harness.nextFrame(); // started

  const error = await harness.nextFrame();
  assert.equal(error.type, "error");
  assert.equal(error.error.code, "NOT_FOUND");
  assert.equal(error.error.message, "missing revision");
  assert.deepEqual(error.error.data, { revision: "HEAD~9" });

  harness.send(shutdownFrame());
  await harness.waitClose();
});

test("Metro error responses reject the pending callback with RpcError", async () => {
  let caught;
  const harness = createHarness(async (ctx) => {
    try {
      await ctx.repo.show({ revision: "missing" });
    } catch (error) {
      caught = error;
    }
  });

  harness.send(runFrame());
  await harness.nextFrame(); // started
  const request = await harness.nextFrame();
  assert.equal(request.method, "repo.show");

  harness.send({
    type: "error",
    id: request.id,
    error: { code: "NOT_FOUND", message: "no such revision", data: { revision: "missing" } },
  });

  const response = await harness.nextFrame();
  assert.equal(response.type, "response");
  assert.equal(response.id, "m-1");
  assert.ok(caught instanceof RpcError);
  assert.equal(caught.code, "NOT_FOUND");
  assert.deepEqual(caught.data, { revision: "missing" });

  harness.send(shutdownFrame());
  await harness.waitClose();
});

test("addon.shutdown answers an in-flight run with SHUTTING_DOWN and exits 0", async () => {
  let rejection;
  const harness = createHarness(async (ctx) => {
    try {
      await ctx.repo.head();
    } catch (error) {
      rejection = error;
    }
  });

  harness.send(runFrame());
  await harness.nextFrame(); // started
  const request = await harness.nextFrame();
  assert.equal(request.method, "repo.head");

  harness.send(shutdownFrame());

  const error = await harness.nextFrame();
  assert.equal(error.type, "error");
  assert.equal(error.id, "m-1");
  assert.equal(error.error.code, "SHUTTING_DOWN");

  assert.equal(await harness.waitClose(), 0);
  await flushMicrotasks();
  assert.equal(rejection?.code, "SHUTTING_DOWN");
});

test("addon.shutdown without addon.run exits quietly", async () => {
  const harness = createHarness(async () => {});
  harness.send(shutdownFrame());

  assert.equal(await harness.waitClose(), 0);
  assert.equal(harness.rawStdout(), "");
});

test("EOF before addon.run exits 0 without output", async () => {
  const harness = createHarness(async () => {});
  harness.endInput();

  assert.equal(await harness.waitClose(), 0);
  assert.equal(harness.rawStdout(), "");
});

test("EOF after a completed run exits 0", async () => {
  const harness = createHarness(async () => {});
  harness.send(runFrame());

  await harness.nextFrame(); // started
  await harness.nextFrame(); // response
  harness.endInput();

  assert.equal(await harness.waitClose(), 0);
});

test("ctx.log writes to stderr and stdout stays JSON-only", async () => {
  const harness = createHarness(async (ctx) => {
    ctx.log.info("diagnostic-line", { value: 1 });
    ctx.progress(25);
  });

  harness.send(runFrame());
  await harness.nextFrame(); // started
  await harness.nextFrame(); // running progress
  await harness.nextFrame(); // response

  harness.send(shutdownFrame());
  await harness.waitClose();

  assert.match(harness.stderr(), /diagnostic-line/);
  assert.doesNotMatch(harness.rawStdout(), /diagnostic-line/);
  const lines = assertJsonFrameLines(harness.rawStdout());
  assert.ok(lines.length >= 3);
});

test("progress is rate limited to 10 notifications per second and started is unique", async () => {
  const harness = createHarness(async (ctx) => {
    for (let value = 0; value < 25; value += 1) {
      ctx.progress(value);
    }
  });

  harness.send(runFrame());

  const frames = [];
  for (;;) {
    const frame = await harness.nextFrame();
    frames.push(frame);
    if (frame.type === "response") break;
  }

  const started = frames.filter(
    (frame) => frame.type === "notification" && frame.params?.phase === "started",
  );
  const running = frames.filter(
    (frame) => frame.type === "notification" && frame.params?.phase === "running",
  );

  assert.equal(started.length, 1);
  assert.equal(running.length, 10);
  assert.deepEqual(
    running.map((frame) => frame.params.progress),
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
  );

  harness.send(shutdownFrame());
  await harness.waitClose();
});

test("concurrent callback requests work while addon.run is pending", async () => {
  let results;
  const harness = createHarness(async (ctx) => {
    results = await Promise.all([ctx.repo.head(), ctx.repo.log({ limit: 1 })]);
  });

  harness.send(runFrame());
  await harness.nextFrame(); // started

  const first = await harness.nextFrame();
  const second = await harness.nextFrame();
  assert.equal(first.method, "repo.head");
  assert.equal(second.method, "repo.log");
  assert.deepEqual(second.params, { limit: 1 });

  // Metro keeps reading while addon.run is pending: an unrelated request must
  // be answered before the handler finishes.
  harness.send({ type: "request", id: "m-2", method: "repo.bogus", params: {} });
  const interim = await harness.nextFrame();
  assert.equal(interim.type, "error");
  assert.equal(interim.id, "m-2");
  assert.equal(interim.error.code, "METHOD_NOT_FOUND");

  harness.send({
    type: "response",
    id: first.id,
    result: { head: null, line: "central" },
  });
  harness.send({
    type: "response",
    id: second.id,
    result: {
      items: [
        { id: "c1", message: "m", author: "a", timestamp: 1, parents: [], line: "central" },
      ],
      next_cursor: null,
    },
  });

  const response = await harness.nextFrame();
  assert.equal(response.type, "response");
  assert.equal(response.id, "m-1");
  assert.equal(results[0].head, null);
  assert.equal(results[1].items.length, 1);

  harness.send(shutdownFrame());
  assert.equal(await harness.waitClose(), 0);
});

test("progress outside 0..100 throws RangeError", async () => {
  let rangeError;
  const harness = createHarness(async (ctx) => {
    try {
      ctx.progress(101);
    } catch (error) {
      rangeError = error;
    }
  });

  harness.send(runFrame());
  await harness.nextFrame(); // started
  await harness.nextFrame(); // response
  assert.ok(rangeError instanceof RangeError);

  harness.send(shutdownFrame());
  await harness.waitClose();
});
