/* One loop: what it does and its acts; its last days, one lane a day; what
   waits on the person in it, what it told them, the box to tell it something,
   and its history: its runs, what the person told it with how it was answered,
   and what they decided; its wakes, inputs and authority. */
import type { SetupRequirementContract } from "@runxhq/contracts";
import { useEffect, useRef, useState } from "preact/hooks";
import { rememberLoopSetup, resumeLoopSetup, useLoopSetup } from "../forms/SetupConnections.js";
import { forgetDrafts } from "../forms/setupDrafts.js";
import { SetupDialog } from "../shell/SetupDialog.js";
import { useApp, useCore, useTool, useView } from "../store/app.js";
import { pickToday } from "../store/ui.js";
import { uri, type LoopView, type ScheduleLane } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { answered } from "../runx/source.js";
import { Block, Btn, Chip, Confirm, Facts, Reading, Seg, StateDot, Unread } from "../ui/kit.js";
import { inline } from "../ui/inline.js";
import { goalFacts } from "../ui/goal.js";
import { KIND, OUTCOME, PAUSED, SAID, STATE, TALK, valueWords } from "../ui/labels.js";
import { qid, Track, Usage, waitingSel } from "../ui/marks.js";
import { loopHref, proposalTitle, proposedFor, runHref, skillHref, skillOf } from "../ui/runs.js";
import { laneOf, useMonth } from "../ui/schedule.js";
import { isLoopAction, loopSkill } from "../ui/skills.js";
import { LoopTile } from "../ui/tiles.js";
import { ago, clock, DAY, dayAfter, dayLabel, dayStart, hour, instant, monthShort, when } from "../ui/time.js";
import { WakeLine } from "../ui/wakes.js";
import { waitingIn } from "./Loops.js";
import { Composer } from "./talk/Composer.js";
import { exchanges, Told } from "./talk/Thread.js";
import { useHistory } from "./today/history.js";
import { answersGiven, changedFields, exhibitOf, kindOf, subOf, titleOf } from "./today/requests.js";

/** One loop's days, newest first, each a lane across the hours: the same drawing as Today's chart. */
function LoopChart({ lane }: { readonly lane: ScheduleLane | undefined }) {
  const { now, ui } = useApp(), days = ui.loop.days.value, t = now.value, d0 = dayStart(t), first = dayAfter(d0, 1 - days);
  const wakes = (lane?.wakes ?? []).filter((wake) => instant(wake.started) >= first && instant(wake.started) <= t);
  return <div class={`tl lc ${days > 14 ? "dense" : days > 7 ? "mid" : ""}`} style={{ "--p": (t - d0) / DAY, "--n": 8 }}>
    <div class="chart">
      <div class="tl-head"><div class="ll"><Seg<number> options={[[7, "7 days"], [14, "14"], [28, "28"]]} value={days} pick={(value) => { ui.loop.days.value = value; }} /></div>
        <div class="ruler">{[0, 3, 6, 9, 12, 15, 18, 21].map((h) => <span style={{ left: `${(h / 24) * 100}%` }}>{hour(h)}</span>)}</div></div>
      <div class="lanes">{Array.from({ length: days }, (_, i) => dayAfter(d0, -i)).map((day) => {
        const next = dayAfter(day, 1), count = (lane?.wakes ?? []).filter((wake) => instant(wake.started) >= day && instant(wake.started) < next).length;
        return <div class={`lane ${day === d0 ? "is-today" : ""}`}><span class="ll"><b>{dayLabel(day)}<i class="mon">{` ${monthShort(day)}`}</i></b><em>{count || ""}</em></span><Track lane={lane} d0={day} d1={next} marked /></div>;
      })}</div>
      <Usage wakes={wakes} d0={first} d1={t + 1} n={96} fold={(m) => (m - dayStart(m)) / (dayAfter(m, 1) - dayStart(m))} />
      <i class="now"><b>{clock(t)}</b></i>
    </div>
  </div>;
}

/** A loop's page before anything of it is read, as when the app opens at its address: the page as it will stand, its
    name and where it lives, and quiet bars where the rest goes. */
