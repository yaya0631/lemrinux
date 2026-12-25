#!/usr/bin/env node
// Builds Lemrinux Icons for Linux: the open-licensed Material Design Icons
// font (@mdi/font 7.4.47, Apache-2.0 / Pictogrammers Free License) with its
// character map remapped onto the legacy Private Use Area code points the
// Slint UI already uses. No glyphs are changed and no third-party UI font is
// included.
//
// Usage:
//   npm pack @mdi/font@7.4.47 && tar -xzf mdi-font-7.4.47.tgz
//   node scripts/build-icon-font.mjs package \
//     apps/desktop/assets/fonts/LemrinuxIcons.ttf
//
// The generated TTF is committed; this script is kept so the remap can be
// rebuilt or adjusted when icons change. It needs only Node (no packages).

import fs from "node:fs";
import path from "node:path";

// Lemrinux UI code point -> Material Design Icons name.
const MAP = {
  0xe700: "menu",
  0xe701: "wifi",
  0xe70a: "tablet",
  0xe70d: "chevron-down",
  0xe70e: "chevron-up",
  0xe710: "plus",
  0xe711: "close",
  0xe713: "cog",
  0xe714: "video",
  0xe71a: "stop",
  0xe71b: "link",
  0xe71d: "apps",
  0xe722: "camera",
  0xe72a: "arrow-right",
  0xe72b: "arrow-left",
  0xe72c: "refresh",
  0xe72e: "lock",
  0xe73e: "check",
  0xe73f: "fullscreen-exit",
  0xe740: "fullscreen",
  0xe74a: "arrow-up",
  0xe74d: "delete",
  0xe74f: "volume-off",
  0xe765: "gesture-tap",
  0xe767: "volume-high",
  0xe768: "play",
  0xe76b: "chevron-left",
  0xe76c: "chevron-right",
  0xe777: "restart",
  0xe790: "palette",
  0xe7a8: "crop",
  0xe7ad: "rotate-right",
  0xe7b8: "package-variant-closed",
  0xe7ba: "alert",
  0xe7c3: "file-document-outline",
  0xe7e8: "power",
  0xe7f4: "monitor",
  0xe80f: "home",
  0xe83d: "shield-check",
  0xe88e: "usb",
  0xe895: "update",
  0xe896: "download",
  0xe898: "check-circle",
  0xe8a0: "merge",
  0xe8a5: "file-document-multiple-outline",
  0xe8a7: "open-in-new",
  0xe8a9: "view-grid",
  0xe8ab: "swap-horizontal",
  0xe8b7: "folder-download",
  0xe8bb: "close",
  0xe8d6: "music",
  0xe8d7: "link-variant",
  0xe8ea: "cellphone",
  0xe8f4: "folder-plus",
  0xe90f: "wrench",
  0xe921: "window-minimize",
  0xe922: "window-maximize",
  0xe923: "window-restore",
  0xe92e: "keyboard",
  0xe945: "broadcast",
  0xe946: "information",
  0xe993: "volume-minus",
  0xe995: "volume-plus",
  0xe9d9: "chart-bar",
  0xe9e9: "tune",
  0xea8f: "bell",
  0xeb9f: "image",
  0xed14: "qrcode",
  0xeda2: "harddisk",
  0xf012: "folder-zip",
};

const FAMILY = "Lemrinux Icons";

function die(msg) {
  console.error(`build-icon-font: ${msg}`);
  process.exit(1);
}

const [, , mdiDir, outFile] = process.argv;
if (!mdiDir || !outFile) {
  die("usage: node scripts/build-icon-font.mjs <unpacked @mdi/font dir> <out.ttf>");
}

