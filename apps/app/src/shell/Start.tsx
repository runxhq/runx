/* Start: the loops a person can hand runx first. Each card is what a skill publishes about the loop it ships: what
   it's called, what it does without being asked, what it brings to the person first, what it needs, and its
   picture. It opens once over a runx that runs no loop of the person's yet. One card stands open and the others
   beside it, each opening in its place; its button is the loop sheet, filled from the skill's own template. Nothing
   about a skill is written here: a runx whose skills publish no card opens nothing. */
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";

import { useApp, useCore } from "../store/app.js";
import type { Skill, StartCard } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Btn } from "../ui/kit.js";
import { SheetClose } from "./Modal.js";

type Offered = { readonly card: StartCard; readonly skill: Skill };

/** The cards this runx can start from: each published card whose skill is here and ships a loop. runx's skills view
    carries no card yet, so only the fixtures hold any. */
function useOffered(): readonly Offered[] {
  const { fixtures } = useApp(), { skills } = useCore();
  return (fixtures?.cards ?? []).flatMap((card) => { const skill = skills?.skills.find((held) => held.calls === card.calls && held.template); return skill ? [{ card, skill }] : []; });
}

export function Start() {
  const { ui } = useApp(), { served, loops } = useCore(), offered = useOffered(), open = ui.sheet.value?.mode === "start", shown = useRef(false);
  // Offered once, when runx is read and runs none of the person's loops: put away, it stays away until the app loads again.
  const offer = served && loops.length === 0 && offered.length > 0;
  useEffect(() => { if (offer && !shown.current && !ui.sheet.peek()) { shown.current = true; ui.sheet.value = { mode: "start" }; } }, [offer]);
  return open && offered.length ? <Sheet offered={offered} close={() => { ui.sheet.value = null; }} /> : null;
}

function Sheet({ offered, close }: { readonly offered: readonly Offered[]; readonly close: () => void }) {
  const { ui } = useApp(), dialog = useRef<HTMLDialogElement>(null), [at, setAt] = useState(0);
  // The sheet itself takes the keyboard as it opens, so the arrows walk its cards at once and no button is lit unasked.
  useLayoutEffect(() => { const opened = dialog.current; opened?.showModal(); opened?.focus(); return () => opened?.close(); }, []);
  const start = (skill: Skill) => { ui.sheet.value = { mode: "new", skill: skill.calls, workspace: skill.workspace }; };
  // A card opened by its press hides the button pressed, so the sheet takes the keyboard back and the arrows go on walking.
  const pick = (i: number) => { setAt(i); dialog.current?.focus(); };
  /** The arrow keys walk the cards, the open one following. */
  const keys = (event: KeyboardEvent) => {
    const step = event.key === "ArrowRight" || event.key === "ArrowDown" ? 1 : event.key === "ArrowLeft" || event.key === "ArrowUp" ? -1 : 0;
    if (!step || (event.target as Element).matches?.("input, textarea")) return;
    event.preventDefault(); setAt((i) => Math.max(0, Math.min(offered.length - 1, i + step)));
  };
  return <dialog ref={dialog} class="start" aria-label="Start a loop" tabIndex={-1} onKeyDown={keys}
    onCancel={(event) => { event.preventDefault(); close(); }} onMouseDown={(event) => { if (event.target === event.currentTarget) close(); }}>
    <div class="st-box">
      <header class="st-head">
        <img src={`${import.meta.env.BASE_URL}runx.svg`} alt="" />
        <div><h1>Hand off the work that keeps coming back to you.</h1><p>Pick one to start. runx works it on a schedule, asks you before anything goes out, and keeps every correction you give it.</p></div>
        <SheetClose onClick={close} />
      </header>
      <ol class="st-cards" style={{ "--at": at, gridTemplateColumns: offered.map((_, i) => (i === at ? "minmax(0, 4.2fr)" : "minmax(0, 1fr)")).join(" ") }}>
        {offered.map(({ card, skill }, i) => {
          const on = i === at;
          return <li key={card.calls} class={`st-card${on ? " on" : ""}`}>
            <img class="st-plate" src={card.image} alt="" />
            <button type="button" class="st-tab" aria-expanded={on} tabIndex={on ? -1 : 0} onClick={() => pick(i)}><b>{card.title}</b><em>{card.promise}</em></button>
            <div class="st-body" inert={!on}>
              <div class="st-what"><h2>{card.title}</h2><p>{card.promise}</p></div>
              <div class="st-does"><h3>On its own</h3><ul>{card.does.map((line) => <li><Icon name="check" />{line}</li>)}</ul></div>
              <div class="st-asks"><h3>Asks you first</h3><p>{card.asks}</p></div>
              <footer><div class="st-needs"><h3>Needs</h3><ul>{card.needs.map((need) => <li>{need}</li>)}</ul></div><Btn cls="go" onClick={() => start(skill)}>{`Start ${card.title.toLowerCase()}`}<Icon name="arrow" /></Btn></footer>
            </div>
          </li>;
        })}
      </ol>
      <footer class="st-foot">
        <ul>
          <li><Icon name="loops" /><b>Works on its own</b><span>Each loop wakes on its schedule and does the legwork.</span></li>
          <li><Icon name="check" /><b>Asks before it acts</b><span>You approve the exact email, post, booking or payment.</span></li>
          <li><Icon name="memory" /><b>Keeps your corrections</b><span>Correct it once. runx proposes the change, and later runs use it.</span></li>
        </ul>
        <Btn onClick={() => { ui.sheet.value = { mode: "new" }; }}>Start from any skill</Btn>
      </footer>
    </div>
  </dialog>;
}
