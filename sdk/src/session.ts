import type { Readable, Writable } from "node:stream";

import { RpcError, errorPayload, toRpcError, type ErrorCode } from "./errors.js";
import { FrameWriter } from "./frame-writer.js";
import type { JsonObject } from "./json.js";
import { createLogger, type Logger } from "./log.js";
import {
  RepoClient,
  WorktreeClient,
  type Capability,
  type RpcTransport,
} from "./metro-api.js";
import {
  MAX_MESSAGE_BYTES,
  MAX_OUTSTANDING_REQUESTS,
  MAX_QUEUE_FRAMES,
  METRO_API_VERSION,
  METRO_API_VERSION_MAX,
  ProtocolError,
  TIMETABLE_VERSION,
  parseFrameBytes,
  serializeMessage,
  type Message,
  type NotificationMessage,
  type ProtocolCode,
  type RequestMessage,
  type ResponseMessage,
  type ErrorMessage,
} from "./protocol.js";
import type { AddonContext, AddonHandler } from "./types.js";

export interface AddonSessionOptions {
  readonly input: Readable;
  readonly output: Writable;
  /** Diagnostics sink. Defaults to `process.stderr`. */
  readonly error?: Writable;
  readonly handler: AddonHandler;
}

interface PendingRequest {
  readonly method: string;
  readonly resolve: (result: JsonObject) => void;
  readonly reject: (error: unknown) => void;
}

type SessionState = "pre_run" | "running" | "finished" | "shutdown";

function parseRunParams(params: JsonObject): string[] {
  if (
    params.api !== METRO_API_VERSION &&
    params.api !== METRO_API_VERSION_MAX
  ) {
    throw new RpcError(
      "INVALID_PARAMS",
      `addon.run api must be ${METRO_API_VERSION} or ${METRO_API_VERSION_MAX}`,
    );
  }
  if (params.protocol !== TIMETABLE_VERSION) {
    throw new RpcError("INVALID_PARAMS", `addon.run protocol must be "${TIMETABLE_VERSION}"`);
  }

  const args = params.args;
  if (!Array.isArray(args) || args.some((arg) => typeof arg !== "string")) {
    throw new RpcError("INVALID_PARAMS", "addon.run args must be a string array");
  }

  return args as string[];
}

/**
 * One Addon <-> Metro stdio session.
 *
 * The input loop is independent of handler execution, so the handler can call
 * back into Metro (`repo.*`, `worktree.read`) while `addon.run` is pending.
 */
export class AddonSession {
  readonly done: Promise<number>;

  private readonly input: Readable;
  private readonly errorOut: Writable;
  private readonly handler: AddonHandler;
  private readonly writer: FrameWriter;
  private readonly logger: Logger;

  private readonly inboundActive = new Set<string>();
  private readonly pending = new Map<string, PendingRequest>();
  private readonly progressTimes: number[] = [];

  private buffer: Buffer = Buffer.alloc(0);
  private nextRequestId = 1;
  private state: SessionState = "pre_run";
  private runSeen = false;
  private runRequestId: string | null = null;
  private runSettled = false;
  private startedSent = false;
  private shuttingDown = false;
  private startedReading = false;
  private closing = false;
  private closed = false;
  private resolveDone!: (code: number) => void;

  constructor(options: AddonSessionOptions) {
    this.input = options.input;
    this.errorOut = options.error ?? process.stderr;
    this.handler = options.handler;

    this.done = new Promise<number>((resolve) => {
      this.resolveDone = resolve;
    });

    this.logger = createLogger((line) => this.writeStderr(line));
    this.writer = new FrameWriter(options.output, {
      onError: (error) => this.handleOutputError(error),
    });
  }

  /** Start consuming stdin. Safe to call once. */
  start(): void {
    if (this.startedReading) return;
    this.startedReading = true;
    this.input.on("data", this.handleData);
    this.input.once("end", this.handleEnd);
    this.input.once("error", this.handleInputError);
  }