const css = fs.readFileSync(path.join(mdiDir, "css", "materialdesignicons.css"), "utf8");
const mdiCode = new Map();
for (const m of css.matchAll(/\.mdi-([a-z0-9-]+)::before\s*\{\s*content:\s*"\\([0-9a-fA-F]+)"/g)) {
  mdiCode.set(m[1], parseInt(m[2], 16));
}

const fontPath = path.join(mdiDir, "fonts", "materialdesignicons-webfont.ttf");
const src = fs.readFileSync(fontPath);

// ---- read the source font's tables -------------------------------------
const sfntVersion = src.readUInt32BE(0);
if (sfntVersion !== 0x00010000 && sfntVersion !== 0x74727565) {
  die(`not a TrueType font (sfnt version 0x${sfntVersion.toString(16)})`);
}
const numTables = src.readUInt16BE(4);
const tables = new Map();
for (let i = 0; i < numTables; i++) {
  const r = 12 + i * 16;
  const tag = src.toString("ascii", r, r + 4);
  const offset = src.readUInt32BE(r + 8);
  const length = src.readUInt32BE(r + 12);
  if (offset + length > src.length) die(`table ${tag} is out of bounds`);
  tables.set(tag, Buffer.from(src.subarray(offset, offset + length)));
}
for (const need of ["cmap", "head", "name", "glyf", "loca", "maxp"]) {
  if (!tables.has(need)) die(`source font has no ${need} table`);
}
const numGlyphs = tables.get("maxp").readUInt16BE(4);

// ---- read the source character map (format 4 and format 12) -----------
const cmap = tables.get("cmap");
const cmapTables = cmap.readUInt16BE(2);
const subtables = [];
for (let i = 0; i < cmapTables; i++) {
  const r = 4 + i * 8;
  subtables.push({
    platform: cmap.readUInt16BE(r),
    encoding: cmap.readUInt16BE(r + 2),
    offset: cmap.readUInt32BE(r + 4),
  });
}

function lookupFormat4(off, code) {
  if (code > 0xffff) return 0;
  const segCount = cmap.readUInt16BE(off + 6) / 2;
  const endBase = off + 14;
  const startBase = endBase + segCount * 2 + 2;
  const deltaBase = startBase + segCount * 2;
  const rangeBase = deltaBase + segCount * 2;
  let lo = 0;
  let hi = segCount - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const end = cmap.readUInt16BE(endBase + mid * 2);
    const start = cmap.readUInt16BE(startBase + mid * 2);
    if (code < start) hi = mid - 1;
    else if (code > end) lo = mid + 1;
    else {
      const delta = cmap.readInt16BE(deltaBase + mid * 2);
      const range = cmap.readUInt16BE(rangeBase + mid * 2);
      if (range === 0) return (code + delta) & 0xffff;
      const gid = cmap.readUInt16BE(rangeBase + mid * 2 + range + (code - start) * 2);
      return gid === 0 ? 0 : (gid + delta) & 0xffff;
    }
  }
  return 0;
}

function lookupFormat12(off, code) {
  const groups = cmap.readUInt32BE(off + 12);
  const base = off + 16;
  let lo = 0;
  let hi = groups - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const r = base + mid * 12;
    const start = cmap.readUInt32BE(r);
    const end = cmap.readUInt32BE(r + 4);
    if (code < start) hi = mid - 1;
    else if (code > end) lo = mid + 1;
    else return cmap.readUInt32BE(r + 8) + (code - start);
  }
  return 0;
}

function glyphForMdi(code) {
  for (const st of subtables) {
    const fmt = cmap.readUInt16BE(st.offset);
    let gid = 0;
    if (fmt === 12) gid = lookupFormat12(st.offset, code);
    else if (fmt === 4) gid = lookupFormat4(st.offset, code);
    if (gid > 0 && gid < numGlyphs) return gid;
  }
  return 0;
}

// ---- resolve every mapped icon -----------------------------------------
const entries = [];
const missing = [];
for (const [cp, name] of Object.entries(MAP)) {
  const mdi = mdiCode.get(name);
  if (mdi === undefined) {
    missing.push(`${name} (no CSS rule)`);
    continue;
  }
  const gid = glyphForMdi(mdi);
  if (!gid) {
    missing.push(`${name} (U+${mdi.toString(16).toUpperCase()}, no glyph)`);
    continue;
  }
  entries.push([Number(cp), gid]);
}
if (missing.length) die(`missing Material Design Icons: ${missing.join(", ")}`);
entries.sort((a, b) => a[0] - b[0]);
if (entries.length !== Object.keys(MAP).length) die("duplicate code points");
if (entries.some(([cp]) => cp >= 0xffff)) die("code point out of BMP");

// ---- a new format 4 cmap for the Lemrinux code points -------------------
const segCount = entries.length + 1;
const segCountX2 = segCount * 2;
let entrySelector = 0;
while (1 << (entrySelector + 1) <= segCount) entrySelector++;
const searchRange = 2 * (1 << entrySelector);
const subLen = 16 + segCount * 8;
const sub = Buffer.alloc(subLen);
sub.writeUInt16BE(4, 0);
sub.writeUInt16BE(subLen, 2);
sub.writeUInt16BE(0, 4);
sub.writeUInt16BE(segCountX2, 6);
sub.writeUInt16BE(searchRange, 8);
sub.writeUInt16BE(entrySelector, 10);
sub.writeUInt16BE(segCountX2 - searchRange, 12);
let p = 14;
for (const [cp] of entries) sub.writeUInt16BE(cp, p), (p += 2);
sub.writeUInt16BE(0xffff, p), (p += 2);
p += 2; // reservedPad
for (const [cp] of entries) sub.writeUInt16BE(cp, p), (p += 2);
sub.writeUInt16BE(0xffff, p), (p += 2);
for (const [cp, gid] of entries) sub.writeUInt16BE((gid - cp) & 0xffff, p), (p += 2);
sub.writeUInt16BE(1, p), (p += 2); // 0xFFFF + 1 -> glyph 0
// idRangeOffset: all zero (each segment maps with idDelta).
const newCmap = Buffer.alloc(4 + 2 * 8 + subLen);
newCmap.writeUInt16BE(0, 0);
newCmap.writeUInt16BE(2, 2);
// Platform 3 (Unicode BMP) subtable, shared by the encoding records.
newCmap.writeUInt16BE(3, 4);
newCmap.writeUInt16BE(1, 6);
newCmap.writeUInt32BE(20, 8);
newCmap.writeUInt16BE(0, 12);
newCmap.writeUInt16BE(3, 14);
newCmap.writeUInt32BE(20, 16);
sub.copy(newCmap, 20);

