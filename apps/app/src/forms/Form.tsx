/* The app's one form. It holds a command's arguments as the person fills
   them, checks them against the command's own schema as they type, and puts
   each error on the field it belongs to: what the schema says the moment a
   field is touched, and runx's refusal on the field it names. Only a refusal
   that names no field the person can see is said at the foot, as is what's
   wrong with a field the form doesn't draw. Every field is
   drawn from its schema; a form says only how a field looks, never what it
   may hold. */
import type { ComponentChildren } from "preact";
import { useMemo, useRef, useState } from "preact/hooks";

import { Refused } from "../runx/source.js";
import { Icon } from "../ui/icons.js";
import { Seg } from "../ui/kit.js";
import { at, branchOf, pointerPart, pointerParts, problems, titleOf, type Schema } from "./schema.js";

/** How a field looks: hidden, a kind of control, its placeholder, a value it starts from, or a drawing of its own. */
export type Look = {
  readonly hidden?: boolean;
  readonly widget?: "textarea" | "lines" | "json" | "chips" | "select";
  /** The control's own class, for the look its form gives it. */
  readonly cls?: string;
  /** How a group of fields is laid out: labelled rows (the default), or name-and-control pairs, as a method's inputs. */
  readonly layout?: "rows" | "pairs";
  readonly requiredOnly?: boolean;
  readonly rows?: number;
  readonly placeholder?: string;
  /** The field's name in this form's design; the schema's title stands in only where the design gives none. */
  readonly label?: string;
  /** The line under the field while it's right, in this form's design: none unless it gives one. The schema's
      description is the label's hover text, never a line of its own: it's written for whoever reads the schema. */
  readonly hint?: string;
  /** For a list of either-or items: each form's name by the key it writes, and what adding one says. */
  readonly branches?: Readonly<Record<string, string>>;
  readonly add?: string;
  readonly start?: unknown;
  /** Whether the control takes the focus when its form first draws. */
  readonly focus?: boolean;
  /** What Enter does in a one-line control: sends its form. */
  readonly enter?: () => void;
  readonly render?: (field: FieldProps) => ComponentChildren;
};
/** Looks by pointer; `*` stands for any one step, as an item of a list. */
export type Looks = Readonly<Record<string, Look>>;

export type Form<T = Record<string, unknown>> = ReturnType<typeof useForm<T>>;
export type FieldProps = { readonly form: Form<any>; readonly pointer: string; readonly schema: Schema | undefined; readonly value: unknown; readonly set: (value: unknown) => void; readonly look: Look; readonly invalid: boolean };

const parts = pointerParts;
function getAt(value: unknown, pointer: string): unknown {
  let here = value;
  for (const part of parts(pointer)) here = here && typeof here === "object" && Object.hasOwn(here, part) ? (here as Record<string, unknown>)[part] : undefined;
  return here;
}
function setAt<T>(value: T, pointer: string, next: unknown): T {
  const [head, ...rest] = parts(pointer);
  if (head === undefined) return next as T;
  const holder: any = Array.isArray(value) ? [...value] : { ...(value as object) };
  const child = setAt(Object.hasOwn(holder, head) ? holder[head] : undefined, rest.length ? `/${rest.map(pointerPart).join("/")}` : "", next);
  if (child === undefined) { if (Array.isArray(holder)) holder.splice(Number(head), 1); else delete holder[head]; }
  else Object.defineProperty(holder, head, { value: child, enumerable: true, configurable: true, writable: true });
  return holder as T;
}
const looksAt = (looks: Looks, pointer: string): Look => looks[pointer] ?? Object.entries(looks).find(([pattern]) => new RegExp(`^${pattern.replace(/\*/g, "[^/]+")}$`).test(pointer))?.[1] ?? {};

