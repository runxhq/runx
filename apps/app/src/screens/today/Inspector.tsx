/* Today's right side: the item picked, whole, with its answers. A request
   is its exhibit and what the answer binds; a run's requests answer together;
   a proposal is its changes, struck and marked; a decision is what was asked,
   what the person said and what came of it; anything else is its facts and
   the loop it belongs to. Answering marks the rows going and moves to the
   next item that waits; with none, the pick stays and follows the answer into
   the day's decisions. */
import { signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useMemo, useRef, useState } from "preact/hooks";

import { rememberLoopSetup, SetupWait } from "../../forms/SetupConnections.js";
import { ConnectorChip } from "../../ui/connector.js";
import { forgetLoopDrafts } from "../../forms/setupDrafts.js";
import { Bare, Control, useForm, type FieldProps } from "../../forms/Form.js";
import { at, type Schema } from "../../forms/schema.js";
import { useApp, useCore, useTool, useView } from "../../store/app.js";
import { pickToday } from "../../store/ui.js";
import type { Args, Executed, Resume, Tool } from "../../runx/source.js";
import { uri, type Decided, type DecidedAnswer, type DecidedProposal, type LoopProposal, type LoopView, type Request, type WaitingProposal, type WaitingRequest, type WaitingRun, type Wake } from "../../runx/views.js";
import { LiveTab } from "../../ui/browser.js";
import { Icon } from "../../ui/icons.js";
import { Block, Btn, Chip, Facts, type Fact } from "../../ui/kit.js";
import { templateFacts } from "../../ui/goal.js";
import { KIND, MANY, OUTCOME, PAUSED, proposedWords, SAID, STATE, STATE_NOW, TALK, UNREADY } from "../../ui/labels.js";
import { History, qid, Track, waitingSel } from "../../ui/marks.js";
import { endedAs, loopHref, proposalTitle, proposedFor, runHref, wakeClass, wakeWord, whyOf, wokenWords } from "../../ui/runs.js";
import { laneOf, useMonth } from "../../ui/schedule.js";
import { LoopName, LoopTile } from "../../ui/tiles.js";
import { tokensIn, tookAll, WakeLine, wakeLine } from "../../ui/wakes.js";
import { ago, clock, dayAfter, dayStart, instant, tok, took, when } from "../../ui/time.js";
import { Aside, besides, EditedBit, Exhibit, LimitBar } from "./Exhibit.js";
import { afterWords, answerOf, answersGiven, askedChanges, byChoice, exhibitOf, kindOf, laidAt, options, questionsOf, saidNo, titleOf, todayItems, waits, wentWrong, type Item, type Option } from "./requests.js";
import { inline } from "../../ui/inline.js";

/** Rows answered and on their way out, by answer: the person can answer the next while the last is on its way. An
    answer's rows are drawn going from the press until Today is read at where it left runx's stores (`until`), when what
    it lists is so; a refusal brings them straight back. */
export type Going = { readonly ids: ReadonlySet<string>; readonly until?: Executed["at"] };
export const leaving = signal<readonly Going[]>([]);
export const isGoing = (id: string) => leaving.value.some((answer) => answer.ids.has(id));

/** Sets an answer's rows going, and returns where to say it landed: at runx's stores it moved, its rows go when Today is
    read there; refused, or having moved none, they're let go at once. */
function goes(ids: readonly string[]) {
  const answer: Going = { ids: new Set(ids) };
  leaving.value = [...leaving.peek(), answer];
  return (at?: Executed["at"]) => {
    leaving.value = leaving.peek().flatMap((going) => (going !== answer ? [going] : at && Object.keys(at).length ? [{ ids: going.ids, until: at }] : []));
  };
}

type At = { readonly workspace: string; readonly loop: string };

function InspHead({ kind, cls, children }: { readonly kind: ComponentChildren; readonly cls: string; readonly children?: ComponentChildren }) {
  const { ui } = useApp();
  return <header class="ih"><button type="button" class="back" aria-label="Back" onClick={() => { ui.picked.value = false; }}><Icon name="arrow" /></button><span class={`ik ${cls}`}>{kind}</span><span class="im">{children}</span></header>;
}
const LoopLink = ({ workspace, name }: { readonly workspace: string; readonly name: string }) => <a class="ll" href={useCore().hrefOf(workspace, name)}><LoopTile workspace={workspace} name={name} /><LoopName workspace={workspace} name={name} tag="span" /></a>;
/** Where an item came from, as its head says it: the loop whose run made it. Talk to runx is none of the person's loops,
    and what it makes says why in its own words, so a head leaves it out. */
function From({ workspace, loop }: { readonly workspace: string; readonly loop?: string }) {
  const { isConversation } = useCore();
  return loop && !isConversation(workspace, loop) ? <LoopLink workspace={workspace} name={loop} /> : null;
}
/** The way from an item to the record of the run behind it, at the head's end: what the run ran, said on hover. */
const Record = ({ workspace, run, calls }: { readonly workspace: string; readonly run: string; readonly calls?: string }) =>
  <a class="rec" href={runHref(workspace, run)} title={calls ? `The record of ${calls}'s run` : "The record of the run behind it"}>Record<Icon name="arrow" /></a>;
const Age = ({ since }: { readonly since: string }) => { const { now } = useApp(); return <span class="age"><b>{ago(now.value - instant(since))}</b><i>{` since ${when(instant(since), now.value)}`}</i></span>; };

/** After an answer, the next item that waits on the person, past a group's own requests: the one below, else the first
    above. With none, the pick stays where it is, and Today moves it to the decision it became. */
function useAdvance() {
  const { ui } = useApp(), { today } = useCore();
  return () => {
    if (!today) return;
    const items = todayItems(today), i = items.findIndex((item) => item.id === ui.today.sel.peek()), current = items[i];
    if (!current) return;
    const next = [...items.slice(i + 1), ...items.slice(0, i)].find((item) => waits(item) && !(current.type === "group" && item.type === "request" && item.run.run === current.run.run));
    if (next) ui.today.sel.value = next.id;
  };
}

/** Sends an answer with its rows going, from the press if they went then. Its toast is the person's own act in words,
    and `after` takes what runx answered; runx's refusal brings the rows and the pick back, and says why. */
