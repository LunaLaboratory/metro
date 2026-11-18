import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { assertJsonFrameLines, startAddon } from "./helpers/mock-metro.js";

const sdkRoot = fileURLToPath(new URL("..", import.meta.url));
const example = path.join(sdkRoot, "examples", "hello-addon.js");
const sigtermFixture = path.join(sdkRoot, "test", "fixtures", "sigterm-addon.mjs");

const run = {
  type: "request",
  id: "m-1",
  method: "addon.run",
  params: { api: 1, protocol: "timetable/0.1", args: ["Alice"] },
};

const shutdown = { type: "notification", method: "addon.shutdown", params: {} };

test("process-level addon lifecycle against a mock Metro", { timeout: 20000 }, async (t) => {
  const metro = startAddon(example, { cwd: sdkRoot });
  t.after(() => {
    if (metro.child.exitCode === null) metro.child.kill("SIGKILL");
  });
  metro.send(run);

  const started = await metro.nextFrame();
  assert.equal(started.type, "notification");
  assert.equal(started.method, "addon.progress");
  assert.deepEqual(started.params, { phase: "started" });

  const beforeRequest = [];
  let request;
  for (;;) {
    const frame = await metro.nextFrame();
    if (frame.type === "request") {
      request = frame;
      break;
    }
    beforeRequest.push(frame);
  }
  assert.equal(request.type, "request");
  assert.equal(request.id, "a-1");
  assert.equal(request.method, "repo.head");
  assert.deepEqual(
    beforeRequest.map((frame) => frame.params.progress),
    [10],
  );

  metro.send({
    type: "response",
    id: request.id,
    result: { head: "b3:deadbeef", line: "central" },
  });

  let response;
  const notifications = [];
  for (;;) {
    const frame = await metro.nextFrame();
    if (frame.type === "response") {
      response = frame;
      break;
    }
    notifications.push(frame);
  }

  assert.equal(response.id, "m-1");
  assert.deepEqual(response.result, { ok: true });
  assert.deepEqual(
    notifications.map((frame) => frame.params.progress),
    [100],
  );

  metro.send(shutdown);
  const exit = await metro.waitExit();
  assert.equal(exit.code, 0);

  assertJsonFrameLines(metro.rawStdout());
  assert.doesNotMatch(metro.rawStdout(), /hello-addon/);
  assert.match(metro.stderr(), /hello-addon: args/);
  assert.match(metro.stderr(), /b3:deadbeef/);
});

test("SIGTERM handling exits without writing to stdout", { timeout: 20000 }, async (t) => {
  const metro = startAddon(sigtermFixture, { cwd: sdkRoot });
  t.after(() => {
    if (metro.child.exitCode === null) metro.child.kill("SIGKILL");
  });
  const exit = await metro.waitExit();

  assert.equal(exit.code, 0);
  assert.equal(metro.rawStdout(), "");
});

test("stdin EOF before addon.run exits quietly", { timeout: 20000 }, async (t) => {
  const metro = startAddon(example, { cwd: sdkRoot });
  t.after(() => {
    if (metro.child.exitCode === null) metro.child.kill("SIGKILL");
  });
  metro.closeInput();

  const exit = await metro.waitExit();
  assert.equal(exit.code, 0);
  assert.equal(metro.rawStdout(), "");
});
