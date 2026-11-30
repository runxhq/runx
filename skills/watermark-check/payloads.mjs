// See the three upstream encoder and decoder sources in SKILL.md.
const profiles = [
  {
    id: "sdxl",
    bits: "101100111110110010010000011110111011000110011110",
    threshold: 36,
  },
  // BFL calls bin(message)[2:], which drops the two leading zeroes of its literal.
  {
    id: "flux",
    bits: "1010101111111010000111100111001111010100101110",
    threshold: 46,
  },
  {
    id: "sd_v1",
    bits: Array.from("StableDiffusionV1", (c) =>
      c.charCodeAt(0).toString(2).padStart(8, "0"),
    ).join(""),
    threshold: 136,
  },
];

const f32 = Math.fround;
const haar = Math.SQRT1_2;
const haar32 = f32(haar);

// OpenCV centers chroma at 128 for bytes and at 0.5 for float32 input.
// FLUX embeds on float32 RGB scaled to 0–255, before quantizing the saved image.
function chromaRows(data, startPixel, length, byteU, floatU) {
  for (let dst = 0, src = startPixel * 3; dst < length; dst++, src += 3) {
    const r = data[src],
      g = data[src + 1],
      b = data[src + 2];
    const y = (4899 * r + 9617 * g + 1868 * b + 8192) >> 14;
    byteU[dst] = ((8061 * (b - y) + 8192) >> 14) + 128;
    const yf = f32(r * f32(0.299) + g * f32(0.587) + b * f32(0.114));
    floatU[dst] = f32(f32(b - yf) * f32(0.492) + 0.5);
  }
}

function floatPair(a, b) {
  return f32(f32(a * haar32) + f32(b * haar32));
}

export function measure({ width, height, data }) {
  const tally = profiles.map((profile) => new Int32Array(profile.bits.length));
  const counts = profiles.map(
    (profile) => new Uint32Array(profile.bits.length),
  );
  const byteU = new Uint8Array(width * 8);
  const floatU = new Float32Array(width * 8);
  let block = 0;
  for (let by = 0; by + 8 <= height; by += 8) {
    chromaRows(data, by * width, byteU.length, byteU, floatU);
    for (let bx = 0; bx + 8 <= width; bx += 8, block++) {
      let byteMax = 0,
        floatMax = 0;
      for (let dy = 0; dy < 8; dy += 2) {
        for (let dx = dy === 0 ? 2 : 0; dx < 8; dx += 2) {
          const i = dy * width + bx + dx,
            j = i + width;
          const left = byteU[i] * haar + byteU[j] * haar;
          const right = byteU[i + 1] * haar + byteU[j + 1] * haar;
          byteMax = Math.max(byteMax, left * haar + right * haar);
          const signed = floatPair(
            floatPair(floatU[i], floatU[j]),
            floatPair(floatU[i + 1], floatU[j + 1]),
          );
          floatMax = Math.max(floatMax, Math.abs(signed));
        }
      }
      const byteVote = byteMax % 36 > 18 ? 1 : 0;
      const floatVote = floatMax % 36 > 18 ? 1 : 0;
      for (let n = 0; n < profiles.length; n++) {
        const index = block % profiles[n].bits.length;
        tally[n][index] += profiles[n].id === "flux" ? floatVote : byteVote;
        counts[n][index]++;
      }
    }
  }
  const result = {};
  profiles.forEach(({ id, bits, threshold }, n) => {
    let matched = 0;
    for (let i = 0; i < bits.length; i++) {
      const bit = tally[n][i] * 255 > counts[n][i] * 127 ? "1" : "0";
      if (bit === bits[i]) matched++;
    }
    const status =
      matched >= threshold
        ? "detected"
        : id === "sdxl" && matched >= 28
          ? "inconclusive"
          : "not_detected";
    result[id] = {
      status,
      matched_bits: matched,
      total_bits: bits.length,
      threshold_bits: threshold,
    };
  });
  return result;
}