function useSend() {
  const { ui, commands } = useApp();
  return async <K extends Tool>(ids: readonly string[], tool: K, args: Args[K], words: readonly (string | null | undefined | false)[], landed = goes(ids), after?: (done: Executed) => void): Promise<boolean> => {
    const from = ui.today.sel.peek();
    try {
      const done = await commands.attempt(tool, args);
      commands.toast(words);
      landed(done.at);
      after?.(done);
      return true;
    } catch (error) {
      commands.toast([error instanceof Error ? error.message : String(error)], true);
      landed();
      ui.today.sel.value = from;
      return false;
    }
  };
}

/** The reason a person gives with an answer, as the command's schema has it, kept as their words; or, once they've
    pressed to ask for changes with nothing in it, what they want changed. */
function useReason(tool: string, pointer: string, asking = false) {
  const command = useTool(tool), field: Schema = (command && at(command, pointer)) ?? { type: "string" };
  return useForm<{ reason: string }>({ type: "object", properties: { reason: field } }, { reason: "" }, { "/reason": { placeholder: asking ? "What should change?" : "Reason, kept as your words", cls: "reason" } });
}

/** Asking for changes takes the person's words: pressed with none, it puts them in the box and says what it wants. */
function useAsking() {
  const [asking, setAsking] = useState(false), foot = useRef<HTMLElement>(null);
  const ask = () => { setAsking(true); requestAnimationFrame(() => foot.current?.querySelector<HTMLElement>(".reason")?.focus()); };
  return { asking, ask, foot };
}

/** The press that asks for changes, beside the answers. */
const AskChanges = ({ onClick }: { readonly onClick: () => void }) => <Btn cls="asks" onClick={onClick}>Ask for changes</Btn>;

/** Whether an answer to a request carries the person's reason: a decision does, and a question's answer or a retry is
    its value alone, which runx refuses with anything beside it. */
const takesReason = (r: Request) => r.kind === "approval" || r.kind === "purchase";

function Foot({ run, qs }: { readonly run: WaitingRun; readonly qs: readonly WaitingRequest[] }) {
  const { asking, ask, foot } = useAsking();
  const { ui } = useApp(), advance = useAdvance(), send = useSend(), reason = useReason("answer", "/answers/approvals/each/reason", asking);
  // The rows that go with the answer: each request's, and the run's own once every request of it is answered.
  const first = qs[0].waited.request, n = qs.length, ids = [...(n === run.requests.length ? [waitingSel(run)] : []), ...qs.map((q) => qid(run, q))];
  const answer = (option: Option) => {
    if (ids.some(isGoing)) return;
    const words = reason.value.reason.trim();
    // Changes are asked in the person's words: with none yet, the box is put before them.
    if (option.changes && !words) { ask(); return; }
    const why = (takesReason(first) && words) || undefined, edits = ui.edits.peek();
    const answers: Resume = option.close ? { close: { outcome: "declined" } }
      : option.changes ? { approvals: Object.fromEntries(qs.map((q) => [q.waited.address, { request_digest: q.waited.request_digest, approved: false, changes: words }])) }
      : { approvals: Object.fromEntries(qs.map((q) => {
      const given = option.approval!(why), revise = edits.get(qid(run, q));
      return [q.waited.address, { request_digest: q.waited.request_digest, ...given, ...(revise && given.approved ? { revise } : {}) }];
    })) };
    const edited = qs.some((q) => edits.has(qid(run, q)));
    const rest = new Map(edits); for (const q of qs) rest.delete(qid(run, q)); ui.edits.value = rest;
    const landed = goes(ids);
    // What the person did, in a word: a decision as runx will record it, a choice as they chose it.
    const given = option.approval?.(), did = option.close ? "Stopped the run" : option.changes ? SAID["changes asked"] : given?.approved === true ? SAID.approved : given?.approved === false ? SAID.declined : first.kind === "retry" ? SAID["sent again"] : option.label;
    // The rows go first, then the pick moves on and the answer is sent.
    setTimeout(() => {
      // What it was done to, as the list names it: one request by its title, several by how many and whose.
      const what = n > 1 ? [`${n} ${MANY[exhibitOf(first)]}`, run.loop ?? run.skill] : [titleOf(first, qs[0].trail)];
      const sending = send(ids, "answer", { workspace: run.workspace, run: run.run, answers }, [did, edited ? "edited" : null, ...what], landed);
      advance();
      void sending;
    }, 170);
  };
  // Questions answered by a form are answered one request at a time.
  if (!options(first).length) return <footer class="if"><em class="dim">{n > 1 ? "Each is answered on its own: open it by its number." : ""}</em></footer>;
  if (ids.some(isGoing)) return <footer class="if"><em class="dim">Sending your answer…</em></footer>;
  // What a model made can be asked to change, in the person's words, and comes back to them made again.
  const changes: Option | null = takesReason(first) && qs.every((q) => q.waited.changes) ? { label: "Ask for changes", changes: true } : null;
  return <footer class="if" ref={foot}>
    {options(first).map((option, i) => <Btn cls={option.primary ? "go" : ""} kbd={i === 0 ? "A" : undefined} onClick={() => answer(option)}>{n > 1 ? `${option.label} ×${n}` : option.label}</Btn>)}
    {changes ? <AskChanges onClick={() => answer(changes)} /> : null}
    {takesReason(first) ? <Bare form={reason} pointer="/reason" /> : null}
  </footer>;
}

/** A question's choices as buttons, one pressed; pressing it again lets it go. A choice's detail is said on hover. */
function Choices({ value, set, schema, invalid, details }: FieldProps & { readonly details: ReadonlyMap<string, string> }) {
  return <div class="choices" role="radiogroup" aria-invalid={invalid || undefined}>{(schema?.enum ?? []).map(String).map((label) =>
    <button type="button" role="radio" aria-checked={value === label} class={value === label ? "on" : ""} title={details.get(label)} onClick={() => set(value === label ? undefined : label)}>{label}</button>)}</div>;
}
/** The person's own words for a question; left empty, they're no answer. */
const Words = ({ value, set, invalid, placeholder }: FieldProps & { readonly placeholder: string }) =>
  <textarea class="words" rows={2} value={String(value ?? "")} placeholder={placeholder} aria-invalid={invalid || undefined} onInput={(e) => { const text = (e.target as HTMLTextAreaElement).value; set(text || undefined); }} />;

