import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef } from "preact/hooks";
import { Icon } from "../ui/icons.js";

export function SheetClose({ onClick, disabled }: { readonly onClick: () => void; readonly disabled?: boolean }) {
  return <button type="button" class="sheet-close" aria-label="Close" title="Close (Esc)" disabled={disabled} onClick={onClick}><Icon name="cross" /></button>;
}

/** Every sheet's head: what it does, in a word or two, with what it acts on beside it in code, and the way out. */
export function SheetHead({ title, code, tile, after, close, busy }: {
  readonly title: string; readonly code?: string; readonly tile?: ComponentChildren; readonly after?: ComponentChildren;
  readonly close: () => void; readonly busy?: boolean;
}) {
  return <div class="pin">{tile}<b class="ttl">{title}</b>{code !== undefined ? <code>{code}</code> : <span class="pin-gap" />}{after}<SheetClose onClick={close} disabled={busy} /></div>;
}

/** Every sheet's foot: a way to throw the sheet's work away on the left, what it says in the middle, and its acts on
    the right, the one that finishes last. */
export function SheetFoot({ aside, said, alert, children }: {
  readonly aside?: ComponentChildren; readonly said?: ComponentChildren; readonly alert?: boolean; readonly children?: ComponentChildren;
}) {
  return <footer class="shfoot">{aside}<span class={`said${alert ? "" : " note"}`} role={said ? (alert ? "alert" : "status") : undefined}>{said}</span>{children}</footer>;
}

export function Modal({ label, close, busy, children, cls }: {
  readonly label: string; readonly close: () => void; readonly busy?: boolean; readonly children: ComponentChildren; readonly cls?: string;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const opened = dialog.current;
    opened?.showModal();
    // The sheet itself takes the keyboard as it opens, unless a field asks for it: no button is lit unasked.
    if (!opened?.querySelector("[autofocus]")) opened?.focus();
    return () => opened?.close();
  }, []);
  return <dialog ref={dialog} class="pal sheet sheet-dialog" aria-label={label} tabIndex={-1}
    onCancel={(event) => { event.preventDefault(); if (!busy) close(); }}
    onMouseDown={(event) => { if (!busy && event.target === event.currentTarget) close(); }}>
    <div class={`pbox wide ${busy ? "busy" : ""} ${cls ?? ""}`}>{children}</div>
  </dialog>;
}