  /** Flush accepted frames to the stream. */
  flushOutput(): Promise<void> {
    return this.writer.idle();
  }

  /**
   * Stop immediately without writing anything further. Used for SIGTERM:
   * termination must not produce stdout output.
   */
  abort(): void {
    if (this.closed) return;
    void this.finish(0, { dropWrites: true });
  }

  private readonly handleData = (chunk: Buffer | string): void => {
    if (this.closed) return;
    const bytes = typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk;
    this.buffer = this.buffer.length === 0 ? bytes : Buffer.concat([this.buffer, bytes]);
    this.drainBuffer();
  };

  private readonly handleEnd = (): void => {
    if (this.closed) return;
    if (this.buffer.length > 0) {
      this.protocolError("PROTOCOL_INVALID_MESSAGE", "input ended with an incomplete frame");
      return;
    }
    void this.finish(0);
  };

  private readonly handleInputError = (error: unknown): void => {
    if (this.closed) return;
    this.writeStderr(`[metro-addon-sdk] stdin error: ${String(error)}\n`);
    void this.finish(1, { dropWrites: true });
  };

  private drainBuffer(): void {
    for (;;) {
      if (this.closed) return;

      const newline = this.buffer.indexOf(0x0a);
      if (newline === -1) {
        if (this.buffer.length > MAX_MESSAGE_BYTES) {
          this.protocolError(
            "PROTOCOL_TOO_LARGE",
            `frame exceeds ${MAX_MESSAGE_BYTES} bytes before LF`,
          );
        }
        return;
      }

      const line = this.buffer.subarray(0, newline);
      this.buffer = this.buffer.subarray(newline + 1);

      if (line.length > MAX_MESSAGE_BYTES) {
        this.protocolError("PROTOCOL_TOO_LARGE", `frame is ${line.length} bytes`);
        return;
      }

      if (line.length === 0) continue;

      this.handleLine(line);
      if (this.closed) return;
    }
  }

  private handleLine(line: Buffer): void {
    let message: Message;
    try {
      message = parseFrameBytes(line, "inbound");
    } catch (error) {
      if (error instanceof ProtocolError) {
        this.protocolError(error.code, error.message);
      } else {
        this.protocolError("PROTOCOL_INVALID_JSON", String(error));
      }
      return;
    }

    this.dispatch(message);
  }

  private dispatch(message: Message): void {
    switch (message.type) {
      case "request":
        this.handleRequest(message);
        return;
      case "response":
        this.handleResponse(message);
        return;
      case "error":
        this.handleErrorMessage(message);
        return;
      case "notification":
        this.handleNotification(message);
        return;
    }
  }

  private handleRequest(message: RequestMessage): void {
    if (this.inboundActive.has(message.id)) {
      this.protocolError("PROTOCOL_DUPLICATE_ID", `request ${message.id} is already in flight`);
      return;
    }

    if (message.method === "addon.run") {
      if (this.shuttingDown) {
        this.sendErrorFrame(message.id, new RpcError("SHUTTING_DOWN", "Addon is shutting down"));
        return;
      }
      if (this.runSeen) {
        this.protocolError("PROTOCOL_INVALID_MESSAGE", "addon.run was already received");
        return;
      }
      this.runSeen = true;

      if (this.inboundActive.size >= MAX_OUTSTANDING_REQUESTS) {
        this.sendErrorFrame(
          message.id,
          new RpcError("RESOURCE_EXHAUSTED", "too many outstanding requests"),
        );
        return;
      }

      let args: string[];
      try {
        args = parseRunParams(message.params);
      } catch (error) {
        this.sendErrorFrame(message.id, toRpcError(error));
        return;
      }

      this.inboundActive.add(message.id);
      this.runRequestId = message.id;
      this.startRun(message.id, args);
      return;
    }

    if (this.shuttingDown) {
      this.sendErrorFrame(message.id, new RpcError("SHUTTING_DOWN", "Addon is shutting down"));
      return;
    }

    if (this.state === "pre_run") {
      this.sendErrorFrame(
        message.id,
        new RpcError("METHOD_NOT_ALLOWED", "addon.run has not been received"),
      );
      return;
    }

    this.sendErrorFrame(
      message.id,
      new RpcError("METHOD_NOT_FOUND", `Unknown method "${message.method}"`),
    );
  }