/** A request of several questions, or one that takes the person's words: a form drawn on the question's paper, its value
    runx's answer, each question's error under it, and runx's refusal kept on the paper until the person answers again.
    The paper and the press that answers it, for wherever the request is drawn. */
function useQuestions(run: WaitingRun, q: WaitingRequest) {
  const { commands } = useApp(), advance = useAdvance();
  const r = q.waited.request as Extract<Request, { kind: "input" }>;
  const schema = useMemo(() => questionsOf(r), [q.waited.request_digest]);
  const question = (pointer: string) => r.questions.find((x) => x.id === pointer.split("/")[1]);
  const form = useForm<Record<string, { option?: string; text?: string }>>(schema, {}, {
    "/*/option": { render: (field) => <Choices {...field} details={new Map((question(field.pointer)?.options ?? []).flatMap((o) => (o.detail ? [[o.label, o.detail] as const] : [])))} /> },
    "/*/text": { render: (field) => <Words {...field} placeholder={question(field.pointer)?.options?.length ? "Or in your own words" : "Your answer"} /> },
  });
  // A refusal stays on the form, by its question; an answer runx took goes as any other does.
  const answer = () => form.submit(async (value) => {
    const given = answerOf(value);
    const done = await commands.attempt("answer", { workspace: run.workspace, run: run.run, answers: { approvals: { [q.waited.address]: { request_digest: q.waited.request_digest, value: given } } } });
    commands.toast([SAID.answered, answersGiven(r, given).join(", ")]);
    goes([qid(run, q)])(done.at);
    advance();
  });
  const paper = <div class="ask">
      {run.loop && <div class="who"><LoopTile workspace={run.workspace} name={run.loop} /><LoopName workspace={run.workspace} name={run.loop} tag="span" /></div>}
      {r.questions.map((x) => {
        const at = `/${x.id}`, error = form.error(at) ?? form.error(`${at}/option`) ?? form.error(`${at}/text`);
        return <div class={`aq ${error ? "invalid" : ""}`}>
          <p>{x.prompt}{x.required ? null : <em class="opt">if you like</em>}</p>{x.description && <p class="dim">{x.description}</p>}
          {schema.properties?.[x.id]?.properties?.option ? <Control form={form} pointer={`${at}/option`} /> : null}
          {schema.properties?.[x.id]?.properties?.text ? <Control form={form} pointer={`${at}/text`} /> : null}
          {error ? <em class="ferr" role="alert">{error}</em> : null}
        </div>;
      })}
      {form.foot ? <p class="ferr" role="alert">{form.foot}</p> : null}
    </div>;
  return { r, paper, foot: <footer class="if"><Btn cls="go" kbd="A" disabled={form.busy} onClick={() => void answer()}>Answer</Btn></footer> };
}
function QuestionsInsp({ run, q }: { readonly run: WaitingRun; readonly q: WaitingRequest }) {
  const { r, paper, foot } = useQuestions(run, q);
  return <article class="insp">
    <InspHead kind={[<Icon name="question" />, kindOf(r)]} cls="you">
      <From workspace={run.workspace} loop={run.loop} /><Age since={q.since} /><Record workspace={run.workspace} run={run.run} calls={`${run.skill}#${run.method}`} />
    </InspHead>
    <div tabIndex={0} aria-label="The item" class={`ib${besides(q) ? "" : " lone"}`}><div class="ex"><LiveTab workspace={run.workspace} run={run.run} />{paper}</div><Aside q={q} run={run} /></div>
    {foot}
  </article>;
}

function RequestInsp({ run, q }: { readonly run: WaitingRun; readonly q: WaitingRequest }) {
  const r = q.waited.request, kind = exhibitOf(r), key = qid(run, q);
  if (r.kind === "setup") return <article class="insp">
    <InspHead kind="Setup required" cls="you">
      <From workspace={run.workspace} loop={run.loop} /><Age since={q.since} /><Record workspace={run.workspace} run={run.run} calls={`${run.skill}#${run.method}`} />
    </InspHead>
    <div class="ib lone"><div class="ex"><SetupWait workspace={run.workspace} run={run.run} waited={q.waited} /></div></div>
  </article>;
  if (r.kind === "input" && !byChoice(r)) return <QuestionsInsp key={key} run={run} q={q} />;
  return <article class="insp">
    <InspHead kind={[<Icon name={kind} />, kindOf(r), r.kind === "approval" && kind !== "purchase" && <em>{kind}</em>]} cls="you">
      <EditedBit keys={[key]} /><From workspace={run.workspace} loop={run.loop} /><Age since={q.since} /><Record workspace={run.workspace} run={run.run} calls={`${run.skill}#${run.method}`} />
    </InspHead>
    <div tabIndex={0} aria-label="The item" class={`ib${besides(q) ? "" : " lone"}`}><div class="ex"><LiveTab workspace={run.workspace} run={run.run} /><Exhibit r={r} rkey={key} run={run} /></div><Aside q={q} run={run} /></div>
    <Foot run={run} qs={[q]} />
  </article>;
}

function GroupInsp({ run }: { readonly run: WaitingRun }) {
  const { ui } = useApp();
  const first = run.requests[0], kind = exhibitOf(first.waited.request), keys = run.requests.map((q) => qid(run, q));
  const labels = [...new Set(run.requests.flatMap((q) => (q.limits ?? []).map((limit) => limit.label)))];
  return <article class="insp">
    <InspHead kind={[<Icon name={kind} />, kindOf(first.waited.request), <em>{`${run.requests.length} ${MANY[kind]}`}</em>]} cls="you">
      <EditedBit keys={keys} /><From workspace={run.workspace} loop={run.loop} /><Age since={first.since} /><Record workspace={run.workspace} run={run.run} calls={`${run.skill}#${run.method}`} />
    </InspHead>
    <div tabIndex={0} aria-label="The item" class={`ib stack${labels.length || first.through ? "" : " lone"}`}>
      <div class="ex">{run.requests.map((q, i) => <div class="one"><button type="button" class="n" title={KIND[q.waited.request.kind]} onClick={() => { ui.today.sel.value = qid(run, q); ui.picked.value = true; }}>{i + 1}</button><Exhibit r={q.waited.request} rkey={qid(run, q)} run={run} /></div>)}</div>
      {labels.length || first.through ? <aside class="as"><Block label="What your answer binds">
        {labels.map((label) => { const each = run.requests.flatMap((q) => (q.limits ?? []).filter((l) => l.label === label)); return <LimitBar limit={each[0]} add={each.reduce((sum, l) => sum + (l.adds ?? 0), 0)} />; })}
        <Facts rows={[first.through && ["Through", <><ConnectorChip name={first.through.connector} /><code>{first.through.operation}</code></>]]} />
      </Block></aside> : null}
    </div>
    <Foot run={run} qs={run.requests} />
  </article>;
}

