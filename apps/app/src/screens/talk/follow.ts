/* How a thread follows its end without taking the reader away from earlier messages.

   - Held at its end, it stays there as the thread grows and as its window changes size: a turn's work landing, its
     answer, the box growing with what's typed.
   - The person scrolling away lets go at the first step, and nothing takes them back but their own scroll to it, what
     they say next, or the button that names the end.
   - A control they press in the thread stays where they pressed it while the thread changes around it, at once or
     later: what it opens, opens under it. If that leaves the thread away from its resting place, they've left it. A
     request they answer goes, and a thread still held is at rest again.

   The thread is the scroller's first child. */
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";

/** How near its resting place a thread the person is scrolling towards counts as there, in pixels. */
const NEAR = 24;
/** What a press can hold in place: a control, never the words around it. */
const CONTROL = "button, a, input, textarea, select, summary, [contenteditable]";

type Stood = { readonly top: number; readonly height: number; readonly client: number };

const end = (el: HTMLElement) => Math.max(0, el.scrollHeight - el.clientHeight);

/** Follow the end of the selected thread until the reader moves away. */
export function useFollow(workspace: string) {
  const scroll = useRef<HTMLDivElement>(null), held = useRef(true), stood = useRef<Stood>({ top: 0, height: 0, client: 0 });
  /** What the person pressed, and where it was on the screen when they did. */
  const pressed = useRef<{ readonly el: Element; readonly top: number } | null>(null);
  const [below, setBelow] = useState(false), [left, setLeft] = useState(false);

  /** Keeps how the thread stands, to tell the person's scroll from the thread's own changes, and says what shows. */
  const note = (el: HTMLElement) => {
    stood.current = { top: el.scrollTop, height: el.scrollHeight, client: el.clientHeight };
    setBelow(el.scrollHeight - el.scrollTop - el.clientHeight > NEAR);
    setLeft(!held.current);
  };
  /** After the thread (`grew`) or its window changed size. A thread that changed around what the person pressed
      keeps that where it was, and is held from then only if that left it at rest. Otherwise a thread held at rest
      is put there: its window changing never lets go of it. */
  const settle = (grew: boolean) => {
    const el = scroll.current;
    if (!el) return;
    if (pressed.current && !pressed.current.el.getClientRects().length) pressed.current = null;
    const kept = pressed.current;
    if (kept && grew) {
      el.scrollTop += kept.el.getBoundingClientRect().top - kept.top;
      held.current = end(el) - el.scrollTop <= 1;
    } else if (held.current) el.scrollTop = end(el);
    // Wherever that left what they pressed is where it's kept from now.
    if (kept) pressed.current = { el: kept.el, top: kept.el.getBoundingClientRect().top };
    note(el);
  };
  const toEnd = () => {
    pressed.current = null;
    held.current = true;
    const el = scroll.current;
    if (!el) return;
    el.scrollTop = end(el);
    note(el);
  };

  useLayoutEffect(toEnd, [workspace]);
  // The scroller and its thread are watched for as long as each is drawn: a thread that's drawn later, or anew, is
  // watched from then.
  const watched = useRef<{ readonly el: Element; readonly thread: Element | null; readonly sized: ResizeObserver } | null>(null);
  useEffect(() => {
    const el = scroll.current, thread = el?.firstElementChild ?? null, had = watched.current;
    if (had?.el === el && had?.thread === thread) return;
    had?.sized.disconnect();
    watched.current = null;
    if (!el) return;
    const sized = new ResizeObserver((entries) => settle(entries.some((entry) => entry.target !== el)));
    sized.observe(el);
    if (thread) sized.observe(thread);
    watched.current = { el, thread, sized };
  });
  useEffect(() => () => watched.current?.sized.disconnect(), []);

  return {
    scroll, below, left, toEnd,
    /** With the same content and viewport size, a position change is a scroll by the reader. */
    onScroll: () => {
      const el = scroll.current;
      if (!el) return;
      const was = stood.current;
      if (el.scrollTop !== was.top && el.scrollHeight === was.height && el.clientHeight === was.client) {
        held.current = end(el) - el.scrollTop <= 1;
        pressed.current = null;
      }
      note(el);
    },
    /** A control pressed in the thread is held where it was pressed. */
    onClickCapture: (event: MouseEvent) => {
      const control = event.target instanceof Element ? event.target.closest(CONTROL) : null;
      if (control && scroll.current?.contains(control)) pressed.current = { el: control, top: control.getBoundingClientRect().top };
    },
    /** Page Up and Page Down move the thread from wherever the person types. */
    onKeyDown: (event: KeyboardEvent) => {
      const el = scroll.current;
      if (!el || event.defaultPrevented || (event.key !== "PageUp" && event.key !== "PageDown")) return;
      event.preventDefault();
      el.scrollTop += (event.key === "PageUp" ? -1 : 1) * Math.max(80, el.clientHeight - 80);
    },
  };
}
