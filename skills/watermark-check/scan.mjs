import { decode, formatOf } from "./images.mjs";
import { measure } from "./payloads.mjs";

const alphabet =
  "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const values = new Uint8Array(128);
for (let i = 0; i < alphabet.length; i++) values[alphabet.charCodeAt(i)] = i;

// artifact.read supplies canonical padded base64 and its decoded byte length.
function copyPage(page, target, start) {
  const s = page.data;
  for (let i = 0, n = start; i < s.length; i += 4) {
    const a = values[s.charCodeAt(i)],
      b = values[s.charCodeAt(i + 1)];
    const c = values[s.charCodeAt(i + 2)],
      d = values[s.charCodeAt(i + 3)];
    target[n++] = (a << 2) | (b >> 4);
    if (s[i + 2] !== "=") target[n++] = (b << 4) | (c >> 2);
    if (s[i + 3] !== "=") target[n++] = (c << 6) | d;
  }
}

const unchecked = (reason) => ({ status: "not_checked", reason });

export async function scan(ctx, inputs) {
  const first = await ctx.read(inputs.first);
  const last = await ctx.read(inputs.last);
  if (
    first.digest !== inputs.digest ||
    last.digest !== first.digest ||
    first.offset !== 0 ||
    first.next_offset !== last.offset
  ) {
    throw new Error("Artifact descriptor and verified pages disagree.");
  }
  if (!last.eof) return report(first.digest, "unknown", "byte_limit");
  const bytes = new Uint8Array(last.next_offset);
  copyPage(first, bytes, 0);
  copyPage(last, bytes, last.offset);
  const format = formatOf(bytes);
  if (format === "other")
    return report(first.digest, format, "unsupported_format");
  let image;
  try {
    image = decode(bytes, format);
  } catch (error) {
    return report(
      first.digest,
      format,
      error.coverageReason ?? "unreadable_image",
    );
  }
  if (image.reason) return report(first.digest, format, image.reason);
  return report(first.digest, format, null, measure(image));
}

function report(digest, format, reason, measured) {
  const checks = measured ?? {
    sdxl: unchecked(reason),
    flux: unchecked(reason),
    sd_v1: unchecked(reason),
  };
  checks.synthid = unchecked(
    format === "png" || format === "jpeg"
      ? "provider_verification_required"
      : "no_local_production_verifier",
  );
  return {
    report: {
      schema: "runx/watermark-check.report.v1",
      digest,
      format,
      checks,
    },
  };
}
