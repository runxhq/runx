# runx browser connector

Add `browser/page.open`, `browser/page.read` and `browser/page.act` to the existing
agent step that needs rendered pages. The agent sees the URL, accessibility
tree and fresh control references on each call. It can follow visible links,
click, fill, choose a visible option or scroll within the bound origins. If the page exceeds the response limit,
pass its `next_offset` and `snapshot` to `page.read`. If a page or account
changes, inspect it again before issuing an action.

Use `web/page.read` or the existing search connector for discovery and static
pages. A browser binding supplies a browser and its permitted sites for one
task. A host selects the binding on the machine it runs runx on and calls the
same operations as a local agent. The host keeps the task, and runx keeps
authority, decisions and receipts.

## Start a browser

The executor uses Unix-domain sockets and currently runs on POSIX hosts.
It uses the same browser operations with Chromium installed on macOS or Linux
or attached over CDP. Native Windows support is pending.

From the runx workspace with Node.js 22 or newer and dependencies installed,
install the pinned Chromium using
`pnpm --filter @runxhq/browser exec playwright-core install chromium`.
Save this config on that machine as `browser.json`.

```json
{
  "binding": "sources",
  "backend": "local",
  "headless": true,
  "site": { "readOrigins": ["https://www.iana.org"] }
}
```

Start `node packages/browser/src/host.mjs browser.json` in a supervised
process and load `connectors/browser` into the runx project. From that
project, bind it with
`runx connector use browser --session --parameter profile=sources --scope browser.read`.

```yaml
calls:
  operations: [browser/page.open, browser/page.read, browser/page.act]
```

Set `headless` to `false` for a window. Set `channel` to `chrome` to use
installed Chrome, or set `executablePath` to an installed Chromium-compatible
browser such as Brave. Run one supervised executor per binding. runx gives
each root run an isolated browser context, shared by its child skills.
Separate runs have separate pages, cookies, and web storage, and can operate
concurrently. The executor closes a context when its root run seals, after
any browser operation in progress returns. An open run, including one
waiting on a person, keeps its context while the executor stays alive.
Each binding admits 16 resident contexts by default. Set `maxContexts` to a
value from 1 to 64 for its host. At capacity an existing context stays
usable and new browser roots are refused until a context is freed.
Use the matching runx executable on the executor's PATH or set
`RUNX_BROWSER_RUNTIME` to its absolute path. The executor uses it to read
committed run heads from the local workspace store through one reusable
native reader while there are contexts to reconcile.
Supply a distinct runx project and process identity per hosted tenant. A
guest binding made before workflow isolation needs to be bound again to
record its stable guest identity.

The same executor can run alongside runx in a dedicated Linux worker or
attach to an exclusive remote Chromium using `"backend": "cdp"` and a
`RUNX_BROWSER_CDP` endpoint supplied to the executor by its host. Each
workflow on CDP receives a fresh anonymous context. For authenticated tasks,
a dedicated local profile supplies cookies and web storage for the permitted
sites. Each workflow gets its own copy. To refresh the seed after signing in
on the dedicated profile, restart the executor. The CDP endpoint is privileged.
Keep it private and arrange for the host to stop
both the executor and the browser when the task ends. Local and pre-provisioned CDP calls charge no per-operation fee through
this connector. The host or browser provider bills any infrastructure separately. Remote provisioning,
provider lease expiry, and attachment to runx Cloud's hosted connector
gateway are separate deployment work.

## Scope a site action

For read-only work, set `site.origin` or enumerate `site.readOrigins`.
For form submissions, enumerate `site.submitOrigins` as a subset of those
origins. Where the task uses a signed-in local profile, `site.account` names
the account page and the visible selectors for its stable ID and login. The
executor checks that identity when it observes or prepares a page.
Page observations include rendered submit controls, their DOM-owned fields,
and visible offer paragraphs. Their references belong to the same snapshot
as the accessibility text.

Grant `browser.release` to the task that needs to submit. Add
`browser/page.prepare` and `browser/page.release` to that agent step. The
agent prepares a currently rendered submit control and receives its
destination, terms and proposal digest. runx binds approval to those fields.
Immediately before submission the executor rechecks the current session,
snapshot, control and exact terms. It forwards one matching POST without
retries. The first implementation accepts URL-encoded native HTML forms.

The response reports the HTTP acknowledgement and an eligible confirmation
URL when the site supplies one. Read the actual record separately and
corroborate it with other evidence when available. If acknowledgement is
lost, inspect current site state before deciding whether any further action
is appropriate. Keep the executor running until confirmation or
reconciliation is complete.

If the executor crashes, restart the same binding and reopen the site. The
new context can look for a confirmation or existing record. A prepared form
and its snapshot belong to the old context, so authorization for that
proposal cannot release a form after restart. If reconciliation establishes
that another submission is needed, prepare the current form and obtain
approval for its new proposal.

## What pages may send

The tab itself only moves within the bound origins. What its pages may send
is runx's `browser.network` setting, which runx passes with each operation.
`open`, the default, lets them reach the network as a person's browser does,
so a site's scripts, frames and bot checks work. `held` does the same until
the agent first clicks, fills or selects on a page. From then that page sends
nothing but its loading assets and Cloudflare's check until runx releases an
approved submission. Set it with `runx config set browser.network held`.

## Bot checks and the person

When Cloudflare's managed challenge stands in for a page, `page.open` and
`follow` admit the challenge's own traffic (Cloudflare's challenge hosts and
the site's `/cdn-cgi/challenge-platform/` path), tick its checkbox once if it
shows one, and return the page Cloudflare releases. The site's clearance
cookie then serves later pages in the same run. Other checks that score the
page as it loads run as they would for a person.

A check the browser cannot pass, such as a slider or a site that refuses the
browser outright, needs the person. The operation refuses and says so, the
agent asks the person through the native human handoff, and the person works
the tab in the live view. Add `"view": { "port": 7788 }` to the config to
serve it on `127.0.0.1:7788`. The executor writes its access link, with a
fresh token, beside its socket as `<binding>.view`. The view streams only the
session's tab and sends the person's clicks, drags and keys into it, so it
works headed, headless or attached, from any device that reaches the port.
On a server, reach it through an SSH tunnel or the host's gateway. While the
person works the tab, their own requests go out as theirs. The agent's next
operation takes the tab back and observes it afresh. Actions on a page with
an open Cloudflare challenge are refused until it clears.

On a server, run the executor headed (`headless: false`) under a virtual
display such as `xvfb-run`.

Browser routing scopes ordinary page requests. Run public browsing inside a
disposable machine with network controls that deny access to other tenants,
private services, and metadata endpoints. An origin list is an application
policy. Enforce the network boundary outside Chromium.

## Check

Run `pnpm --filter @runxhq/browser test` after installing Chromium. On
headless Linux, the same suite can exercise a window by setting
`BROWSER_TEST_HEADED=1` and running under Xvfb. The tests use an in-process
site and do not need a vendor account.
Set `RUNX_BROWSER_TEST_RUNTIME` to the locally built runx binary to exercise
durable root sealing and approval across separate native processes.
