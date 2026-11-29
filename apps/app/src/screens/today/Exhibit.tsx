/* What a request asks of the person, drawn as what it is: a message as
   paper, a change as its diff, a payment as money, a command as a terminal.
   Every value of what executes that the content doesn't reach is listed by
   its JSON pointer beneath, never hidden. A field the gate lets the person
   revise is edited in place. */
import { signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef, useState } from "preact/hooks";

import { useApp, useView } from "../../store/app.js";
import { uri, type Call, type Limit, type Request, type RunView, type Step, type WaitingRequest } from "../../runx/views.js";
import { Icon } from "../../ui/icons.js";
import { Block, Chip, Facts } from "../../ui/kit.js";
import { LoopName, LoopTile } from "../../ui/tiles.js";
import { ConnectorChip, ConnectorRow } from "../../ui/connector.js";
import { Elapsed } from "../../ui/live.js";
import { callBad, callGoing, callMs, callWait, stepAddressOf, stepCalls, targetOf } from "../../ui/runs.js";
import { instant, ms, num, took, when } from "../../ui/time.js";
import { inline } from "../../ui/inline.js";
import { content, diffLines, money, unmapped } from "./requests.js";

/** Bumped when the person resets their edits, so each edited field starts again from the request's own words. */
const resets = signal(0);

/** Text the person may change before approving: only the fields its gate offers. */
function Editable({ tag: Tag, cls = "", rkey, field, value, line = true }: { readonly tag: "dd" | "div" | "span"; readonly cls?: string; readonly rkey: string; readonly field: string; readonly value: string; readonly line?: boolean }) {
  const { ui } = useApp(), ref = useRef<HTMLElement>(null);
  // The words are set when the field appears or is reset, never while the person types in it.
  useLayoutEffect(() => { if (ref.current) ref.current.innerText = ui.edits.peek().get(rkey)?.[field] ?? value; }, [rkey, field, value, resets.value]);
  const input = () => {
    const text = (ref.current?.innerText ?? "").replace(/\n$/, ""), edits = new Map(ui.edits.peek()), mine = { ...(edits.get(rkey) ?? {}) };
    if (text === value) delete mine[field]; else mine[field] = text;
    if (Object.keys(mine).length) edits.set(rkey, mine); else edits.delete(rkey);
    ui.edits.value = edits;
  };
  return <Tag ref={ref as never} class={`${cls} ed`.trim()} contentEditable={"plaintext-only" as never} spellcheck={false} title="Edit in place" onInput={input}
    onKeyDown={(event) => { if (event.key === "Escape" || (line && event.key === "Enter")) { event.preventDefault(); (event.currentTarget as HTMLElement).blur(); } event.stopPropagation(); }} />;
}
function Field({ tag: Tag, cls, rkey, field, revisable, value, line }: { readonly tag: "dd" | "div" | "span"; readonly cls?: string; readonly rkey: string; readonly field: string; readonly revisable: readonly string[] | undefined; readonly value: string; readonly line?: boolean }) {
  return revisable?.includes(field) ? <Editable tag={Tag} cls={cls} rkey={rkey} field={field} value={value} line={line} /> : <Tag class={cls}>{value}</Tag>;
}

/** That the person changed what they'll approve, and the way back. */
export function EditedBit({ keys }: { readonly keys: readonly string[] }) {
  const { ui } = useApp(), edited = keys.some((key) => ui.edits.value.has(key));
  if (!edited) return null;
  const reset = () => { const edits = new Map(ui.edits.peek()); for (const key of keys) edits.delete(key); ui.edits.value = edits; resets.value++; };
  return <span class="edited"><Chip text="Edited" cls="you" /><button type="button" onClick={reset}>Reset</button></span>;
}

