/* Settings: runx itself, its models, what it tells the person and how, its
   connections and the clients linked to it. */
import { useEffect, useState } from "preact/hooks";

import type { Delivery } from "../notify/cloud.js";
import { useApp, useCore } from "../store/app.js";
import type { SettingsView } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Btn, Chip, Facts, Seg, Tile, Toggle, Unread } from "../ui/kit.js";
import { SERVING, accountWords } from "../ui/labels.js";
import { ConnectorMark, useConnector } from "../ui/connector.js";

const ConnectorTitle = ({ name }: { readonly name: string }) => <>{useConnector(name).title}</>;
import { ago, instant, ms, num, stamp, when } from "../ui/time.js";

type Model = NonNullable<SettingsView["models"]>[number];
/** How the model stands, from what runx carries: the last call a loop's wake made to it, else how runx serves it.
    With neither, runx hasn't said, and its dot says nothing. */
export function modelState(m: Model, t: number): { dot: string; short: string; long: string; bad: boolean; run?: string } {
  const last = m.last_call, serving = m.serving;
  if (last?.answered) return { dot: "ok", short: ms(last.ms), long: `answers in ${ms(last.ms)} · ${when(instant(last.at), t)}`, bad: false };
  if (last) return { dot: "failing", short: "failed", long: `failed · ${when(instant(last.at), t)}`, bad: true, run: `#run/${encodeURIComponent(last.workspace)}/${encodeURIComponent(last.run)}` };
  if (serving) { const words = serving.state === "fails" ? serving.why ?? SERVING.fails : SERVING[serving.state] ?? ""; return { dot: serving.state === "answers" ? "ok" : serving.state === "fails" ? "failing" : "", short: words, long: [words, when(instant(serving.at), t)].filter(Boolean).join(" · "), bad: serving.state === "fails" }; }
  return { dot: "", short: "", long: "", bad: false };
}

/** The model runx's driver works `package`'s `method` on, as runx chooses it: the one chosen for that method, else for the package, else the default. */
export function modelFor(settings: SettingsView | undefined, package_: string, method: string): Model | undefined {
  const models = settings?.models ?? [];
  return models.find((m) => m.skills?.includes(`${package_}#${method}`)) ?? models.find((m) => m.skills?.includes(package_)) ?? models.find((m) => m.name === "default");
}

/** How the last notification to a browser went. */
const Last = ({ last }: { readonly last?: Delivery }) => {
  const { now } = useApp();
  return last ? <span class={`last ${last.ok ? "" : "bad"}`}>{last.ok ? `last sent ${when(instant(last.at), now.value)}` : `failed ${when(instant(last.at), now.value)}${last.why ? ` · ${last.why}` : ""}`}</span> : null;
};

/** Where push can't reach on iPhone and iPad: a page that isn't on the Home Screen. */
const APPLE_MOBILE = typeof navigator !== "undefined" && /iPhone|iPad/.test(navigator.userAgent);

