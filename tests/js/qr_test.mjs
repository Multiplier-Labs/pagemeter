// SPDX-License-Identifier: MIT OR Apache-2.0
// Self-check of assets/dashboard/js/qr.js: encodes strings, then decodes
// the matrix back (format bits, unmasking, de-interleaving, Reed–Solomon
// check, payload) and checks the fixed patterns. Run by tests/qr.rs.

import assert from 'node:assert/strict';
import { capacity, encode, formatBits, rsDivisor, rsRemainder, versionBits } from '../../assets/dashboard/js/qr.js';

const BLOCKS = [null, [10, [[1, 16]]], [16, [[1, 28]]], [26, [[1, 44]]], [18, [[2, 32]]], [24, [[2, 43]]],
  [16, [[4, 27]]], [18, [[4, 31]]], [22, [[2, 38], [2, 39]]], [22, [[3, 36], [2, 37]]], [26, [[4, 43], [1, 44]]]];
const MASKS = [
  (r, c) => (r + c) % 2 === 0, (r) => r % 2 === 0, (r, c) => c % 3 === 0, (r, c) => (r + c) % 3 === 0,
  (r, c) => (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0, (r, c) => ((r * c) % 2) + ((r * c) % 3) === 0,
  (r, c) => (((r * c) % 2) + ((r * c) % 3)) % 2 === 0, (r, c) => (((r + c) % 2) + ((r * c) % 3)) % 2 === 0,
];

// Reed–Solomon: the worked 1-M "HELLO WORLD" example (alphanumeric data
// codewords) from the QR literature.
const hello = [32, 91, 11, 120, 209, 114, 220, 77, 67, 64, 236, 17, 236, 17, 236, 17];
assert.deepEqual(rsRemainder(hello, rsDivisor(10)), [196, 35, 39, 119, 235, 215, 231, 226, 93, 23]);

// Capacities in bytes at level M (byte mode).
assert.deepEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map(capacity), [14, 26, 42, 62, 84, 106, 122, 152, 180, 213]);

// Format and version information: the BCH codes of known values.
assert.equal(formatBits(0), 0b101010000010010); // level M, mask 0
assert.equal(versionBits(7), 0x07c94);
assert.equal(versionBits(10), 0x0a4d3);

function readFormat(q) {
  let bits = 0;
  const m = q.modules;
  const at = (r, c) => (m[r][c] ? 1 : 0);
  const order = [];
  for (let i = 0; i <= 5; i++) order.push([i, 8]);
  order.push([7, 8], [8, 8], [8, 7]);
  for (let i = 9; i < 15; i++) order.push([8, 14 - i]);
  order.forEach(([r, c], i) => { bits |= at(r, c) << i; });
  let bits2 = 0;
  const n = q.size;
  for (let i = 0; i < 8; i++) bits2 |= at(8, n - 1 - i) << i;
  for (let i = 8; i < 15; i++) bits2 |= at(n - 15 + i, 8) << i;
  assert.equal(bits, bits2, 'both format copies agree');
  return bits;
}

function decode(q) {
  const n = q.size;
  const m = q.modules;
  for (const [r0, c0] of [[0, 0], [0, n - 7], [n - 7, 0]]) {
    for (let r = 0; r < 7; r++) {
      for (let c = 0; c < 7; c++) {
        const d = Math.max(Math.abs(r - 3), Math.abs(c - 3));
        assert.equal(m[r0 + r][c0 + c], d !== 2, `finder at ${r0},${c0}`);
      }
    }
  }
  for (let i = 8; i < n - 8; i++) {
    assert.equal(m[6][i], i % 2 === 0, 'horizontal timing');
    assert.equal(m[i][6], i % 2 === 0, 'vertical timing');
  }
  assert.equal(m[n - 8][8], true, 'dark module');
  const fmt = readFormat(q);
  assert.equal(fmt, formatBits(q.mask));
  const raw = fmt ^ 0x5412;
  assert.equal(raw >>> 13, 0, 'error correction level M');
  assert.equal((raw >>> 10) & 7, q.mask);

  const bits = [];
  for (let right = n - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    const upward = ((right + 1) & 2) === 0;
    for (let vert = 0; vert < n; vert++) {
      const r = upward ? n - 1 - vert : vert;
      for (let j = 0; j < 2; j++) {
        const c = right - j;
        if (q.functionModules[r][c]) continue;
        bits.push(m[r][c] !== MASKS[q.mask](r, c) ? 1 : 0);
      }
    }
  }
  const [ecLen, groups] = BLOCKS[q.version];
  const total = groups.reduce((a, [k, l]) => a + k * (l + ecLen), 0);
  assert.equal(bits.length, total * 8 + q.remainderBits, 'codeword and remainder bits fill the symbol');
  const cw = [];
  for (let i = 0; i < total * 8; i += 8) cw.push(bits.slice(i, i + 8).reduce((a, b) => (a << 1) | b, 0));

  const blocks = [];
  groups.forEach(([k, l]) => { for (let i = 0; i < k; i++) blocks.push({ len: l, d: [], e: [] }); });
  let p = 0;
  const maxLen = Math.max(...blocks.map((b) => b.len));
  for (let i = 0; i < maxLen; i++) blocks.forEach((b) => { if (i < b.len) b.d.push(cw[p++]); });
  for (let i = 0; i < ecLen; i++) blocks.forEach((b) => b.e.push(cw[p++]));
  const div = rsDivisor(ecLen);
  blocks.forEach((b) => assert.deepEqual(rsRemainder(b.d, div), b.e, 'block error correction'));

  const data = blocks.flatMap((b) => b.d);
  const dbits = data.flatMap((b) => [7, 6, 5, 4, 3, 2, 1, 0].map((i) => (b >>> i) & 1));
  const take = (k) => { let v = 0; for (let i = 0; i < k; i++) v = (v << 1) | dbits.shift(); return v; };
  assert.equal(take(4), 0b0100, 'byte mode');
  const len = take(q.version < 10 ? 8 : 16);
  const out = [];
  for (let i = 0; i < len; i++) out.push(take(8));
  return new TextDecoder().decode(new Uint8Array(out));
}

const samples = [
  'a',
  'HELLO WORLD',
  'otpauth://totp/Pagemeter:owner%40example.com?secret=JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP&issuer=Pagemeter&algorithm=SHA1&digits=6&period=30',
  'x'.repeat(14), 'x'.repeat(15), 'x'.repeat(62), 'x'.repeat(122), 'x'.repeat(123), 'y'.repeat(213),
  'ünïcødé ✓ 🙂',
];
for (const text of samples) {
  const q = encode(text);
  assert.ok(q, `encodes ${text.length} chars`);
  assert.equal(q.size, 17 + 4 * q.version);
  assert.equal(decode(q), text);
  for (let mask = 0; mask < 8; mask++) assert.equal(decode(encode(text, mask)), text, `mask ${mask}`);
}
assert.equal(encode('x'.repeat(14)).version, 1);
assert.equal(encode('x'.repeat(15)).version, 2);
assert.equal(encode('x'.repeat(123)).version, 8);
assert.equal(encode('y'.repeat(213)).version, 10);
assert.equal(encode('y'.repeat(214)), null, 'too long for version 10');
console.log(`qr ok: ${samples.length} samples × 9 encodings decoded`);
