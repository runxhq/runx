/* What runx keeps for the person: their own words and what agents found, by
   where each is kept; or the index as a turn reads it. */
import { useApp, useCore } from "../store/app.js";
import type { MemoryEntry } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Block, Chip, Facts, Seg, Unread } from "../ui/kit.js";
import { LEVEL, PURPOSE, TRUST } from "../ui/labels.js";
import { calendar, instant, stamp, yearDay } from "../ui/time.js";

/** The purposes that make the person's words a standing rule. */
const STANDING = new Set(["mandate", "procedure"]);
/** A handle's parts: `memory:<stream>#<key>@<version>`. */
function handleOf(e: MemoryEntry) {
  const m = /^memory:(.+)#([^#@]+)@(\d+)$/.exec(e.handle);
  return m ? { stream: m[1], key: m[2], version: m[3] } : { stream: "", key: e.handle, version: "" };
}
/** An entry whatever its version: its handle less the version. */
const entryId = (e: MemoryEntry) => e.handle.replace(/@\d+$/, "");
/** Each entry's key as an index shows it: the shortest start, at least 8 characters, no other entry of its stream shares. */
function shortKeys(entries: readonly MemoryEntry[]) {
  const keys = entries.map((e) => ({ handle: e.handle, ...handleOf(e) })).sort((a, b) => a.stream.localeCompare(b.stream) || a.key.localeCompare(b.key));
  const shared = (a?: { stream: string; key: string }, b?: { stream: string; key: string }) => { if (!a || !b || a.stream !== b.stream) return 0; let n = 0; while (n < a.key.length && a.key[n] === b.key[n]) n++; return n; };
  return new Map(keys.map((k, i) => [k.handle, k.key.slice(0, Math.max(8, shared(keys[i - 1], k) + 1, shared(k, keys[i + 1]) + 1))]));
}

/** The index a turn reads, as runx/memory#index writes it with room for every line: one header per stream and purpose,
    the person's standing rules first, oldest first, then their other words and the observations, newest first;
    what's disabled or past its last date left out. */
function MemoryIndex({ entries }: { readonly entries: readonly MemoryEntry[] }) {
  const { now } = useApp(), today = new Date(now.value).toISOString().slice(0, 10);
  const current = entries.filter((e) => !e.disabled && !(e.valid_until && e.valid_until < today));
  const older = (a: MemoryEntry, b: MemoryEntry) => a.kept.localeCompare(b.kept);
  const lines = [
    ...current.filter((e) => e.kind === "said" && STANDING.has(e.purpose)).sort(older),
    ...current.filter((e) => e.kind === "said" && !STANDING.has(e.purpose)).sort((a, b) => older(b, a)),
    ...current.filter((e) => e.kind === "observed").sort((a, b) => older(b, a)),
  ];
  const short = shortKeys(lines), groups = new Map<string, MemoryEntry[]>();
  for (const e of lines) { const id = `${handleOf(e).stream} ${e.purpose}`; groups.set(id, [...(groups.get(id) ?? []), e]); }
  return <pre class="index">{[...groups.values()].map((group) => [
    <b>{`memory:${handleOf(group[0]).stream}`}</b>, <i>{` ${group[0].purpose}`}</i>, "\n",
    group.map((e) => `${short.get(e.handle)}@${handleOf(e).version} ${e.date ?? "undated"}${e.line ? ` ${e.line}` : ""}\n`), "\n"])}</pre>;
}

