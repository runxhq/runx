/* What a run or a call returned, as a person reads it. runx records a result as its skill returned it, any JSON at
   all, in the order its method lists it, so it's drawn by its shape and its order alone, never by its skill: a list
   as a section of rows that open, an item as its facts, its words and what it refers to, and a change as its diff.
   Nothing is left out: every field keeps its name, one that holds nothing is named in a line, and the exact JSON is
   the page's to download. */
import { createContext, type ComponentChildren } from "preact";
import { useContext, useState } from "preact/hooks";

import { useApp, useCore } from "../store/app.js";
import { ChangeCard, diffLines, useShown } from "./change.js";
import { Icon } from "./icons.js";
import { inline, Said } from "./inline.js";
import { Facts, type Fact } from "./kit.js";
import { addressHref, loopHref } from "./runs.js";
import { instant, when } from "./time.js";

type Rec = Readonly<Record<string, unknown>>;
type Scalar = string | number | boolean | null;

const isRec = (value: unknown): value is Rec => !!value && typeof value === "object" && !Array.isArray(value);
const isScalar = (value: unknown): value is Scalar => value === null || typeof value !== "object";
/** A value that holds nothing: nothing recorded, no text, no items, no fields. */
const holdsNothing = (value: unknown): boolean => value == null || value === "" || (Array.isArray(value) ? value.length === 0 : isRec(value) && Object.keys(value).length === 0);
/** Words a person reads, as against a name, an id, a path or a digest: text with a space in it, or long text in a
    script that writes none. It decides how a text is set, as words or as code, never which text is read first. */
export const isWords = (value: unknown): boolean => typeof value === "string" && (/\s/.test(value.trim()) || (value.length > 32 && /[^\x21-\x7e]/.test(value)));
const isMoment = (value: string) => /^\d{4}-\d\d-\d\dT\d\d:\d\d(?::\d\d(?:\.\d+)?)?(?:Z|[+-]\d\d:?\d\d)$/.test(value) && !Number.isNaN(Date.parse(value));
const isDigest = (value: string) => /^sha256:[0-9a-f]{64}$/.test(value);
/** A list of plain values: names, ids, lines of words. */
const isList = (value: unknown): value is readonly Scalar[] => Array.isArray(value) && value.length > 0 && value.every(isScalar);
/** An item with nothing inside it to open: plain values and lists of them. */
const isFlat = (rec: Rec) => Object.values(rec).every((value) => isScalar(value) || holdsNothing(value) || isList(value));
/** An item's fields that hold something, in the order recorded. */
const held = (rec: Rec) => Object.entries(rec).filter(([, field]) => !holdsNothing(field));

/** A field's name as a label: a name written in snake or kebab case reads as its words; any other is left as it is. */
export function labelOf(key: string) {
  return /^[A-Za-z0-9]+(?:[_-][A-Za-z0-9]+)*$/.test(key) ? key.replace(/[_-]/g, " ").replace(/^./, (first) => first.toUpperCase()) : key;
}

/** What a change is, as runx's content says one: files, each by its path, with its diff or none, and at least one
    with its diff. Anything else under `files` is an item's list like any other. */
type Changed = Rec & { readonly path: string; readonly diff?: string | null };
function changeOf(rec: Rec): readonly Changed[] | null {
  const files = Object.hasOwn(rec, "files") ? rec.files : undefined;
  if (!Array.isArray(files) || !files.length || !files.every((file) => isRec(file) && typeof file.path === "string" && (file.diff == null || typeof file.diff === "string"))) return null;
  return files.some((file) => typeof (file as Rec).diff === "string") ? (files as readonly Changed[]) : null;
}

/** Rows that read as a table: a few items of the same few plain fields, none a paragraph. */
const TABLE_COLUMNS = 6, TABLE_CELL = 80;
export function tableOf(items: readonly (readonly [string | null, unknown])[]): { readonly keyed: boolean; readonly columns: readonly string[]; readonly rows: readonly (readonly [string | null, Rec])[] } | null {
  if (items.length < 2 || !items.every(([, item]) => isRec(item) && Object.values(item).every((value) => isScalar(value) && !(typeof value === "string" && value.length > TABLE_CELL)))) return null;
  const columns = [...new Set(items.flatMap(([, item]) => Object.keys(item as Rec)))];
  if (!columns.length || columns.length > TABLE_COLUMNS) return null;
  return { keyed: items.some(([key]) => key !== null), columns, rows: items as readonly (readonly [string | null, Rec])[] };
}

