import type { JsonObject } from "./json.js";

/**
 * Error codes usable in a Timetable `error` envelope.
 *
 * `PROTOCOL_*` diagnostics are intentionally not part of this union; they are
 * local diagnostics written to stderr before the session terminates.
 */
export type ErrorCode =
  | "METHOD_NOT_FOUND"
  | "METHOD_NOT_ALLOWED"
  | "INVALID_PARAMS"
  | "PERMISSION_DENIED"
  | "NOT_FOUND"
  | "RESOURCE_EXHAUSTED"
  | "TIMEOUT"
  | "SHUTTING_DOWN"
  | "STALE_CURSOR"
  | "INTERNAL_ERROR";

/** Error carried by an `error` frame, or thrown by a MetroAPI method. */
export class RpcError extends Error {
  readonly code: ErrorCode;
  readonly data: JsonObject | undefined;

  constructor(code: ErrorCode, message?: string, data?: JsonObject) {
    super(message ?? code);
    this.name = "RpcError";
    this.code = code;
    this.data = data;
  }
}

export function toRpcError(value: unknown): RpcError {
  if (value instanceof RpcError) return value;
  if (value instanceof Error) {
    return new RpcError("INTERNAL_ERROR", value.message || "Internal error");
  }
  return new RpcError("INTERNAL_ERROR", String(value));
}

export interface ErrorPayload {
  readonly code: ErrorCode;
  readonly message: string;
  readonly data?: JsonObject;
}

/** Build the `error` object of an `error` frame. `data` is included only when set. */
export function errorPayload(error: RpcError): ErrorPayload {
  return error.data === undefined
    ? { code: error.code, message: error.message }
    : { code: error.code, message: error.message, data: error.data };
}
