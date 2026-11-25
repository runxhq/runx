/* The person's history: what they decided, each with what they said and how
   its run stands since. Today's list keeps what waits; this is where what
   they answered goes, read back as far as a screen asks. */
import { useEffect } from "preact/hooks";

import { useApp, useCore } from "../../store/app.js";
import { uri, type Decided, type TodayView } from "../../runx/views.js";
import { dayAfter, dayStart, instant } from "../../ui/time.js";
import { decidedItems, type DecidedItem } from "./requests.js";

/** The days before today a read of the person's history takes at once: a week. Reading further back adds a week's
    read, so no read grows with how far back the person looks. */
const WEEK = 7;

/** The Today view of each week before today, back `days` days: today's own day is Today's, always current. */
function weeksBack(d0: number, days: number): string[] {
  const out: string[] = [];
  for (let back = 0; back < days - 1; back += WEEK) {
    const until = dayAfter(d0, -back), from = dayAfter(d0, -Math.min(back + WEEK, days - 1));
    out.push(uri.today(new Date(from), new Date(until)));
  }
  return out;
}

/** What the person decided over the last `days` days to the end of today, newest first. The day's decisions are
    Today's own. The weeks before are read while `open`, a week to a read, and each week read is held, so a week
    further back reads one more week, never the whole span again. `reading` says a week asked for isn't in yet. The
    fixtures have one day, which is all their history. */
export function useHistory(days: number, open = true): { readonly past: readonly DecidedItem[]; readonly reading: boolean } {
  const { now, views, fixtures } = useApp(), { today } = useCore(), d0 = dayStart(now.value);
  const weeks = open && !fixtures ? weeksBack(d0, days) : [];
  useEffect(() => { const let_go = weeks.map((address) => views.hold(address)); return () => { for (const go of let_go) go(); }; }, [views, weeks.join(" ")]);
  const read = weeks.map((address) => views.view<TodayView>(address).docs.value?.[0]?.decided);
  const decided: Decided[] = [...(today?.decided ?? []), ...read.flatMap((week) => week ?? [])];
  const all = new Map(decidedItems(decided).map((item) => [item.id, item] as const));
  return { past: [...all.values()].sort((a, b) => instant(b.d.at) - instant(a.d.at)), reading: read.some((week) => !week) };
}
