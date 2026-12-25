// Builds the Linux tray icon pixmaps from the app logo.
//
// The tray (StatusNotifierItem) wants raw ARGB32 pixmaps (network byte order:
// A, R, G, B), not PNG. This decodes LemrinuxDev/resources/assets/logo-256.png
// with Node's zlib and writes box-filtered 64x64 and 32x32 copies:
//
//   apps/desktop/assets/icons/tray-64.argb
//   apps/desktop/assets/icons/tray-32.argb
//
// Run with: node scripts/build-tray-icon.mjs

import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const src = path.join(root, "LemrinuxDev/resources/assets/logo-256.png");
const outDir = path.join(root, "apps/desktop/assets/icons");

/** Decodes an 8-bit RGBA, non-interlaced PNG into straight RGBA bytes. */
function decodePng(buf) {
  const sig = [137, 80, 78, 71, 13, 10, 26, 10];
  for (let i = 0; i < sig.length; i++) {
    if (buf[i] !== sig[i]) throw new Error("not a PNG");
  }
  let pos = 8;
  let width = 0;
  let height = 0;
  const idat = [];
  while (pos < buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.toString("ascii", pos + 4, pos + 8);
    const data = buf.subarray(pos + 8, pos + 8 + len);
    pos += 12 + len;
    if (type === "IHDR") {
      width = data.readUInt32BE(0);
      height = data.readUInt32BE(4);
      const bitDepth = data[8];
      const colorType = data[9];
      const compression = data[10];
      const filter = data[11];
      const interlace = data[12];
      if (bitDepth !== 8 || colorType !== 6 || compression !== 0 || filter !== 0 || interlace !== 0) {
        throw new Error(
          `unsupported PNG (depth ${bitDepth}, color ${colorType}, interlace ${interlace})`,
        );
      }
    } else if (type === "IDAT") {
      idat.push(data);
    } else if (type === "IEND") {
      break;
    }
  }
  if (!width || !height) throw new Error("PNG has no IHDR");

  const raw = zlib.inflateSync(Buffer.concat(idat));
  const bpp = 4;
  const stride = width * bpp;
  if (raw.length !== height * (stride + 1)) {
    throw new Error(`unexpected PNG data size ${raw.length}`);
  }
  const out = Buffer.alloc(height * stride);
  let p = 0;
  for (let y = 0; y < height; y++) {
    const filter = raw[p++];
    const row = y * stride;
    for (let x = 0; x < stride; x++) {
      const v = raw[p++];
      const a = x >= bpp ? out[row + x - bpp] : 0;
      const b = y > 0 ? out[row - stride + x] : 0;
      const c = x >= bpp && y > 0 ? out[row - stride + x - bpp] : 0;
      let r;
      if (filter === 0) r = v;
      else if (filter === 1) r = (v + a) & 255;
      else if (filter === 2) r = (v + b) & 255;
      else if (filter === 3) r = (v + ((a + b) >> 1)) & 255;
      else if (filter === 4) r = (v + paeth(a, b, c)) & 255;
      else throw new Error(`bad PNG filter ${filter}`);
      out[row + x] = r;
    }
  }
  return { width, height, rgba: out };
}

function paeth(a, b, c) {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  return pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
}

/**
 * Box-filters straight RGBA by an integer factor and returns ARGB bytes.
 * Averaging happens premultiplied so transparent pixels do not darken edges.
 */
function downscaleArgb(rgba, width, height, size) {
  if (width % size !== 0 || height % size !== 0) {
    throw new Error(`cannot box-filter ${width}x${height} to ${size}x${size}`);
  }
  const f = width / size;
  const n = f * f;
  const out = Buffer.alloc(size * size * 4);
  for (let ty = 0; ty < size; ty++) {
    for (let tx = 0; tx < size; tx++) {
      let sa = 0;
      let sr = 0;
      let sg = 0;
      let sb = 0;
      for (let dy = 0; dy < f; dy++) {
        let i = ((ty * f + dy) * width + tx * f) * 4;
        for (let dx = 0; dx < f; dx++, i += 4) {
          const a = rgba[i + 3];
          sa += a;
          sr += rgba[i] * a;
          sg += rgba[i + 1] * a;
          sb += rgba[i + 2] * a;
        }
      }
      const o = (ty * size + tx) * 4;
      if (sa > 0) {
        out[o] = Math.round(sa / n);
        out[o + 1] = Math.round(sr / sa);
        out[o + 2] = Math.round(sg / sa);
        out[o + 3] = Math.round(sb / sa);
      }
    }
  }
  return out;
}

const png = decodePng(fs.readFileSync(src));
if (png.width !== 256 || png.height !== 256) {
  throw new Error(`expected 256x256 logo, got ${png.width}x${png.height}`);
}
fs.mkdirSync(outDir, { recursive: true });
for (const size of [64, 32]) {
  const argb = downscaleArgb(png.rgba, png.width, png.height, size);
  const file = path.join(outDir, `tray-${size}.argb`);
  fs.writeFileSync(file, argb);
  console.log(`${path.relative(root, file)}: ${argb.length} bytes (${size}x${size})`);
}
