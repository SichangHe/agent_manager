/** The app's icon as a PNG, drawn at build time (no image file in the repository): five sound bars on a full square, inside the circle a phone may cut it to. */
import {deflateSync, crc32} from 'node:zlib';
const BARS = [0.16, 0.34, 0.5, 0.28, 0.12], WIDTH = 0.064, GAP = 0.05, BACK = [23, 37, 84], FRONT = [255, 255, 255];
export function icon(size) {
  const span = BARS.length * WIDTH + (BARS.length - 1) * GAP, inside = (x, y) => BARS.some((h, i) => {
    const cx = 0.5 - span / 2 + WIDTH / 2 + i * (WIDTH + GAP), dy = Math.max(0, Math.abs(y - 0.5) - (h / 2 - WIDTH / 2));
    return Math.hypot(x - cx, dy) <= WIDTH / 2;
  });
  const S = 4, rows = Buffer.alloc((size * 3 + 1) * size);   // each pixel is the mean of S x S points
  for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
    let n = 0; for (let i = 0; i < S * S; i++) n += inside((x + (i % S + 0.5) / S) / size, (y + (Math.floor(i / S) + 0.5) / S) / size);
    for (let c = 0; c < 3; c++) rows[y * (size * 3 + 1) + 1 + x * 3 + c] = Math.round(BACK[c] + (FRONT[c] - BACK[c]) * n / (S * S));
  }
  const chunk = (type, data) => { const body = Buffer.concat([Buffer.from(type), data]), out = Buffer.alloc(body.length + 8); out.writeUInt32BE(data.length, 0); body.copy(out, 4); out.writeUInt32BE(crc32(body), body.length + 4); return out; };
  const head = Buffer.alloc(13); head.writeUInt32BE(size, 0); head.writeUInt32BE(size, 4); head.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', head), chunk('IDAT', deflateSync(rows, {level: 9})), chunk('IEND', Buffer.alloc(0))]);
}