// ---- a new name table: unique family name, attribution ---------------
function utf16be(s) {
  const b = Buffer.alloc(s.length * 2);
  for (let i = 0; i < s.length; i++) b.writeUInt16BE(s.charCodeAt(i), i * 2);
  return b;
}
const names = [
  [0, "Copyright (c) Pictogrammers. Lemrinux Icons remap for Linux; see LICENSE-MDI.txt."],
  [1, FAMILY],
  [2, "Regular"],
  [3, "LemrinuxIcons-Regular-1.0"],
  [4, FAMILY],
  [5, "Version 1.0; derived from @mdi/font 7.4.47"],
  [6, "LemrinuxIcons-Regular"],
  [13, "Apache License 2.0; see LICENSE-MDI.txt"],
  [14, "https://www.apache.org/licenses/LICENSE-2.0"],
  [16, FAMILY],
  [17, "Regular"],
];
const records = [];
let stringBytes = 0;
for (const [id, text] of names) {
  const b = utf16be(text);
  records.push({ id, len: b.length, off: stringBytes, b });
  stringBytes += b.length;
}
const newName = Buffer.alloc(6 + records.length * 12 + stringBytes);
newName.writeUInt16BE(0, 0);
newName.writeUInt16BE(records.length, 2);
newName.writeUInt16BE(6 + records.length * 12, 4);
records.forEach((r, i) => {
  const o = 6 + i * 12;
  newName.writeUInt16BE(3, o); // Platform ID 3 (Unicode BMP)
  newName.writeUInt16BE(1, o + 2); // Unicode BMP
  newName.writeUInt16BE(0x0409, o + 4); // English (US)
  newName.writeUInt16BE(r.id, o + 6);
  newName.writeUInt16BE(r.len, o + 8);
  newName.writeUInt16BE(r.off, o + 10);
  r.b.copy(newName, 6 + records.length * 12 + r.off);
});

// ---- checksums and output ----------------------------------------------
function checksum(buf) {
  let sum = 0;
  for (let i = 0; i < buf.length; i += 4) {
    const b0 = buf[i] ?? 0;
    const b1 = buf[i + 1] ?? 0;
    const b2 = buf[i + 2] ?? 0;
    const b3 = buf[i + 3] ?? 0;
    sum = (sum + ((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)) >>> 0;
  }
  return sum;
}

tables.set("cmap", newCmap);
tables.set("name", newName);
const head = tables.get("head");
if (head.readUInt32BE(12) !== 0x5f0f3cf5) die("bad head magic");
head.writeUInt32BE(0, 8); // checkSumAdjustment, fixed after assembly

const tags = [...tables.keys()].sort();
const n = tags.length;
const headerSize = 12 + n * 16;
let entrySel = 0;
while (1 << (entrySel + 1) <= n) entrySel++;
const range = searchRangeFor(n);
const out = Buffer.alloc(headerSize + tags.reduce((a, t) => a + ((tables.get(t).length + 3) & ~3), 0));
out.writeUInt32BE(sfntVersion, 0);
out.writeUInt16BE(n, 4);
out.writeUInt16BE(range, 6);
out.writeUInt16BE(entrySel, 8);
out.writeUInt16BE(n * 16 - range, 10);
let offset = headerSize;
let dir = 12;
const tableOffsets = new Map();
for (const tag of tags) {
  const data = tables.get(tag);
  const padded = (data.length + 3) & ~3;
  out.write(tag, dir, 4, "ascii");
  out.writeUInt32BE(checksum(data), dir + 4);
  out.writeUInt32BE(offset, dir + 8);
  out.writeUInt32BE(data.length, dir + 12);
  data.copy(out, offset);
  tableOffsets.set(tag, { offset, length: data.length });
  offset += padded;
  dir += 16;
}
const total = checksum(out);
const headPos = tableOffsets.get("head").offset;
out.writeUInt32BE((0xb1b0afba - total) >>> 0, headPos + 8);

fs.mkdirSync(path.dirname(outFile), { recursive: true });
fs.writeFileSync(outFile, out);
console.log(
  `wrote ${outFile}: ${out.length} bytes, ${entries.length} icons, ${numGlyphs} glyphs, family "${FAMILY}"`,
);

function searchRangeFor(count) {
  let e = 0;
  while (1 << (e + 1) <= count) e++;
  return (1 << e) * 16;
}