export function useForm<T = Record<string, unknown>>(schema: Schema, initial: T, looks: Looks = {}, edited?: (next: T) => void) {
  const [value, setValue] = useState<T>(initial);
  const current = useRef(initial);
  const [touched, setTouched] = useState<ReadonlySet<string>>(new Set());
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<{ readonly field?: string; readonly why: string } | null>(null);
  const [local, setLocal] = useState<ReadonlyMap<string, string>>(new Map());
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const errors = useMemo(() => { const found = problems(schema, value); for (const [pointer, why] of local) found.set(pointer, why); return found; }, [schema, value, local]);
  const seen = (pointer: string) => tried || [...touched].some((done) => pointer === done || pointer.startsWith(`${done}/`) || done.startsWith(`${pointer}/`));
  /** Whether a field at the pointer is drawn: a refusal for one that isn't is said at the foot. */
  const drawn = (pointer: string) => !parts(pointer).some((_, i) => looksAt(looks, `/${parts(pointer).slice(0, i + 1).map(pointerPart).join("/")}`).hidden) && !!at(schema, pointer, value);
  async function perform(work: () => Promise<unknown>): Promise<boolean> {
    if (pending.current) return false;
    pending.current = true;
    setBusy(true);
    setRefused(null);
    try { await work(); return true; }
    catch (error) { setRefused({ field: error instanceof Refused ? error.field : undefined, why: error instanceof Error ? error.message : String(error) }); return false; }
    finally { pending.current = false; setBusy(false); }
  }
  return {
    schema, value, looks, busy,
    get: (pointer: string) => getAt(value, pointer),
    set(pointer: string, next: unknown) {
      current.current = setAt(current.current, pointer, next);
      setValue(current.current);
      edited?.(current.current);
      setTouched((had) => (had.has(pointer) ? had : new Set(had).add(pointer)));
      if (refused?.field && (refused.field === pointer || refused.field.startsWith(`${pointer}/`) || pointer.startsWith(`${refused.field}/`))) setRefused(null);
      else if (refused && !refused.field) setRefused(null);
    },
    /** Says a field can't be read as its control holds it, as JSON that doesn't parse; undefined clears it. */
    flag(pointer: string, why: string | undefined) { setLocal((had) => { const next = new Map(had); if (why) next.set(pointer, why); else next.delete(pointer); return next; }); },
    /** The error a field shows: runx's, else the schema's once the person has touched it or tried to send. */
    error(pointer: string): string | undefined { return refused?.field === pointer ? refused.why : seen(pointer) ? errors.get(pointer) : undefined; },
    /** What's said at the foot: a refusal that names no field drawn, else, once the person has tried to send, what's wrong with a field the form doesn't draw. */
    get foot() {
      if (refused && (!refused.field || !drawn(refused.field))) return refused.why;
      if (tried) for (const [pointer, why] of errors) if (!drawn(pointer)) return why;
      return null;
    },
    /** Starts again from a value, as when a file is read anew. */
    reset(next: T) { current.current = next; setValue(next); setTouched(new Set()); setTried(false); setRefused(null); setLocal(new Map()); },
    /** Sends the form: refused here while a field is wrong, else the work runs and runx's refusal lands where it names. */
    async submit(work: (value: T) => Promise<unknown>): Promise<boolean> {
      if (pending.current) return false;
      setTried(true);
      return errors.size ? false : perform(() => work(value));
    },
    /** Acts on a subject the host already saved. */
    perform,
  };
}

/** A field as a row: its title, its control, and under it the error, else what the schema says it is. */
export function Field({ form, pointer, label, children }: { readonly form: Form<any>; readonly pointer: string; readonly label?: string; readonly children?: ComponentChildren }) {
  const look = looksAt(form.looks, pointer);
  if (look.hidden) return null;
  const schema = at(form.schema, pointer, form.value), key = parts(pointer).at(-1) ?? "", error = form.error(pointer);
  return <div class={`sf ${error ? "invalid" : ""}`}>
    <span class="sl2" title={schema?.description}>{label ?? look.label ?? titleOf(schema, key)}</span>
    <div class="fc">{children ?? <Control form={form} pointer={pointer} />}{error ? <em class="ferr" role="alert">{error}</em> : look.hint ? <em class="sh2">{look.hint}</em> : null}</div>
  </div>;
}

/** A field's control alone, with its error under it: for a form of one field, drawn in its place. */
export function Bare({ form, pointer, after }: { readonly form: Form<any>; readonly pointer: string; readonly after?: ComponentChildren }) {
  const error = form.error(pointer);
  return <div class={`fbare ${error ? "invalid" : ""}`}><div class="frow"><Control form={form} pointer={pointer} />{after}</div>{error ? <em class="ferr" role="alert">{error}</em> : null}</div>;
}

