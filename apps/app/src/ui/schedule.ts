/* The schedule views the screens share: four weeks to today, which the
   Loops table, a loop's days and Today's glance all draw from. */
import { useApp, useView } from "../store/app.js";
import { uri, type ScheduleView } from "../runx/views.js";
import { dayAfter } from "./time.js";

/** The schedule between two instants, held while drawn. */
export const useSchedule = (from: number, until: number) => useView<ScheduleView>(uri.schedule(new Date(from), new Date(until))).data;
/** Four weeks to the end of today. */
export function useMonth() {
  const { now } = useApp(), t = now.value;
  return useSchedule(dayAfter(t, -27), dayAfter(t, 1));
}
export const laneOf = (view: ScheduleView | undefined, workspace: string, name: string) => view?.lanes.find((lane) => lane.workspace === workspace && lane.name === name);
