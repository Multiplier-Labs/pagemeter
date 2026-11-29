// SPDX-License-Identifier: MIT OR Apache-2.0
// A small QR code encoder (ISO/IEC 18004) for two-factor enrolment: byte
// mode, error correction level M, versions 1–10, all eight masks scored with
// the standard penalty rules. Written from the specification.

import { s } from './dom.js';

// Per version (1–10), level M: [EC codewords per block, [[blocks, data codewords], …]].
const BLOCKS = [
  null,
  [10, [[1, 16]]],
  [16, [[1, 28]]],
  [26, [[1, 44]]],
  [18, [[2, 32]]],
  [24, [[2, 43]]],
  [16, [[4, 27]]],
  [18, [[4, 31]]],
  [22, [[2, 38], [2, 39]]],
  [22, [[3, 36], [2, 37]]],
  [26, [[4, 43], [1, 44]]],
];

const ALIGN = [null, [], [6, 18], [6, 22], [6, 26], [6, 30], [6, 34], [6, 22, 38], [6, 24, 42], [6, 26, 46], [6, 28, 50]];
const REMAINDER_BITS = [0, 0, 7, 7, 7, 7, 7, 0, 0, 0, 0];
/** Format bits of error correction level M. */
const ECL_M = 0;

export const MAX_VERSION = 10;

function dataCodewords(v) {
  return BLOCKS[v][1].reduce((n, [count, len]) => n + count * len, 0);
}

/** The largest byte payload of a version at level M. */
export function capacity(v) {
  const countBits = v < 10 ? 8 : 16;
  return Math.floor((dataCodewords(v) * 8 - 4 - countBits) / 8);
}

// GF(256) with the QR polynomial x^8 + x^4 + x^3 + x^2 + 1.
function gfMul(x, y) {
  let z = 0;
  for (let i = 7; i >= 0; i--) {
    z = (z << 1) ^ ((z >>> 7) * 0x11d);
    z ^= ((y >>> i) & 1) * x;
  }
  return z & 0xff;
}

/** Coefficients of the Reed–Solomon generator polynomial (highest first,
 *  leading 1 omitted). */
export function rsDivisor(degree) {
  const r = new Array(degree).fill(0);
  r[degree - 1] = 1;
  let root = 1;
  for (let i = 0; i < degree; i++) {
    for (let j = 0; j < r.length; j++) {
      r[j] = gfMul(r[j], root);
      if (j + 1 < r.length) r[j] ^= r[j + 1];
    }
    root = gfMul(root, 0x02);
  }
  return r;
}

export function rsRemainder(data, divisor) {
  const result = new Array(divisor.length).fill(0);
  for (const b of data) {
    const factor = b ^ result.shift();
    result.push(0);
    for (let i = 0; i < divisor.length; i++) result[i] ^= gfMul(divisor[i], factor);
  }
  return result;
}

function utf8(text) {
  return Array.from(new TextEncoder().encode(text));
}

/** Data codewords (with mode, length, terminator and padding). */
function encodeData(bytes, v) {
  const bits = [];
  const push = (val, n) => { for (let i = n - 1; i >= 0; i--) bits.push((val >>> i) & 1); };
  push(0b0100, 4);
  push(bytes.length, v < 10 ? 8 : 16);
  bytes.forEach((b) => push(b, 8));
  const cap = dataCodewords(v) * 8;
  push(0, Math.min(4, cap - bits.length));
  while (bits.length % 8) bits.push(0);
  const out = [];
  for (let i = 0; i < bits.length; i += 8) out.push(bits.slice(i, i + 8).reduce((a, b) => (a << 1) | b, 0));
  for (let pad = 0xec; out.length < dataCodewords(v); pad ^= 0xec ^ 0x11) out.push(pad);
  return out;
}

/** Split into blocks, add error correction, interleave. */
function addEcc(data, v) {
  const [ecLen, groups] = BLOCKS[v];
  const divisor = rsDivisor(ecLen);
  const blocks = [];
  let k = 0;
  for (const [count, len] of groups) {
    for (let i = 0; i < count; i++) {
      const d = data.slice(k, k + len);
      k += len;
      blocks.push({ d, e: rsRemainder(d, divisor) });
    }
  }
  const out = [];
  const maxLen = Math.max(...blocks.map((b) => b.d.length));
  for (let i = 0; i < maxLen; i++) blocks.forEach((b) => { if (i < b.d.length) out.push(b.d[i]); });
  for (let i = 0; i < ecLen; i++) blocks.forEach((b) => out.push(b.e[i]));
  return out;
}