  private startRun(id: string, args: string[]): void {
    this.state = "running";
    this.sendStarted();

    const context = this.createContext(args);
    void (async () => {
      try {
        await this.handler(context);
        this.completeRun(id, { ok: true });
      } catch (error) {
        this.completeRun(id, undefined, toRpcError(error));
      } finally {
        if (this.state === "running") this.state = "finished";
      }
    })();
  }

  private completeRun(id: string, result?: JsonObject, error?: RpcError): void {
    if (this.runSettled) return;
    this.runSettled = true;
    this.inboundActive.delete(id);

    if (this.closed) return;
    if (error !== undefined) {
      this.sendErrorFrame(id, error);
    } else {
      this.sendResponseFrame(id, result ?? { ok: true });
    }
  }

  private handleResponse(message: ResponseMessage): void {
    if (this.closed || this.shuttingDown) return;

    const pending = this.pending.get(message.id);
    if (pending === undefined) {
      this.protocolError("PROTOCOL_UNKNOWN_ID", `no pending request for ${message.id}`);
      return;
    }

    this.pending.delete(message.id);
    pending.resolve(message.result);
  }

  private handleErrorMessage(message: ErrorMessage): void {
    if (this.closed || this.shuttingDown) return;

    const pending = this.pending.get(message.id);
    if (pending === undefined) {
      this.protocolError("PROTOCOL_UNKNOWN_ID", `no pending request for ${message.id}`);
      return;
    }

    this.pending.delete(message.id);
    pending.reject(
      new RpcError(
        message.error.code as ErrorCode,
        message.error.message,
        message.error.data,
      ),
    );
  }

  private handleNotification(message: NotificationMessage): void {
    if (message.method === "addon.shutdown") {
      this.shutdown();
    }
  }

  private shutdown(): void {
    if (this.shuttingDown || this.closed) return;
    this.shuttingDown = true;
    this.state = "shutdown";

    this.rejectPending(new RpcError("SHUTTING_DOWN", "Addon is shutting down"));

    if (this.runRequestId !== null && !this.runSettled) {
      const id = this.runRequestId;
      this.runSettled = true;
      this.inboundActive.delete(id);
      this.sendErrorFrame(id, new RpcError("SHUTTING_DOWN", "Addon is shutting down"));
    }

    this.inboundActive.clear();
    void this.finish(0);
  }

  private rejectPending(error: RpcError): void {
    for (const pending of this.pending.values()) pending.reject(error);
    this.pending.clear();
  }

  private async request(method: string, params: JsonObject): Promise<JsonObject> {
    if (this.closed || this.shuttingDown) {
      throw new RpcError("SHUTTING_DOWN", "Addon is shutting down");
    }
    if (this.state !== "running") {
      throw new RpcError("METHOD_NOT_ALLOWED", "addon.run is not running");
    }
    if (this.pending.size >= MAX_OUTSTANDING_REQUESTS) {
      throw new RpcError("RESOURCE_EXHAUSTED", "too many outstanding requests");
    }
    if (this.writer.queued >= MAX_QUEUE_FRAMES) {
      throw new RpcError("RESOURCE_EXHAUSTED", "outgoing queue is full");
    }

    const id = `a-${this.nextRequestId}`;
    this.nextRequestId += 1;

    let frame: string;
    try {
      frame = serializeMessage({ type: "request", id, method, params });
    } catch {
      throw new RpcError("INVALID_PARAMS", "params are not JSON-serializable");
    }

    if (Buffer.byteLength(frame, "utf8") > MAX_MESSAGE_BYTES) {
      throw new RpcError("RESOURCE_EXHAUSTED", "request exceeds 1 MiB");
    }

    return new Promise<JsonObject>((resolve, reject) => {
      this.pending.set(id, { method, resolve, reject });
      if (!this.writer.enqueue(frame, { force: false })) {
        this.pending.delete(id);
        reject(new RpcError("RESOURCE_EXHAUSTED", "outgoing queue is full"));
      }
    });
  }

