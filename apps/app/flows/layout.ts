/* What a person sees go wrong in a layout, read from the page as it's drawn: words or controls run past the screen's
   edge, a panel that scrolls sideways, words drawn over words. Each returns what it found, in words. */
import type { Page } from "@playwright/test";

/** What straddles the screen's right edge, part on it and part past it, outside anything that scrolls sideways: words or
    controls a person can't reach. Off-screen things, wholly past the edge, are a drawer's or a sheet's at rest. */
export function pastTheEdge(page: Page) {
  return page.evaluate(() => {
    const scrolls = (el: Element) => { for (let at = el.parentElement; at; at = at.parentElement) { const x = getComputedStyle(at).overflowX; if (x === "auto" || x === "scroll") return true; } return false; };
    return [...document.body.querySelectorAll("*")].flatMap((el) => {
      const box = el.getBoundingClientRect(), style = getComputedStyle(el);
      if (!box.width || !box.height || style.visibility === "hidden" || style.opacity === "0" || el.closest("#toast, #tip")) return [];
      if (box.left >= innerWidth || box.right <= innerWidth + 1 || scrolls(el)) return [];
      return [`${el.tagName.toLowerCase()}.${String(el.className).replace(/\s+/g, ".")} "${(el.textContent ?? "").trim().slice(0, 40)}" ends at ${Math.round(box.right)} of ${innerWidth}`];
    });
  });
}

/** Words drawn over other words: two runs of text whose boxes cross, outside what floats over the page on purpose (a
    bar fixed to the screen, a sticky heading, a toast or tip) and outside the chart, whose marker of now crosses its
    hours by design. */
export function overlapping(page: Page) {
  return page.evaluate(() => {
    // Words are compared within the layer they're drawn in: the page, or what floats over it (a fixed panel or bar, a
    // sticky heading), each its own. What floats over other words on purpose, and the chart, aren't compared.
    // What a closed disclosure folds isn't drawn, though the browser still lays it out: only its summary shows.
    const folded = (el: Element) => { const shut = el.closest("details:not([open])"); return !!shut && !shut.querySelector(":scope > summary")?.contains(el); };
    const skipped = (el: Element) => !!el.closest(".tl, #toast, #tip") || folded(el);
    const layer = (el: Element | null): Element | null => { for (let at = el; at; at = at.parentElement) { const p = getComputedStyle(at).position; if (p === "fixed" || p === "sticky") return at; } return null; };
    const words: { box: DOMRect; text: string; el: Element; layer: Element | null }[] = [];
    const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    for (let node = walk.nextNode(); node; node = walk.nextNode()) {
      const text = node.textContent?.trim(), el = node.parentElement;
      if (!text || !el || skipped(el)) continue;
      const style = getComputedStyle(el);
      if (style.visibility === "hidden" || style.opacity === "0") continue;
      // What a run of text shows: its box cut by each box above it that clips, as an ellipsis or a list that scrolls
      // does. The page itself scrolls without hiding: what's below the screen is drawn where it is.
      let clip = new DOMRect(-1e6, -1e6, 2e6, 2e6);
      for (let at: Element | null = el; at && at !== document.body && at !== document.documentElement; at = at.parentElement) {
        const o = getComputedStyle(at);
        if (o.overflowX !== "visible" || o.overflowY !== "visible") { const c = at.getBoundingClientRect(), l = Math.max(clip.left, c.left), t = Math.max(clip.top, c.top); clip = new DOMRect(l, t, Math.min(clip.right, c.right) - l, Math.min(clip.bottom, c.bottom) - t); }
      }
      const range = document.createRange(); range.selectNodeContents(node);
      for (const raw of range.getClientRects()) {
        const l = Math.max(raw.left, clip.left), t = Math.max(raw.top, clip.top), box = new DOMRect(l, t, Math.min(raw.right, clip.right) - l, Math.min(raw.bottom, clip.bottom) - t);
        if (box.width > 1 && box.height > 1) words.push({ box, text, el, layer: layer(el) });
      }
    }
    const crossed: string[] = [];
    for (let i = 0; i < words.length; i++) for (let j = i + 1; j < words.length; j++) {
      const a = words[i], b = words[j];
      if (a.el === b.el || a.layer !== b.layer) continue;
      const w = Math.min(a.box.right, b.box.right) - Math.max(a.box.left, b.box.left), h = Math.min(a.box.bottom, b.box.bottom) - Math.max(a.box.top, b.box.top);
      if (w > 2 && h > 3) crossed.push(`"${a.text.slice(0, 30)}" over "${b.text.slice(0, 30)}"`);
    }
    return crossed;
  });
}

/** What scrolls sideways with something out of sight, past what's drawn to be swiped: a strip of skills, the chart, a
    diff, a table or a listing kept as it was written. A panel or a list that scrolls sideways hides words. */
const SWIPED = ".mlist, .tl, .chart, pre, table, .res, .code, .file, .ln";
export function sideways(page: Page) {
  return page.evaluate((swiped) => [...document.body.querySelectorAll("*")].flatMap((el) => {
    const x = getComputedStyle(el).overflowX;
    if ((x !== "auto" && x !== "scroll") || !el.clientWidth || el.scrollWidth <= el.clientWidth + 1 || el.matches(swiped)) return [];
    return [`${el.tagName.toLowerCase()}.${String(el.className).replace(/\s+/g, ".")} holds ${el.scrollWidth} in ${el.clientWidth}`];
  }), SWIPED);
}
