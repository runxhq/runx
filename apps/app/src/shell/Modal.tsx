import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef } from "preact/hooks";
import { Icon } from "../ui/icons.js";

export function SheetClose({ onClick, disabled }: { readonly onClick: () => void; readonly disabled?: boolean }) {
  return <button type="button" class="sheet-close" aria-label="Close" title="Close (Esc)" disabled={disabled} onClick={onClick}><Icon name="cross" /></button>;
}

export function Modal({ label, close, busy, children, cls }: {
  readonly label: string; readonly close: () => void; readonly busy?: boolean; readonly children: ComponentChildren; readonly cls?: string;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const opened = dialog.current;
    opened?.showModal();
    return () => opened?.close();
  }, []);
  return <dialog ref={dialog} class="pal sheet sheet-dialog" aria-label={label}
    onCancel={(event) => { event.preventDefault(); if (!busy) close(); }}
    onMouseDown={(event) => { if (!busy && event.target === event.currentTarget) close(); }}>
    <div class={`pbox wide ${busy ? "busy" : ""} ${cls ?? ""}`}>{children}</div>
  </dialog>;
}
