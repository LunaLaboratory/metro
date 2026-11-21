import { JsonParseError, parseJsonStrict, type JsonObject, type JsonValue } from "./json.js";

export const TIMETABLE_VERSION = "timetable/0.1";
export const METRO_API_VERSION = 1;
export const METRO_API_VERSION_MAX = 2;

export const MAX_MESSAGE_BYTES = 1024 * 1024;
export const MAX_ID_BYTES = 64;
export const MAX_OUTSTANDING_REQUESTS = 64;
export const MAX_QUEUE_FRAMES = 256;

export type ProtocolCode =
  | "PROTOCOL_INVALID_JSON"
  | "PROTOCOL_INVALID_MESSAGE"
  | "PROTOCOL_UNKNOWN_TYPE"
  | "PROTOCOL_DUPLICATE_ID"
  | "PROTOCOL_UNKNOWN_ID"
  | "PROTOCOL_TOO_LARGE";

export class ProtocolError extends Error {
  readonly code: ProtocolCode;

  constructor(code: ProtocolCode, message: string) {
    super(message);
    this.name = "ProtocolError";
    this.code = code;
  }
}

export interface RequestMessage {
  readonly type: "request";
  readonly id: string;
  readonly method: string;
  readonly params: JsonObject;
}

export interface ResponseMessage {
  readonly type: "response";
  readonly id: string;
  readonly result: JsonObject;
}

export interface RpcErrorPayload {
  readonly code: string;
  readonly message: string;
  readonly data?: JsonObject;
}

export interface ErrorMessage {
  readonly type: "error";
  readonly id: string;
  readonly error: RpcErrorPayload;
}

export interface NotificationMessage {
  readonly type: "notification";
  readonly method: string;
  readonly params: JsonObject;
}

export type Message = RequestMessage | ResponseMessage | ErrorMessage | NotificationMessage;

/** `inbound` is Metro -> Addon, `outbound` is Addon -> Metro. */
export type ProtocolDirection = "inbound" | "outbound";

const UTF8_DECODER = new TextDecoder("utf-8", { fatal: true, ignoreBOM: false });
const UTF8_ENCODER = new TextEncoder();

export function isJsonObject(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function invalid(message: string): never {
  throw new ProtocolError("PROTOCOL_INVALID_MESSAGE", message);
}

function requireObject(value: unknown, field: string): JsonObject {
  if (!isJsonObject(value)) invalid(`${field} must be an object`);
  return value;
}

function optionalObject(value: unknown, field: string): JsonObject {
  if (value === undefined) return {};
  return requireObject(value, field);
}

function requireString(value: unknown, field: string): string {
  if (typeof value !== "string") invalid(`${field} must be a string`);
  return value;
}

function requireId(value: unknown, expectedPrefix: string): string {
  if (typeof value !== "string") invalid("id must be a string");
  if (!value.startsWith(expectedPrefix)) {
    invalid(`id must start with "${expectedPrefix}"`);
  }
  if (UTF8_ENCODER.encode(value).byteLength > MAX_ID_BYTES) {
    invalid(`id must be at most ${MAX_ID_BYTES} UTF-8 bytes`);
  }
  return value;
}

function requireErrorPayload(value: unknown): RpcErrorPayload {
  const payload = requireObject(value, "error");
  const code = requireString(payload.code, "error.code");
  const message = requireString(payload.message, "error.message");
  const data = payload.data === undefined ? undefined : requireObject(payload.data, "error.data");
  return data === undefined ? { code, message } : { code, message, data };
}

function requireProgressParams(params: JsonObject): void {
  const phase = params.phase;
  if (phase !== "started" && phase !== "running") {
    invalid('notification "addon.progress" phase must be "started" or "running"');
  }
  if (params.progress !== undefined) {
    const progress = params.progress;
    if (
      typeof progress !== "number" ||
      !Number.isFinite(progress) ||
      progress < 0 ||
      progress > 100
    ) {
      invalid('notification "addon.progress" progress must be a number in 0..100');
    }
  }
}

function requireNotification(method: string, params: JsonObject, direction: ProtocolDirection): void {
  if (direction === "inbound") {
    if (method !== "addon.shutdown") {
      invalid(`unknown inbound notification "${method}"`);
    }
    if (Object.keys(params).length !== 0) {
      invalid('notification "addon.shutdown" must have empty params');
    }
    return;
  }

  if (method !== "addon.progress") {
    invalid(`unknown outbound notification "${method}"`);
  }
  requireProgressParams(params);
}

/**
 * Validate a decoded JSON value as a Timetable message.
 *
 * Envelope fields that are not part of v0.1 are ignored for forward
 * compatibility. Unknown message types and unknown notifications are protocol
 * errors.
 */
export function validateMessage(value: unknown, direction: ProtocolDirection): Message {
  if (!isJsonObject(value)) invalid("message must be an object");

  const type = value.type;
  if (typeof type !== "string") invalid("type is required and must be a string");

  const requestPrefix = direction === "inbound" ? "m-" : "a-";
  const responsePrefix = direction === "inbound" ? "a-" : "m-";

  switch (type) {
    case "request": {
      return {
        type: "request",
        id: requireId(value.id, requestPrefix),
        method: requireString(value.method, "method"),
        params: optionalObject(value.params, "params"),
      };
    }
    case "response": {
      return {
        type: "response",
        id: requireId(value.id, responsePrefix),
        result: requireObject(value.result, "result"),
      };
    }
    case "error": {
      return {
        type: "error",
        id: requireId(value.id, responsePrefix),
        error: requireErrorPayload(value.error),
      };
    }
    case "notification": {
      const method = requireString(value.method, "method");
      const params = optionalObject(value.params, "params");
      requireNotification(method, params, direction);
      return { type: "notification", method, params };
    }
    default:
      throw new ProtocolError("PROTOCOL_UNKNOWN_TYPE", `unknown message type "${type}"`);
  }
}

function hasUtf8Bom(line: Uint8Array): boolean {
  return line.length >= 3 && line[0] === 0xef && line[1] === 0xbb && line[2] === 0xbf;
}

/**
 * Decode and validate one received frame (without its trailing LF).
 * Throws ProtocolError on any frame-level violation.
 */
export function parseFrameBytes(line: Uint8Array, direction: ProtocolDirection = "inbound"): Message {
  if (line.byteLength > MAX_MESSAGE_BYTES) {
    throw new ProtocolError(
      "PROTOCOL_TOO_LARGE",
      `frame is ${line.byteLength} bytes; limit is ${MAX_MESSAGE_BYTES}`,
    );
  }

  if (line.length > 0 && line[line.length - 1] === 0x0d) {
    throw new ProtocolError("PROTOCOL_INVALID_MESSAGE", "CRLF is not allowed; frames end with LF");
  }

  if (hasUtf8Bom(line)) {
    throw new ProtocolError("PROTOCOL_INVALID_JSON", "UTF-8 BOM is not allowed");
  }

  let text: string;
  try {
    text = UTF8_DECODER.decode(line);
  } catch {
    throw new ProtocolError("PROTOCOL_INVALID_JSON", "frame is not valid UTF-8");
  }

  let value: JsonValue;
  try {
    value = parseJsonStrict(text);
  } catch (error) {
    if (error instanceof JsonParseError) {
      throw new ProtocolError("PROTOCOL_INVALID_JSON", error.message);
    }
    throw new ProtocolError("PROTOCOL_INVALID_JSON", "invalid JSON");
  }

  return validateMessage(value, direction);
}

/** Serialize a message as one JSON line (without the trailing LF). */
export function serializeMessage(message: Message): string {
  return JSON.stringify(message);
}
