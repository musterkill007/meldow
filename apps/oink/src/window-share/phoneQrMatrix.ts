// ISO/IEC 18004, QR Model 2, version 5-M. The pairing URL is ASCII and fits
// in one byte-mode segment. Its fragment must never leave the device to render it.
const SIDE = 37;
const BLOCK = 43;
const PARITY = 24;

// GF(256) with primitive polynomial x^8 + x^4 + x^3 + x^2 + 1.
function product(a: number, b: number) {
  let result = 0;
  while (b) {
    if (b & 1) result ^= a;
    a = (a << 1) ^ (a & 128 ? 0x11d : 0);
    b >>>= 1;
  }
  return result;
}

function codewords(url: string) {
  const bytes = new TextEncoder().encode(url);
  if (bytes.length > 2 * BLOCK - 2) throw new RangeError('Pairing URL exceeds QR capacity');

  // Mode (4 bits), length (8), payload, zero terminator (4), then pad bytes.
  const data = [0x40 | (bytes.length >>> 4)];
  let tail = bytes.length & 15;
  for (const byte of bytes) {
    data.push((tail << 4) | (byte >>> 4));
    tail = byte & 15;
  }
  data.push(tail << 4);
  for (let pad = 0; data.length < 2 * BLOCK; pad++) data.push(pad % 2 ? 0x11 : 0xec);

  // Reed-Solomon generator with roots 1, 2, 2², …, 2²³.
  const generator = [1];
  for (let i = 0, root = 1; i < PARITY; i++, root = product(root, 2)) {
    generator.push(0);
    for (let j = i + 1; j > 0; j--) generator[j] ^= product(generator[j - 1], root);
  }
  const blocks = [data.slice(0, BLOCK), data.slice(BLOCK)];
  for (const block of blocks) {
    const work = block.concat(Array(PARITY).fill(0));
    for (let i = 0; i < BLOCK; i++) {
      const lead = work[i];
      for (let j = 1; j <= PARITY; j++) work[i + j] ^= product(generator[j], lead);
    }
    block.push(...work.slice(BLOCK));
  }
  return blocks[0].flatMap((byte, i) => [byte, blocks[1][i]]);
}

function pattern(mask: number) {
  const grid = Array.from({ length: SIDE }, () => Array<number>(SIDE).fill(-1));
  function square(cx: number, cy: number, radius: number, white: number) {
    for (let y = Math.max(0, cy - radius); y <= Math.min(SIDE - 1, cy + radius); y++) {
      for (let x = Math.max(0, cx - radius); x <= Math.min(SIDE - 1, cx + radius); x++) {
        const ring = Math.max(Math.abs(x - cx), Math.abs(y - cy));
        grid[y][x] = Number(ring !== white && ring !== 4);
      }
    }
  }
  square(3, 3, 4, 2);
  square(33, 3, 4, 2);
  square(3, 33, 4, 2);
  square(30, 30, 2, 1);
  for (let i = 8; i < SIDE - 8; i++) grid[6][i] = grid[i][6] = 1 - i % 2;

  // Level M = 00. Protect the format's mask id with BCH(15,5).
  let remainder = mask << 10;
  for (let bit = 14; bit >= 10; bit--) {
    if (remainder & (1 << bit)) remainder ^= 0x537 << (bit - 10);
  }
  const format = ((mask << 10) | remainder) ^ 0x5412;
  const near = [0, 1, 2, 3, 4, 5, 7, 8];
  for (let i = 0; i < 15; i++) {
    const value = (format >>> i) & 1;
    if (i < 8) grid[near[i]][8] = grid[8][SIDE - 1 - i] = value;
    else grid[8][near[14 - i]] = grid[SIDE - 15 + i][8] = value;
  }
  grid[SIDE - 8][8] = 1;
  return grid;
}

const masks: ((x: number, y: number) => number)[] = [
  (x, y) => (x + y) % 2,
  (_, y) => y % 2,
  x => x % 3,
  (x, y) => (x + y) % 3,
  (x, y) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2,
  (x, y) => (x * y) % 2 + (x * y) % 3,
  (x, y) => ((x * y) % 2 + (x * y) % 3) % 2,
  (x, y) => ((x + y) % 2 + (x * y) % 3) % 2,
];

function penalty(grid: number[][]) {
  let cost = 0, dark = 0;
  for (let y = 0; y < SIDE; y++) {
    for (let x = 0; x < SIDE; x++) {
      const cell = grid[y][x];
      dark += cell;
      if (x && y && grid[y - 1][x] === cell && grid[y][x - 1] === cell && grid[y - 1][x - 1] === cell) cost += 3;
    }
    for (const line of [grid[y], grid.map(row => row[y])]) {
      let run = 1;
      for (let i = 1; i < SIDE; i++) {
        run = line[i] === line[i - 1] ? run + 1 : 1;
        if (run >= 5) cost += run === 5 ? 3 : 1;
      }
      // Finder-like patterns with four light cells on either side.
      const strip = '0000' + line.join('') + '0000';
      for (let i = 0; i + 11 <= strip.length; i++) {
        if (strip.startsWith('00001011101', i) || strip.startsWith('10111010000', i)) cost += 40;
      }
    }
  }
  return cost + 10 * Math.floor(Math.abs(20 * dark / (SIDE * SIDE) - 10));
}

/** Rows of dark (1) and light (0) modules, excluding the quiet zone. */
export function phoneQrMatrix(value: string): string[] {
  const words = codewords(value);
  let best: number[][] = [], score = Infinity;
  masks.forEach((mask, index) => {
    const grid = pattern(index);
    let offset = 0, up = true;
    // Zigzag in pairs of columns, skipping the vertical timing pattern.
    for (let right = SIDE - 1; right > 0; right -= 2) {
      if (right === 6) right--;
      for (let step = 0; step < SIDE; step++) {
        const y = up ? SIDE - 1 - step : step;
        for (let x = right; x >= right - 1; x--) {
          if (grid[y][x] !== -1) continue;
          const byte = words[offset >>> 3] ?? 0; // seven trailing remainder bits
          grid[y][x] = ((byte >>> (7 - offset % 8)) & 1) ^ Number(mask(x, y) === 0);
          offset++;
        }
      }
      up = !up;
    }
    const cost = penalty(grid);
    if (cost < score) { best = grid; score = cost; }
  });
  return best.map(row => row.join(''));
}
