import type { Writable } from "node:stream";

import { AddonSession } from "./session.js";
import type { AddonDefinition, AddonHandler } from "./types.js";

function flushWritable(stream: Writable): Promise<void> {
  return new Promise<void>((resolve) => {
    try {
      stream.write("", () => resolve());
    } catch {
      resolve();
    }
  });
}

/**
 * Run an addon on stdio until Metro sends `addon.shutdown`, stdin closes, or a
 * protocol error terminates the session.
 *
 * This function owns the process lifetime: it installs SIGTERM/SIGINT handlers
 * that terminate without writing to stdout, and exits the process when the
 * session ends. Do not call it more than once.
 */
export async function serve(handler: AddonHandler): Promise<void> {
  const session = new AddonSession({
    input: process.stdin,
    output: process.stdout,
    error: process.stderr,
    handler,
  });

  let aborted = false;
  const onSignal = (): void => {
    aborted = true;
    session.abort();
  };

  process.on("SIGTERM", onSignal);
  process.on("SIGINT", onSignal);
  session.start();

  const code = await session.done;

  process.off("SIGTERM", onSignal);
  process.off("SIGINT", onSignal);

  // On abort the writer queue was dropped on purpose; nothing may be flushed.
  if (!aborted) {
    await flushWritable(process.stdout);
  }

  process.exit(code);
}

/** Identity helper that preserves the handler type. */
export function defineAddon<T extends AddonDefinition>(definition: T): T {
  return definition;
}