  private sendProgress(value: number): void {
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > 100) {
      throw new RangeError("progress must be a number between 0 and 100");
    }

    if (this.closed || this.shuttingDown) return;

    const now = Date.now();
    while (this.progressTimes.length > 0) {
      const oldest = this.progressTimes[0];
      if (oldest === undefined || oldest > now - 1000) break;
      this.progressTimes.shift();
    }

    // Timetable: at most 10 addon.progress notifications per second.
    if (this.progressTimes.length >= 10) return;
    this.progressTimes.push(now);

    this.writer.enqueue(
      serializeMessage({
        type: "notification",
        method: "addon.progress",
        params: { phase: "running", progress: value },
      }),
      { force: false },
    );
  }

  private sendStarted(): void {
    if (this.startedSent) return;
    this.startedSent = true;
    this.writer.enqueue(
      serializeMessage({
        type: "notification",
        method: "addon.progress",
        params: { phase: "started" },
      }),
      { force: true },
    );
  }

  private sendResponseFrame(id: string, result: JsonObject): void {
    if (this.closed) return;
    this.writer.enqueue(serializeMessage({ type: "response", id, result }), {
      force: true,
    });
  }

  private sendErrorFrame(id: string, error: RpcError): void {
    if (this.closed) return;
    this.writer.enqueue(
      serializeMessage({
        type: "error",
        id,
        error: errorPayload(error),
      }),
      { force: true },
    );
  }

  private createContext(args: string[]): AddonContext {
    const transport: RpcTransport = {
      request: (method, params) => this.request(method, params),
    };

    const capabilities = (process.env.METRO_ADDON_CAPABILITIES ?? "")
      .split(",")
      .map((value) => value.trim())
      .filter((value): value is Capability => value.length > 0);
    const staging = process.env.METRO_ADDON_STAGING;

    return {
      args: Object.freeze([...args]),
      repo: new RepoClient(transport),
      worktree: new WorktreeClient(transport),
      log: this.logger,
      capabilities: Object.freeze(capabilities),
      staging: staging === undefined || staging === "" ? null : staging,
      progress: (value: number) => {
        this.sendProgress(value);
      },
    };
  }

  private protocolError(code: ProtocolCode, detail: string): void {
    if (this.closed) return;
    this.writeStderr(`[metro-addon-sdk] protocol error ${code}: ${detail}\n`);
    void this.finish(1, { dropWrites: true });
  }

  private handleOutputError(error: unknown): void {
    if (this.closed) return;
    this.writeStderr(`[metro-addon-sdk] stdout error: ${String(error)}\n`);
    void this.finish(0, { dropWrites: true });
  }

  private async finish(code: number, options: { dropWrites?: boolean } = {}): Promise<void> {
    if (this.closing) {
      await this.done;
      return;
    }

    this.closing = true;
    this.closed = true;
    this.detachInput();
    this.rejectPending(new RpcError("SHUTTING_DOWN", "Addon session closed"));

    if (options.dropWrites === true) {
      this.writer.close();
    }

    if (options.dropWrites !== true) {
      await this.writer.idle();
    }

    this.resolveDone(code);
  }

  private detachInput(): void {
    this.input.off("data", this.handleData);
    this.input.off("end", this.handleEnd);
    this.input.off("error", this.handleInputError);
    this.input.pause();

    const unref = (this.input as unknown as { unref?: () => void }).unref;
    if (typeof unref === "function") unref.call(this.input);
  }

  private writeStderr(line: string): void {
    try {
      this.errorOut.write(line);
    } catch {
      // Diagnostics are best effort.
    }
  }
}
