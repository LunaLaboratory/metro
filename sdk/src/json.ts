/**
 * Strict JSON reader for Timetable frames.
 *
 * `JSON.parse` silently accepts duplicate object keys and has no hook for
 * rejecting them, while Timetable v0.1 forbids duplicate keys. It also has no
 * depth limit. This parser accepts exactly RFC 8259 JSON (no BOM, no comments,
 * no trailing commas, no NaN/Infinity) and rejects duplicate keys.
 */

export type JsonPrimitive = string | number | boolean | null;
export type JsonValue = JsonPrimitive | JsonValue[] | { [key: string]: JsonValue };

export interface JsonObject {
  [key: string]: JsonValue;
}

export class JsonParseError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "JsonParseError";
  }
}

const MAX_DEPTH = 128;

export function parseJsonStrict(text: string): JsonValue {
  let index = 0;
  const length = text.length;

  function fail(message: string): never {
    throw new JsonParseError(`${message} at offset ${index}`);
  }

  function skipWhitespace(): void {
    while (index < length) {
      const code = text.charCodeAt(index);
      if (code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d) {
        index += 1;
      } else {
        return;
      }
    }
  }

  function isDigit(code: number): boolean {
    return code >= 0x30 && code <= 0x39;
  }

  function parseString(): string {
    // Caller guarantees the current character is the opening quote.
    index += 1;
    let result = "";
    let chunkStart = index;

    while (index < length) {
      const code = text.charCodeAt(index);

      if (code === 0x22) {
        result += text.slice(chunkStart, index);
        index += 1;
        return result;
      }

      if (code === 0x5c) {
        result += text.slice(chunkStart, index);
        index += 1;
        if (index >= length) fail("unterminated escape sequence");

        const escape = text.charCodeAt(index);
        switch (escape) {
          case 0x22:
            result += '"';
            index += 1;
            break;
          case 0x5c:
            result += "\\";
            index += 1;
            break;
          case 0x2f:
            result += "/";
            index += 1;
            break;
          case 0x62:
            result += "\b";
            index += 1;
            break;
          case 0x66:
            result += "\f";
            index += 1;
            break;
          case 0x6e:
            result += "\n";
            index += 1;
            break;
          case 0x72:
            result += "\r";
            index += 1;
            break;
          case 0x74:
            result += "\t";
            index += 1;
            break;
          case 0x75: {
            if (index + 4 >= length) fail("unterminated unicode escape");
            const hex = text.slice(index + 1, index + 5);
            if (!/^[0-9a-fA-F]{4}$/.test(hex)) fail("invalid unicode escape");
            result += String.fromCharCode(Number.parseInt(hex, 16));
            index += 5;
            break;
          }
          default:
            fail("invalid escape sequence");
        }

        chunkStart = index;
        continue;
      }

      if (code < 0x20) fail("unescaped control character in string");
      index += 1;
    }

    return fail("unterminated string");
  }

  function parseNumber(): number {
    const start = index;

    if (text.charCodeAt(index) === 0x2d) index += 1;

    if (index >= length) fail("unexpected end of number");
    let code = text.charCodeAt(index);

    if (code === 0x30) {
      index += 1;
    } else if (code >= 0x31 && code <= 0x39) {
      index += 1;
      while (index < length && isDigit(text.charCodeAt(index))) index += 1;
    } else {
      fail("invalid number");
    }

    if (index < length && text.charCodeAt(index) === 0x2e) {
      index += 1;
      if (index >= length || !isDigit(text.charCodeAt(index))) fail("invalid fraction");
      while (index < length && isDigit(text.charCodeAt(index))) index += 1;
    }

    if (index < length) {
      code = text.charCodeAt(index);
      if (code === 0x65 || code === 0x45) {
        index += 1;
        if (index < length) {
          const sign = text.charCodeAt(index);
          if (sign === 0x2b || sign === 0x2d) index += 1;
        }
        if (index >= length || !isDigit(text.charCodeAt(index))) fail("invalid exponent");
        while (index < length && isDigit(text.charCodeAt(index))) index += 1;
      }
    }

    const raw = text.slice(start, index);
    const value = Number(raw);
    if (!Number.isFinite(value)) fail("non-finite number");
    return value;
  }

  function parseObject(depth: number): JsonValue {
    index += 1; // {
    const result: { [key: string]: JsonValue } = {};
    const keys = new Set<string>();

    skipWhitespace();
    if (index < length && text.charCodeAt(index) === 0x7d) {
      index += 1;
      return result;
    }

    for (;;) {
      skipWhitespace();
      if (index >= length || text.charCodeAt(index) !== 0x22) {
        fail("expected object key");
      }

      const key = parseString();
      if (keys.has(key)) fail(`duplicate object key ${JSON.stringify(key)}`);
      keys.add(key);

      skipWhitespace();
      if (index >= length || text.charCodeAt(index) !== 0x3a) fail("expected ':'");
      index += 1;

      skipWhitespace();
      const value = parseValue(depth + 1);
      // defineProperty keeps "__proto__" as an ordinary own property.
      Object.defineProperty(result, key, {
        value,
        enumerable: true,
        writable: true,
        configurable: true,
      });

      skipWhitespace();
      if (index >= length) fail("unterminated object");
      const next = text.charCodeAt(index);
      if (next === 0x2c) {
        index += 1;
        continue;
      }
      if (next === 0x7d) {
        index += 1;
        return result;
      }
      fail("expected ',' or '}'");
    }
  }

  function parseArray(depth: number): JsonValue {
    index += 1; // [
    const result: JsonValue[] = [];

    skipWhitespace();
    if (index < length && text.charCodeAt(index) === 0x5d) {
      index += 1;
      return result;
    }

    for (;;) {
      skipWhitespace();
      result.push(parseValue(depth + 1));
      skipWhitespace();
      if (index >= length) fail("unterminated array");
      const next = text.charCodeAt(index);
      if (next === 0x2c) {
        index += 1;
        continue;
      }
      if (next === 0x5d) {
        index += 1;
        return result;
      }
      fail("expected ',' or ']'");
    }
  }

  function parseValue(depth: number): JsonValue {
    if (depth > MAX_DEPTH) fail("maximum nesting depth exceeded");
    if (index >= length) fail("unexpected end of input");

    const code = text.charCodeAt(index);

    if (code === 0x7b) return parseObject(depth);
    if (code === 0x5b) return parseArray(depth);
    if (code === 0x22) return parseString();
    if (code === 0x2d || isDigit(code)) return parseNumber();

    if (code === 0x74) {
      if (text.startsWith("true", index)) {
        index += 4;
        return true;
      }
      fail("invalid literal");
    }
    if (code === 0x66) {
      if (text.startsWith("false", index)) {
        index += 5;
        return false;
      }
      fail("invalid literal");
    }
    if (code === 0x6e) {
      if (text.startsWith("null", index)) {
        index += 4;
        return null;
      }
      fail("invalid literal");
    }

    fail("unexpected character");
  }

  skipWhitespace();
  const value = parseValue(0);
  skipWhitespace();
  if (index !== length) fail("trailing data after JSON value");
  return value;
}