type View = "list" | "index";
export function Memory() {
  const { ui } = useApp(), { memory, wsName, unread: unreadViews } = useCore();
  if (!memory) return <Unread title="Memory" error={unreadViews.memory} cls="memory" />;
  const all = memory.entries, unread = memory.unread ?? [];
  const placeOf = (e: MemoryEntry) => ({ id: [e.level, e.workspace ?? "", e.name ?? ""].join("/"), level: e.level, name: e.name ?? (e.workspace ? wsName(e.workspace) : undefined) });
  const places = [...new Map([["personal//", { id: "personal//", level: "personal", name: undefined as string | undefined }], ...all.map((e) => [placeOf(e).id, placeOf(e)] as const)]).values()]
    .sort((a, b) => Object.keys(LEVEL).indexOf(a.level) - Object.keys(LEVEL).indexOf(b.level) || (a.name ?? "").localeCompare(b.name ?? ""));
  const level = places.some((p) => p.id === ui.memory.level.value) ? ui.memory.level.value : "all";
  const inLevel = (e: MemoryEntry) => level === "all" || placeOf(e).id === level;
  const entries = all.filter(inLevel), dated = (e: MemoryEntry) => e.date ?? e.kept;
  const groups: [string, MemoryEntry[]][] = [
    ["Standing rules", entries.filter((e) => e.kind === "said" && STANDING.has(e.purpose)).sort((a, b) => dated(a).localeCompare(dated(b)))],
    ["Your words", entries.filter((e) => e.kind === "said" && !STANDING.has(e.purpose)).sort((a, b) => dated(b).localeCompare(dated(a)))],
    ["Observations", entries.filter((e) => e.kind === "observed").sort((a, b) => dated(b).localeCompare(dated(a)))],
  ];
  // With none picked, the first that applies: what a turn reads, never one disabled while another applies.
  const listed = groups.flatMap((g) => g[1]), entry = entries.find((e) => entryId(e) === ui.memory.entry.value) ?? listed.find((e) => !e.disabled) ?? listed[0];
  const short = shortKeys(all), view = ui.memory.view.value as View;
  const pick = (id: string) => { ui.memory.level.value = id; ui.memory.entry.value = null; };
  const chip = (e: MemoryEntry) => (e.disabled ? <Chip text="disabled" /> : e.kind === "said" && e.history ? <Chip text="edited" /> : null);
  const day = (e: { date?: string; kept: string }) => (e.date ? calendar(e.date) : yearDay(instant(e.kept)));
  return <section class="page memory">
    <header class="ph"><h1>Memory</h1><span class="count">{all.length}</span><Seg<View> options={[["list", "Entries"], ["index", "As a turn reads it"]]} value={view} pick={(value) => { ui.memory.view.value = value; }} /></header>
    <div class="mem">
      <nav class="levels">
        <button type="button" class={level === "all" ? "on" : ""} onClick={() => pick("all")}><b>All levels</b><i>{all.length}</i></button>
        {places.map((place) => {
          const here = all.filter((e) => placeOf(e).id === place.id), said = here.filter((e) => e.kind === "said").length, seen = here.length - said;
          return <button type="button" class={level === place.id ? "on" : ""} onClick={() => pick(place.id)}><b>{LEVEL[place.level]}{place.name && <em title={place.name}>{place.name}</em>}</b><i>{here.length}</i>
            <span>{said ? <u class="said" style={{ flex: said }} /> : null}{seen ? <u class="seen" style={{ flex: seen }} /> : null}</span></button>;
        })}
        <div class="key"><span><u class="said" />said, confirmed</span><span><u class="seen" />observed, evidence only</span></div>
      </nav>
      {view === "index" ? <MemoryIndex entries={entries} /> : <div class="entries">
        {groups.map(([label, list]) => (list.length ? <section><h3 class="sh">{label}<b>{list.length}</b></h3>{list.map((e) => <button type="button" class={`entry ${e.kind}${e === entry ? " on" : ""}${e.disabled ? " disabled" : ""}`} onClick={() => { ui.memory.entry.value = entryId(e); ui.picked.value = true; }}>
          <p>{e.line ?? e.text}</p>
          <span><code>{`${short.get(e.handle)}@${handleOf(e).version}`}</code><time>{day(e)}</time><em>{PURPOSE[e.purpose] ?? e.purpose}</em><em>{LEVEL[e.level]}</em>{e.valid_until ? <em>{`until ${calendar(e.valid_until)}`}</em> : null}{chip(e)}</span>
        </button>)}</section> : null))}
        {entries.length ? null : <p class="quiet">{level === "all" ? "Nothing kept yet." : "Nothing kept at this level."}</p>}
        {unread.length ? <section><h3 class="sh bad">Not read<b>{unread.length}</b></h3>{unread.map((u) => <div class="broken"><span class="ri"><Icon name="failing" /></span><span><b><code>{wsName(u.workspace)}</code></b><em>{u.why}</em></span></div>)}</section> : null}
      </div>}
      {entry ? <article class="edetail">
        <div class={`kindline ${entry.kind}`}><button type="button" class="back" aria-label="Back" onClick={() => { ui.picked.value = false; }}><Icon name="arrow" /></button>{entry.kind === "said" ? "You said" : "runx observed"}</div>
        <blockquote class={entry.kind}>{entry.text}</blockquote>
        <Facts rows={[entry.line && ["Index line", entry.line], ["Purpose", PURPOSE[entry.purpose] ?? entry.purpose], ["Trust", TRUST[entry.kind]],
          ["Handle", <code title={entry.handle}>{`memory:${handleOf(entry).stream}#${short.get(entry.handle)}@${handleOf(entry).version}`}</code>], entry.date && ["Date", calendar(entry.date)],
          entry.valid_until && ["Valid until", calendar(entry.valid_until)], [entry.kind === "said" ? "Confirmed" : "Kept", stamp(instant(entry.kept))],
          entry.disabled && ["Disabled", [stamp(instant(entry.disabled.at)), entry.disabled.reason].filter(Boolean).join(" · ")]]} />
        {entry.answers ? <Block label="Answers"><p class="q">{entry.answers.question}</p><p class="dim">{entry.answers.asked_by}</p></Block> : null}
        {entry.sources?.length ? <Block label="Sources"><ul class="plain">{entry.sources.map((source) => <li>{source}</li>)}</ul></Block> : null}
        {entry.history ? <Block label="History"><ol class="hist2"><li class="cur"><code>{`@${entry.version}`}</code><time>{day(entry)}</time><p>{entry.text}</p></li>
          {entry.history.map((old) => <li><code>{`@${old.version}`}</code><time>{day(old)}</time><p>{old.text}</p></li>)}</ol></Block> : null}
      </article> : <article class="edetail none" />}
    </div>
  </section>;
}
