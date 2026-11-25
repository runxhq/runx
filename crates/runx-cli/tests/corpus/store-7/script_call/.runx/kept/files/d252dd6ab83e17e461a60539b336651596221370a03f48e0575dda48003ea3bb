export default async function (ctx, { value }) {
  const child = await ctx.skill("../gate", { value });
  return { confirmed: child.digest_result.digest };
}