/** Text before and after a change: what both keep, with what goes struck and what comes marked. */
function Change({ before, after }: { readonly before: string; readonly after: string }) {
  let start = 0, end = 0;
  while (start < before.length && start < after.length && before[start] === after[start]) start++;
  while (end < before.length - start && end < after.length - start && before[before.length - 1 - end] === after[after.length - 1 - end]) end++;
  const gone = before.slice(start, before.length - end), come = after.slice(start, after.length - end);
  if (!before || (gone && come && gone.length + come.length > after.length)) return <>{before ? <p class="before">{before}</p> : null}<p class="after"><ins>{after}</ins></p></>;
  return <>{gone ? <p class="before">{gone}</p> : null}<p class="after">{after.slice(0, start)}{come ? <ins>{come}</ins> : null}{after.slice(after.length - end)}</p></>;
}

/** What wakes a loop, as its facts say it. */
const wakesRow = (wakes: readonly string[] | undefined): Fact => !!wakes?.length && ["Wakes", <ul class="plain">{wakes.map((wake) => <li>{wake}</li>)}</ul>];

/** What a proposal would write: a change to its loop's file, struck and marked against the file as it stands, or the
    loop it would make. */
function Proposed({ workspace, loop: by, proposal }: { readonly workspace: string; readonly loop: string; readonly proposal: LoopProposal }) {
  // Only a change is drawn against the file it changes: a start or a removal acts on its loop whole, drawn as the file
  // the run read writes it, which the loop's record keeps once it's removed, and as it stands now while it does.
  const { now } = useApp(), { loopAt } = useCore(), t = now.value;
  const pr = proposal.proposal, loop = proposedFor(by, pr), file = useView<LoopView>(pr.kind === "change" ? uri.loop(workspace, loop) : null).data?.file;
  // Each field a change writes, against the loop as it stands: an empty authority is the workspace's standing one, an
  // empty goal or end takes it away, and a daily limit of zero meters nothing.
  const listed = pr.kind === "change" ? loopAt(workspace, loop) : undefined, none = "none";
  const pairs: [string, string, string][] = pr.kind === "change"
    ? [...(pr.brief != null ? [["brief", file?.brief ?? "", pr.brief] as [string, string, string]] : []), ...Object.entries(pr.inputs ?? {}).map(([key, value]) => [`inputs.${key}`, String(file?.inputs?.[key] ?? ""), value === null ? none : String(value)] as [string, string, string]),
      ...(pr.on != null ? [["on", (listed?.wakes_on ?? []).join(" · "), proposal.wakes_on?.join(" · ") ?? ""] as [string, string, string]] : []),
      ...(pr.authority != null ? [["authority", file?.authority ?? "standing", pr.authority || "standing"] as [string, string, string]] : []),
      ...(pr.per_day_usd != null ? [["per_day_usd", file?.per_day_usd ? `$${file.per_day_usd}` : none, pr.per_day_usd ? `$${pr.per_day_usd}` : none] as [string, string, string]] : []),
      ...(pr.goal != null ? [["goal", listed?.goal?.says ?? none, typeof pr.goal.says === "string" ? pr.goal.says : none] as [string, string, string]] : []),
      ...(pr.ends != null ? [["ends", listed?.ends?.written ?? none, pr.ends || none] as [string, string, string]] : [])]
    : [];
  const on = proposal.acts_on, stands = on ? loopAt(workspace, loop) : undefined, ended = stands?.last && endedAs(stands.last.ending);
  return <div class="propose">
    <div class="who"><LoopTile workspace={workspace} name={loop} calls={on?.calls} />{proposalTitle(loop, pr)}</div>
    {pairs.map(([field, before, after]) => <div class="chg"><code>{field}</code><Change before={before} after={after} /></div>)}
    {on ? <Facts rows={[["Calls", <code>{on.calls}</code>], on.brief && ["Brief", on.brief],
      wakesRow(on.wakes_on),
      stands && ["Now", stands.why ? `${STATE[stands.state]}: ${stands.why}` : STATE[stands.state]],
      stands?.last && ended && ["Last run", `${OUTCOME[ended] ?? ended}, ${when(instant(stands.last.at), t)}`]]} /> : null}
    {pr.kind === "new_loop" ? <Facts rows={[["Name", pr.name], pr.from && ["From", <code>{pr.from}</code>], ["Calls", <code>{pr.calls}</code>], ["Brief", pr.brief],
      ...templateFacts(pr.template),
      wakesRow(proposal.wakes_on),
      ...Object.entries(pr.inputs ?? {}).map(([key, value]) => [<code>{key}</code>, typeof value === "string" ? value : JSON.stringify(value)] as const)]} /> : null}
  </div>;
}
/** Why a run proposed what it did, in its words, under who proposed it: its loop, or runx for Talk to runx. */
function WhyProposed({ pr, workspace, by }: { readonly pr: LoopProposal["proposal"]; readonly workspace: string; readonly by?: string }) {
  const { isConversation } = useCore();
  return "why" in pr && pr.why?.trim() ? <Block label={`Why ${!by || isConversation(workspace, by) ? "runx" : by} proposes it`}><p class="msaid">{inline(pr.why)}</p></Block> : null;
}

