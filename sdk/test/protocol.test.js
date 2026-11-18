import assert from "node:assert/strict";
import test from "node:test";

import { parseJsonStrict } from "../dist/json.js";
import {
  MAX_MESSAGE_BYTES,
  ProtocolError,
  parseFrameBytes,
  validateMessage,
} from "../dist/protocol.js";

function frame(value) {
  return Buffer.from(JSON.stringify(value), "utf8");
}

function expectProtocolError(fn, code) {
  assert.throws(fn, (error) => {
    assert.ok(error instanceof ProtocolError, `expected ProtocolError, got ${error}`);
    assert.equal(error.code, code);
    return true;
  });
}

const run = {
  type: "request",
  id: "m-1",
  method: "addon.run",
  params: { api: 1, protocol: "timetable/0.1", args: [] },
};

test("parses request, response, error and notification envelopes", () => {
  const request = parseFrameBytes(frame(run));
  assert.equal(request.type, "request");
  assert.equal(request.id, "m-1");
  assert.equal(request.method, "addon.run");
  assert.deepEqual(request.params.args, []);

  const response = parseFrameBytes(
    frame({ type: "response", id: "a-1", result: { head: "b3:x", line: "central" } }),
  );
  assert.equal(response.type, "response");
  assert.equal(response.result.line, "central");

  const error = parseFrameBytes(
    frame({
      type: "error",
      id: "a-2",
      error: { code: "NOT_FOUND", message: "missing", data: { path: "x" } },
    }),
  );
  assert.equal(error.type, "error");
  assert.deepEqual(error.error.data, { path: "x" });

  const notification = parseFrameBytes(
    frame({ type: "notification", method: "addon.shutdown", params: {} }),
  );
  assert.equal(notification.type, "notification");
});

test("accepts outbound progress notifications", () => {
  const started = validateMessage(
    { type: "notification", method: "addon.progress", params: { phase: "started" } },
    "outbound",
  );
  assert.equal(started.params.phase, "started");

  const running = validateMessage(
    { type: "notification", method: "addon.progress", params: { phase: "running", progress: 50 } },
    "outbound",
  );
  assert.equal(running.params.progress, 50);
});

test("ignores unknown envelope fields", () => {
  const message = validateMessage({ ...run, future: true }, "inbound");
  assert.equal(message.type, "request");
});

test("rejects invalid JSON", () => {
  expectProtocolError(() => parseFrameBytes(Buffer.from("{not json")), "PROTOCOL_INVALID_JSON");
  expectProtocolError(
    () => parseFrameBytes(Buffer.from('{"type":"request",}')),
    "PROTOCOL_INVALID_JSON",
  );
  expectProtocolError(
    () => parseFrameBytes(Buffer.from('{"type":"request","id":"m-1","method":"x","params":{"v":NaN}}')),
    "PROTOCOL_INVALID_JSON",
  );
  expectProtocolError(
    () => parseFrameBytes(Buffer.from('{"type":"request","id":"m-1","method":"x","params":{"v":Infinity}}')),
    "PROTOCOL_INVALID_JSON",
  );
  expectProtocolError(
    () =>
      parseFrameBytes(
        Buffer.from('{"type":"request","id":"m-1","method":"x","params":{},"params":{}}'),
      ),
    "PROTOCOL_INVALID_JSON",
  );
});

test("rejects BOM without stripping it", () => {
  const bom = Buffer.from([0xef, 0xbb, 0xbf]);
  expectProtocolError(
    () => parseFrameBytes(Buffer.concat([bom, frame(run)])),
    "PROTOCOL_INVALID_JSON",
  );
});

test("rejects CRLF frame endings", () => {
  expectProtocolError(
    () => parseFrameBytes(Buffer.concat([frame(run), Buffer.from("\r")])),
    "PROTOCOL_INVALID_MESSAGE",
  );
});

test("rejects frames larger than 1 MiB", () => {
  expectProtocolError(
    () => parseFrameBytes(Buffer.alloc(MAX_MESSAGE_BYTES + 1, 0x61)),
    "PROTOCOL_TOO_LARGE",
  );
});

test("rejects unknown message types and notifications", () => {
  expectProtocolError(
    () => parseFrameBytes(frame({ type: "ack", id: "m-1" })),
    "PROTOCOL_UNKNOWN_TYPE",
  );
  expectProtocolError(
    () => parseFrameBytes(frame({ type: "notification", method: "custom.event", params: {} })),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () =>
      parseFrameBytes(
        frame({ type: "notification", method: "addon.progress", params: { phase: "running" } }),
      ),
    "PROTOCOL_INVALID_MESSAGE",
  );
});

test("validates notification params", () => {
  expectProtocolError(
    () =>
      parseFrameBytes(
        frame({ type: "notification", method: "addon.shutdown", params: { force: true } }),
      ),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () =>
      validateMessage(
        { type: "notification", method: "addon.progress", params: { phase: "done" } },
        "outbound",
      ),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () =>
      validateMessage(
        { type: "notification", method: "addon.progress", params: { phase: "running", progress: 101 } },
        "outbound",
      ),
    "PROTOCOL_INVALID_MESSAGE",
  );
});

test("validates id prefix, type and length", () => {
  expectProtocolError(
    () => parseFrameBytes(frame({ type: "request", id: "a-1", method: "x", params: {} })),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () => parseFrameBytes(frame({ type: "response", id: "m-1", result: {} })),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () =>
      parseFrameBytes(
        frame({ type: "request", id: `m-${"x".repeat(64)}`, method: "x", params: {} }),
      ),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () => parseFrameBytes(frame({ id: "m-1", method: "x", params: {} })),
    "PROTOCOL_INVALID_MESSAGE",
  );
});

test("validates params, result and error data shapes", () => {
  expectProtocolError(
    () => parseFrameBytes(frame({ type: "request", id: "m-1", method: "x", params: [] })),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () => parseFrameBytes(frame({ type: "response", id: "a-1", result: [] })),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () =>
      parseFrameBytes(
        frame({ type: "error", id: "a-1", error: { code: "X", message: "y", data: [] } }),
      ),
    "PROTOCOL_INVALID_MESSAGE",
  );
  expectProtocolError(
    () => parseFrameBytes(frame({ type: "error", id: "a-1", error: "boom" })),
    "PROTOCOL_INVALID_MESSAGE",
  );
});

test("strict JSON parser rejects prototypes and keeps __proto__ inert", () => {
  const value = parseJsonStrict('{"__proto__":{"polluted":true},"ok":1}');
  assert.equal(Object.getPrototypeOf(value), Object.prototype);
  assert.equal(value.ok, 1);
  assert.equal({}.polluted, undefined);
  assert.ok(Object.hasOwn(value, "__proto__"));
});

test("strict JSON parser handles nesting and unicode escapes", () => {
  const value = parseJsonStrict('{"a":[1,-2.5e2,true,false,null,"\\u00e9"]}');
  assert.equal(value.a[1], -250);
  assert.equal(value.a[5], "é");
  assert.throws(() => parseJsonStrict("[".repeat(200)), /nesting/);
});