const MASKS = [
  (r, c) => (r + c) % 2 === 0,
  (r) => r % 2 === 0,
  (r, c) => c % 3 === 0,
  (r, c) => (r + c) % 3 === 0,
  (r, c) => (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0,
  (r, c) => ((r * c) % 2) + ((r * c) % 3) === 0,
  (r, c) => (((r * c) % 2) + ((r * c) % 3)) % 2 === 0,
  (r, c) => (((r + c) % 2) + ((r * c) % 3)) % 2 === 0,
];

export function formatBits(mask) {
  const data = (ECL_M << 3) | mask;
  let rem = data;
  for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
  return ((data << 10) | rem) ^ 0x5412;
}

export function versionBits(v) {
  let rem = v;
  for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
  return (v << 12) | rem;
}

class Matrix {
  constructor(v) {
    this.version = v;
    this.size = 17 + 4 * v;
    this.m = Array.from({ length: this.size }, () => new Array(this.size).fill(false));
    this.fn = Array.from({ length: this.size }, () => new Array(this.size).fill(false));
  }

  set(r, c, dark) {
    this.m[r][c] = dark;
    this.fn[r][c] = true;
  }

  functionPatterns() {
    const n = this.size;
    for (let i = 0; i < n; i++) {
      this.set(6, i, i % 2 === 0);
      this.set(i, 6, i % 2 === 0);
    }
    for (const [r0, c0] of [[3, 3], [3, n - 4], [n - 4, 3]]) {
      for (let dr = -4; dr <= 4; dr++) {
        for (let dc = -4; dc <= 4; dc++) {
          const r = r0 + dr;
          const c = c0 + dc;
          if (r < 0 || c < 0 || r >= n || c >= n) continue;
          const d = Math.max(Math.abs(dr), Math.abs(dc));
          this.set(r, c, d !== 2 && d !== 4);
        }
      }
    }
    const pos = ALIGN[this.version];
    for (const r0 of pos) {
      for (const c0 of pos) {
        if ((r0 === 6 && c0 === 6) || (r0 === 6 && c0 === pos[pos.length - 1]) || (r0 === pos[pos.length - 1] && c0 === 6)) continue;
        for (let dr = -2; dr <= 2; dr++) {
          for (let dc = -2; dc <= 2; dc++) this.set(r0 + dr, c0 + dc, Math.max(Math.abs(dr), Math.abs(dc)) !== 1);
        }
      }
    }
    this.format(0); // reserve
    if (this.version >= 7) {
      const bits = versionBits(this.version);
      for (let i = 0; i < 18; i++) {
        const dark = ((bits >>> i) & 1) === 1;
        const a = n - 11 + (i % 3);
        const b = Math.floor(i / 3);
        this.set(b, a, dark);
        this.set(a, b, dark);
      }
    }
  }

  /** Write the 15 format bits in both copies, and the dark module. */
  format(mask) {
    const n = this.size;
    const bits = formatBits(mask);
    const bit = (i) => ((bits >>> i) & 1) === 1;
    for (let i = 0; i <= 5; i++) this.set(i, 8, bit(i));
    this.set(7, 8, bit(6));
    this.set(8, 8, bit(7));
    this.set(8, 7, bit(8));
    for (let i = 9; i < 15; i++) this.set(8, 14 - i, bit(i));
    for (let i = 0; i < 8; i++) this.set(8, n - 1 - i, bit(i));
    for (let i = 8; i < 15; i++) this.set(n - 15 + i, 8, bit(i));
    this.set(n - 8, 8, true);
  }

  /** Place codeword bits in the zigzag order. */
  place(codewords) {
    const n = this.size;
    let i = 0;
    const total = codewords.length * 8;
    for (let right = n - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5;
      const upward = ((right + 1) & 2) === 0;
      for (let vert = 0; vert < n; vert++) {
        const r = upward ? n - 1 - vert : vert;
        for (let j = 0; j < 2; j++) {
          const c = right - j;
          if (this.fn[r][c]) continue;
          if (i < total) this.m[r][c] = ((codewords[i >>> 3] >>> (7 - (i & 7))) & 1) === 1;
          i++;
        }
      }
    }
  }

  applyMask(mask) {
    const f = MASKS[mask];
    for (let r = 0; r < this.size; r++) {
      for (let c = 0; c < this.size; c++) if (!this.fn[r][c] && f(r, c)) this.m[r][c] = !this.m[r][c];
    }
  }

  penalty() {
    const n = this.size;
    const m = this.m;
    let score = 0;
    const lines = [];
    for (let i = 0; i < n; i++) {
      lines.push(m[i]);
      lines.push(m.map((row) => row[i]));
    }
    const finder1 = [1, 0, 1, 1, 1, 0, 1, 0, 0, 0, 0];
    const finder2 = [0, 0, 0, 0, 1, 0, 1, 1, 1, 0, 1];
    for (const line of lines) {
      let run = 1;
      for (let i = 1; i <= n; i++) {
        if (i < n && line[i] === line[i - 1]) run++;
        else {
          if (run >= 5) score += 3 + (run - 5);
          run = 1;
        }
      }
      for (let i = 0; i + 11 <= n; i++) {
        const matches = (p) => p.every((b, k) => (line[i + k] ? 1 : 0) === b);
        if (matches(finder1) || matches(finder2)) score += 40;
      }
    }
    for (let r = 0; r + 1 < n; r++) {
      for (let c = 0; c + 1 < n; c++) {
        const v = m[r][c];
        if (m[r][c + 1] === v && m[r + 1][c] === v && m[r + 1][c + 1] === v) score += 3;
      }
    }
    let dark = 0;
    m.forEach((row) => row.forEach((x) => { if (x) dark++; }));
    score += 10 * Math.floor(Math.abs((dark * 100) / (n * n) - 50) / 5);
    return score;
  }
}

/**
 * Encode `text` (UTF-8). Returns {version, size, mask, modules} with
 * modules[row][col] true for dark, or null if it doesn't fit version 10.
 * `forceMask` (0–7) skips mask selection (for tests).
 */
export function encode(text, forceMask) {
  const bytes = utf8(text);
  let v = 1;
  while (v <= MAX_VERSION && bytes.length > capacity(v)) v++;
  if (v > MAX_VERSION) return null;
  const codewords = addEcc(encodeData(bytes, v), v);
  const build = (mask) => {
    const q = new Matrix(v);
    q.functionPatterns();
    q.place(codewords);
    q.applyMask(mask);
    q.format(mask);
    return q;
  };
  let best = null;
  let bestMask = 0;
  const masks = forceMask === undefined ? [0, 1, 2, 3, 4, 5, 6, 7] : [forceMask];
  for (const mask of masks) {
    const q = build(mask);
    const p = q.penalty();
    if (!best || p < best.p) {
      best = { q, p };
      bestMask = mask;
    }
  }
  return {
    version: v,
    size: best.q.size,
    mask: bestMask,
    modules: best.q.m,
    functionModules: best.q.fn,
    codewords,
    remainderBits: REMAINDER_BITS[v],
  };
}

/** An SVG of the code with a 4-module quiet zone, or null if too long. */
export function qrSvg(text, { label = 'QR code', pixels = 200 } = {}) {
  const qr = encode(text);
  if (!qr) return null;
  const border = 4;
  const dim = qr.size + border * 2;
  let d = '';
  for (let r = 0; r < qr.size; r++) {
    for (let c = 0; c < qr.size; c++) {
      if (qr.modules[r][c]) d += `M${c + border},${r + border}h1v1h-1z`;
    }
  }
  return s('svg', {
    viewBox: `0 0 ${dim} ${dim}`,
    width: pixels,
    height: pixels,
    role: 'img',
    'aria-label': label,
    class: 'qr',
    'shape-rendering': 'crispEdges',
  },
  s('rect', { width: dim, height: dim, fill: '#ffffff' }),
  s('path', { d, fill: '#000000' }));
}
