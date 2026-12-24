// Only discovery needs judgment. Keep source bytes and digests together
// from the read through indexing, including results held as artifacts.
export default async function acquire(ctx, { paths, urls, ...question }) {
  const source_packets = [];
  if (paths.length + urls.length > 20) {
    throw new Error("Supply at most 20 paths and URLs in total.");
  }
  if (!paths.length && !urls.length) {
    const selected = await ctx.skill(".#discover", question);
    urls = await ctx.read(selected.urls);
  }
  if (paths.length) {
    const files = await ctx.tool("fs.read_bundle", { paths, max_bytes: 500000, on_missing: "error" });
    const bundle = await ctx.read(files.file_read_bundle);
    source_packets.push(...bundle.files);
  }
  for (const url of urls) {
    const fetched = await ctx.skill("../web-fetch", { url, extract: "text" });
    source_packets.push(await ctx.read(fetched.provider_operation));
  }
  return { source_packets };
}