/** A proposal's answers: accept it into its loop's file, or decline it, with the person's reason if they give one. */
function ProposalFoot({ p }: { readonly p: WaitingProposal }) {
  const { asking, ask, foot } = useAsking();
  const { draftScope } = useApp(), advance = useAdvance(), send = useSend(), reason = useReason("proposal_decline", "/why", asking);
  const pr = p.proposal.proposal, id = `p:${p.proposal.id}`, words = proposedWords(pr.kind), target = proposedFor(p.loop, pr);
  // An accepted removal forgets the loop's drafts, as the person's own removal does; an accepted start that needs setup
  // first goes on to it at the loop it starts, as a loop the person makes does.
  const accepted = (done: Executed) => {
    if (pr.kind === "remove") forgetLoopDrafts(draftScope, p.workspace, target);
    if (pr.kind === "start" && done.setup?.length) {
      location.hash = loopHref(p.workspace, target);
      rememberLoopSetup({ workspace: p.workspace, loop: target });
    }
  };
  const decide = (tool: "proposal_accept" | "proposal_decline", label: string) => () => {
    if (isGoing(id)) return;
    const why = reason.value.reason.trim() || undefined;
    const sending = send([id], tool, { workspace: p.workspace, loop: p.loop, proposal: p.proposal.id, ...(tool === "proposal_decline" && why ? { why } : {}) }, [label, proposalTitle(p.loop, pr)],
      undefined, tool === "proposal_accept" ? accepted : undefined);
    advance();
    void sending;
  };
  // A change or a new loop holds what its maker wrote, which it proposes again changed as the person asks.
  const changeable = pr.kind === "change" || pr.kind === "new_loop";
  const askChanges = () => {
    if (isGoing(id)) return;
    const changes = reason.value.reason.trim();
    if (!changes) { ask(); return; }
    const sending = send([id], "proposal_decline", { workspace: p.workspace, loop: p.loop, proposal: p.proposal.id, changes }, [SAID["changes asked"], proposalTitle(p.loop, pr)]);
    advance();
    void sending;
  };
  if (isGoing(id)) return <footer class="if"><em class="dim">Sending your answer…</em></footer>;
  return <footer class="if" ref={foot}>
    {p.proposal.outdated ? null : <Btn cls="go" kbd="A" onClick={decide("proposal_accept", words.accepted)}>{words.accept}</Btn>}
    <Btn onClick={decide("proposal_decline", words.declined)}>{words.decline}</Btn>
    {changeable ? <AskChanges onClick={askChanges} /> : null}
    <Bare form={reason} pointer="/reason" />
  </footer>;
}

function ProposalInsp({ p }: { readonly p: WaitingProposal }) {
  const pr = p.proposal.proposal;
  return <article class="insp">
    <InspHead kind={[<Icon name="proposal" />, KIND.proposal, p.proposal.outdated && <em>outdated</em>]} cls="you">
      <From workspace={p.workspace} loop={p.loop} /><Age since={p.proposal.at} /><Record workspace={p.workspace} run={p.proposal.run} />
    </InspHead>
    <div tabIndex={0} aria-label="The item" class="ib">
      <div class="ex"><Proposed workspace={p.workspace} loop={p.loop} proposal={p.proposal} /></div>
      <aside class="as"><WhyProposed pr={pr} workspace={p.workspace} by={p.loop} /></aside>
    </div>
    <ProposalFoot p={p} />
  </article>;
}

/** What a run asks of the person, drawn outside Today's window on the same paper with the same answers: a turn of the
    conversation asks in its thread, and what's answered there leaves what waits as it does from here. */
export function Asked({ run, q }: { readonly run: WaitingRun; readonly q: WaitingRequest }) {
  const r = q.waited.request, key = qid(run, q), { nameOf } = useCore();
  if (r.kind === "setup") return <div class="asked"><SetupWait workspace={run.workspace} run={run.run} waited={q.waited} who={run.loop ? nameOf(run.workspace, run.loop) : undefined} /></div>;
  if (r.kind === "input" && !byChoice(r)) return <AskedQuestions key={key} run={run} q={q} />;
  return <div class="asked"><Exhibit r={r} rkey={key} run={run} /><Foot run={run} qs={[q]} /></div>;
}
function AskedQuestions({ run, q }: { readonly run: WaitingRun; readonly q: WaitingRequest }) {
  const { paper, foot } = useQuestions(run, q);
  return <div class="asked">{paper}{foot}</div>;
}
/** A proposal a run made, the same way. */
export const AskedProposal = ({ p }: { readonly p: WaitingProposal }) => <div class="asked"><Proposed workspace={p.workspace} loop={p.loop} proposal={p.proposal} /><ProposalFoot p={p} /></div>;

/** A question as it was answered: each prompt, its choices with the one taken pressed, and the person's own words. */
function Answered({ r, value, at }: { readonly r: Extract<Request, { kind: "input" }>; readonly value: unknown; readonly at: { readonly workspace: string; readonly loop?: string } }) {
  const given = (value && typeof value === "object" ? value : {}) as Record<string, { option?: string; text?: string } | undefined>;
  return <div class="ask answered">
    {at.loop && <div class="who"><LoopTile workspace={at.workspace} name={at.loop} /><LoopName workspace={at.workspace} name={at.loop} tag="span" /></div>}
    {r.questions.map((x) => { const a = given[x.id]; return <div class="aq">
      <p>{x.prompt}</p>
      {x.options?.length ? <div class="choices">{x.options.map((o) => <button type="button" disabled class={a?.option === o.label ? "on" : ""}>{o.label}</button>)}</div> : null}
      {a?.text ? <p class="said">{a.text}</p> : null}
      {a ? null : <p class="dim">Left unanswered</p>}
    </div>; })}
  </div>;
}

/** What an answer was given as: its reason, what it asked to change, and what was revised before approving. */
type Given = { readonly reason?: unknown; readonly changes?: unknown; readonly revise?: Readonly<Record<string, unknown>> };
const givenOf = (value: unknown): Given => (value && typeof value === "object" ? value : {}) as Given;
/** What was asked, as it was answered, wherever an answer is read: a question with its choices and the words given
    it, anything else as its exhibit, which reads as it was approved and can't be edited. */
export const AnsweredExhibit = ({ r, value, rkey, at }: { readonly r: Request; readonly value: unknown; readonly rkey: string; readonly at: { readonly workspace: string; readonly loop?: string } }) =>
  (r.kind === "input" ? <Answered r={r} value={value} at={at} /> : <Exhibit r={r} rkey={rkey} run={at} revised={givenOf(value).revise ?? {}} />);
/** The words that came with an answer: its reason, what it asked to change, and which fields were changed before
    approving. `mine`, they're the reader's own. */