function LoopReading({ workspace, name }: { readonly workspace: string; readonly name: string }) {
  const { wsNamed } = useCore();
  return <section class="page loop reading" aria-busy="true">
    <header class="lhead2">
      <nav class="loop-path" aria-label="Breadcrumb"><a href="#loops">Loops</a>{wsNamed(workspace) ? <><Icon name="chevron" /><span>{wsNamed(workspace)}</span></> : null}</nav>
      <div class="loop-heading"><div class="loop-identity"><LoopTile workspace={workspace} name={name} cls="xl" /><h1>{name}</h1></div><p class="brief"><Reading w="min(32em, 100%)" /></p></div>
    </header>
  </section>;
}

export function Loop({ workspace, name, resume = false }: { readonly workspace: string; readonly name: string; readonly resume?: boolean }) {
  const { now, ui, commands, draftScope } = useApp(), { today, skills, wsName, wsNamed, skillNamed, isConversation, loopAt } = useCore(), month = useMonth();
  const { data: view, error } = useView<LoopView>(uri.loop(workspace, name));
  const runAction = useTool("loop_run");
  const inspect = useLoopSetup();
  const t = now.value, lane = laneOf(month, workspace, name);
  // Its history's latest entries, and the person's decisions read back as far as the oldest answer among them, so each
  // says what was asked and what they answered.
  const latest = [...(lane?.wakes ?? []).slice(-40).map((wake) => ({ at: instant(wake.started), wake })), ...(lane?.messages ?? []).map((message) => ({ at: instant(message.at), message })), ...(lane?.answers ?? []).map((answer) => ({ at: instant(answer.at), answer }))]
    .sort((a, b) => b.at - a.at).slice(0, 14);
  const oldest = Math.min(...latest.flatMap((entry) => ("answer" in entry ? [entry.at] : [])));
  const decided = useHistory(Number.isFinite(oldest) ? Math.ceil((dayAfter(dayStart(t), 1) - oldest) / DAY) : 1).past;
  const [setup, setSetup] = useState<{ readonly loop: string; readonly revision: string; readonly requirements: readonly SetupRequirementContract[] }>();
  const [checking, setChecking] = useState(false);
  const [setupOpen, setSetupOpen] = useState(false);
  const [setupError, setSetupError] = useState<string>();
  const checkingRef = useRef(false);
  const at = { workspace, loop: name };
  const sheetOpen = !!ui.sheet.value;
  const check = async () => {
    if (!inspect || checkingRef.current) return;
    checkingRef.current = true;
    setChecking(true);
    setSetupOpen(true);
    rememberLoopSetup(at);
    setSetupError(undefined);
    try { setSetup({ loop: name, ...await inspect(at) }); }
    catch (error) { setSetupError(error instanceof Error ? error.message : String(error)); }
    finally { checkingRef.current = false; setChecking(false); }
  };
  useEffect(() => {
    if (view?.written && inspect && !sheetOpen && !setupOpen && (resume || resumeLoopSetup(at))) void check();
  }, [!!view?.written, !!inspect, sheetOpen, setupOpen, resume]);
  // Until its own view is read, the page stands on what the app already holds of it: its summary, as Loops lists it,
  // and its days. What only its file and its record say comes in place when the view does.
  const loop = view?.summary ?? loopAt(workspace, name);
  // A view that couldn't be read says why, in place of a page still waiting on it.
  if (error && !view) return <Unread title={name} error={error} />;
  if (!loop) return <LoopReading workspace={workspace} name={name} />;
  const currentSetup = setup?.loop === name ? setup : view?.setup;
  const file = view?.file, skill = skillOf(loop.calls), held = skillNamed(skill), brief = file?.brief ?? loop.brief;
  // A way its runs ended, as their receipts name it; and how many of its latest ended the way its last did.
  const ended = (outcome: string) => OUTCOME[outcome === "completed" ? "done" : outcome] ?? outcome, holds = loop.runs?.holding?.count ?? 0;
  const bound = loopSkill(skills?.skills ?? [], workspace, file?.calls ?? view?.written?.calls ?? loop.calls);
  const calledSkill = held ?? bound;
  const actionMethods = runAction ? bound?.methods.filter((method) => method.launches?.includes("loop_action")) ?? [] : [];
  const showAction = (method: string, inputs?: Readonly<Record<string, unknown>>) =>
    () => { ui.sheet.value = { mode: "action", workspace, loop: name, method, inputs }; };
  const waiting = (today?.waiting ?? []).filter((run) => run.workspace === workspace && run.loop === name), proposals = (today?.proposals ?? []).filter((p) => p.workspace === workspace
    // What its own runs proposed, and what another's, the conversation's, would do to it.
    && (p.loop === name || proposedFor(p.loop, p.proposal.proposal) === name));
  const closeSetup = () => {
    rememberLoopSetup(at, false);
    if (resume) location.replace(loopHref(workspace, name));
    else setSetupOpen(false);
  };
  const start = async () => {
    if (checkingRef.current) return;
    checkingRef.current = true;
    setChecking(true);
    setSetupError(undefined);
    try {
      const expected_revision = setupOpen ? currentSetup?.revision ?? view?.written?.revision : view?.written?.revision;
      const done = await commands.attempt("loop_start", { workspace, loop: name, ...(expected_revision ? { expected_revision } : {}) });
      if (done.setup?.length && done.setup_revision) {
        setSetup({ loop: name, revision: done.setup_revision, requirements: done.setup });
        rememberLoopSetup(at);
        setSetupOpen(true);
      } else { setSetup(undefined); closeSetup(); commands.toast(answered(done)); }
    } catch (error) {
      const why = error instanceof Error ? error.message : String(error);
      if (setupOpen) setSetupError(why);
      else commands.toast([why]);
    } finally { checkingRef.current = false; setChecking(false); }
  };
  const discardSetup = async () => {
    const revision = currentSetup?.revision;
    if (checkingRef.current || !revision) return;
    checkingRef.current = true;
    setChecking(true);
    setSetupError(undefined);
    try {
      const done = await commands.attempt("loop_remove", { ...at, expected_revision: revision, draft_only: true });
      forgetDrafts(draftScope, ["setup", workspace, name]);
      forgetDrafts(draftScope, ["loop-edit", workspace, name]);
      rememberLoopSetup(at, false);
      location.replace("#loops");
      commands.toast(answered(done));
    } catch (error) {
      setSetupError(error instanceof Error ? error.message : String(error));
    } finally { checkingRef.current = false; setChecking(false); }
  };
  const act = (tool: "loop_run_now" | "loop_stop" | "loop_retry" | "loop_skip") => () => void commands.run(tool, { workspace, loop: name });
  const toToday = (sel: string) => () => { pickToday(ui, sel); location.hash = "#today"; };
  // The messages a run took together are answered once, under the last of them.
  const carries = new Set(exchanges(lane?.messages ?? []).map((said) => said[said.length - 1]));
  const history = latest.map((entry) => {
    if ("wake" in entry) return <WakeLine workspace={workspace} wake={entry.wake} now={t} />;
    if ("message" in entry) return <Told key={entry.message.id ?? entry.message.at} workspace={workspace} lanes={month?.lanes ?? []} message={entry.message} answered={carries.has(entry.message)} />;
    // A decision says what was asked and what the person answered, where runx still reads its run; else the word it kept.
    const a = entry.answer, d = decided.find((x) => x.d.what.kind === "answer" && x.d.what.run === a.run && x.d.at === a.at)?.d, w = d?.what.kind === "answer" ? d.what : undefined;
    const words = w ? [SAID[w.said] ?? w.said, titleOf(w.waited.request), answersGiven(w.waited.request, w.value).join(", ")].filter(Boolean).join(" · ") : SAID[a.said] ?? a.said;
    return <li class="dec"><time>{when(entry.at, t)}</time><span class="who">{a.by.kind === "person" ? "you" : a.by.kind}</span><p>{words}</p></li>;
  });
  const feeds = (file?.wakes_on ?? []).filter((on) => on.feed);
  return <section class="page loop">
    <header class="lhead2">
      <nav class="loop-path" aria-label="Breadcrumb">
        {isConversation(workspace, name) ? <a href="#talk">{TALK}</a> : <a href="#loops">Loops</a>}
        {wsNamed(workspace) ? <><Icon name="chevron" /><span>{wsNamed(workspace)}</span></> : null}
      </nav>
      <div class="loop-heading">
        <div class="loop-identity">
          <LoopTile workspace={workspace} name={name} cls="xl" />
          <h1>{name}</h1>
          <span class="loop-status"><StateDot loop={loop} />{loop.state === "new" ? "Not started" : STATE[loop.state]}</span>
        </div>
        {brief || loop.why ? <p class="brief">{brief ?? inline(loop.why ?? "")}</p> : null}
        <div class="lacts" role="group" aria-label="Loop actions">
          {loop.can.includes("start") ? <Btn cls={loop.state === "new" || view?.pending_revision ? "go" : ""} disabled={!view || checking || !!currentSetup?.requirements.length} onClick={() => void start()}>Start</Btn> : null}
          {loop.can.includes("run_now") ? <Btn cls={loop.state === "new" ? "" : "ink"} onClick={act("loop_run_now")}><Icon name="run" />Run now</Btn> : null}
          {loop.can.includes("stop") ? <Btn onClick={act("loop_stop")}><Icon name="stop" />Stop</Btn> : null}
          {inspect && view?.written && loop.state !== "running" && !currentSetup?.requirements.length ? <Btn disabled={checking} onClick={() => void check()}>{checking ? "Checking setup…" : "Check setup"}</Btn> : null}
          {loop.can.includes("retry") ? <Btn title={PAUSED.retry} onClick={act("loop_retry")}>Retry</Btn> : null}
          {loop.can.includes("skip") ? <Btn title={PAUSED.skip} onClick={act("loop_skip")}>Resume</Btn> : null}
          {!view ? null : view.written ? <Btn onClick={() => { ui.sheet.value = { mode: "edit", workspace, loop: name }; }}>Edit</Btn>
            : <Confirm label="Remove" ask={`Remove ${name}`} says="It has no file, only its record. It stops and leaves your loops; its record and its runs' receipts stay." act={async () => { const done = await commands.attempt("loop_remove", { workspace, loop: name }); commands.toast([done.said]); location.hash = "#loops"; }} />}
          {currentSetup?.requirements.length && !setupOpen ? <button class="btn setup-notice" type="button" onClick={() => void check()}><Icon name="key" />Finish setup</button> : null}
        </div>
      </div>
      <div class="loop-details">
        {loop.calls && <span class="loop-source">Skill {calledSkill ? <a href={skillHref(calledSkill.package)} title={loop.calls}><code>{loop.calls.replace(/^\.\/skills\//, "")}</code></a> : <code>{loop.calls}</code>}</span>}
        {view?.pending_revision && <span>Start to apply changes</span>}
        {waitingIn(loop) > 0 && <span>{waitingIn(loop)} waiting on you</span>}
      </div>
    </header>
    {setupOpen ? <SetupDialog at={{ workspace, loop: name }} revision={currentSetup?.revision}
      requirements={currentSetup?.requirements ?? []} reviewing={checking} error={setupError}
      close={closeSetup} start={loop.can.includes("start") ? () => void start() : undefined} check={inspect ? () => void check() : undefined}
      discard={loop.state === "new" && currentSetup?.revision ? () => void discardSetup() : undefined} /> : null}
    <LoopChart lane={lane} />
    <div class="lbody">
      <div class="lmain">
        {waiting.length || proposals.length ? <Block label="Waiting on you">{[
          ...waiting.flatMap((run) => run.requests.map((q) => { const r = q.waited.request; return { at: instant(q.since), node: <button type="button" class={`row request ${exhibitOf(r)}`} onClick={toToday(run.requests.length > 1 ? waitingSel(run) : qid(run, q))}><span class="ri"><Icon name={exhibitOf(r)} /></span><span class="rm"><b>{titleOf(r, q.trail)}</b><em>{subOf(r) ?? kindOf(r)}</em></span><span class="rr"><b>{ago(t - instant(q.since))}</b><em>{kindOf(r)}</em></span></button> }; })),
          ...proposals.map((p) => ({ at: instant(p.proposal.at), node: <button type="button" class="row request proposal" onClick={toToday(`p:${p.proposal.id}`)}><span class="ri"><Icon name="proposal" /></span><span class="rm"><b>{proposalTitle(p.loop, p.proposal.proposal)}</b><em>{p.proposal.proposal.kind === "new_loop" ? p.proposal.proposal.brief : changedFields(p).join(", ")}</em></span><span class="rr"><b>{ago(t - instant(p.proposal.at))}</b><em>{KIND.proposal}</em></span></button> })),
        ].sort((a, b) => a.at - b.at).map((entry) => entry.node)}</Block> : null}
        {view?.notices?.length ? <Block label="Notices"><ol class="log">{view.notices.slice().reverse().map((notice) => {
          const action = notice.action;
          const available = action && runAction && bound?.methods.some((method) => method.name === action.method && isLoopAction(method));
          return <li class="msg" key={notice.id}>
            <time>{when(instant(notice.at), t)}</time><span class="who">runx</span>
            <span class="ntext">{notice.run ? <a href={runHref(workspace, notice.run)} title={notice.run}>{inline(notice.text)}</a> : inline(notice.text)}
              {available && action ? <Btn onClick={showAction(action.method, action.inputs)}>{action.label ?? `Run ${action.method}`}</Btn> : null}
            </span>
          </li>;
        })}</ol></Block> : null}
        {/* What the person tells the loop is its own box, over the history its words and their answers land in. Who
            answers is said where runx says it: the loop itself, or runx about it. */}
        {loop.can.includes("message") ? <Composer workspace={workspace} loop={name} placeholder={`Talk to ${name}`} shownIn={uri.loop(workspace, name)}
          who={view?.messages_to === undefined ? null : view.messages_to === name ? <><code>{name}</code> answers</> : <>runx answers, about <code>{name}</code></>} /> : null}
        <Block label="History"><ol class="log">{history}</ol></Block>
      </div>
      <aside class="lside">
        {actionMethods.length ? <Block label="Actions"><ul class="plain">{actionMethods.map((method) =>
          <li key={method.name}><Btn onClick={showAction(method.name)}>Run {method.name}</Btn></li>
        )}</ul></Block> : null}
        {loop.runs ? <Block label={loop.runs.of === 1 ? "Its last run" : `Its last ${loop.runs.of} runs`}><Facts rows={[
          // How its latest runs have ended since one ended otherwise: whether what came before still happens. Said when
          // more than its last run, and fewer than all of them, ended that way.
          holds > 1 && holds < loop.runs.of && [`Last ${holds}`, `${ended(loop.runs.holding.outcome)} · since ${when(instant(loop.runs.holding.since), t)}`, loop.runs.holding.outcome === "completed" ? undefined : "bad"] as const,
          ...Object.entries(loop.runs.ended).sort(([, a], [, b]) => b.count - a.count).map(([outcome, { count, last }]) => [ended(outcome), `${count} · ${when(instant(last), t)}`, outcome === "completed" ? undefined : "bad"] as const),
          ["Since", when(instant(loop.runs.since), t)] as const]} /></Block> : null}
        {loop.goal || loop.ends ? <Block label="What it's for"><Facts rows={goalFacts(loop.goal, loop.ends?.written)} /></Block> : null}
        <Block label="Wakes on">{view ? <ul class="plain">{(file?.wakes_on ?? []).map((on) => <li><code>{on.feed ? "feed" : on.webhook ? "webhook" : "clock"}</code>{on.trigger}</li>)}</ul> : <Reading w="14em" />}</Block>
        {file?.inputs && Object.keys(file.inputs).length ? <Block label="Inputs"><Facts rows={Object.entries(file.inputs).map(([key, value]) => [<code>{key}</code>, valueWords(value)] as const)} /></Block> : null}
        {file && (file.authority || file.per_day_usd !== undefined) ? <Block label="Authority"><Facts rows={[
          ["Acts under", file.authority ?? "Workspace default"],
          file.per_day_usd !== undefined && ["Daily spending limit", new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", maximumFractionDigits: 6 }).format(file.per_day_usd)],
        ]} /></Block> : null}
        {feeds.length ? <Block label="Watches"><Facts rows={feeds.map((on) => [on.feed!.feed, on.feed!.read_up_to ?? "–"] as const)} /></Block> : null}
      </aside>
    </div>
  </section>;
}
