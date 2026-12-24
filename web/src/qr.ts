/**
 * QR codes for text, with the lowest level of error correction: what they show
 * is on a screen and in one piece. Up to version 20, which has room for 858 bytes.
 */

/** For each version: codewords for error correction per block, and blocks. */
const BLOCKS = [
  [7, 1],
  [10, 1],
  [15, 1],
  [20, 1],
  [26, 1],
  [18, 2],
  [20, 2],
  [24, 2],
  [30, 2],
  [18, 4],
  [20, 4],
  [24, 4],
  [26, 4],
  [30, 4],
  [22, 6],
  [24, 6],
  [28, 6],
  [30, 6],
  [28, 7],
  [28, 8],
] as const;

/** Multiplies in the field that the error correction uses. */
function times(a: number, b: number) {
  let product = 0;
  for (let i = 7; i >= 0; i--) {
    product = (product << 1) ^ ((product >> 7) * 0x11d);
    product ^= ((b >> i) & 1) * a;
  }
  return product;
}

/** The codewords that correct errors in these. */
function correction(data: number[], degree: number) {
  const divisor: number[] = Array(degree - 1).fill(0);
  divisor.push(1);
  for (let i = 0, root = 1; i < degree; i++, root = times(root, 2))
    for (let j = 0; j < degree; j++)
      divisor[j] = times(divisor[j] ?? 0, root) ^ (divisor[j + 1] ?? 0);
  const rest: number[] = Array(degree).fill(0);
  for (const byte of data) {
    const factor = byte ^ (rest.shift() ?? 0);
    rest.push(0);
    for (let j = 0; j < degree; j++)
      rest[j] = (rest[j] ?? 0) ^ times(divisor[j] ?? 0, factor);
  }
  return rest;
}

/** Where the small squares are, in both directions. */
function alignments(version: number) {
  if (version === 1) return [];
  const count = Math.floor(version / 7) + 2;
  const step = Math.floor((version * 8 + count * 3 + 5) / (count * 4 - 4)) * 2;
  const last = version * 4 + 10;
  const others = Array.from({ length: count - 1 }, (_, i) => last - i * step);
  return [6, ...others.reverse()];
}

/** How many bytes a version has in all. */
function capacity(version: number) {
  const count = version === 1 ? 0 : Math.floor(version / 7) + 2;
  let modules = (16 * version + 128) * version + 64;
  if (count) modules -= (25 * count - 10) * count - 55;
  if (version >= 7) modules -= 36;
  return Math.floor(modules / 8);
}

/** The bytes in the order they are drawn, or nothing if there is no room. */
function codewords(text: Uint8Array, version: number) {
  const [degree, blocks] = BLOCKS[version - 1] ?? [0, 0];
  const total = capacity(version);
  const room = total - degree * blocks;
  const long = version >= 10;
  if (text.length + (long ? 3 : 2) > room) return undefined;
  // Bytes come after four bits that say so and their number.
  const length = [...(long ? [text.length >> 8] : []), text.length & 255];
  const nibbles = [4, ...[...length, ...text].flatMap((b) => [b >> 4, b & 15])];
  nibbles.push(0);
  const data = Array.from(
    { length: nibbles.length / 2 },
    (_, i) => ((nibbles[2 * i] ?? 0) << 4) | (nibbles[2 * i + 1] ?? 0),
  );
  for (let pad = 0xec; data.length < room; pad ^= 0xec ^ 0x11) data.push(pad);

  const shorter = blocks - (total % blocks);
  const size = Math.floor(total / blocks) - degree;
  const parts: number[][] = [];
  for (let i = 0, at = 0; i < blocks; i++) {
    const end = at + size + (i < shorter ? 0 : 1);
    parts.push(data.slice(at, end));
    at = end;
  }
  const mixed = (parts: number[][], length: number) =>
    Array.from({ length }, (_, i) => parts.map((p) => p[i]))
      .flat()
      .filter((b) => b !== undefined);
  const corrections = parts.map((part) => correction(part, degree));
  return [...mixed(parts, size + 1), ...mixed(corrections, degree)];
}

/** Rows of dark and light modules. */
export function qr(text: string): boolean[][] {
  const bytes = new TextEncoder().encode(text);
  let version = 0;
  let words: number[] | undefined;
  while (!words) {
    if (++version > BLOCKS.length) throw new Error("Too long for a QR code");
    words = codewords(bytes, version);
  }
  const size = version * 4 + 17;
  const rows: (boolean | undefined)[][] = Array.from({ length: size }, () =>
    Array(size).fill(undefined),
  );
  const set = (x: number, y: number, dark: boolean) => {
    const row = rows[y];
    if (row && x >= 0 && x < size) row[x] = dark;
  };
  const square = (x: number, y: number, radius: number) => {
    for (let dy = -radius; dy <= radius; dy++)
      for (let dx = -radius; dx <= radius; dx++) {
        const ring = Math.max(Math.abs(dx), Math.abs(dy));
        set(x + dx, y + dy, ring !== 2 && ring !== 4);
      }
  };
  for (let i = 0; i < size; i++) {
    set(6, i, i % 2 === 0);
    set(i, 6, i % 2 === 0);
  }
  square(3, 3, 4);
  square(size - 4, 3, 4);
  square(3, size - 4, 4);
  const at = alignments(version);
  const end = at.at(-1);
  for (const x of at)
    for (const y of at) {
      const isCorner =
        (x === 6 && y === 6) ||
        (x === 6 && y === end) ||
        (x === end && y === 6);
      if (isCorner) continue;
      for (let dy = -2; dy <= 2; dy++)
        for (let dx = -2; dx <= 2; dx++)
          set(x + dx, y + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
    }

  // The level of error correction, and always the same mask: what is masked here
  // is close to random already.
  let rest = 8;
  for (let i = 0; i < 10; i++) rest = (rest << 1) ^ ((rest >> 9) * 0x537);
  const format = ((8 << 10) | rest) ^ 0x5412;
  for (let i = 0; i < 15; i++) {
    const dark = ((format >> i) & 1) === 1;
    if (i < 8) {
      set(8, i < 6 ? i : i + 1, dark);
      set(size - 1 - i, 8, dark);
    } else {
      set(i === 8 ? 7 : 14 - i, 8, dark);
      set(8, size - 15 + i, dark);
    }
  }
  set(8, size - 8, true);
  if (version >= 7) {
    let rest = version;
    for (let i = 0; i < 12; i++) rest = (rest << 1) ^ ((rest >> 11) * 0x1f25);
    const bits = (version << 12) | rest;
    for (let i = 0; i < 18; i++) {
      const dark = ((bits >> i) & 1) === 1;
      const [a, b] = [size - 11 + (i % 3), Math.floor(i / 3)];
      set(a, b, dark);
      set(b, a, dark);
    }
  }

  // In pairs of columns, up and down from the right.
  let bit = 0;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step++)
      for (const x of [right, right - 1]) {
        const y = ((right + 1) & 2) === 0 ? size - 1 - step : step;
        const row = rows[y];
        if (!row || row[x] !== undefined) continue;
        const word = words[bit >> 3] ?? 0;
        const dark = ((word >> (7 - (bit & 7))) & 1) === 1;
        row[x] = dark !== ((x + y) % 2 === 0);
        bit++;
      }
  }
  return rows.map((row) => row.map((dark) => dark === true));
}