export function AnswerWords({ value, mine = true }: { readonly value: unknown; readonly mine?: boolean }) {
  const given = givenOf(value);
  return <>
    {typeof given.reason === "string" && given.reason ? <Block label={mine ? "Your reason" : "The reason given"}><p class="msaid">{given.reason}</p></Block> : null}
    {typeof given.changes === "string" && given.changes ? <Block label={mine ? "What you asked to change" : "What was asked to change"}><p class="msaid">{given.changes}</p></Block> : null}
    {given.revise && Object.keys(given.revise).length ? <Block label={mine ? "You changed" : "Changed before approving"}><p class="dim">{Object.keys(given.revise).join(", ")}</p></Block> : null}
  </>;
}

/** What came of an answer: how its run stands since, in a sentence, with its line or why it stopped. */
function After({ d, w }: { readonly d: Decided; readonly w: DecidedAnswer }) {
  const { now } = useApp(), { nameOf } = useCore(), t = now.value, a = w.after, who = d.loop ? nameOf(d.workspace, d.loop) : w.skill;
  const head = a.as === "running" ? `${who} is going on with it.` : a.as === "waiting" ? `${who} went on, and asks you something again.`
    : a.outcome === "completed" ? `${who} finished at ${when(instant(a.at), t)}.` : w.said === "declined" ? `${who} stopped there, at ${when(instant(a.at), t)}.` : `${who} ended ${afterWords(a)} at ${when(instant(a.at), t)}.`;
  const bad = wentWrong(d);
  return <Block label="What happened next">
    <p class={`then${bad ? " bad" : ""}`}>{a.as === "running" ? <i class="dot live" /> : null}{head}</p>
    {a.as === "ended" && a.line && w.said !== "declined" ? <p class="msaid">{inline(a.line)}</p> : null}
    {a.as === "ended" && bad && a.why && a.why !== a.line ? <p class="msaid bad">{inline(a.why)}</p> : null}
  </Block>;
}

/** Something the person decided today: what was asked, as they answered it, and what came of it. */
function DecidedInsp({ d }: { readonly d: Decided }) {
  const { now, ui, commands } = useApp(), { today, loopAt, hrefOf, isConversation } = useCore(), t = now.value, no = saidNo(d), asked = askedChanges(d);
  const head = (kind: string, run: string, calls?: string) => <InspHead kind={[<Icon name={asked ? "proposal" : no ? "cross" : "check"} />, kind]} cls={no || asked ? "" : "ok"}>
    <From workspace={d.workspace} loop={d.loop} /><span class="age">{`you, ${when(instant(d.at), t)}`}</span><Record workspace={d.workspace} run={run} calls={calls} />
  </InspHead>;
  const openLoop = d.loop ? <Btn href={hrefOf(d.workspace, d.loop)}>{isConversation(d.workspace, d.loop) ? `Open ${TALK}` : "Manage loop"}</Btn> : null;
  if (d.what.kind === "proposal") {
    const w: DecidedProposal = d.what, pr = w.proposal.proposal, words = proposedWords(pr.kind), target = proposedFor(d.loop ?? "Its loop", pr);
    // A change, a start or a removal acts on the loop it names, as it stands now: gone once removed.
    const names = pr.kind === "change" || pr.kind === "start" || pr.kind === "remove", acted = names ? loopAt(d.workspace, target) : undefined;
    const made = pr.kind === "new_loop" && w.accepted ? loopAt(d.workspace, pr.name) : undefined;
    // What it acted on is the loop it names, not the conversation that proposed it.
    const then = pr.kind === "done" ? (w.accepted ? `${d.loop ?? "Its loop"} stopped.` : `${d.loop ?? "Its loop"} went on.`)
      : w.changes ? "Your words went back to what proposed it, to propose it again with them."
      : !w.accepted ? "Nothing changed."
      : pr.kind === "start" ? (!acted ? `${target} is removed now.` : `${target} ${STATE_NOW[acted.state]}${acted.state === "running" ? "" : " now"}.`)
      : pr.kind === "remove" ? `${target} was removed. Its record stays.`
      : pr.kind !== "new_loop" ? `${target}'s file has it, from its next wake.`
      : !made ? `${pr.name} was made.` : made.state === "new" ? `${pr.name} is made and not started: it wakes once you start it.` : made.state === "running" ? `${pr.name} is made and started.` : `${pr.name} is made, and ${STATE[made.state].toLowerCase()}.`;
    return <article class="insp">
      {head(w.accepted ? words.accepted : w.changes ? SAID["changes asked"] : words.declined, w.proposal.run)}
      <div tabIndex={0} aria-label="The item" class="ib">
        <div class="ex"><Proposed workspace={d.workspace} loop={d.loop ?? ""} proposal={w.proposal} /></div>
        <aside class="as"><WhyProposed pr={pr} workspace={d.workspace} by={d.loop} />{w.words?.trim() ? <Block label={w.changes ? "What you asked to change" : "Your words"}><p class="msaid">{w.words}</p></Block> : null}<Block label="What happened next"><p class="then">{then}</p></Block></aside>
      </div>
      <footer class="if">
        {made?.can.includes("start") ? <Btn cls="go" kbd="A" onClick={() => void commands.run("loop_start", { workspace: d.workspace, loop: made.name })}>{`Start ${made.name}`}</Btn> : null}
        {made ? <Btn href={loopHref(d.workspace, made.name)}>{`Manage ${made.name}`}</Btn>
          : acted ? <Btn href={loopHref(d.workspace, acted.name)}>{`Manage ${acted.name}`}</Btn> : names ? null : openLoop}
      </footer>
    </article>;
  }
  if (d.what.kind === "close") {
    const w = d.what;
    return <article class="insp">
      {head("Stopped", w.run, `${w.skill}#${w.method}`)}
      <div tabIndex={0} aria-label="The item" class="ib plain"><div class="ex">
        <div class="about"><Facts rows={[["Run", <code>{`${w.skill}#${w.method}`}</code>], ["Stopped", when(instant(d.at), t)], ["Since", "Nothing more of it ran. What it had already changed stays changed."]]} />
          {d.loop && <Glance workspace={d.workspace} name={d.loop} />}</div>
      </div></div>
      <footer class="if"><Btn kbd="↵" href={runHref(d.workspace, w.run)}>Open run</Btn>{openLoop}</footer>
    </article>;
  }
  const w: DecidedAnswer = d.what, r = w.waited.request;
  const again = w.after.as === "waiting" ? today?.waiting.find((run) => run.run === w.run) : undefined;
  return <article class="insp">
    {head(SAID[w.said] ?? w.said, w.run, `${w.skill}#${w.method}`)}
    <div tabIndex={0} aria-label="The item" class="ib">
      <div class="ex"><AnsweredExhibit r={r} value={w.value} rkey={`d:${w.run}/${w.waited.address}`} at={d} /></div>
      <aside class="as"><After d={d} w={w} /><AnswerWords value={w.value} /></aside>
    </div>
    <footer class="if">
      {again ? <Btn cls="go" kbd="A" onClick={() => pickToday(ui, waitingSel(again))}>See what it asks</Btn> : null}
      <Btn kbd={again ? undefined : "↵"} href={runHref(d.workspace, w.run)}>Open run</Btn>{openLoop}
    </footer>
  </article>;
}