/** What Cloud tells the person, and where: this browser, the others, what about, and email. */
function Notifications() {
  const { push, notify, here, now, linked } = useApp(), n = notify.view.value;
  const [said, setSaid] = useState<{ readonly text: string; readonly bad: boolean } | null>(null), [busy, setBusy] = useState(false);
  useEffect(() => { void notify.read(); }, [notify]);
  const box = (rows: preact.ComponentChildren) => <section><h2>Notifications</h2><div class="box">{rows}</div></section>;
  // A browser linked before its relay kept keys for notifying is linked again: said as what to do, with the way there.
  if (!n && notify.relink.value && linked) return box(<div class="srow"><Icon name="message" /><span class="grow"><b>This browser</b><em>It was linked before this relay sent notifications. Link it again to turn them on here.</em></span><Btn onClick={linked.relink}>Link again</Btn></div>);
  if (!notify.offered.value) return box(<div class="srow"><Icon name="message" /><span class="grow"><b>This browser</b><em>This relay doesn't send notifications</em></span></div>);
  if (!n) return box(<div class="srow"><em class={notify.error.value ? "bad" : ""}>{notify.error.value ?? "…"}</em></div>);
  if (!n.key) return box(<div class="srow"><em>This relay doesn't send notifications</em></div>);
  const key = n.key, mine = n.browsers.find((b) => b.client === here), state = push.state.value, on = state === "on" && !!mine;
  const others = n.browsers.filter((b) => b.client !== here);
  const doing = async (work: () => Promise<string | void>) => {
    setBusy(true); setSaid(null);
    try { const done = await work(); if (done) setSaid({ text: done, bad: false }); } catch (error) { setSaid({ text: error instanceof Error ? error.message : String(error), bad: true }); } finally { setBusy(false); }
  };
  const togglePush = () => doing(() => (on ? push.disable(() => notify.unsubscribe()) : push.enable(key, (subscription) => notify.subscribe(subscription))));
  const choose = (change: { waits?: boolean; failing?: boolean }) => () => void doing(() => notify.choose(change));
  const test = () => doing(async () => {
    const tested = await notify.test();
    return [tested.sent ? `sent to ${tested.sent} browser${tested.sent > 1 ? "s" : ""}` : null, ...tested.failed.map((f) => `${n.browsers.find((b) => b.client === f.client)?.name ?? f.client} failed: ${f.why}`)].filter(Boolean).join(" · ");
  });
  const words = state === "unsupported" ? (APPLE_MOBILE ? "On iPhone and iPad, add runx to the Home Screen and turn this on there" : "This browser can't take notifications")
    : state === "denied" ? "Blocked for this site in the browser's settings" : on ? `on since ${when(instant(mine!.since), now.value)}` : state === "on" ? "Cloud doesn't know this browser yet: turn it on again" : "";
  return box([
    <div class="srow"><Icon name="message" /><span class="grow"><b>This browser</b><em>{words}</em>{mine && <Last last={mine.last} />}</span><Toggle on={on} label="Notifications in this browser" disabled={busy || state === "unsupported" || state === "denied"} onClick={() => void togglePush()} /></div>,
    others.map((b) => <div class="srow"><Icon name="key" /><span class="grow"><b>{b.name}</b><em>{`on since ${when(instant(b.since), now.value)}`}</em><Last last={b.last} /></span></div>),
    <div class="srow"><span class="grow"><b>Something waits on me</b><em>A run waits for an answer, or a loop proposes a change</em></span><Toggle on={n.on.waits} label="When something waits on me" disabled={busy} onClick={choose({ waits: !n.on.waits })} /></div>,
    <div class="srow"><span class="grow"><b>A loop fails</b><em>Once each time a loop starts failing, or runx pauses it</em></span><Toggle on={n.on.failing} label="When a loop fails" disabled={busy} onClick={choose({ failing: !n.on.failing })} /></div>,
    <div class="srow"><Icon name="message" /><span class="grow"><b>Email</b><em>Comes with signing in to runx: it goes to your account's address</em></span></div>,
    <div class="srow"><span class="grow">{said ? <span class={said.bad ? "said" : "told"}>{said.text}</span> : <em>A test goes to every browser that's on</em>}</span><Btn disabled={busy} onClick={() => void test()}>Send a test</Btn></div>,
  ]);
}

/** How the home's link stands: served by runx at its address, or carried by its relay, since when or why not. */
function LinkRow({ link, t }: { readonly link: NonNullable<SettingsView["link"]>; readonly t: number }) {
  const at = link.served ?? link.relay ?? "", since = link.connected_since;
  const said = since ? `${at} · ${link.served ? "serving" : "connected"} since ${when(instant(since), t)}` : link.why ?? at;
  return <div class={`srow ${link.why ? "bad" : ""}`}><b>{link.served ? "Served" : "Relay"}</b><em>{said}</em><i class={`dot ${since ? "ok" : "failing"}`} /></div>;
}

export function Settings() {
  const { now, ui, here } = useApp(), { settings: s, wsName, unread } = useCore();
  if (!s) return <Unread title="Settings" error={unread.settings} cls="settings" />;
  const t = now.value, models = s.models ?? [], unready = s.unready_models ?? [];
  const price = (micro: number) => `$${(micro / 1e6).toLocaleString(undefined, { maximumFractionDigits: 4 })} / M`;
  type Theme = "" | "light" | "dark";
  return <section class="page settings">
    <header class="ph"><h1>Settings</h1></header>
    <div class="sets">
      <section><h2>runx</h2><div class="box">
        {/* How runx runs is the terminal's to change: these say how it stands, and the command that changes it. */}
        <div class="srow"><b>Always on</b><em>{[s.runx.version, s.runx.port ? `localhost:${s.runx.port}` : null, s.runx.since ? `up ${ago(t - instant(s.runx.since))}` : null].filter(Boolean).join(" · ")}</em><code class="how">{s.runx.on ? "runx off" : "runx on"}</code><Chip text={s.runx.on ? "on" : "off"} cls={s.runx.on ? "ok" : ""} /></div>
        {s.runx.sim ? <div class="srow sim"><b>Simulated time</b><em>{`at ${stamp(instant(s.runx.sim.at))} · ${s.runx.sim.holding ? "holding until you answer what waits on you" : "moving to the next time something is due"}`}</em><code class="how">runx off</code><Chip text={s.runx.sim.holding ? "holding" : "moving"} cls={s.runx.sim.holding ? "you" : "ok"} /></div> : null}
        <div class="srow"><b>On at login</b><em /><code class="how">{s.runx.at_login ? "runx on --not-at-login" : "runx on --at-login"}</code><Chip text={s.runx.at_login ? "yes" : "no"} cls={s.runx.at_login ? "ok" : ""} /></div>
        {s.link ? <LinkRow link={s.link} t={t} /> : null}
        <div class="srow"><b>Appearance</b><em /><Seg<Theme> options={[["", "System"], ["light", "Light"], ["dark", "Dark"]]} value={ui.theme.value as Theme} pick={(value) => { ui.theme.value = value; }} /></div>
      </div></section>
      {models.length || unready.length ? <section><h2>{models.length + unready.length > 1 ? "Models" : "Model"}{models.length + unready.length > 1 ? <span class="count">{models.length + unready.length}</span> : null}</h2><div class="box">
        {/* Each model a turn may be worked on: its name, the skills chosen for it, and how it stands. */}
        {models.flatMap((m) => {
          const state = modelState(m, t), works = m.skills?.length ? `works ${m.skills.join(", ")}` : null;
          return [
            <div class={`srow model ${state.bad ? "bad" : ""}`}><i class={`dot ${state.dot}`} /><b>{m.model}</b><em>{[m.name, works, state.long].filter(Boolean).join(" · ")}</em>{state.run ? <a class="btn" href={state.run}><span class="button-label">Open run</span></a> : null}</div>,
            <div class="grid4"><Facts rows={[["Provider", m.provider], ["Dialect", m.dialect], ["Endpoint", <code>{m.endpoint}</code>], ["Output cap", `${num(m.output_cap)} tokens`],
              ["Price in", m.prices ? price(m.prices.input) : "none"], ["Price out", m.prices ? price(m.prices.output) : "none"], m.prices && ["Cached in", price(m.prices.cached_input)]]} /></div>,
          ];
        })}
        {unready.map((u) => <div class="srow model bad"><i class="dot failing" /><b>{u.name}</b><em>{[u.skills?.length ? `works ${u.skills.join(", ")}` : null, u.why].filter(Boolean).join(" · ")}</em></div>)}
      </div></section> : null}
      <Notifications />
      <section><h2>Connections<span class="count">{s.connections.length}</span></h2><div class="box">
        {s.connections.map((c) => {
          const who = accountWords(c);
          return <div class="srow conn" key={c.instance}><ConnectorMark name={c.connector} cls="md" />
            <span class="conn-who"><b><ConnectorTitle name={c.connector} /></b><em><code>{who.name}</code>{` · ${who.kind}`}</em></span>
            <span class="cl">{c.scopes?.map((scope) => <i key={scope}>{scope}</i>)}</span>
            {s.workspaces.length > 1 ? <code class="ws">{wsName(c.workspace)}</code> : null}
            {c.selected ? <Chip text="default" cls="ok" /> : null}</div>;
        })}
        {s.connections.length ? null : <div class="srow"><em>None yet: <code>runx connector use</code> connects one</em></div>}
      </div></section>
      <section><h2>Linked clients<span class="count">{s.clients.length}</span></h2><div class="box">
        {s.clients.map((c) => <div class="srow conn"><span class="ri"><Icon name="key" /></span><b>{c.name}<em>{`linked ${when(instant(c.linked_at), t)}`}</em></b><span class="cl"><code title={c.id}>{c.id.length > 16 ? `${c.id.slice(0, 14)}…` : c.id}</code></span>{c.id === here ? <Chip text="this client" cls="ok" /> : null}</div>)}
        {s.clients.length ? null : <div class="srow"><em>None yet: <code>runx link</code> links one</em></div>}
      </div></section>
    </div>
  </section>;
}