/** The control a schema calls for. A compact one, in a row of others, carries its title as its placeholder. */
export function Control({ form, pointer, compact = false, hint, label }: { readonly form: Form<any>; readonly pointer: string; readonly compact?: boolean; readonly hint?: string; readonly label?: string }) {
  const look = looksAt(form.looks, pointer), schema = at(form.schema, pointer, form.value), value = form.get(pointer), invalid = !!form.error(pointer);
  const parent = pointer.slice(0, pointer.lastIndexOf("/"));
  const set = (next: unknown) => form.set(pointer, next === undefined && parent !== pointer && Array.isArray(form.get(parent)) ? null : next);
  if (look.render) return <>{look.render({ form, pointer, schema, value, set, look, invalid })}</>;
  const enter = look.enter && ((e: KeyboardEvent) => { if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); look.enter!(); } });
  const name = label ?? look.label ?? titleOf(schema, parts(pointer).at(-1) || "Value");
  const common = { class: look.cls, autoFocus: look.focus, "aria-invalid": invalid || undefined, "aria-label": name, placeholder: look.placeholder ?? hint ?? (compact ? schema?.title : undefined), autocomplete: "off", spellcheck: false } as const;
  const options = schema?.enum?.map((value) => ({ value, label: typeof value === "string" ? titleOf(undefined, value) : String(value) }))
    ?? (schema?.oneOf?.every((option) => option.const !== undefined) ? schema.oneOf.map((option) => ({ value: option.const, label: option.title ?? String(option.const) })) : undefined);
  if (options?.length && options.every(({ value }) => value === null || typeof value !== "object")) {
    const index = options.findIndex((option) => option.value === value);
    return <select class={look.cls} aria-label={name} aria-invalid={invalid || undefined} value={index < 0 ? "" : String(index)}
      onChange={(event) => set(event.currentTarget.value === "" ? undefined : options[Number(event.currentTarget.value)].value)}>
      <option value="">Choose an option</option>
      {options.map((option, index) => <option key={index} value={String(index)}>{option.label}</option>)}
    </select>;
  }
  if (schema?.type === "string" || (!schema?.type && typeof value === "string")) {
    if (look.widget === "textarea") return <textarea {...common} rows={look.rows ?? 3} value={String(value ?? "")} onInput={(e) => set((e.target as HTMLTextAreaElement).value)} />;
    if (schema?.format === "date-time") return <Timestamp label={name} value={value} invalid={invalid} set={set} />;
    const type = schema?.format === "date" ? "date" : schema?.format === "time" ? "time" : schema?.format === "email" ? "email" : schema?.format === "uri" ? "url" : "text";
    return <input {...common} type={type} value={String(value ?? "")} onKeyDown={enter} onInput={(e) => {
      const text = (e.target as HTMLInputElement).value;
      set(text === "" && (type !== "text" || (schema?.minLength ?? 0) > 0) ? undefined : text);
    }} />;
  }
  if (schema?.type === "number" || schema?.type === "integer")
    return <input {...common} class={look.cls ?? "n2"} type="number" step={schema.type === "integer" ? "1" : "any"} value={value == null ? "" : String(value)} onInput={(e) => { const text = (e.target as HTMLInputElement).value; set(text === "" ? undefined : Number(text)); }} />;
  if (schema?.type === "boolean")
    return <div aria-label={name} role="group"><Seg<string> options={[["true", "Yes"], ["false", "No"]]} value={value === true ? "true" : value === false ? "false" : ""} pick={(v) => set(v === "true")} /></div>;
  if (schema?.type === "array") {
    const items = schema.items ?? {}, list = Array.isArray(value) ? value : [];
    if (items.enum && (schema.uniqueItems || look.widget === "chips"))
      return <span class="days">{items.enum.map((o) => <button type="button" class={list.includes(o) ? "on" : ""} aria-pressed={list.includes(o)} onClick={() => set(list.includes(o) ? list.filter((x) => x !== o) : items.enum!.filter((x) => x === o || list.includes(x)))}>{String(o)}</button>)}</span>;
    if (items.oneOf || items.type === "object") return <Items form={form} pointer={pointer} schema={schema} />;
    if (items.type === "number" || items.type === "integer" || items.type === "boolean" || items.type === "array" || items.enum)
      return <TypedList form={form} pointer={pointer} schema={schema} />;
    if (!Object.keys(items).length && look.layout === "rows") return <Json form={form} pointer={pointer} rows={look.rows} invalid={invalid} label={name} />;
    return <Lines form={form} pointer={pointer} rows={look.rows} placeholder={look.placeholder} invalid={invalid} label={name} />;
  }
  if (schema?.type === "object" && schema.properties && look.layout === "pairs") {
    const names = look.requiredOnly ? schema.required ?? [] : Object.keys(schema.properties);
    const grouped = names.some((key) => schema.properties?.[key]?.type === "object");
    const rank = (key: string) => schema.properties?.[key]?.type === "object" ? 0 : schema.required?.includes(key) ? 1 : 2;
    const ordered = grouped ? [...names].sort((left, right) => rank(left) - rank(right)) : names;
    return <div class={grouped ? "ins2 config-fields" : "ins2"}>{ordered.map((key) => <Pair key={key} form={form} pointer={`${pointer}/${pointerPart(key)}`} required={!!schema.required?.includes(key)} />)}</div>;
  }
  if (schema?.type === "object" && schema.properties) return <div class="fgroup">{Object.keys(schema.properties).map((key) => <Field key={key} form={form} pointer={`${pointer}/${pointerPart(key)}`} />)}</div>;
  return <Json form={form} pointer={pointer} rows={look.rows} invalid={invalid} label={name} />;
}

