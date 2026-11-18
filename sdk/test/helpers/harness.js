import { PassThrough } from "node:stream";

import { AddonSession } from "../../dist/session.js";

const DEFAULT_TIMEOUT = 3000;

class FrameQueue {
  constructor(onClose) {
    this.queue = [];
    this.waiters = [];
    this.onClose = onClose;
    this.text = "";
  }

  pushText(text) {
    this.text += text;
    while (true) {
      const index = this.text.indexOf("\n");
      if (index === -1) return;
      const line = this.text.slice(0, index);
      this.text = this.text.slice(index + 1);
      if (line === "") continue;

      let frame;
      try {
        frame = JSON.parse(line);
      } catch (error) {
        frame = { __invalidJson: true, error, line };
      }
      this.deliver(frame);
    }
  }

  deliver(frame) {
    const waiter = this.waiters.shift();
    if (waiter !== undefined) {
      waiter.resolve(frame);
    } else {
      this.queue.push(frame);
    }
  }

  next(timeout = DEFAULT_TIMEOUT) {
    if (this.queue.length > 0) return Promise.resolve(this.queue.shift());
    if (this.onClose.value !== null) {
      return Promise.reject(new Error(`session closed (${this.onClose.value}) before next frame`));
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const index = this.waiters.findIndex((entry) => entry.resolve === wrappedResolve);
        if (index !== -1) this.waiters.splice(index, 1);
        reject(new Error("timed out waiting for a frame"));
      }, timeout);
      const wrappedResolve = (value) => {
        clearTimeout(timer);
        resolve(value);
      };
      this.waiters.push({ resolve: wrappedResolve, reject });
    });
  }

  close(code) {
    this.onClose.value = code;
    for (const waiter of this.waiters.splice(0)) {
      waiter.reject(new Error(`session closed (${code}) before next frame`));
    }
  }
}

/**
 * In-memory addon harness. `output` is a PassThrough; parsed frames and raw
 * stdout text are exposed for assertions.
 */
export function createHarness(handler) {
  const input = new PassThrough();
  const output = new PassThrough();
  const error = new PassThrough();

  const closeState = { value: null };
  const frames = new FrameQueue(closeState);

  let stdoutText = "";
  let stderrText = "";

  output.on("data", (chunk) => {
    const text = chunk.toString("utf8");
    stdoutText += text;
    frames.pushText(text);
  });
  error.on("data", (chunk) => {
    stderrText += chunk.toString("utf8");
  });

  const session = new AddonSession({
    input,
    output,
    error,
    handler,
  });

  session.done.then((code) => frames.close(code));
  session.start();

  return {
    session,
    send(frame) {
      input.write(`${JSON.stringify(frame)}\n`);
    },
    sendRaw(text) {
      input.write(text);
    },
    sendBytes(bytes) {
      input.write(bytes);
    },
    nextFrame(timeout) {
      return frames.next(timeout);
    },
    rawStdout() {
      return stdoutText;
    },
    stderr() {
      return stderrText;
    },
    endInput() {
      input.end();
    },
    waitClose() {
      return session.done;
    },
  };
}
