// Portable decoders and the pixel layout required by the reference detector.
import {
  applyUnfilter,
  jpeg,
  zlib,
  ZStream,
  zConstants,
} from "./vendor/codecs.mjs";

export const PIXEL_LIMIT = 4194304;
const channelCounts = { 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 };
const adam7 = [
  [0, 0, 8, 8],
  [4, 0, 8, 8],
  [0, 4, 4, 8],
  [2, 0, 4, 4],
  [0, 2, 2, 4],
  [1, 0, 2, 2],
  [0, 1, 1, 2],
];
const pngSignature = [137, 80, 78, 71, 13, 10, 26, 10];
const crcTable = Uint32Array.from({ length: 256 }, (_, n) => {
  for (let i = 0; i < 8; i++) n = (n >>> 1) ^ (n & 1 ? 0xedb88320 : 0);
  return n >>> 0;
});

export function formatOf(bytes) {
  if (pngSignature.every((b, i) => bytes[i] === b)) return "png";
  if (bytes[0] === 255 && bytes[1] === 216) return "jpeg";
  return "other";
}

function requireValue(test) {
  if (!test) throw new Error("invalid image");
}

function crc(bytes, start, end) {
  let result = -1;
  for (let i = start; i < end; i++)
    result = crcTable[(result ^ bytes[i]) & 255] ^ (result >>> 8);
  return (result ^ -1) >>> 0;
}

// zlib owns byte counts, End-of-Stream and Adler validation. A fixed output
// buffer keeps the decoder within the dimensions admitted from IHDR.
function inflateScanlines(input, expected, finalChunkSize) {
  const stream = new ZStream();
  requireValue(zlib.inflateInit2(stream, 15) === zConstants.Z_OK);
  try {
    stream.input = input;
    stream.avail_in = input.length;
    stream.output = new Uint8Array(expected);
    stream.avail_out = expected;
    // A final IDAT may carry padding after the complete zlib stream (PNG §11.2.3).
    const status = zlib.inflate(stream, zConstants.Z_FINISH);
    requireValue(
      status === zConstants.Z_STREAM_END && stream.total_out === expected && stream.avail_in <= finalChunkSize,
    );
    return stream.output;
  } finally {
    zlib.inflateEnd(stream);
  }
}

function pngChunks(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const length = view.getUint32(8);
  requireValue(length === 13 && view.getUint32(12) === 0x49484452);
  const width = view.getUint32(16),
    height = view.getUint32(20);
  const depth = bytes[24],
    color = bytes[25],
    channels = channelCounts[color];
  requireValue(
    width &&
      height &&
      channels &&
      bytes[26] === 0 &&
      bytes[27] === 0 &&
      bytes[28] <= 1,
  );
  const allowed =
    color === 3 ? [1, 2, 4, 8] : color === 0 ? [1, 2, 4, 8, 16] : [8, 16];
  requireValue(allowed.includes(depth));
  let palette,
    ended = false,
    closedData = false,
    hasData = false,
    animated = false;
  const parts = [];
  for (let offset = 8; offset < bytes.length;) {
    const len = view.getUint32(offset),
      start = offset + 8,
      end = start + len;
    requireValue(end + 4 <= bytes.length);
    const type = String.fromCharCode(...bytes.subarray(offset + 4, start));
    requireValue(crc(bytes, offset + 4, end) === view.getUint32(end));
    if (type !== "IDAT" && hasData) closedData = true;
    switch (type) {
      case "IHDR":
        requireValue(offset === 8);
        break;
      case "PLTE":
        requireValue(
          !palette && !hasData && len > 0 && len <= 768 && len % 3 === 0,
        );
        palette = bytes.subarray(start, end);
        break;
      case "acTL":
        animated = true;
        break;
      case "IDAT":
        requireValue(!closedData && (color !== 3 || palette));
        if (len) parts.push(bytes.subarray(start, end));
        hasData = true;
        break;
      case "IEND":
        requireValue(len === 0 && hasData && end + 4 === bytes.length);
        ended = true;
        break;
      default:
        requireValue((bytes[offset + 4] & 32) !== 0);
    }
    offset = end + 4;
  }
  requireValue(ended);
  return {
    width,
    height,
    depth,
    color,
    channels,
    parts,
    palette,
    animated,
    interlace: bytes[28],
  };
}

