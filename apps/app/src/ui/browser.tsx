/* A run's browser tab, live (control.md §12): the view read in a loop, each read the tab's next repaint, and the
   person's pointer, wheel and keys given back to it. It draws nothing while the run has no browser open. Whatever
   they do in it is their own browsing; the run's next step takes the tab back. */
import { useEffect, useRef, useState } from "preact/hooks";

import { useApp } from "../store/app.js";
import type { BrowserEvent, BrowserKey } from "../runx/source.js";
import { uri, type BrowserView } from "../runx/views.js";

type Tab = NonNullable<BrowserView["tab"]>;
const KEYS: ReadonlySet<string> = new Set<BrowserKey>(["Enter", "Backspace", "Tab", "Escape", "Delete", "ArrowLeft", "ArrowUp", "ArrowRight", "ArrowDown"]);

export function LiveTab({ workspace, run }: { readonly workspace: string; readonly run: string }) {
  const { source } = useApp();
  const [tab, setTab] = useState<Tab | null>(null);
  const image = useRef("");
  const screen = useRef<HTMLImageElement>(null);

  useEffect(() => {
    let stopped = false;
    void (async () => {
      for (let after = 0; !stopped;) {
        const [view] = await source.read<BrowserView>(uri.browser(workspace, run, after)).catch(() => []);
        if (stopped) return;
        if (!view?.live || !view.tab) return setTab(null);
        if (view.tab.image) image.current = view.tab.image;
        after = view.tab.frame;
        setTab(view.tab);
      }
    })();
    return () => { stopped = true; };
  }, [source, workspace, run]);

  // One input at a time, in order, so a drag arrives as it was made; a move waits for the last to land.
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  const moving = useRef(false), pressed = useRef(false);
  const give = (event: BrowserEvent) => (queue.current = queue.current
    .then(() => source.call("browser_input", { workspace, run, event }))
    .catch(() => undefined));
  const at = (event: { clientX: number; clientY: number }) => {
    const box = screen.current!.getBoundingClientRect();
    return { x: (event.clientX - box.left) / box.width, y: (event.clientY - box.top) / box.height };
  };

  if (!tab || !image.current) return null;
  return <figure class="live-tab" aria-label="The run's browser">
    <figcaption><span>{tab.title || tab.url}</span><em>{tab.url}</em></figcaption>
    <img ref={screen} tabIndex={0} alt={`The page at ${tab.url}`} src={`data:image/jpeg;base64,${image.current}`}
      draggable={false}
      onPointerDown={(event) => { screen.current!.focus(); screen.current!.setPointerCapture(event.pointerId); pressed.current = true; void give({ type: "down", ...at(event) }); }}
      onPointerMove={(event) => {
        if (!pressed.current || moving.current) return;
        moving.current = true;
        void give({ type: "move", ...at(event) }).then(() => { moving.current = false; });
      }}
      onPointerUp={(event) => { if (!pressed.current) return; pressed.current = false; void give({ type: "up", ...at(event) }); }}
      onWheel={(event) => { event.preventDefault(); void give({ type: "wheel", ...at(event), dx: event.deltaX, dy: event.deltaY }); }}
      onKeyDown={(event) => {
        if (event.metaKey || event.ctrlKey) return;
        if (event.key.length === 1) { event.preventDefault(); void give({ type: "text", text: event.key }); }
        else if (KEYS.has(event.key)) { event.preventDefault(); void give({ type: "key", key: event.key as BrowserKey }); }
      }} />
  </figure>;
}
