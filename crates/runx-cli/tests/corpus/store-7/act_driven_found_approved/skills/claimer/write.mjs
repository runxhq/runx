// Claim ann's entry in the package's own record, at the version it was decided at, then write it.
export default async function (ctx, { value }) {
  const written = await ctx.operation(
    "fixture/ledger/entry.post",
    { to: "ann@example.test", body: value },
    { idempotency_key: "entry-1", claim: { stream: "entries", key: "ann", expected_version: 0, type: "entry.writing", data: {} } },
  );
  return { entry: written.provider_operation.result.entry_ref };
}
