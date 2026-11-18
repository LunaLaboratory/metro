function readString(buffer, offset, length) {
  let end = offset;
  const limit = offset + length;
  while (end < limit && buffer[end] !== 0) end += 1;
  return buffer.toString("utf8", offset, end);
}

function entrySize(header) {
  const raw = readString(header, 124, 12).trim();
  if (raw === "") return 0;
  const value = Number.parseInt(raw, 8);
  return Number.isFinite(value) ? value : 0;
}

function entryName(header) {
  const name = readString(header, 0, 100);
  const prefix = readString(header, 345, 155);
  return prefix === "" ? name : `${prefix}/${name}`;
}

/** Minimal POSIX ustar reader, sufficient for inspecting `npm pack` output. */
export function listTarEntries(buffer) {
  const entries = [];
  let offset = 0;

  while (offset + 512 <= buffer.length) {
    const header = buffer.subarray(offset, offset + 512);
    if (header.every((byte) => byte === 0)) break;

    const name = entryName(header);
    const size = entrySize(header);
    const type = header[156] === 0 ? "0" : String.fromCharCode(header[156]);

    entries.push({ name, size, type });
    offset += 512 + Math.ceil(size / 512) * 512;
  }

  return entries;
}

export function readTarEntry(buffer, wanted) {
  let offset = 0;
  while (offset + 512 <= buffer.length) {
    const header = buffer.subarray(offset, offset + 512);
    if (header.every((byte) => byte === 0)) return null;

    const name = entryName(header);
    const size = entrySize(header);
    const start = offset + 512;
    if (name === wanted) return buffer.subarray(start, start + size);

    offset += 512 + Math.ceil(size / 512) * 512;
  }
  return null;
}