/** What a closed row says of its item, by the rule runx's own line of a result follows (`in_words`): its fields in the
    order recorded, each under its name, a text, a number or a yes or no as it is and a list by how many it holds,
    with what it holds left to be opened. A row has room for more than a line, so after an item's own fields come
    those of each item it holds directly, never deeper. No field is put before another for what it holds: the order
    is the result's own. `diff` is what a change adds and takes, where the item is one or holds one directly. */
export type Says = readonly [name: string, value: Scalar | { readonly count: number }];
export type Glance = { readonly diff?: { readonly add: number; readonly del: number }; readonly says: readonly Says[] };
export function glanceOf(value: unknown): Glance {
  if (isScalar(value)) return { says: holdsNothing(value) ? [] : [["", value]] };
  if (Array.isArray(value)) return { says: [["", { count: value.length }]] };
  const item = value as Rec, near = [item, ...Object.values(item).filter(isRec)];
  const says = near.flatMap((one) => held(one).flatMap(([key, field]): Says[] => (isScalar(field) ? [[key, field]] : Array.isArray(field) ? [[key, { count: field.length }]] : [])));
  const files = near.map(changeOf).find((change) => change);
  if (!files) return { says };
  const counts = files.map((file) => diffLines(file.diff ?? ""));
  return { diff: { add: counts.reduce((n, c) => n + c.add, 0), del: counts.reduce((n, c) => n + c.del, 0) }, says };
}

/** How many a part holds, where it's a list. */
const countOf = (value: unknown) => (Array.isArray(value) ? value.length : null);

/** What's read, and how it's set. What a run returned is read: its words are runx's and its skills', whose `code`,
    **bold**, paragraphs and lists are drawn, a field's name reads as a label, a moment as its time and a digest by
    its start, and what holds nothing is named in a line. What a call returned, and what an approval binds, is set as
    it came: a file's lines or a command's output as often as words, so every name and value is exactly as recorded,
    an empty one as what it is. `workspace` is where its addresses lead; with none, nothing in it is a link. */
type Reading = { readonly workspace: string; readonly asCame: boolean };
const ReadingContext = createContext<Reading>({ workspace: "", asCame: false });
const useReading = () => useContext(ReadingContext);

/** Words at length, words in a line, and a field's name. */
const Words = ({ text }: { readonly text: string }) => (useReading().asCame ? <pre class="rd-text">{text}</pre> : <div class="rd-words"><Said text={text} /></div>);
const Line = ({ text }: { readonly text: string }) => (useReading().asCame ? <span class="rd-came">{text}</span> : <>{inline(text)}</>);
const Name = ({ of }: { readonly of: string }) => <>{useReading().asCame ? of : labelOf(of)}</>;
/** The names an item is held under, read through what only wraps it. */
const Names = ({ of }: { readonly of: readonly string[] }) => <>{of.map((name, index) => [index ? " › " : "", <Name of={name} />])}</>;

/** A plain value as it reads: a moment as its time, a digest short with the whole of it a hover away, a name as
    code, words as words; and, where it's `linked`, an address of runx's as a link to what it names. A row's head is
    one button, so nothing in it is a link: an address there is read, and followed from the item once it's open. Set
    as it came, a value is what was recorded, whole, and one that holds nothing is written as what it is. */
function Value({ value, linked = true }: { readonly value: unknown; readonly linked?: boolean }) {
  const { now } = useApp(), { loopAt } = useCore(), { workspace, asCame } = useReading();
  if (asCame && (typeof value !== "string" || value === "")) return <code>{JSON.stringify(value)}</code>;
  if (value == null || value === "") return <span class="dim">–</span>;
  if (typeof value !== "string") return <>{typeof value === "boolean" ? (value ? "Yes" : "No") : String(value)}</>;
  if (isWords(value)) return <Line text={value} />;
  if (!asCame && isMoment(value)) return <time dateTime={value} title={value}>{when(instant(value), now.value)}</time>;
  if (!asCame && isDigest(value)) return <code class="rd-dg" title={value}>{`${value.slice(0, 15)}…`}</code>;
  // A loop is linked by its workspace and name, so the conversation's opens Talk in its own workspace.
  const href = linked && workspace ? addressHref(value, workspace, (ws, name) => (loopAt(ws, name) ? loopHref(ws, name) : undefined)) : undefined;
  return href ? <a class="rd-ref" href={href}><code>{value}</code></a> : <code>{value}</code>;
}
const facts = (rows: readonly (readonly [string, unknown])[]) => <Facts rows={rows.map(([key, value]): Fact => [<Name of={key} />, <Value value={value} />])} />;
/** The fields of an item that hold nothing, named in a line. */
function Nothing({ of }: { readonly of: Rec }) {
  const names = Object.keys(of).filter((key) => holdsNothing(of[key]));
  return names.length ? <p class="rd-none">Nothing in {names.map((name, index) => [index ? ", " : "", <Name of={name} />])}</p> : null;
}

