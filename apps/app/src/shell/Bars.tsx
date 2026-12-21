/* What sits over every screen: the way to runx while it's down, and the last
   command's toast. */
import { useLayoutEffect, useRef } from "preact/hooks";

import { useApp } from "../store/app.js";
import { Icon } from "../ui/icons.js";
import { Btn } from "../ui/kit.js";
import { DOWN } from "../ui/labels.js";
import { when } from "../ui/time.js";

/** The way to runx while it's down: why, since when, and what the person can do. */
export function Down() {
  const { ui, now, linked } = useApp(), link = ui.link.value;
  if (link.ok) return null;
  return <div class="down" role="status"><i class="dot failing" /><b>{DOWN[link.why]}</b><em>{`since ${when(link.since, now.value)}`}</em>
    {(link.why === "unlinked" || link.why === "signed_out") && linked ? <Btn cls="go" onClick={linked.relink}>{linked.signIn ? "Sign in" : "Link again"}</Btn> : <em>showing what it last said</em>}</div>;
}

export function Toast() {
  const { ui } = useApp(), toast = ui.toast.value, box = useRef<HTMLDivElement>(null);
  // A sheet is a dialog, drawn over the page in the browser's top layer: a toast said while one is open is put there
  // too, above it, so what runx did is read as plainly from a sheet as from a screen.
  useLayoutEffect(() => {
    const el = box.current;
    if (!toast || !el?.showPopover) return;
    const shown = el.matches(":popover-open");
    if (shown && !document.querySelector("dialog[open]")) return;
    if (shown) el.hidePopover();
    el.showPopover();
  }, [toast]);
  return <div id="toast" ref={box} popover="manual" class={`${toast ? "on" : ""}${toast?.refused ? " refused" : ""}`} role={toast?.refused ? "alert" : "status"}>
    {toast ? toast.parts.map((part) => <span>{part}</span>) : null}
    {toast?.refused ? <button type="button" class="put" aria-label="Put it away" onClick={() => { ui.toast.value = null; }}><Icon name="cross" /></button> : null}
  </div>;
}