/** Every value of what executes that no content field reaches, by its JSON pointer. */
function Unmapped({ u, shown = [] }: { readonly u: Record<string, unknown>; readonly shown?: readonly string[] }) {
  return <Given rows={Object.entries(u).filter(([pointer]) => !shown.includes(pointer)).map(([pointer, value]) => [pointer.replace(/^\//, ""), value] as const)} />;
}

/** A value a person reads at a glance: words, a number, a yes or no, or a short list of words; never a digest. */
const glanced = (value: unknown): boolean =>
  typeof value === "number" || typeof value === "boolean" || (typeof value === "string" && !value.startsWith("sha256:")) ||
  (Array.isArray(value) && value.length <= 8 && value.every((one) => typeof one === "string" && !one.startsWith("sha256:")));

/** Values beside what a request presents: each read at a glance as a fact, and anything else, such as the package it
    names and its digests, as it is, folded: there to check, never in the way. */
function Given({ rows }: { readonly rows: readonly (readonly [string, unknown])[] }) {
  if (!rows.length) return null;
  const facts = rows.filter(([, value]) => glanced(value)), exact = rows.filter(([, value]) => !glanced(value));
  return <div class="um">
    {facts.length ? <Facts rows={facts.map(([name, value]) => [name, Array.isArray(value) ? value.join(", ") : String(value)] as const)} /> : null}
    {exact.length ? <Folded label="Exactly what you approve"><pre class="res">{JSON.stringify(Object.fromEntries(exact), null, 2)}</pre></Folded> : null}
  </div>;
}

/** A request as its exhibit. One the person has answered is given `revised`, what they changed before approving: it
    reads as they approved it, and nothing in it can be edited. */
export function Exhibit({ r, rkey, run, revised }: { readonly r: Request; readonly rkey: string; readonly run?: { readonly workspace: string; readonly loop?: string }; readonly revised?: Readonly<Record<string, unknown>> }): preact.JSX.Element {
  const { now } = useApp();
  const c = content(r), u = unmapped(r), revisable = r.kind === "approval" && !revised ? r.gate.revisable : undefined;
  const at = (name: string) => u[`/${name}`], text = (name: string) => (at(name) == null ? "" : String(at(name)));
  const field = (tag: "dd" | "div" | "span", name: string, value: string, cls?: string, line = true) => <Field tag={tag} cls={cls} rkey={rkey} field={name} revisable={revisable} value={typeof revised?.[name] === "string" ? (revised[name] as string) : value} line={line} />;
  const many = (...kids: ComponentChildren[]) => <>{kids}</>;
  if (c?.kind === "message") return many(
    <div class="paper">
      <dl><dt>From</dt><dd>{c.from ?? ""}</dd><dt>To</dt><dd>{(c.to ?? []).join(", ")}</dd>{(c.cc ?? []).length ? [<dt>Cc</dt>, <dd>{c.cc!.join(", ")}</dd>] : null}<dt>Subject</dt>{field("dd", "subject", c.subject ?? "", "subj")}</dl>
      {field("div", "body", c.body ?? "", "body", false)}
    </div>, <Unmapped u={u} />);
  if (c?.kind === "change") {
    const files = (c.files ?? []).map((f) => ({ ...f, ...diffLines(f.diff) }));
    return many(
      <div class="code">
        {text("title") || text("repository") ? <header><b>{text("title")}</b><div>{text("repository") ? <code>{text("repository")}</code> : null}{text("head") ? <code>{text("head")}</code> : null}{text("base") ? [<Icon name="arrow" />, <code>{text("base")}</code>] : null}</div></header> : null}
        <ul class="files">{files.map((f) => <li><code>{f.path}</code><span class="add">{`+${f.add}`}</span><span class="del">{`−${f.del}`}</span></li>)}</ul>
        {files.filter((f) => f.hunks.length).map((f) => <div class="file"><div class="fn">{f.path}</div>{f.hunks.map((hunk) => [<div class="at">{hunk.at}</div>, hunk.lines.map(([sign, line]) => <div class={`ln ${sign === "+" ? "add" : sign === "-" ? "del" : ""}`}><i>{sign}</i>{line}</div>)])}</div>)}
      </div>, <Unmapped u={u} shown={["/title", "/repository", "/head", "/base"]} />);
  }
  if (c?.kind === "payment") {
    const lines = Array.isArray(at("lines")) ? (at("lines") as { label: string; amount: string }[]) : [];
    return many(
      <div class="money">
        <div class="amt"><span>{c.currency ?? ""}</span>{money(c.amount_minor ?? 0, "").trim()}</div>
        <div class="payee">{c.payee ?? ""}</div><div class="memo">{c.memo ?? ""}</div>
        {lines.length ? <table><tbody>{lines.map((line) => <tr><td>{line.label}</td><td>{line.amount}</td></tr>)}<tr class="sum"><td>Total</td><td>{money(c.amount_minor ?? 0, c.currency ?? "")}</td></tr></tbody></table> : null}
        <Facts rows={[at("due") != null && ["Due", text("due")], c.method && ["Method", c.method]]} />
      </div>, <Unmapped u={u} shown={["/due", "/lines"]} />);
  }
  if (c?.kind === "command") return many(<div class="term"><div class="cwd">{c.cwd ?? ""}</div><div class="argv"><i>$</i>{field("span", "argv", (c.argv ?? []).join(" "))}</div></div>, <Unmapped u={u} />);
  if (c?.kind === "document") return many(<div class="remember"><blockquote>{c.body ?? ""}</blockquote><Facts rows={[["Title", field("span", "title", c.title ?? "")]]} /></div>, <Unmapped u={u} />);
  if (c?.kind === "table") return many(<div class="paper"><table class="res"><tbody><tr>{(c.columns ?? []).map((col) => <th>{col}</th>)}</tr>{(c.rows ?? []).map((row) => <tr>{(c.columns ?? []).map((col) => <td>{String(row[col] ?? "")}</td>)}</tr>)}</tbody></table></div>, <Unmapped u={u} />);
  if (r.kind === "input") return <div class="ask">{run?.loop && <div class="who"><LoopTile workspace={run.workspace} name={run.loop} /><LoopName workspace={run.workspace} name={run.loop} tag="span" /></div>}{r.questions.map((q) => [<p>{q.prompt}</p>, q.description && <p class="dim">{q.description}</p>])}</div>;
  if (r.kind === "retry") return <div class="failure"><div class="what">{r.reason}</div><Facts rows={[["Reason", r.reason, "bad"], r.resend && ["Sent again", r.resend], ["Tried again in", took(r.retry_after_seconds)]]} /></div>;
  if (r.kind === "purchase") return <div class="money"><div class="amt"><span>{r.purchase.currency}</span>{money(r.purchase.amount_minor, "").trim()}</div><div class="payee">{r.purchase.seller_ref.label ?? r.purchase.seller_ref.uri}</div><div class="memo">{r.purchase.skill}</div><Facts rows={[["Quote expires", when(instant(r.purchase.quote.expires_at), now.value)]]} /></div>;
  // An approval runx presents no content for, such as one of its own commands: what it does, and what it's given. An
  // ask is given its own reason, which binds the person's yes to that sentence: it's said once, as what it does. What
  // it binds exactly, the packages and digests it names, is one click away, never in the way of the sentence.
  if (r.kind === "approval") {
    const given = r.gate.payload, all = given && typeof given === "object" && !Array.isArray(given) ? Object.entries(given).filter(([, value]) => value !== r.gate.reason) : null;
    // A connector it names is drawn as every screen draws one, with what it takes, costs and reaches.
    const connector = all?.find(([name, value]) => name === "connector" && typeof value === "string")?.[1] as string | undefined;
    const operation = all?.find(([name, value]) => name === "operation" && typeof value === "string")?.[1] as string | undefined;
    const fields = connector ? all!.filter(([name]) => name !== "connector" && name !== "operation") : all;
    // What it's given and what no content reaches are one list, each value once.
    const named = new Map<string, unknown>(fields ?? (given != null ? [["given", given]] : []));
    for (const [pointer, value] of Object.entries(u)) {
      const name = pointer.replace(/^\//, "");
      if (!named.has(name) && value !== r.gate.reason && !(connector && (name === "connector" || name === "operation"))) named.set(name, value);
    }
    return <div class="gate"><div class="what">{r.gate.reason}</div>
      {connector ? <ConnectorRow name={connector} operation={operation} cls="framed" /> : null}
      <Given rows={[...named]} />
    </div>;
  }
  return <div class="paper">{(r as Request).kind}</div>;
}

export function LimitBar({ limit, add = 0 }: { readonly limit: Limit; readonly add?: number }) {
  const show = (n: number) => (limit.unit ? `${limit.unit} ${num(n)}` : num(n));
  return <div class="limit">
    <div><span>{limit.label}</span><b>{add ? `${show(limit.used)} + ${show(add)}` : show(limit.used)}<em>{` / ${show(limit.of)}`}</em></b></div>
    <div class="bar"><i style={{ width: `${Math.min(100, (limit.used / limit.of) * 100)}%` }} />{add ? <i class="add" style={{ width: `${(add / limit.of) * 100}%` }} /> : null}</div>
  </div>;
}

/** Under a call or a skill step, the calls of the runs it started, each run's in a list of its own under it, and theirs
    under each in turn. The calls a call made itself, as a turn's script does, are a step at that call's own address:
    they're drawn once, under it. `row` draws a call, as the list around it does. */
export function Nested({ under, address, row = (c) => <CallRow c={c} /> }: { readonly under: (address: string) => readonly Step[]; readonly address: string; readonly row?: (c: Call) => ComponentChildren }) {
  const steps = under(address);
  if (!steps.length) return null;
  return <li class="nested"><ol class="trail">{steps.flatMap((step) => [
    ...stepCalls(step).map((c) => [row(c), <Nested under={under} address={c.address} row={row} />]),
    step.address === address ? null : <Nested under={under} address={step.address} row={row} />])}</ol></li>;
}

/** A call on its line; a call a slot served names its connector, and, quietly, each passed over before it. In a run
    still going (`live`), one under way counts its time as it goes: in a run that ended, a call that never settled
    stopped with it. */
export const CallRow = ({ c, live = false }: { readonly c: Call; readonly live?: boolean }) => <>
  <li class={callBad(c) ? "bad" : callWait(c) ? "wait" : live && callGoing(c) ? "going" : ""}><code>{targetOf(c)}</code><span>{c.subject ?? ""}</span><em>{c.served ? <ConnectorChip name={c.served.connector} cls="sm" /> : null}{c.result ?? ("reason" in c.outcome ? c.outcome.reason : "changes" in c.outcome ? `Asked for changes: ${c.outcome.changes}` : "")}</em><i>{live && callGoing(c) ? <Elapsed since={instant(c.started)} /> : ms(callMs(c))}</i></li>
  {c.served?.passed?.map((passed) => <li key={passed.connector} class="passed"><span><ConnectorChip name={passed.connector} cls="sm" />passed over: {inline(passed.why)}</span></li>)}
</>;

/** What a call returned, where its record keeps it: rows as a table, anything else as it is. */
export function Result({ c }: { readonly c: Call }) {
  if (c.outcome.status !== "completed" || !c.outcome.output) return null;
  const output = c.outcome.output as Record<string, unknown>;
  const rows = Object.values(output).find((v) => Array.isArray(v) && v.length && typeof v[0] === "object") as Record<string, unknown>[] | undefined;
  if (rows) { const cols = Object.keys(rows[0]); return <li class="view"><table class="res"><tbody><tr>{cols.map((col) => <th>{col}</th>)}</tr>{rows.map((row) => <tr>{cols.map((col) => <td>{String(row[col] ?? "")}</td>)}</tr>)}</tbody></table></li>; }
  return <li class="view"><pre class="res">{Object.values(output).map((v) => (typeof v === "string" ? v : JSON.stringify(v, null, 2))).join("\n")}</pre></li>;
}

/** A part of what's beside a request that the person opens if they want it: there to check, never in the way. */
function Folded({ label, children }: { readonly label: string; readonly children: ComponentChildren }) {
  const [open, setOpen] = useState(false);
  return <section class="blk fold"><h3><button type="button" aria-expanded={open} onClick={() => setOpen(!open)}>{label}<Icon name="chevron" /></button></h3>{open ? children : null}</section>;
}

/** Whether a request has anything beside it: with nothing, its exhibit takes the panel's width. */
export const besides = (q: WaitingRequest) => !!(q.said || q.trail?.length || q.limits?.length || q.through);
/** Beside a request: what the model said and, to open, the reasoning its reply came with; what ran before it asked
    and, to open, what each call returned; and what the answer binds, where it binds a limit or goes through a
    connection. The request's digest is its run's receipt's to show. */
export const Aside = ({ q, run }: { readonly q: WaitingRequest; readonly run: { readonly workspace: string; readonly run: string } }) => (besides(q) ? <Beside q={q} run={run} /> : null);
function Beside({ q, run }: { readonly q: WaitingRequest; readonly run: { readonly workspace: string; readonly run: string } }) {
  // The reasoning is in the run's own view: the last reply of the step the request is at is the one that asked.
  // Asked from a step with no model, such as a script's calls, it's the reasoning of the turn that made the call it's under.
  const view = useView<RunView>(uri.run(run.workspace, run.run)).data;
  let step = view?.steps.filter((s) => s.address === stepAddressOf(q.waited.address)).at(-1);
  while (step && !step.rounds?.length && step.under) { const above = stepAddressOf(step.under); step = view?.steps.filter((s) => s.address === above).at(-1); }
  const reasoning = step?.rounds?.at(-1)?.model_calls.at(-1)?.reasoning?.trim();
  const [results, setResults] = useState(false), returned = (q.trail ?? []).some((c) => c.outcome.status === "completed" && c.outcome.output);
  return <aside class="as" tabIndex={0} aria-label="Beside the item">
    {q.said && <Block label="The model said"><p class="msaid">{q.said}</p></Block>}
    {reasoning ? <Folded label="Its reasoning"><p class="reasoning">{reasoning}</p></Folded> : null}
    {q.trail?.length ? <Block label="Before it asked"><ol class="trail">{q.trail.map((c) => [<CallRow c={c} />, results ? <Result c={c} /> : null])}</ol>
      {returned ? <button type="button" class="more" aria-expanded={results} onClick={() => setResults(!results)}>What each returned<Icon name="chevron" /></button> : null}</Block> : null}
    {q.limits?.length || q.through ? <Block label="What your answer binds">
      {q.limits?.map((limit) => <LimitBar limit={limit} add={limit.adds} />)}
      <Facts rows={[q.through && ["Through", <><ConnectorChip name={q.through.connector} /><code>{q.through.operation}</code></>]]} />
    </Block> : null}
  </aside>;
}