function Timestamp({ label, value, invalid, set }: { readonly label: string; readonly value: unknown; readonly invalid: boolean; readonly set: (value: unknown) => void }) {
  const parsed = typeof value === "string" ? /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?)(.*)$/i.exec(value) : null;
  const local = parsed?.[1] ?? "";
  const offset = parsed?.[2] ?? "Z";
  const write = (time: string, zone: string) => set(time ? `${time.length === 16 ? `${time}:00` : time}${zone}` : undefined);
  return <div class="timestamp-control">
    <input type="datetime-local" step="any" aria-label={label} aria-invalid={invalid || undefined} value={local}
      onInput={(event) => write(event.currentTarget.value, offset)} />
    <input type="text" autoComplete="off" spellcheck={false} aria-label={`${label} UTC offset`} aria-invalid={invalid || undefined}
      placeholder="+11:00" title="Use Z for UTC or an offset such as +11:00" value={offset} disabled={!local}
      onInput={(event) => write(local, event.currentTarget.value)} />
  </div>;
}

/** A field as a name beside its control, as a method's inputs are drawn: its name as code, marked when it's needed. */
function Pair({ form, pointer, required }: { readonly form: Form<any>; readonly pointer: string; readonly required: boolean }) {
  const schema = at(form.schema, pointer, form.value), key = parts(pointer).at(-1) ?? "", error = form.error(pointer);
  const wide = schema?.type === "array" || schema?.type === "object";
  return <div class={`in${wide ? " in-wide" : ""}${error ? " invalid" : ""}`} title={schema?.description}>
    <code>{titleOf(schema, key)}{required ? <i> *</i> : null}</code>
    <span class="fc"><Control form={form} pointer={pointer} hint={schema?.description} />{error ? <em class="ferr" role="alert">{error}</em> : looksAt(form.looks, pointer).hint ? <em class="sh2">{looksAt(form.looks, pointer).hint}</em> : null}</span>
  </div>;
}

/** A list of text, one to a line; or JSON, when the text starts as a list does. */
function Lines({ form, pointer, rows, placeholder, invalid, label }: { readonly form: Form<any>; readonly pointer: string; readonly rows?: number; readonly placeholder?: string; readonly invalid: boolean; readonly label: string }) {
  const value = form.get(pointer), [text, setText] = useState(() => (Array.isArray(value) && value.every((v) => typeof v === "string") ? value.join("\n") : value === undefined ? "" : JSON.stringify(value)));
  const read = (next: string) => {
    setText(next);
    if (next.trim().startsWith("[")) { try { form.flag(pointer, undefined); form.set(pointer, JSON.parse(next)); } catch { form.flag(pointer, "This is a list: one to a line, or JSON such as [\"one\", \"two\"]"); } return; }
    form.flag(pointer, undefined);
    const lines = next.split("\n").map((line) => line.trim()).filter(Boolean);
    form.set(pointer, lines.length ? lines : undefined);
  };
  return <textarea class="mono" rows={rows ?? 3} value={text} placeholder={placeholder ?? "one to a line"} aria-label={label} aria-invalid={invalid || undefined} onInput={(e) => read((e.target as HTMLTextAreaElement).value)} />;
}

