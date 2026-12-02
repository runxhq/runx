# The link

A link is your runx and one client, such as the app in your phone's browser.
runx serves the client itself, at an address you give it, or a relay carries
the link when your runx has no address a browser can reach. Either way the
client speaks the same protocol, and runx verifies every message a client
sends with the key that client registered when it linked.

```
client ──HTTPS──► your tunnel or proxy ──► runx (your machine)    served
client ──HTTPS──► relay ◄──WebSocket── runx (your machine)         relayed
  signs each                               verifies each signature,
  message                                  serves views and commands
```

Served, what you see and do passes only through the tunnel or proxy you chose.
Relayed, runx dials the relay and holds one connection open, so nothing
listens on your network.

## Words

| Words | What it does |
|---|---|
| `runx link --serve <address>` | runx serves its own link at `address`, such as `127.0.0.1:47950`, while it's on, and prints a one-time code. Point a tunnel or a reverse proxy at that address; nothing else of runx's is reached there |
| `runx link [address]` | Prints a one-time code. The client that enters it is linked: runx registers its key and, from then on, the always-on runx keeps a connection to the relay at `address` (by default, runx's own) while it's on. Linked already, it says how its links stand |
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

## Served by runx

With `--serve`, the always-on listens at the address it was given, apart from
its own port, which stays on loopback for the CLI, local agents and webhooks.
That address serves only what a browser needs:

| Path | What it is |
|---|---|
| `/app/` | The app, from the `app` folder beside the runx binary. It writes its own content policy, connecting only to its own origin, and no other site may frame it |
| `/link/clients` | Linking, as above |
| `/link/mcp` | Sessions, as above |
| `/link/notify…` | Notifications, as below |
| `/health` | `{"status": "ok"}` |

runx keeps `{serve, home, codes}` in `<home>/link.json`. It mints its home id
the first time, as a relay would, and registers nowhere. A client links and
speaks exactly as it would through a relay, so the app is the same either way:
runx answers `/link/clients` from its own codes and `/link/mcp` from its own
sessions. What a relay checks for a session itself, the stream a `GET` holds
and a `DELETE`, runx checks the same way, by the words below.

## Notifications

A linked browser can be told what waits on the person while the app is closed.
Each request is signed by a linked client, with the key it linked with, over
`runx-cloud\n{runx-time}\n{METHOD} {path}\n{body}`, whose first line is no MCP
message's, so neither can be taken for the other. A session's `GET` and
`DELETE` are signed the same way, with the session as the body.

| Request | What it does |
|---|---|
| `GET /link/notify` | The push key browsers subscribe with, the person's choices, and each browser told |
| `POST /link/notify/push` | `{endpoint, keys: {p256dh, auth}}`: this browser is told, at most 16 a home. Its endpoint is a browser's push service |
| `DELETE /link/notify/push` | This browser is told no more |
| `POST /link/notify/choices` | `{waits?, failing?}`: what the person is told of |
| `POST /link/notify/shown` | `{notices: ["sha256:…"]}`: what the app drew while visible, never told |
| `POST /link/notify/test` | A test to every browser told, at most every ten seconds |

A notice that comes to wait starts a two-minute hold, so an open app shows it
first and a burst goes as one. When the hold ends, what still waits, wasn't told
and wasn't shown goes to each browser as one notification that counts what waits
and what's failing and names none of it. Each notice is told once.

Served, runx keeps all of this in `<home>/link-notify.json`: its push key pair,
made in the home, each browser's subscription, the person's choices and what
each notice was told. It sends each push itself, encrypted to the browser
(RFC 8291) and signed with its own key (RFC 8292), only to a browser's push
service at a public address. Relayed, the relay keeps it and pushes, told by
`attention`.

## What a relay can and can't do

A relay sees what passes through it: views and commands, under TLS between
each party and the relay. Unasked, it learns only what `attention` says:
how many things wait on the person, of which kind, and when that changes.
Each is an opaque id, the same one Today's item carries, and nothing of its
workspace, loop, run or words. It can drop or delay a message, but it can't forge
one, change one, or replay one, since each is signed by a key only the client
holds. Encrypting views end to end, so a relay sees only ciphertext, comes
before anyone but runx's makers uses it.