/** A loop at a glance: its state, brief, today and last two weeks. Talk to runx has none: nobody starts or stops it,
    what it calls is runx's own, and the panel's head already leads to it. */
function Glance({ workspace, name }: { readonly workspace: string; readonly name: string }) {
  const { now } = useApp(), { loopAt, hrefOf, isConversation } = useCore(), month = useMonth(), loop = loopAt(workspace, name);
  if (!loop || isConversation(workspace, name)) return null;
  const lane = laneOf(month, workspace, name), d0 = dayStart(now.value);
  return <div class="glance">
    <a class="gh" href={hrefOf(workspace, name)}><LoopTile workspace={workspace} name={name} /><LoopName workspace={workspace} name={name} /><code>{loop.calls}</code><Chip text={STATE[loop.state]} cls={loop.state} /></a>
    {loop.brief && <p class="brief">{loop.brief}</p>}
    <div class="gt"><span>Today</span><Track lane={lane} d0={d0} d1={dayAfter(d0, 1)} cls="mini" /></div>
    <div class="gt"><span>14 days</span><History lane={lane} /></div>
  </div>;
}

function FactsInsp({ icon, kind, cls, at, rows, children }: { readonly icon: string; readonly kind: string; readonly cls: string; readonly at: At | null; readonly rows: readonly Fact[]; readonly children?: ComponentChildren }) {
  return <article class="insp">
    <InspHead kind={[<Icon name={icon} />, kind]} cls={cls}>{at && <LoopLink workspace={at.workspace} name={at.loop} />}</InspHead>
    <div tabIndex={0} aria-label="The item" class="ib plain"><div class="ex">{at ? <div class="about"><Facts rows={rows} /><Glance workspace={at.workspace} name={at.loop} /></div> : <Facts rows={rows} />}</div></div>
    {children ? <footer class="if">{children}</footer> : null}
  </article>;
}

/** With nothing picked, the window is the day so far: each loop that ran today on a line, in the chart's order, with
    how many runs it made, how long they worked and what they read, any that didn't simply end, and what its last one
    said. A line opens to its runs, each as its loop's history has it. The head counts nothing: the day's head line
    already says how many ran to an end, and a third number beside it would be of something else. A day nothing has
    run in yet is left clear. */
function Ran() {
  const { now, ui } = useApp(), month = useMonth(), t = now.value, d0 = dayStart(t), open = ui.today.open.value;
  const loops = (month?.lanes ?? []).map((lane) => ({ lane, wakes: lane.wakes.filter((wake) => { const at = instant(wake.started); return at >= d0 && at <= t; }).reverse() })).filter((loop) => loop.wakes.length);
  if (!loops.length) return <article class="insp none"><div class="nil"><img src={`${import.meta.env.BASE_URL}runx.svg`} alt="" /></div></article>;
  const toggle = (key: string) => () => { const next = new Set(open); if (!next.delete(key)) next.add(key); ui.today.open.value = next; };
  return <article class="insp">
    <InspHead kind={[<Icon name="run" />, "Ran today"]} cls="" />
    <div tabIndex={0} aria-label="The day's runs" class="ib plain"><div class="ex"><ol class="ran">{loops.map(({ lane, wakes }) => {
      const key = `${lane.workspace}/${lane.name}`, shown = open.has(key), line = wakeLine(wakes[0]);
      return <li key={key}>
        <button type="button" aria-expanded={shown} onClick={toggle(key)}>
          <span class="of"><LoopTile workspace={lane.workspace} name={lane.name} /><LoopName workspace={lane.workspace} name={lane.name} /></span>
          <span class="k">{wakes.length === 1 ? "1 run" : `${wakes.length} runs`}</span><em class="n took">{tookAll(wakes)}</em><em class="n">{tokensIn(wakes)}</em>
          <span class="said">{unsettled(wakes).map(([word, k]) => <b class={word}>{wakes.length === 1 ? OUTCOME[word] : `${k} ${OUTCOME[word].toLowerCase()}`}</b>)}{line ? <span class="line">{line}</span> : null}</span>
          <time>{when(instant(wakes[0].started), t)}</time><Icon name="chevron" />
        </button>
        {shown ? <ol class="log">{wakes.map((wake) => <WakeLine key={wake.run} workspace={lane.workspace} wake={wake} now={t} />)}</ol> : null}
      </li>;
    })}</ol></div></div>
  </article>;
}
/** The runs among these that didn't simply end done, by their word and how many: what's still open first, then what
    went wrong, then what was ended some other way. An ending with no word of its own reads as done, as its line does. */
function unsettled(wakes: readonly Wake[]): [string, number][] {
  const count = new Map<string, number>();
  for (const wake of wakes) { const word = wakeWord(wake); if (word !== "done" && OUTCOME[word]) count.set(word, (count.get(word) ?? 0) + 1); }
  const first = ["waiting", "running", "failed", "couldnt_run"], place = (word: string) => (first.indexOf(word) + 1 || first.length + 1);
  return [...count].sort((a, b) => place(a[0]) - place(b[0]));
}

