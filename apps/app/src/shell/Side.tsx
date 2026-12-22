/* The sidebar: runx's name, with light or dark beside it; the screens, with
   what each holds; every loop, with what it asks of the person or when it
   wakes next; and how runx and its model stand, said in a word when the way
   to runx is down, over the way to talk to runx. */
import { useState } from "preact/hooks";

import { useApp, useCore, type Loop } from "../store/app.js";
import { toggleTheme } from "../store/ui.js";
import { modelState } from "../screens/Settings.js";
import { waitingIn } from "../screens/Loops.js";
import { asked } from "../screens/today/requests.js";
import { Icon } from "../ui/icons.js";
import { StateDot } from "../ui/kit.js";
import { DOWN_SHORT, TALK } from "../ui/labels.js";
import { loopHref } from "../ui/runs.js";
import { clock, dayLabel, instant, soon, when } from "../ui/time.js";

export function Side({ at }: { readonly at: string }) {
  const { ui, now } = useApp(), { today, loops, loopsDocs, skills, memory, settings: s, served, wsName } = useCore(), link = ui.link.value, t = now.value;
  // Each workspace's loops under its name when runx serves more than one; one with no loop running stays folded until
  // opened, so a kept copy of a workspace never reads as every loop twice.
  const [opened, setOpened] = useState<Readonly<Record<string, boolean>>>({});
  // Whether a conversation's turn is at work now, or waits on the person: said quietly on the way to it from every other
  // screen, as a loop at work says it, since the conversation shows the turn itself as it goes.
  const turns = (loopsDocs ?? []).map((doc) => doc.conversation);
  const talking = at === "talk" ? "" : turns.some((turn) => turn.waiting > 0) ? "you" : turns.some((turn) => turn.live?.waits_on === "nothing") ? "live" : "";
  const views = skills?.skills.filter((skill) => skill.view && skill.workspace).length;
  const nav: [string, string, number | undefined, string?][] = [["today", "Today", today && asked(today), "you"], ["views", "Views", views], ["loops", "Loops", served ? loops.length : undefined], ["skills", "Skills", skills?.skills.length], ["memory", "Memory", memory?.entries.length], ["settings", "Settings", undefined]];
  const route = ui.route.value, model = s?.models?.find((m) => m.name === "default"), state = model && modelState(model, t);
  const spaces = [...new Set(loops.map((loop) => loop.workspace))];
  const row = (loop: Loop) => <a href={loopHref(loop.workspace, loop.name)} class={route.name === "loop" && route.workspace === loop.workspace && route.id === loop.name ? "on" : ""}>
    <StateDot loop={loop} /><span>{loop.name}</span>{waitingIn(loop) ? <i class="you">{waitingIn(loop)}</i> : loop.next_wake ? <em title={when(instant(loop.next_wake), t)}>{soon(instant(loop.next_wake), t)}</em> : null}
  </a>;
  return <aside class="side">
    <div class="shead">
      <a class="brand" href="#today"><img src={`${import.meta.env.BASE_URL}runx.svg`} alt="" />runx</a>
      <button type="button" title="Light or dark (T)" aria-label="Light or dark" onClick={() => toggleTheme(ui)}><Icon name="moon" /></button>
    </div>
    <nav>{nav.map(([id, label, n, cls]) => <a href={`#${id}`} class={at === id ? "on" : ""}><Icon name={id} />{label}{n ? <i class={cls}>{n}</i> : null}</a>)}
      <a href="#talk" class={`phone${at === "talk" ? " on" : ""}`}><Icon name="command" />Talk{talking ? <i class={`dot ${talking}`} /> : null}</a></nav>
    <div class="sl"><span>Loops</span><button type="button" title="New loop" onClick={() => { ui.sheet.value = { mode: "new" }; }}><Icon name="plus" /></button></div>
    <div class="sloops">{spaces.length < 2 ? loops.map(row) : spaces.map((space) => {
      const held = loops.filter((loop) => loop.workspace === space);
      const open = opened[space] ?? (held.some((loop) => loop.state === "running" || loop.live) || (route.name === "loop" && route.workspace === space));
      return <>
        <button type="button" class="sws" aria-expanded={open} onClick={() => setOpened({ ...opened, [space]: !open })}><span>{wsName(space)}</span>{open ? null : <em>{held.length}</em>}</button>
        {open ? held.map(row) : null}
      </>;
    })}</div>
    <div class="sfoot">
      <a class={`stat ${link.ok ? "" : "bad"}`} href="#settings"><i class={`dot ${!link.ok ? "failing" : s?.runx.on ? "ok" : "stopped"}`} /><span>{s ? `runx ${s.runx.version}` : "runx"}</span><em>{!link.ok ? DOWN_SHORT[link.why] : s?.runx.sim ? `sim · ${dayLabel(instant(s.runx.sim.at))} ${clock(instant(s.runx.sim.at))}` : s?.runx.port ? `:${s.runx.port}` : ""}</em></a>
      {model && state && <a class={`stat ${state.bad ? "bad" : ""}`} href={state.run ?? "#settings"}><i class={`dot ${state.dot}`} /><span>{model.model}</span><em>{state.short}</em></a>}
      <a class={`cmd${at === "talk" ? " on" : ""}`} href="#talk" title={talking === "live" ? "runx is answering" : talking ? "runx waits on you" : undefined}><Icon name="command" /><span class="button-label">{TALK}</span>{talking ? <i class={`dot ${talking}`} /> : null}<kbd>⌘K</kbd></a>
    </div>
  </aside>;
}
