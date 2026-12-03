# Domain Connect

This track starts at runx OSS `a6187abfa50b` (0.12.0). The skill pins its
connector manifests. Stage those exact bytes together.

## Skill and connector responsibilities

`domain-connect` owns the workflow. It checks the requested DNS change,
reads existing records, obtains approval for the exact write, and checks
published DNS. A product can supply its TXT or CNAME challenge and use the
result to decide when to run its own verification step.

`cloudflare/dns` owns the Cloudflare API operations and their permission
mapping. It takes a zone-scoped API token, or a connection to the person's
Cloudflare account through runx.ai's Cloudflare app: runx.ai exchanges the
code and refreshes with the app's secret, and the connection's tokens stay in
the person's runx. runx checks the instance, approval and readback when
executing the skill. Signed in with `runx login`, connect it with:

```sh
runx connector use cloudflare/dns --connect
```

Cloudflare's consent selects an account and grants Zone Read, DNS Read,
DNS Write and User Details Read. The connection records the Cloudflare user's
stable ID; the skill names the one zone it writes, and its approval binds the
exact write.

A future Route 53 connector would use the same DNS workflow with its own
operations and authentication. A scoped IAM role with temporary credentials
would bind a hosted zone and its allowed record changes. The runx grant and
approval flow would still apply. This worktree implements Cloudflare.

## Test the contract

Build `runx-cli` and `runx-js-worker` together from this worktree. Run
`runx test ./skills/domain-connect --json` in an isolated project and runx
home. The fixture suite uses the real run, approval, connector and receipt
paths. Its hosted provider responses simulate Connect and Cloudflare.

## Qualify on a disposable zone

Use one active zone in a disposable Cloudflare account and two fresh direct
children. Obtain the exact challenge at a test destination for each child.
Record the test zone ID, account ID and authoritative nameservers before
binding a credential.

1. Bind a token scoped to this zone through the local `cloudflare/dns`
   connector. Inject it as `CLOUDFLARE_DNS_TOKEN` in the isolated project.
   At the terminal, run `runx skill ./skills/domain-connect --inputs input.json`
   and use its native resume prompt for the displayed write. Inspect the
   method for its input fields.
2. Through staging's runx.ai, connect the same connector revision with
   `runx connector use cloudflare/dns --connect`. Repeat the skill on the
   second child with its own stable idempotency key.
3. For each run, record the receipt ID, DNS record ID, exact Cloudflare
   readback, independent answer from the authoritative nameservers, and
   the test destination's verification. Check that the repeat run has no
   write and the pre-existing control record is unchanged. Check that
   a revoked connection stops before the provider.
4. If the provider may have accepted a request whose answer was lost,
   inspect the exact name and value in Cloudflare. Keep the run's original
   attempt and idempotency key while resolving the retry decision. Use
   `domain-connect#verify` for propagation checks without write authority.
5. Through the designated test operator, remove only the two known test
   records, and revoke the connection and the token.

The skill returns DNS state. The destination owns its separate verification
step. Mark the live qualification complete only after both runs include that
evidence.

The live token trial created and read back a disposable TXT record on a
user-controlled zone. Qualify the connection the same way, as step 2 says.
