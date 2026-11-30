// Threefry2x32-20 as used by DeepMind's public single-key tournament detector.
const rotations = [13, 15, 26, 6, 17, 29, 16, 24];
const depth = 30,
  publicKey = 654,
  history = 1024;

function threefry(k0, k1, x, y) {
  const keys = [k0, k1, (0x1bd11bda ^ k0 ^ k1) >>> 0];
  x = (x + k0) >>> 0;
  y = (y + k1) >>> 0;
  for (let round = 0; round < 20; round++) {
    x = (x + y) >>> 0;
    const r = rotations[round % 8];
    y = (((y << r) | (y >>> (32 - r))) ^ x) >>> 0;
    if (round % 4 === 3) {
      const s = (round + 1) / 4;
      x = (x + keys[s % 3]) >>> 0;
      y = (y + keys[(s + 1) % 3] + s) >>> 0;
    }
  }
  return [x, y];
}

// Accumulate ratios relative to the first term so even very small tails have a finite log.
function upperHalfLogTail(n, k) {
  let logFirst = -n * Math.LN2;
  for (let i = 1; i <= Math.min(k, n - k); i++)
    logFirst += Math.log((n - i + 1) / i);
  let mass = 1,
    term = 1;
  for (let i = k; i < n; i++) {
    term *= (n - i) / (i + 1);
    mass += term;
    if (term < Number.EPSILON * mass) break;
  }
  return logFirst + Math.log(mass);
}

function logTail(n, k) {
  if (k === 0) return 0;
  return k > n / 2
    ? upperHalfLogTail(n, k)
    : Math.log1p(-Math.exp(upperHalfLogTail(n, n - k + 1)));
}

export function checkTokens({ token_ids: ids, eos_token_ids: eos }) {
  const stop = ids.findIndex((t) => eos.includes(t));
  const end = stop < 0 ? ids.length : stop;
  const last = new Map();
  let eligible = 0,
    ones = 0;
  for (let i = 4; i < end; i++) {
    let key = [0, publicKey];
    for (let j = i - 4; j < i; j++) key = threefry(key[0], key[1], 0, ids[j]);
    const signature = key[0] + "/" + key[1];
    const previous = last.get(signature);
    last.set(signature, i);
    if (
      (key[0] === 0 && key[1] === 0 && i - 4 < history) ||
      (previous !== undefined && i - previous <= history)
    )
      continue;
    eligible++;
    let bits = threefry(key[0], key[1], ids[i], 0)[1] & 0x3fffffff;
    while (bits) {
      bits &= bits - 1;
      ones++;
    }
  }
  const finding = {
    schema: "runx/watermark-check.text_finding.v1",
    profile: "deepmind-public-654-d30",
    eligible_tokens: eligible,
    ones,
    trials: eligible * depth,
    threshold_p: 0.001,
  };
  if (!eligible)
    return {
      finding: {
        ...finding,
        status: "inconclusive",
        reason: "no_eligible_tokens",
      },
    };
  const log10_p = logTail(finding.trials, ones) / Math.LN10;
  return {
    finding: {
      ...finding,
      log10_p,
      status: log10_p < -3 ? "detected" : "not_detected",
    },
  };
}
