/* The schedule views the screens share: four weeks to today, which the
   Loops table, a loop's days and Today's glance all draw from. */
import { useApp, useView } from "../store/app.js";
import { uri, type ScheduleView } from "../runx/views.js";
import { dayAfter } from "./time.js";

/** The schedule between two instants, held while drawn. */
export const useSchedule = (from: number, until: number) => useView<ScheduleView>(uri.schedule(new Date(from), new Date(until))).data;
/** Four weeks to the end of today, where `t` falls. */
export const monthAt = (t: number) => uri.schedule(new Date(dayAfter(t, -27)), new Date(dayAfter(t, 1)));
/** Four weeks to the end of today. */
export const useMonth = () => useView<ScheduleView>(monthAt(useApp().now.value)).data;
/** The same four weeks as the app already holds them, never read for this: what a screen draws from while its own
    view is on its way. */
export function useKeptMonth() {
  const { now, views } = useApp();
  return views.view<ScheduleView>(monthAt(now.value)).docs.value?.[0];
}
export const laneOf = (view: ScheduleView | undefined, workspace: string, name: string) => view?.lanes.find((lane) => lane.workspace === workspace && lane.name === name);
