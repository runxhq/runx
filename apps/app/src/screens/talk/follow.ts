/* How a thread keeps its newest turn in sight, and never moves under the person.

   It rests where the newest turn reads from its start: at its end while that turn fits the window, and with the turn's
   first line at the top once it's taller, the rest a scroll away. So a long answer is met at its first line, and the
   line that says where a turn stands stays in sight however much work lists under it.

   - Held at rest, it stays there as the thread grows and as its window changes size: a turn's work landing, its
     answer, the box growing with what's typed.
   - The person scrolling away lets go at the first step, and nothing takes them back but their own scroll to it, what
     they say next, or the button that names the end.
   - A control they press in the thread stays where they pressed it while the thread changes around it, at once or
     later: what it opens, opens under it. If that leaves the thread away from its resting place, they've left it. A
     request they answer goes, and a thread still held is at rest again.

   The thread is whatever the scroller's first child is, and its newest turn that child's last. */
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";

/** How near its resting place a thread the person is scrolling towards counts as there, in pixels. */
const NEAR = 24;
/** The room over the newest turn when its start is held at the top. */
const OVER = 14;
/** What a press can hold in place: a control, never the words around it. */
const CONTROL = "button, a, input, textarea, select, summary, [contenteditable]";

type Stood = { readonly top: number; readonly height: number; readonly client: number };

/** Where the thread rests: its end, or its newest turn's start where that's higher. */
function rest(el: HTMLElement): number {
  const end = el.scrollHeight - el.clientHeight, newest = el.firstElementChild?.lastElementChild;
  if (!newest) return Math.max(0, end);
  const start = newest.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop - OVER;
  return Math.max(0, Math.min(end, start));
}

/** The scroller's ref and handlers, whether the thread's end is out of sight (`below`), whether the person has left
    its resting place (`left`), and the way to its end. `said` is what changes when the person says something or the
    thread becomes another's: each takes the thread to rest. */
export function useFollow(said: readonly unknown[]) {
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
      held.current = Math.abs(el.scrollTop - rest(el)) <= NEAR;
    } else if (held.current) el.scrollTop = rest(el);
    // Wherever that left what they pressed is where it's kept from now.
    if (kept) pressed.current = { el: kept.el, top: kept.el.getBoundingClientRect().top };
    note(el);
  };
  const go = (to: (el: HTMLElement) => number) => {
    const el = scroll.current;
    if (!el) return;
    pressed.current = null;
    el.scrollTop = to(el);
    held.current = Math.abs(el.scrollTop - rest(el)) <= NEAR;
    note(el);
  };

  useLayoutEffect(() => go(rest), said);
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
    scroll, below, left,
    /** To the thread's very end. */
    toEnd: () => go((el) => el.scrollHeight - el.clientHeight),
    /** The thread moved. Under a window and a thread the same size, the person moved it: going from its resting place
        lets go at the first step, and coming to it holds once near. Any other move is the thread's own. */
    onScroll: () => {
      const el = scroll.current;
      if (!el) return;
      const was = stood.current;
      if (el.scrollTop !== was.top && el.scrollHeight === was.height && el.clientHeight === was.client) {
        const at = rest(el), off = Math.abs(el.scrollTop - at);
        held.current = off < Math.abs(was.top - at) ? off <= NEAR : off <= 1;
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