/** A list of plain values: lines of words as a list of them, anything else each on its line, as what it is. */
function List({ items }: { readonly items: readonly Scalar[] }) {
  const [shown, more] = useShown(items);
  return <>{items.every(isWords) ? <ul class="rd-lines">{shown.map((line) => <li><Line text={line as string} /></li>)}</ul> : <ul class="rd-refs">{shown.map((one) => <li><Value value={one} /></li>)}</ul>}{more}</>;
}

/** A table of plain items, each a row; items kept by name lead with it. A field an item doesn't have is an empty
    cell, whatever its name. */
function Table({ table }: { readonly table: NonNullable<ReturnType<typeof tableOf>> }) {
  const [shown, more] = useShown(table.rows);
  return <><div class="rd-table"><table class="res"><tbody>
    <tr>{table.keyed ? <td /> : null}{table.columns.map((column) => <th><Name of={column} /></th>)}</tr>
    {shown.map(([key, row]) => <tr>{table.keyed ? <th scope="row">{key}</th> : null}{table.columns.map((column) => <td>{Object.hasOwn(row, column) ? <Value value={row[column]} /> : ""}</td>)}</tr>)}
  </tbody></table></div>{more}</>;
}

/** Which rows of a list are open. The list holds it, so opening every row and closing every row are said from what
    is open now, whichever way each row got there. */
type Opened = { readonly has: (index: number) => boolean; readonly toggle: (index: number) => void; readonly all: (count: number) => boolean; readonly set: (count: number, open: boolean) => void };
function useOpened(): Opened {
  const [open, setOpen] = useState<ReadonlySet<number>>(new Set());
  return {
    has: (index) => open.has(index),
    toggle: (index) => { const next = new Set(open); if (!next.delete(index)) next.add(index); setOpen(next); },
    all: (count) => count > 0 && open.size === count,
    set: (count, opened) => setOpen(new Set(opened ? Array.from({ length: count }, (_, index) => index) : [])),
  };
}

/** One thing that opens: closed, what it says of itself; open, all of it. An item of a list is numbered; an item
    held under a name is led by that name, and by how many it holds where it's a list. */
type RowOf = { readonly id?: string; readonly names?: readonly string[]; readonly value: unknown };
function Row({ row, index, open, toggle }: { readonly row: RowOf; readonly index?: number; readonly open: boolean; readonly toggle: () => void }) {
  const glance = glanceOf(row.value), count = row.names ? countOf(row.value) : null;
  // A list under its name says how many in its name's line: its row has nothing more to say of it.
  const says = count != null ? [] : glance.says;
  return <li class={`rd-row${open ? " open" : ""}${index != null ? " nth" : ""}`} id={row.id}>
    <button type="button" class="rd-head" aria-expanded={open} onClick={toggle}>
      {index != null ? <i class="rd-n">{index}</i> : null}
      <span class="rd-what">
        {row.names ? <b><Names of={row.names} />{count != null ? <i>{count}</i> : null}</b> : null}
        {says.length || glance.diff ? <span class="rd-says">
          {glance.diff ? <span class="rd-diff"><i class="add">{`+${glance.diff.add}`}</i><i class="del">{`−${glance.diff.del}`}</i></span> : null}
          {says.map(([name, said]) => <span>{name ? <em><Name of={name} /></em> : null}{isScalar(said) ? <Value value={said} linked={false} /> : <i>{said.count}</i>}</span>)}
        </span> : row.names ? null : <span class="rd-says dim">–</span>}
      </span>
      <Icon name="chevron" />
    </button>
    {open ? <div class="rd-body"><Part value={row.value} /></div> : null}
  </li>;
}

/** Rows, of a list's items or of what an item holds under its names; `opened` is theirs unless what's above them
    holds it. A long list draws its first rows, and more as they're asked for; `whole`, every row is drawn, as the
    parts a result's head leads to are. */