export function dimensionReason(width, height) {
  if (Math.min(width, height) < 256) return "image_too_small";
  if (width * height > PIXEL_LIMIT) return "pixel_limit";
  return null;
}

function png(bytes) {
  const {
    width,
    height,
    depth,
    color,
    channels,
    parts,
    palette,
    animated,
    interlace,
  } = pngChunks(bytes);
  const reason = animated ? "animated_image" : dimensionReason(width, height);
  if (reason) return { reason };
  const passes = (interlace ? adam7 : [[0, 0, 1, 1]]).map(([x, y, dx, dy]) => {
    const w = Math.ceil((width - x) / dx),
      h = Math.ceil((height - y) / dy);
    return {
      x,
      y,
      dx,
      dy,
      w,
      h,
      rowBytes: Math.ceil((w * channels * depth) / 8),
    };
  });
  const expected = passes.reduce((n, p) => n + p.h * (1 + p.rowBytes), 0);
  const compressed = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let cursor = 0;
  for (const part of parts) {
    compressed.set(part, cursor);
    cursor += part.length;
  }
  requireValue(parts.length > 0);
  const raw = inflateScanlines(compressed, expected, parts[parts.length - 1].length);
  const rgb = new Uint8Array(width * height * 3);
  cursor = 0;
  for (const p of passes) {
    let prior = new Uint8Array(p.rowBytes),
      row = new Uint8Array(p.rowBytes);
    for (let y = p.y; y < height; y += p.dy) {
      const filter = raw[cursor++];
      const line = raw.subarray(cursor, cursor + p.rowBytes);
      applyUnfilter(
        filter,
        line,
        row,
        prior,
        p.rowBytes,
        Math.ceil((channels * depth) / 8),
      );
      cursor += p.rowBytes;
      let sample = 0;
      for (let x = p.x; x < width; x += p.dx, sample += channels) {
        const target = 3 * (y * width + x);
        if (color === 2 || color === 6) {
          const stride = depth === 16 ? 2 : 1;
          rgb[target] = row[sample * stride];
          rgb[target + 1] = row[(sample + 1) * stride];
          rgb[target + 2] = row[(sample + 2) * stride];
        } else {
          const mask = (1 << depth) - 1;
          const v =
            depth < 8
              ? (row[(sample * depth) >> 3] >>
                  (8 - depth - ((sample * depth) % 8))) &
                mask
              : row[sample * (depth === 16 ? 2 : 1)];
          if (color === 3) {
            requireValue(v * 3 + 2 < palette.length);
            rgb[target] = palette[v * 3];
            rgb[target + 1] = palette[v * 3 + 1];
            rgb[target + 2] = palette[v * 3 + 2];
          } else {
            const gray = depth < 8 ? Math.round((v * 255) / mask) : v;
            rgb[target] = rgb[target + 1] = rgb[target + 2] = gray;
          }
        }
      }
      [prior, row] = [row, prior];
    }
  }
  return { width, height, data: rgb };
}

export function decode(bytes, format) {
  if (format === "png") return png(bytes);
  requireValue(
    bytes.length >= 4 &&
      bytes[bytes.length - 2] === 255 &&
      bytes[bytes.length - 1] === 217,
  );
  const image = jpeg(bytes, {
    useTArray: true,
    formatAsRGBA: false,
    tolerantDecoding: false,
    maxResolutionInMP: PIXEL_LIMIT / 1e6,
    maxMemoryUsageInMB: 128,
  });
  const reason = dimensionReason(image.width, image.height);
  return reason ? { reason } : image;
}
