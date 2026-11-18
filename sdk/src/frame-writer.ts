import type { Writable } from "node:stream";

import { MAX_QUEUE_FRAMES } from "./protocol.js";

export interface FrameWriterOptions {
  /** Queue length used for non-forced frames. Defaults to Timetable's 256. */
  readonly maxQueue?: number;
  /** Called once if the output stream errors. */
  readonly onError?: (error: unknown) => void;
}

/**
 * Single writer for stdout. Frames are queued and written in call order; a
 * `drain` is awaited before continuing when the stream applies backpressure.
 *
 * Response frames use `force: true` because they must not be dropped. Requests
 * and notifications pass through the queue limit and may be refused.
 */
export class FrameWriter {
  private readonly out: Writable;
  private readonly maxQueue: number;
  private readonly onError: ((error: unknown) => void) | undefined;
  private readonly queue: string[] = [];
  private readonly idleWaiters: Array<() => void> = [];
  private writing = false;
  private waitingDrain = false;
  private closed = false;

  private readonly handleDrain = (): void => {
    this.waitingDrain = false;
    this.pump();
    this.resolveIdleIfIdle();
  };

  private readonly handleError = (error: unknown): void => {
    if (this.closed) return;
    this.closed = true;
    this.queue.length = 0;
    this.detach();
    this.onError?.(error);
    this.resolveIdleIfIdle();
  };

  constructor(out: Writable, options: FrameWriterOptions = {}) {
    this.out = out;
    this.maxQueue = options.maxQueue ?? MAX_QUEUE_FRAMES;
    this.onError = options.onError;
    this.out.on("error", this.handleError);
  }

  get queued(): number {
    return this.queue.length;
  }

  get isClosed(): boolean {
    return this.closed;
  }

  enqueue(frame: string, options: { force?: boolean } = {}): boolean {
    if (this.closed) return false;
    if (!options.force && this.queue.length >= this.maxQueue) return false;

    this.queue.push(frame.endsWith("\n") ? frame : `${frame}\n`);
    this.pump();
    return true;
  }

  /** Resolves when every accepted frame has been handed to the stream. */
  idle(): Promise<void> {
    if (this.isIdle()) return Promise.resolve();
    return new Promise<void>((resolve) => {
      this.idleWaiters.push(resolve);
    });
  }

  /** Drop queued frames and stop writing. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.queue.length = 0;
    this.detach();
    this.resolveIdleIfIdle();
  }

  private isIdle(): boolean {
    return this.closed || (this.queue.length === 0 && !this.writing && !this.waitingDrain);
  }

  private pump(): void {
    if (this.closed || this.writing || this.waitingDrain) return;
    this.writing = true;

    while (this.queue.length > 0) {
      const frame = this.queue.shift();
      if (frame === undefined) break;

      let accepted: boolean;
      try {
        accepted = this.out.write(frame);
      } catch (error) {
        this.handleError(error);
        return;
      }

      if (!accepted) {
        this.writing = false;
        this.waitingDrain = true;
        this.out.once("drain", this.handleDrain);
        return;
      }
    }

    this.writing = false;
    this.resolveIdleIfIdle();
  }

  private resolveIdleIfIdle(): void {
    if (!this.isIdle()) return;
    const waiters = this.idleWaiters.splice(0);
    for (const resolve of waiters) resolve();
  }

  private detach(): void {
    this.out.off("error", this.handleError);
    this.out.off("drain", this.handleDrain);
  }
}