function Rows({ rows, numbered = false, opened, whole = false }: { readonly rows: readonly RowOf[]; readonly numbered?: boolean; readonly opened?: Opened; readonly whole?: boolean }) {
  const own = useOpened(), open = opened ?? own, [first, more] = useShown(rows), shown = whole ? rows : first;
  return <><ol class="rd-rows">{shown.map((row, index) => <Row key={index} row={row} index={numbered ? index + 1 : undefined} open={open.has(index)} toggle={() => open.toggle(index)} />)}</ol>{whole ? null : more}</>;
}

/** A list's items: a table where they read as one, else each a numbered row that opens. */
function Items({ items, opened }: { readonly items: readonly unknown[]; readonly opened?: Opened }) {
  const table = tableOf(items.map((item) => [null, item] as const));
  return table ? <Table table={table} /> : <Rows rows={items.map((value) => ({ value }))} numbered opened={opened} />;
}

/** What's held under a name, read through an item that only wraps another to what it wraps: one with that one
    field and no other. `names` is the way to it, each kept, so nothing goes unnamed. */
function through(name: string, value: unknown): { readonly names: readonly string[]; readonly value: unknown } {
  const names = [name];
  for (let inner = value; ;) {
    const only = isRec(inner) && !changeOf(inner) && Object.keys(inner).length === 1 ? Object.entries(inner)[0] : undefined;
    if (!only || holdsNothing(only[1]) || isScalar(only[1]) || isList(only[1])) return { names, value: inner };
    names.push(only[0]); inner = only[1];
  }
}
/** Whether what's held is drawn in place under its name: an item with nothing in it to open, and a change. */
const inPlace = (value: unknown) => isRec(value) && (isFlat(value) || !!changeOf(value));

/** A part by what it is: a plain value, a list of them, a list of items, or an item. An item is its plain values as
    facts, then its words, each under its name, its lists, the change it is as its diff with whatever else its files
    carry, and what it holds: an item with nothing in it to open is drawn in place, and anything deeper is a row that
    opens. What holds nothing is said to: named in a line, or, set as it came, written as what it is. */
function Part({ value }: { readonly value: unknown }): preact.JSX.Element {
  const { asCame } = useReading();
  if (holdsNothing(value)) return asCame ? <p class="rd-one"><Value value={value} /></p> : <p class="rd-none">Nothing</p>;
  if (isScalar(value)) return isWords(value) ? <Words text={value as string} /> : <p class="rd-one"><Value value={value} /></p>;
  if (isList(value)) return <List items={value} />;
  if (Array.isArray(value)) return <Items items={value} />;
  // A change's card draws its files and, where it's text, its title: those are read there, every other field here.
  const item = value as Rec, files = changeOf(item), title = files && typeof item.title === "string" ? item.title : undefined;
  const fields = Object.entries(item).filter(([key, field]) => (asCame || !holdsNothing(field)) && !(files && key === "files") && !(title !== undefined && key === "title"));
  const values = fields.filter(([, field]) => (isScalar(field) && !isWords(field)) || holdsNothing(field)), words = fields.filter(([, field]) => isWords(field)), lists = fields.filter(([, field]) => isList(field));
  const holds = fields.filter(([, field]) => !holdsNothing(field) && !isScalar(field) && !isList(field));
  // An item that only holds items of the same few plain fields, each under its name, reads as a table of them.
  const table = !values.length && !words.length && !lists.length && !files ? tableOf(holds) : null;
  const parts = table ? [] : holds.map(([key, field]) => through(key, field));
  // What a changed file carries beside its path and its diff, the digests of what it held and holds, is read under it.
  const beside = (files ?? []).map((file) => [file.path, Object.fromEntries(Object.entries(file).filter(([key]) => key !== "path" && key !== "diff"))] as const).filter(([, more]) => Object.keys(more).length);
  return <div class="rd-item">
    {values.length ? facts(values) : null}
    {words.map(([key, field]) => <div class="rd-field"><h4><Name of={key} /></h4><Words text={field as string} /></div>)}
    {lists.map(([key, field]) => <div class="rd-field"><h4><Name of={key} /><i>{(field as readonly Scalar[]).length}</i></h4><List items={field as readonly Scalar[]} /></div>)}
    {files ? <ChangeCard title={title} files={files} /> : null}
    {beside.map(([path, more]) => <div class="rd-field in"><h4><code>{path}</code></h4><Part value={more} /></div>)}
    {table ? <Table table={table} /> : null}
    {parts.filter((part) => inPlace(part.value)).map((part) => <div class="rd-field in"><h4><Names of={part.names} /></h4><Part value={part.value} /></div>)}
    {parts.some((part) => !inPlace(part.value)) ? <Rows rows={parts.filter((part) => !inPlace(part.value))} /> : null}
    {asCame ? null : <Nothing of={item} />}
  </div>;
}

