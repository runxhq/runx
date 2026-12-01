/* Round 9's small drawings, as components: each draws what it's given. */
import type { ComponentChildren } from "preact";
import { toChildArray } from "preact";
import { useState } from "preact/hooks";

import type { LoopSummary } from "../runx/views.js";

/** A small seeded random, so a name's hue is the same everywhere. */
export function prng(text: string) {
  let a = 2166136261;
  for (const c of text) a = Math.imul(a ^ c.charCodeAt(0), 16777619);
  return () => { a = (a + 0x6d2b79f5) | 0; let t = Math.imul(a ^ (a >>> 15), 1 | a); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}

/** A skill's tile: its own mark, drawn as an image so nothing in it can run, else its initials on its hue. */
export function Tile({ name, mark, src, cls = "" }: { readonly name: string; readonly mark?: string; readonly src?: string; readonly cls?: string }) {
  const [failed, setFailed] = useState<string>();
  const image = mark ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(mark)}` : src;
  if (image && failed !== image) return <img class={`tile ${cls}`} src={image} alt="" referrerpolicy="no-referrer" onError={() => setFailed(image)} />;
  const parts = name.split("-");
  // Its initials stand in for a mark: a drawing, never read out before the name they come from.
  return <span class={`tile ${cls}`} aria-hidden="true" style={{ "--hue": Math.floor(prng(name)() * 24) * 15 }}>{(parts[0][0] + (parts[1]?.[0] ?? parts[0][1] ?? "")).toLowerCase()}</span>;
}

export const Chip = ({ text, cls = "" }: { readonly text: string; readonly cls?: string }) => <span class={`chip ${cls}`}><span class="button-label">{text}</span></span>;

/** A row of Facts: a label, its value, and the value's class; a falsy row is left out. A value in pieces, as runx's
    words with their marks are, reads as one line. */
export type Fact = readonly [ComponentChildren, ComponentChildren, string?] | false | null | undefined | "" | 0;
export function Facts({ rows }: { readonly rows: readonly Fact[] }) {
  return <dl class="facts">{rows.filter((row): row is Exclude<Fact, false | null | undefined | "" | 0> => !!row).map(([label, value, cls]) => [<dt>{label}</dt>, <dd class={cls}>{Array.isArray(value) ? <span>{value}</span> : value}</dd>])}</dl>;
}

export const Block = ({ label, children }: { readonly label: ComponentChildren; readonly children?: ComponentChildren }) => <section class="blk"><h3>{label}</h3>{children}</section>;

/** A button, or with `href` a link drawn as one: what goes somewhere is a link, so it opens in a new tab as any link
    does and what it leads to is read the moment the pointer is on it. */
export function Btn({ children, onClick, href, cls = "", kbd, title, disabled, type = "button" }: { readonly children: ComponentChildren; readonly onClick?: () => void; readonly href?: string; readonly cls?: string; readonly kbd?: string; readonly title?: string; readonly disabled?: boolean; readonly type?: "button" | "submit" }) {
  const inside = [toChildArray(children).map((child, index) => typeof child === "string" || typeof child === "number" ? <span class="button-label" key={index}>{child}</span> : child), kbd && <kbd>{kbd}</kbd>];
  if (href) return <a class={`btn ${cls}`} href={href} title={title}>{inside}</a>;
  return <button type={type} class={`btn ${cls}`} title={title} disabled={disabled} onClick={onClick}>{inside}</button>;
}

/** A button that asks once before it acts: the first press says what it will do, the second does it. A refusal
    stays under it, in runx's words, until the person tries again or keeps the thing. */
export function Confirm({ label, ask, says, act }: { readonly label: ComponentChildren; readonly ask: string; readonly says?: string; readonly act: () => Promise<unknown> }) {
  const [asking, setAsking] = useState(false), [busy, setBusy] = useState(false), [refused, setRefused] = useState<string | null>(null);
  if (!asking) return <Btn onClick={() => setAsking(true)}>{label}</Btn>;
  const go = async () => {
    setBusy(true); setRefused(null);
    try { await act(); setAsking(false); } catch (error) { setRefused(error instanceof Error ? error.message : String(error)); } finally { setBusy(false); }
  };
  return <span class="confirm2">
    <Btn cls="bad" disabled={busy} onClick={() => void go()}>{ask}</Btn><Btn onClick={() => { setAsking(false); setRefused(null); }}>Keep it</Btn>
    {refused ? <em class="ferr" role="alert">{refused}</em> : says ? <em>{says}</em> : null}
  </span>;
}

/** Choices side by side, one on; each may carry a count. */
/** A switch the person flips. */
export const Toggle = ({ on, onClick, disabled, label }: { readonly on: boolean; readonly onClick: () => void; readonly disabled?: boolean; readonly label: string }) =>
  <button type="button" class={`toggle ${on ? "on" : ""}`} role="switch" aria-checked={on} aria-label={label} disabled={disabled} onClick={onClick}><i /></button>;

export function Seg<T extends string | number>({ options, value, pick }: { readonly options: readonly (readonly [T, string, number?])[]; readonly value: T; readonly pick: (id: T) => void }) {
  return <div class="seg" role="tablist">{options.map(([id, label, n]) => <button type="button" role="tab" aria-selected={id === value} class={id === value ? "on" : ""} onClick={() => pick(id)}><span class="button-label">{label}</span>{n != null && <i>{n}</i>}</button>)}</div>;
}

/** A loop's state as a dot: live while it runs and waits on nothing. */
export const StateDot = ({ loop }: { readonly loop?: LoopSummary }) => <i class={`dot ${loop ? (loop.live && loop.live.waits_on === "nothing" ? "live" : loop.state) : ""}`} />;

/** A screen whose view couldn't be read and has nothing kept: its title, and runx's words for why. */
export const Unread = ({ title, error, cls = "" }: { readonly title: string; readonly error?: string; readonly cls?: string }) =>
  <section class={`page ${cls}`}><header class="ph"><h1>{title}</h1></header>{error ? <p class="unread">{error}</p> : null}</section>;

/** Where words will be once they're read: a quiet bar of about their width, so nothing moves when they come. */
export const Reading = ({ w = "8em", cls = "" }: { readonly w?: string; readonly cls?: string }) => <i class={`reading ${cls}`} style={w ? { width: w } : undefined} aria-hidden="true" />;
