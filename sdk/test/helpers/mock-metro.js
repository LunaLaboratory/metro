import { spawn } from "node:child_process";

const DEFAULT_TIMEOUT = 10000;

class ChildFrameQueue {
  constructor(state) {
    this.queue = [];
    this.waiters = [];
    this.text = "";
    this.state = state;
  }

  push(chunk) {
    this.text += chunk.toString("utf8");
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
      const waiter = this.waiters.shift();
      if (waiter !== undefined) waiter.resolve(frame);
      else this.queue.push(frame);
    }
  }

  next(timeout = DEFAULT_TIMEOUT) {
    if (this.queue.length > 0) return Promise.resolve(this.queue.shift());
    if (this.state.exit !== null) {
      return Promise.reject(
        new Error(`addon exited (${this.state.exit.code}/${this.state.exit.signal}) before next frame`),
      );
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const index = this.waiters.findIndex((entry) => entry.resolve === wrappedResolve);
        if (index !== -1) this.waiters.splice(index, 1);
        reject(new Error("timed out waiting for an addon frame"));
      }, timeout);
      const wrappedResolve = (value) => {
        clearTimeout(timer);
        resolve(value);
      };
      this.waiters.push({ resolve: wrappedResolve, reject });
    });
  }

  close() {
    for (const waiter of this.waiters.splice(0)) {
      waiter.reject(
        new Error(`addon exited (${this.state.exit?.code}/${this.state.exit?.signal}) before next frame`),
      );
    }
  }
}

/** Spawn an addon script and expose framed stdout plus raw streams. */
export function startAddon(script, options = {}) {
  const child = spawn(process.execPath, [script], {
    cwd: options.cwd ?? process.cwd(),
    env: { ...process.env, ...options.env },
    stdio: ["pipe", "pipe", "pipe"],
  });

  const state = { exit: null };
  const frames = new ChildFrameQueue(state);

  let stdoutText = "";
  let stderrText = "";
  let resolveExit;
  const exitPromise = new Promise((resolve) => {
    resolveExit = resolve;
  });

  child.stdout.on("data", (chunk) => {
    stdoutText += chunk.toString("utf8");
    frames.push(chunk);
  });
  child.stderr.on("data", (chunk) => {
    stderrText += chunk.toString("utf8");
  });
  child.on("exit", (code, signal) => {
    state.exit = { code, signal };
    frames.close();
    resolveExit({ code, signal });
  });

  return {
    child,
    send(frame) {
      child.stdin.write(`${JSON.stringify(frame)}\n`);
    },
    sendRaw(text) {
      child.stdin.write(text);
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
    waitExit() {
      return exitPromise;
    },
    closeInput() {
      child.stdin.end();
    },
    kill(signal = "SIGTERM") {
      return child.kill(signal);
    },
  };
}

export function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function assertJsonFrameLines(text) {
  const lines = text.split("\n").filter((line) => line !== "");
  for (const line of lines) {
    let parsed;
    try {
      parsed = JSON.parse(line);
    } catch {
      throw new Error(`stdout contains a non-JSON line: ${JSON.stringify(line)}`);
    }
    if (typeof parsed.type !== "string") {
      throw new Error(`stdout frame has no type: ${JSON.stringify(parsed)}`);
    }
  }
  return lines;
}