export function Inspector({ item }: { readonly item: Item | undefined }) {
  const { now, commands } = useApp(), { loopAt, hrefOf, isConversation, nameOf } = useCore(), t = now.value;
  if (!item) return <Ran />;
  const open = (at: At) => <Btn href={hrefOf(at.workspace, at.loop)}>{isConversation(at.workspace, at.loop) ? `Open ${TALK}` : "Manage loop"}</Btn>;
  const runNow = (at: At) => { const loop = loopAt(at.workspace, at.loop); return loop?.can.includes("run_now") ? <Btn kbd="R" onClick={() => void commands.run("loop_run_now", { workspace: at.workspace, loop: at.loop })}>Run now</Btn> : null; };
  switch (item.type) {
    // Each request is its own: what's opened beside one, a call's output or what it binds, isn't open on the next.
    case "request": return <RequestInsp key={`${item.run.workspace}/${item.id}`} run={item.run} q={item.q} />;
    case "group": return <GroupInsp run={item.run} />;
    case "proposal": return <ProposalInsp p={item.p} />;
    case "decided": return <DecidedInsp key={item.id} d={item.d} />;
    case "unready": {
      const u = item.u, path = laidAt(u);
      // A workspace runx couldn't read, its store or where it lies: its fix is the person's, at a terminal, and runx's
      // why is all the app says of it. Its row is the read's own, so it has no since. A store names no loop, its loops
      // being in it; a folder that doesn't load names each whose file is still there, by a name alone, since none of
      // them has a page while it doesn't.
      if (u.what === "store" || u.what === "workspace") return <FactsInsp icon="failing" kind="Not ready" cls="bad" at={null} rows={[["Why", inline(u.why), "bad"], path ? ["Where", <code>{path}</code>] : ["Workspace", <code>{u.name}</code>],
        u.loops.length > 0 && ["Loops", <span class="cl">{u.loops.map((full) => { const cut = full.lastIndexOf("/"); return <i>{nameOf(full.slice(0, cut), full.slice(cut + 1))}</i>; })}</span>]]} />;
      return <FactsInsp icon="failing" kind="Not ready" cls="bad" at={null} rows={[["Why", inline(u.why), "bad"], [UNREADY[u.what], u.name], ["Since", when(instant(u.since), t)], ["Loops", <span class="cl">{u.loops.map((full) => { const cut = full.indexOf("/"), name = full.slice(cut + 1); return <a href={hrefOf(full.slice(0, cut), name)}>{nameOf(full.slice(0, cut), name)}</a>; })}</span>]]}><Btn href="#settings">Open settings</Btn></FactsInsp>; }
    case "failing": {
      const f = item.f, loop = loopAt(f.workspace, f.loop), at = { workspace: f.workspace, loop: f.loop };
      // A loop runx paused waits on the person: it runs again when they retry, or moves past its batch when they skip.
      if (f.paused) return <FactsInsp icon="failing" kind={STATE.paused} cls="bad" at={f} rows={[["Reason", inline(f.why), "bad"], ["Since", when(instant(f.since), t)], ["In a row", `${f.in_a_row}×`]]}>
        {loop?.can.includes("retry") ? <Btn cls="go" kbd="A" title={PAUSED.retry} onClick={() => void commands.run("loop_retry", at)}>Retry</Btn> : null}
        {loop?.can.includes("skip") ? <Btn title={PAUSED.skip} onClick={() => void commands.run("loop_skip", at)}>Resume</Btn> : null}{open(f)}
      </FactsInsp>;
      return <FactsInsp icon="failing" kind="Failing" cls="bad" at={f} rows={[["Reason", inline(f.why), "bad"], ["Since", when(instant(f.since), t)], ["In a row", `${f.in_a_row}×`], f.retry_at && ["Next", when(instant(f.retry_at), t)]]}>{runNow(f)}{open(f)}{loop?.can.includes("stop") ? <Btn onClick={() => void commands.run("loop_stop", at)}>Stop loop</Btn> : null}</FactsInsp>;
    }
    case "overdue": { const o = item.o; return <FactsInsp icon="overdue" kind="Overdue" cls="late" at={o} rows={[["Why", inline(o.why), "late"], ["Due", when(instant(o.due), t)], ["Late by", ago(t - instant(o.due))], o.queued ? ["Queued", `${o.queued}×`] : null]}>{open(o)}</FactsInsp>; }
    case "changed": {
      const c = item.c, run = c.run;
      return <FactsInsp icon="changed" kind="Told you" cls="" at={c} rows={[["What", inline(c.text)], ["At", when(instant(c.at), t)]]}>
        {run ? <Btn kbd="↵" href={runHref(c.workspace, run)}>Open run</Btn> : null}{open(c)}
      </FactsInsp>;
    }
    case "next": { const e = item.e; return <FactsInsp icon="next" kind="Scheduled" cls="" at={e} rows={[["At", when(instant(e.at), t)], ["In", ago(instant(e.at) - t)], ["On", e.what]]}>{runNow(e)}{open(e)}</FactsInsp>; }
    default: {
      const { lane, wake } = item, cls = wakeClass(wake), start = instant(wake.started), end = wake.ended ? instant(wake.ended.at) : null, why = whyOf(wake.ended?.ending), at = { workspace: lane.workspace, loop: lane.name };
      return <FactsInsp icon="run" kind={OUTCOME[cls]} cls={cls === "failed" || cls === "couldnt_run" ? "bad" : cls === "waiting" ? "you" : ""} at={at}
        rows={[wake.line && ["What", inline(wake.line)], ["Run", <code>{wake.run}</code>], ["Method", <code>{lane.calls ?? ""}</code>], ["Woken by", wokenWords(wake.woken_by)], wake.late && ["Due", `${clock(instant(wake.late.due))}${wake.late.away ? ` · runx was off until ${clock(instant(wake.late.away.until))}` : ""}`, "late"], ["Started", when(start, t)], end && ["Took", took((end - start) / 1000)], why && ["Reason", inline(why), "bad"], wake.usage && ["Model", `${tok(wake.usage.tokens.input_tokens)} in · ${tok(wake.usage.tokens.output_tokens)} out · ${tok(wake.usage.tokens.cached_input_tokens ?? 0)} cached`]]}>
        <Btn kbd="↵" href={runHref(lane.workspace, wake.run)}>Open run</Btn>{open(at)}
      </FactsInsp>;
    }
  }
}
