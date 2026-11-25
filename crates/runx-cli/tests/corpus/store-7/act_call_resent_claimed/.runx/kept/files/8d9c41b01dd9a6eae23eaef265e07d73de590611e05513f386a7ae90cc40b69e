// Write one entry to ann's account under one key, and say which entry it is.
export default async function (ctx, { value, operation }) {
  const written = await ctx.operation(operation, { to: "ann@example.test", body: value }, { idempotency_key: "entry-1" });
  return { entry: written.provider_operation.result.entry_ref };
}