/** A value of any shape, as JSON. */
function Json({ form, pointer, rows, invalid, label }: { readonly form: Form<any>; readonly pointer: string; readonly rows?: number; readonly invalid: boolean; readonly label: string }) {
  const value = form.get(pointer), [text, setText] = useState(() => (value === undefined ? "" : JSON.stringify(value, null, 2)));
  const read = (next: string) => {
    setText(next);
    if (!next.trim()) { form.flag(pointer, undefined); form.set(pointer, undefined); return; }
    try { form.flag(pointer, undefined); form.set(pointer, JSON.parse(next)); } catch { form.flag(pointer, "This is JSON, such as {\"key\": \"value\"}"); }
  };
  return <textarea class="mono" rows={rows ?? 3} value={text} placeholder="{ }" aria-label={label} aria-invalid={invalid || undefined} onInput={(e) => read((e.target as HTMLTextAreaElement).value)} />;
}

function TypedList({ form, pointer, schema }: { readonly form: Form<any>; readonly pointer: string; readonly schema: Schema }) {
  const value = form.get(pointer), list = Array.isArray(value) ? value : [];
  const item = schema.items ?? {};
  const name = item.title ?? "Item";
  const append = () => form.set(pointer, [...list, item.default ?? (item.type === "array" ? [] : null)]);
  return <div class="wakes">
    {list.map((_, index) => <div class="witem" key={index}>
      <div class="wake">
        <div class="grow"><Control form={form} pointer={`${pointer}/${index}`} label={`${name} ${index + 1}`} /></div>
        <button type="button" class="x" aria-label={`Remove ${name.toLowerCase()} ${index + 1}`} onClick={() => form.set(pointer, list.filter((_, i) => i !== index))}>×</button>
      </div>
      {form.error(`${pointer}/${index}`) ? <em class="ferr" role="alert">{form.error(`${pointer}/${index}`)}</em> : null}
    </div>)}
    <button type="button" class="plus" disabled={schema.maxItems !== undefined && list.length >= schema.maxItems} onClick={append}><Icon name="plus" />Add {name.toLowerCase()}</button>
  </div>;
}

/** A list whose items are one of several forms, as a loop's wakes: each item's form chosen, its fields beside it. */
function Items({ form, pointer, schema }: { readonly form: Form<any>; readonly pointer: string; readonly schema: Schema }) {
  const list = (form.get(pointer) as unknown[] | undefined) ?? [], items = schema.items!, branches = items.oneOf ?? [items], look = looksAt(form.looks, pointer);
  /** A form's name: the design's, by the key it writes, else the schema's title, else that key. */
  const nameOf = (branch: Schema, k: number) => { const key = branch.required?.[0] ?? Object.keys(branch.properties ?? {})[0] ?? ""; return look.branches?.[key] ?? branch.title ?? (key ? titleOf(undefined, key) : `Form ${k + 1}`); };
  const fresh = (branch: Schema, i: number): Record<string, unknown> => Object.fromEntries(Object.entries(branch.properties ?? {}).map(([key, child]) => [key, looksAt(form.looks, `${pointer}/${i}/${key}`).start ?? child.default ?? (branch.required?.includes(key) ? (child.type === "array" ? [] : "") : undefined)]).filter(([, v]) => v !== undefined));
  return <div class="wakes">
    {list.map((item, i) => {
      const branch = branchOf(items, item) ?? (items.oneOf ? undefined : items), where = `${pointer}/${i}`;
      const error = form.error(where) ?? Object.keys(branch?.properties ?? {}).map((key) => form.error(`${where}/${key}`)).find(Boolean);
      if (!branch) return <div class="wake"><code class="raw">{JSON.stringify(item)}</code><button type="button" class="x" title="Remove" onClick={() => form.set(pointer, list.filter((_, k) => k !== i))}>×</button></div>;
      return <div class="witem">
        <div class="wake">
          {branches.length > 1 ? <select aria-label="Item type" aria-invalid={!!error || undefined} value={String(branches.indexOf(branch))} onChange={(e) => { const next = branches[Number((e.target as HTMLSelectElement).value)]; form.set(where, fresh(next, i)); }}>{branches.map((b, k) => <option value={String(k)}>{nameOf(b, k)}</option>)}</select> : null}
          {Object.keys(branch.properties ?? {}).map((key) => <Control form={form} pointer={`${where}/${key}`} compact />)}
          <button type="button" class="x" title="Remove" onClick={() => form.set(pointer, list.filter((_, k) => k !== i))}>×</button>
        </div>
        {error ? <em class="ferr" role="alert">{error}</em> : null}
      </div>;
    })}
    <button type="button" class="plus" onClick={() => form.set(pointer, [...list, fresh(branches[0], list.length)])}><Icon name="plus" />{look.add ?? `Add ${items.title?.toLowerCase() ?? "one"}`}</button>
  </div>;
}