/** A list a result holds, under its own name with how many it holds; its rows open and close together from here. */
function Section({ id, name, value }: { readonly id?: string; readonly name: string; readonly value: readonly unknown[] }) {
  const opened = useOpened(), opens = !isList(value) && !tableOf(value.map((item) => [null, item] as const)), all = opened.all(value.length);
  return <section class="rd-sec" id={id}>
    <h3><span><Name of={name} /></span><b>{value.length}</b>
      {opens ? <button type="button" class="rd-all" onClick={() => opened.set(value.length, !all)}>{all ? "Close all" : "Open all"}</button> : null}</h3>
    {opens ? <Items items={value} opened={opened} /> : <Part value={value} />}
  </section>;
}

/** A part of a result a person can go straight to, by its name and how many it holds. Each has an id of its own,
    whatever the parts are named. */
export type ResultPart = { readonly name: string; readonly label: string; readonly count: number | null; readonly id: string };
export function partsOf(value: unknown): readonly ResultPart[] {
  if (!isRec(value) || changeOf(value)) return [];
  const taken = new Set<string>();
  return held(value).filter(([, field]) => !isScalar(field)).map(([name, field]) => {
    const plain = `result-${name.replace(/[^A-Za-z0-9_-]/g, "-")}`;
    let id = plain;
    for (let n = 2; taken.has(id); n++) id = `${plain}-${n}`;
    taken.add(id);
    return { name, label: labelOf(name), count: countOf(field), id };
  });
}

/** A result. One that is an item reads as its own words and facts, then each part it holds in the order it lists
    them: a list as a section of its rows, and an item under its name as a row that opens, so what a result says in
    lists is read at once and what it carries beside them stays a line each. One that holds a single item, and
    nothing beside it, reads as that item under its name; any other as the one part it is. `asCame` sets it as it
    was recorded. `anchored`, its parts can be gone straight to by the ids `partsOf` gives: for the one result a page
    is of, never for each call's beside it. */
export function ResultReader({ value, workspace, asCame = false, anchored = false }: { readonly value: unknown; readonly workspace: string; readonly asCame?: boolean; readonly anchored?: boolean }): preact.JSX.Element {
  let body: ComponentChildren = <Part value={value} />;
  if (isRec(value) && !changeOf(value) && !holdsNothing(value)) {
    const fields = Object.entries(value).filter(([, field]) => asCame || !holdsNothing(field)), alone = fields.length === 1 && isRec(fields[0][1]) && !holdsNothing(fields[0][1]) ? through(fields[0][0], fields[0][1]) : undefined;
    // Items that follow one another are one list of rows; a list between them starts the next.
    const blocks: (ResultPart & { readonly value: unknown })[][] = [];
    for (const part of partsOf(value)) {
      const one = { ...part, value: value[part.name] }, last = blocks.at(-1);
      if (!Array.isArray(one.value) && last && !Array.isArray(last[0].value)) last.push(one); else blocks.push([one]);
    }
    const values = fields.filter(([, field]) => (isScalar(field) && !isWords(field)) || holdsNothing(field));
    body = alone ? <div class="rd-field top"><h4><Names of={alone.names} /></h4><Part value={alone.value} /></div> : [
      ...fields.filter(([, field]) => isWords(field)).map(([key, field]) => <div class="rd-field top"><h4><Name of={key} /></h4><Words text={field as string} /></div>),
      values.length ? facts(values) : null,
      ...blocks.map((block) => (Array.isArray(block[0].value) ? <Section key={block[0].name} id={anchored ? block[0].id : undefined} name={block[0].name} value={block[0].value} />
        : <Rows key={block[0].name} whole rows={block.map((part) => ({ id: anchored ? part.id : undefined, ...through(part.name, part.value) }))} />)),
      asCame ? null : <Nothing of={value} />,
    ];
  }
  return <ReadingContext.Provider value={{ workspace, asCame }}><div class="rd">{body}</div></ReadingContext.Provider>;
}
