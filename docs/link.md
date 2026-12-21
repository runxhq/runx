# The link

A link is your runx and one client, such as the app in your phone's browser.
runx serves the client itself, at an address you give it, or a relay carries
the link when your runx has no address a browser can reach. Either way the
client speaks the same protocol to the same handler in runx, and each session
is sealed between the client and runx: a relay, a tunnel or a proxy between
them carries bytes it can't read, change or replay.

```
client ──HTTPS──► your tunnel or proxy ──► runx (your machine)    served
client ──HTTPS──► relay ◄──WebSocket── runx (your machine)         relayed
  seals each                               opens each message,
  message                                  serves views and commands
```

Served, nothing stands between the client and runx but the tunnel or proxy you
chose. Relayed, runx dials the relay and holds one connection open, so nothing
listens on your network, and the relay forwards each request down it.

## Words

| Words | What it does |
|---|---|
| `runx link --serve <address>` | runx serves its own link at `address`, such as `127.0.0.1:47950`, while it's on. It confirms browser sign-in when configured and prints a one-time code only for pairing. Point a tunnel or a reverse proxy at that address; nothing else of runx's is reached there |
| `runx link [address]` | For pairing, prints a one-time code. Configured browser sign-in requires a served home. The client that enters it is linked: runx registers its key and, from then on, the always-on runx keeps a connection to the relay at `address` (by default, runx's own) while it's on. Linked already, it says how its links stand |
| `runx unlink` | Forgets every client and the relay. Nothing dials out |
| `runx status` | Says whether runx is connected to its relay, since when, or why not |

A code for another way of reaching the home, served where it was relayed, or
through another relay, lets the old link go as `runx unlink` does: its clients,
and its relay told to forget the home. A relay that can't be told is set aside,
dialed by nothing, and told again by each later `runx link` or `runx unlink`.
A served link given a new address keeps its clients.

## Linking

1. **runx registers with the relay**, the first time it links there:
   `POST {address}/link/homes` answers `{home, secret}`. runx keeps both in
   `<home>/link.json`, readable by its user alone, and authenticates its
   connection with the secret from then on. Served, runx mints its own home id
   and registers nowhere.
2. **runx mints a code**: twelve characters of Crockford base32 (60 bits),
   good for ten minutes and one client. With its first code it also makes its
   link key, ECDSA P-256, kept as PKCS#8 in `<home>/link.json`. It tells the
   relay the code's SHA-256 over its connection, never the code itself, and
   prints the code.
3. **The client makes a key pair**: ECDSA P-256, its private key kept by the
   browser and never extracted. It sends `POST {address}/link/clients`:

   ```json
   {"code": "sha256:<hex of the code's SHA-256>",
    "name": "Safari on Kam's phone",
    "key": "<base64url SPKI of its public key>",
    "proof": "<base64url HMAC-SHA256 of the SPKI bytes, keyed by the code>"}
   ```

4. **runx checks the proof against its code.** A relay that holds only the
   code's digest can't make a proof for a key of its own. runx registers the
   client in `<home>/clients.json` as `{id, name, key, person, linked_at}`,
   under the home's person, forgets the code, and answers:

   ```json
   {"client": "<its id>", "home": "<the home>",
    "runx": "<base64url SPKI of runx's link key>",
    "proof": "<base64url HMAC-SHA256, keyed by the code, over
               runx-link-1\n{home}\n{client}\n{runx}\n{the client's key}>"}
   ```

5. **The client checks runx's proof** with the code that was typed, and keeps
   runx's key with the link. A relay can't swap in a key of its own, since it
   never held the code.

A second device links the same way, with a new code. A client linked before
sessions were sealed has no runx key, so it links again once.

## Sessions

The client speaks MCP at `{address}/link/mcp`.

**Opening.** The client makes an ECDH P-256 key pair for the session, its
private half not extractable, and sends `initialize` as a `POST` with:

- `runx-home`: the home it linked to;
- `runx-client`: its client id;
- `runx-seal`: base64url of its session key's uncompressed point;
- `runx-time`: the time it signed, RFC 3339;
- `runx-signature`: base64url of the raw 64-byte ECDSA P-256 signature with
  SHA-256, by the key it linked with, over
  `runx-link-2\n{runx-time}\n{runx-seal}\n{body}`.

runx checks the signature and that the time is within a minute of its clock,
makes its own session key, and answers with:

- `mcp-session-id`: the session;
- `runx-seal`: its session key's point;
- `runx-seal-signature`: its link key's signature over the transcript
  `runx-seal-1\n{home}\n{client}\n{session}\n{the client's point}\n{runx's point}`;
- `runx-seq` and the `initialize` response, sealed as below.

The client checks the signature with the runx key it kept from linking before
it opens the answer. Both ends derive the session's keys with HKDF-SHA256, the
ECDH secret as input and the SHA-256 of the transcript as salt: the info
`runx-seal-1 app` gives the client's AES-256-GCM key, and `runx-seal-1 runx`
gives runx's. The keys live only in memory: a runx that restarts loses its
sessions, and the client opens another.

**Sealed messages.** Each later request carries `mcp-session-id`, `runx-home`
and `runx-seq: n`, a number from 1 the client never uses twice in a session.
It's sealed under the client's key, its nonce four zero bytes and then `n` as
eight bytes big-endian, its additional data `{METHOD} /link/mcp {session}`:

- a `POST`'s body is one JSON-RPC message, sealed, in base64url;
- a `GET`, which holds a server-sent event stream of what runx sends the
  session unasked, and a `DELETE`, which ends the session, seal an empty body
  and carry it in `runx-sealed`.

runx refuses a number the session has used, a message that doesn't open, and
one sealed for another session. Its own answers and stream events are sealed
under its key with its own numbers: an answer gives its number in `runx-seq`,
with the additional data `answer /link/mcp {session}`, and an event gives it
as the event's `id`, with `event /link/mcp {session}`. The body, or the
event's data, is the sealed bytes in base64url.

runx serves each session its own MCP server, the same views and commands the
always-on's port serves, as the client's person.

## The relay

runx opens one WebSocket to its relay: `GET {address}/link/homes/{home}` with
`Authorization: Bearer <secret>`. The relay forwards each link request for the
home down it, and streams runx's answer back. It understands no session. Each
frame is one JSON object:

| From | Frame | Meaning |
|---|---|---|
| runx | `{"code": "sha256:…", "until": "<time>"}` | A code waits for its client until then |
| relay | `{"request": n, "method", "path", "headers", "body"}` | A request for this home. `headers` holds only `content-type`, `mcp-session-id` and `runx-*`; `body` is base64url |
| runx | `{"response": n, "status", "headers", "body"}` | Its whole answer |
| runx | `{"response": n, "status", "headers", "stream": true}`, then `{"data": n, "body"}`…, then `{"end": n}` | A streamed answer |
| relay | `{"cancel": n}` | The client went away |

The relay forwards `POST /link/clients`, routed by the body's `code` to the
home waiting on it, and `/link/mcp`, routed by `runx-home`. It keeps each
home's id and its secret's digest, and the codes waiting, by digest and
expiry.

## Served by runx

With `--serve`, the always-on listens at the address it was given, apart from
its own port, which stays on loopback for the CLI, local agents and webhooks.
That address serves only what a browser needs:

| Path | What it is |
|---|---|
| `/app/` | The app, carried in the runx binary: a release builds it first and won't build runx without it, and a build that names none serves `link_app_absent`. It writes its own content policy, connecting only to its own origin, and no other site may frame it |
| `/link/clients` | Linking, as above |
| `/link/mcp` | Sessions, as above |
| `/health` | `{"status": "ok"}` |

The same handler answers a served request and a relayed one.

## Notifications

A linked browser can be told what waits on the person while the app is closed.
It asks in its session, with JSON-RPC methods runx's link answers before the
session's MCP server sees them:

| Method | What it does |
|---|---|
| `runx/notify/read` | The push key browsers subscribe with, the person's choices, and each browser told |
| `runx/notify/push` | `{endpoint, keys: {p256dh, auth}}`: this browser is told, at most 16 a home. Its endpoint is a browser's push service |
| `runx/notify/unpush` | This browser is told no more |
| `runx/notify/choices` | `{waits?, failing?}`: what the person is told of |
| `runx/notify/shown` | `{notices: ["sha256:…"]}`: what the app drew while visible, never told |
| `runx/notify/test` | A test to every browser told, at most every ten seconds |

A refusal is a JSON-RPC error whose `data.code` says which, such as
`notify_choices_invalid`.

A notice that comes to wait starts a two-minute hold, so an open app shows it
first and a burst goes as one. When the hold ends, what still waits, wasn't told
and wasn't shown goes to each browser as one notification that counts what waits
and what's failing and names none of it. Each notice is told once.

runx keeps all of this in `<home>/link-notify.json`: its push key pair, made in
the home, each browser's subscription, the person's choices and what each
notice was told. It sends each push itself, served or relayed, encrypted to
the browser (RFC 8291) and signed with its own key (RFC 8292), only to a
browser's push service at a public address.

## What a relay can and can't do

A relay sees which home a request is for, when requests arrive and how large
they are, the code digests runx tells it, and the `initialize` messages, which
carry the client's name and capabilities and none of the person's data. It
can't read a view, a command or a notification, forge a message or replay one.
It can drop or delay one.

The app a relay serves is the code the browser runs, so a relay serving a
changed app could read what that app shows. The app can also be opened from
your own runx, at the address it serves.

## Browser sign-in on a served home

A served home can require OpenID Connect sign-in on its public HTTPS origin.
Configure the issuer and client before enabling this mode. A site with several
workspaces applies one browser access policy to all of them.
On a new home, `runx link --serve 127.0.0.1:47882` creates the served link
and its signing key. Pairing codes are refused by a home enforcing sign-in.

Set `RUNX_BROWSER_SIGN_IN` in the always-on process environment to the absolute
path of a private JSON file. Set the environment on the service that runs the
home. Register the exact public callback with the issuer.

```json
{
  "issuer": "https://identity.example.com",
  "public_origin": "https://runx.example.com",
  "client_id": "runx-production",
  "client_secret_env": "RUNX_BROWSER_CLIENT_SECRET",
  "label": "Example",
  "additional_scopes": ["groups"],
  "staff_claim": { "key": "groups", "value": "runx-staff" },
  "admin_claim": { "key": "groups", "value": "runx-administrators" }
}
```

Use the issuer spelling advertised by OIDC discovery, including its path and
any trailing slash. The callback above is
`https://runx.example.com/link/sign-in/callback`. If the provider hosts an
authorization endpoint, token endpoint or key set on another origin, include
that exact HTTPS origin in `additional_origins`. runx verifies RS256, ES256 and
Ed25519 ID tokens. The provider must support Authorization Code with S256 PKCE
and a nonce. Omit `client_secret_env` for a registered public
client. Confidential clients can use `client_secret_basic` or
`client_secret_post` according to issuer discovery. runx requests `openid`
by default. Add only the issuer scopes required for the configured identity
claims. A reverse proxy must forward `/app/` and `/link/` without caching
sign-in or control responses.

Keep the policy in the protected home as `browser-access.json`. The issuer
value must match the one in the sign-in configuration. Use exact provider
subject IDs. runx reads this file when it admits a request. Replace it
atomically and give it the same private permissions as the other home files.

```json
{
  "issuer": "https://identity.example.com",
  "staff": ["person-1"],
  "superadmins": ["person-2"],
  "revoked": []
}
```

Before rendering any stored views, the app asks `GET /link/sign-in` which
policy the home serves. An unconfigured home responds with its home ID and
`pairing: true`. On a relay without this route the client must first prove
the sealed session. A failed probe alone never grants access to stored views.

The staff claim or an explicit staff grant gives a verified person the team's
control session. A superadmin must also be staff and requires an explicit subject grant and, if
configured, the matching admin claim. The operator verifying access makes a
random challenge of 16 to 64 bytes, encoded as unpadded base64url, and opens
`/link/sign-in/admin/start?challenge=<challenge>` in the administrator's
browser. After the provider confirms the same identity, runx returns a proof
from `/link/sign-in/admin?challenge=<challenge>`. The proof requires a signed
`auth_time` within five minutes. The verifier checks the signature on the
canonical `proof` JSON using this home's independently trusted P-256 link
public key. The response carries the raw 64-byte ECDSA signature as unpadded
base64url. The proof binds the exact home, origin, issuer, hashed person
identity, scope `runx.browser.superadmin`, and challenge. Times are Unix
seconds. Check expiry and consume the challenge once. The proof is valid for
at most one minute. Remove a superadmin's entry to end their administrative
access. Put a subject in `revoked` to end
that person's browser access even if the provider still says they are staff.
Control requests check the policy before dispatch. Event streams and browser
pushes check it before delivery. A browser must sign in and enable push for its
new enrollment when switching from a pairing code. Changes to issuer group
membership take effect when runx gets a fresh ID token. Use the home revocation
list when access must end right away.

On the home server, use the protected `link.json` to derive the public key
for the verifier. This command prints the base64url SPKI public key.

```sh
python3 - "$RUNX_HOME/link.json" <<'PY'
import base64, json, subprocess, sys
from pathlib import Path
encoded = json.loads(Path(sys.argv[1]).read_bytes())["key"]
private_der = base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4))
public_der = subprocess.run(
    ["openssl", "pkey", "-inform", "DER", "-pubout", "-outform", "DER"],
    input=private_der, stdout=subprocess.PIPE, check=True,
).stdout
print(base64.urlsafe_b64encode(public_der).decode().rstrip("="))
PY
```

A successful sign-in opens a runx session with an HttpOnly cookie and a browser
key. The issuer's access token stays out of the app and is discarded after the
code exchange. runx reuses the active session on reload up to eight hours or
the ID token's expiry, whichever is sooner. A restart preserves unexpired
sessions for the same home and issuer configuration. During a provider exchange,
the home keeps enrolled clients visible in Settings. Restarting before all
outstanding claims have been reconciled requires a fresh sign-in.
Renewing with the same issuer identity and browser key preserves its enrollment.
A signed-in mode response includes a challenge bound to the login. To enroll,
sign the UTF-8 text `runx.browser.enroll`, one newline and the challenge with
the browser key (ECDSA P-256, SHA-256). Send the base64url signature as
`proof` with `key` and `previous` to `POST /link/sign-in/client`. A verified
enrollment retires any earlier account using that browser key, including
when the previous account’s cookies have been lost. To sign out, send
`home`, `client`, `challenge` and `proof` to `POST /link/sign-in/logout`.
Sign the four UTF-8 lines `runx.browser.logout`, home, client and challenge
with one newline between each and no trailing newline. Only the issuing
home can confirm sign-out. If the key proves a prior login, a 409 with `link_logout_renewed` supplies the current
challenge to sign once more. This exchange grants no access. Keep the key
until the server confirms retirement with a 204 response. The managed app
requires BroadcastChannel so sign-out also closes offline tabs.
The app checks `GET /link/sign-in` to establish its browser cookie before
opening the provider. A second start replaces the first one in that browser.
Signing out revokes the runx session, rotates the browser cookie and cancels
pending sign-in in that browser. When a verified
renewal loses a staff or administrator claim, earlier sessions for that person
lose that claim too. New claims apply only to the renewed session. Each person
has a distinct issuer-bound identity on their control session. The selected workspace determines which conversation the app shows.

When sign-in is required, the served browser entry point admits only signed-in
clients. A home with no sign-in configuration offers its usual pairing flow.
Verify a known staff identity against the exact configured issuer in a
disposable home before enabling sign-in. If the home uses the superadmin proof,
verify it with a designated superadmin and confirm that ordinary staff is refused.

### Changing or restoring a served home

Set the sign-in configuration on both the service and the shell that manages
its link. In configured mode `runx link --serve` sets the listening address
and clears outstanding pairing codes. Open the registered HTTPS origin to
sign in. If the shell and service disagree on the sign-in configuration, linking
stops before replacing the current transport. Restart the service with the
intended settings before trying again.

Before switching versions, record the previous binary digest, service settings,
private configuration and policy. Close the ingress and stop the service,
including notification delivery. Snapshot the stopped home and project together
with their ownership and permissions. Keep the link signing key with the home.
Test the new version with a disposable home first.

For rollback, isolate ingress and stop delivery again. Preserve the failed state
for diagnosis. Restore a consistent snapshot and its matching binary and private
configuration. Apply current revocations, retire outstanding codes and remove
old sessions, clients and subscriptions whose access cannot be confirmed.
Keep ingress closed when the restored version lacks the required identity
policy. Before reopening, verify the signing identity, an authorized control
read, denial for anonymous and revoked clients, and the notification recipients.
Never restore an old grant merely because it was in a snapshot.
