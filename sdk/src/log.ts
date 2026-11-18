/** Addon logger. Every method writes to stderr, never stdout. */
export interface Logger {
  debug(...values: unknown[]): void;
  info(...values: unknown[]): void;
  warn(...values: unknown[]): void;
  error(...values: unknown[]): void;
}

function formatValue(value: unknown): string {
  if (typeof value === "string") return value;
  if (value instanceof Error) return value.message;
  try {
    const serialized = JSON.stringify(value);
    return serialized === undefined ? String(value) : serialized;
  } catch {
    return String(value);
  }
}

export function createLogger(
  write: (line: string) => void,
  prefix = "metro-addon",
): Logger {
  const emit = (level: string, values: unknown[]): void => {
    const text = values.map(formatValue).join(" ");
    write(`[${prefix}] [${level}] ${text}\n`);
  };

  return {
    debug: (...values) => emit("debug", values),
    info: (...values) => emit("info", values),
    warn: (...values) => emit("warn", values),
    error: (...values) => emit("error", values),
  };
}
