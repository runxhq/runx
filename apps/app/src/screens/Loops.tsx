/* Every loop runx serves, one row each: what it calls and wakes on, today
   and its last two weeks, its last run and its next. Grouped by workspace
   when runx serves more than one. */
import { useApp, useCore, type Loop } from "../store/app.js";
import { Icon } from "../ui/icons.js";
import { Btn, Chip, Seg, Unread } from "../ui/kit.js";
import { OUTCOME, STATE } from "../ui/labels.js";
import { History, Track } from "../ui/marks.js";
import { endedAs, live, loopHref, loopSetupHref, outcomeOf } from "../ui/runs.js";
import { readDraft } from "../forms/setupDrafts.js";
import { newLoopDraft, type NewLoopDraft } from "../shell/LoopSheet.js";
import { laneOf, useMonth } from "../ui/schedule.js";
import { LoopTile } from "../ui/tiles.js";
import { ago, dayAfter, dayStart, DAY, hour, instant, when } from "../ui/time.js";
import { inline, plain } from "../ui/inline.js";

/** What waits on the person in a loop: its runs' requests and its proposals. */
export const waitingIn = (loop: Loop | { waiting: number; proposals?: readonly unknown[] }) => loop.waiting + (loop.proposals?.length ?? 0);

type Filter = "all" | "waiting" | "failing" | "off";
const tests: Record<Filter, (loop: Loop) => boolean> = {
  all: () => true,
  waiting: (loop) => waitingIn(loop) > 0,
  failing: (loop) => loop.state === "failing" || loop.state === "couldnt_run",
  off: (loop) => !live(loop.state),
};

export function Loops() {
  const { now, ui, draftScope } = useApp(), { loops, loopsDocs, wsName, unread } = useCore(), month = useMonth();
  if (!loopsDocs && unread.loops) return <Unread title="Loops" error={unread.loops} cls="loops" />;
  const t = now.value, d0 = dayStart(t), many = (loopsDocs?.length ?? 0) > 1, filter = ui.loops.filter.value as Filter;
  const shown = loops.filter(tests[filter] ?? tests.all);
  const draft = !ui.sheet.value && readDraft<NewLoopDraft>(draftScope, newLoopDraft);
  return <section class="page loops">
    <header class="ph"><h1>Loops</h1>
      <Seg<Filter> options={[["all", "All", loops.length], ["waiting", "Waiting on you", loops.filter(tests.waiting).length], ["failing", "Failing", loops.filter(tests.failing).length], ["off", "Off", loops.filter(tests.off).length]]} value={filter} pick={(value) => { ui.loops.filter.value = value; }} />
      <Btn cls="ink" onClick={() => { ui.sheet.value = { mode: "new" }; }}><Icon name={draft ? "arrow" : "plus"} />{draft ? "Resume draft" : "New loop"}</Btn>
    </header>
    <div class="table">
      <div class="tr th"><span>Loop</span><span>Wakes on</span><span class="tday">Today{[6, 12, 18].map((h) => <i style={{ left: `${(h / 24) * 100}%` }}>{hour(h)}</i>)}</span><span>14 days</span><span>Last run</span><span>Next</span><span /></div>
      {shown.map((loop, i) => {
        const setup = loop.state === "new" || loop.why === "Setup required";
        const lane = laneOf(month, loop.workspace, loop.name);
        const last = loop.live ? { at: loop.live.since, cls: loop.live.waits_on === "person" ? "waiting" : loop.live.waits_on === "older_runx" ? "stranded" : "running" } : loop.last ? { at: loop.last.at, cls: outcomeOf(loop.last.ending) } : null, cls = last?.cls ?? "";
        return [
          many && loop.workspace !== shown[i - 1]?.workspace ? <h3 class="sh ws">{wsName(loop.workspace)}<b>{shown.filter((other) => other.workspace === loop.workspace).length}</b></h3> : null,
          <a class="tr" href={setup ? loopSetupHref(loop.workspace, loop.name) : loopHref(loop.workspace, loop.name)}>
            <span class="lname"><LoopTile workspace={loop.workspace} name={loop.name} cls="md" /><span><b class="nm">{loop.name}{setup ? <Chip text={loop.state === "new" ? "Set up" : "Needs setup"} cls="late" /> : loop.state === "running" ? null : <Chip text={STATE[loop.state]} cls={loop.state} />}</b><em>{loop.brief ?? (loop.why ? inline(loop.why) : "")}</em></span></span>
            <span class="won"><code>{loop.calls ?? ""}</code><em>{(loop.wakes_on ?? []).join(" · ")}</em></span>
            <span class="tday" style={{ "--p": (t - d0) / DAY }}><Track lane={lane} d0={d0} d1={dayAfter(d0, 1)} cls="mini" /></span>
            <History lane={lane} />
            <span class="lr last" data-label="Last" title={loop.last?.line ? plain(loop.last.line) : undefined}>{last ? [<b class={cls}>{OUTCOME[!loop.live && loop.last ? endedAs(loop.last.ending) : cls] ?? OUTCOME[cls]}</b>, <em>{when(instant(last.at), t)}</em>] : <em>–</em>}</span>
            <span class="lr next" data-label="Next">{loop.next_wake ? [<b>{when(instant(loop.next_wake), t)}</b>, <em>{ago(instant(loop.next_wake) - t)}</em>] : <em>{lane?.listens ? loop.wakes_on?.[0] ?? "" : "–"}</em>}</span>
            <span class="lw">{waitingIn(loop) ? <i class="you">{waitingIn(loop)}</i> : null}</span>
          </a>,
        ];
      })}
      {shown.length ? null : <div class="nothing">0</div>}
    </div>
  </section>;
}
