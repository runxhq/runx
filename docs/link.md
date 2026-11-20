# The link

A link is your runx and one client, such as the app in your phone's browser,
carried by a relay. runx dials the relay and holds one connection open, so
nothing listens on your network and no port is opened. The relay forwards and
stores nothing of yours; it can't act as you, because runx verifies every
message a client sends with the key that client registered when it linked.

```
client ──HTTPS──► relay ◄──WebSocket── runx (your machine)
  signs each        forwards           verifies each signature,
  message           by client          serves views and commands
```

## Words

| Words | What it does |
|---|---|
| `runx link [address]` | Prints a one-time code. The client that enters it is linked: runx registers its key and, from then on, the always-on runx keeps a connection to the relay at `address` (by default, runx's own) while it's on. Linked already, it says how its links stand |
| `runx unlink` | Forgets every client and the relay. Nothing dials out |
| `runx status` | Says whether runx is connected to its relay, since when, or why not |

## Linking

1. **runx registers with the relay**, the first time it links there:
   `POST {address}/link/homes` answers `{home, secret}`. runx keeps both in
   `<home>/link.json`, readable by its user alone, and authenticates its
   connection with the secret from then on.
2. **runx mints a code**: twelve characters of Crockford base32 (60 bits),
   good for ten minutes and one client. It tells the relay the code's SHA-256
   over its connection, never the code itself, and prints the code.
3. **The client makes a key pair**: ECDSA P-256, its private key kept by the
   browser and never extracted. It sends the relay
   `POST {address}/link/clients` with:

   ```json
   {"code": "sha256:<hex of the code's SHA-256>",
    "name": "Safari on Kam's phone",
    "key": "<base64url SPKI of its public key>",
    "proof": "<base64url HMAC-SHA256 of the SPKI bytes, keyed by the code>"}
   ```

4. **The relay forwards it to the runx that registered that code**, and runx
   checks the proof against its code. A relay that holds only the code's
   digest can't make a proof for a key of its own. runx registers the client
   in `<home>/clients.json` as `{id, name, key, person, linked_at}`, under the
   home's person, forgets the code, and answers the relay with the client's
   id, which the relay returns to the client as `{client, home}`.

A second device links the same way, with a new code.

## Sessions

The client speaks MCP to the relay at `{address}/link/mcp`, with the headers:

- `runx-home`: the home it linked to;
- `runx-client`: its client id;
- `runx-time`: the time it signed, RFC 3339;
- `runx-signature`: base64url of the raw 64-byte ECDSA P-256 signature with
  SHA-256 (WebCrypto's `{name: "ECDSA", hash: "SHA-256"}`) over the bytes
  `{runx-time}\n{mcp-session-id or ""}\n{body}`.

A `POST` carries one JSON-RPC message and is answered with that message's
response. A `GET` holds a server-sent event stream of what runx sends the
session unasked, such as `notifications/resources/updated`. `DELETE` ends the
session.

The relay and runx speak over one WebSocket that runx opens:
`GET {address}/link/homes/{home}` with `Authorization: Bearer <secret>`.
Each frame is one JSON object:

| From | Frame | Meaning |
|---|---|---|
| runx | `{"code": "sha256:…", "until": "<time>"}` | A code waits for its client until then |
| relay | `{"link": "<id>", "code": "sha256:…", "name", "key", "proof"}` | A client asks to link |
| runx | `{"linked": "<id>", "client": "<client id>"}` or `{"refused": "<id>", "why": "…"}` | runx's answer |
| relay | `{"open": "<session>", "client": "<client id>"}` | A client opened a session |
| relay | `{"session": "<session>", "signed_session": "<session or \"\">", "time", "signature", "body": "<the POST body, exactly as sent>"}` | A client's message: the bytes it signed, and the session it signed them under |
| runx | `{"session": "<session>", "message": {…}}` | runx's response or notification |
| either | `{"close": "<session>"}` | The session ended |
| runx | `{"attention": [{"notice": "sha256:…", "kind": "waits" \| "proposal" \| "failing"}]}` | What waits on the person now, across the home's workspaces, so a browser that isn't open can be told. Sent on each new connection and whenever it changes |

The relay forwards a message's body as the bytes it received, never
parsed and written again, so runx checks exactly what the client signed. A
client signs its first message, `initialize`, before any session exists, so
under the session `""`; the relay then opens the session and forwards it with
`signed_session` empty. Every later message is signed under its session.

runx serves each session its own MCP server, the same views and commands the
always-on's port serves, as the client's person. It checks every message
before serving it: the client is linked; its signature verifies over
`{time}\n{signed_session}\n{body}`; `signed_session` is the session, or empty
for an `initialize`; its time is within a minute of runx's clock; and the
session hasn't sent that JSON-RPC id before. A message that fails is answered
with an error saying which, and served nothing.

## What a relay can and can't do

A relay sees what passes through it: views and commands, under TLS between
each party and the relay. Unasked, it learns only what `attention` says:
how many things wait on the person, of which kind, and when that changes.
Each is an opaque id, the same one Today's item carries, and nothing of its
workspace, loop, run or words. It can drop or delay a message, but it can't forge
one, change one, or replay one, since each is signed by a key only the client
holds. Encrypting views end to end, so a relay sees only ciphertext, comes
before anyone but runx's makers uses it.
