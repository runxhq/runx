/* Times as a person reads them: every view's time is an RFC 3339 instant, and
   each is drawn in the person's own zone and words. Instants are milliseconds
   since the epoch throughout the app. */
const pad = (n: number) => String(n).padStart(2, "0");
const DAY = 86400000;

const WEEKDAY = new Intl.DateTimeFormat(undefined, { weekday: "short" });
const LONG = new Intl.DateTimeFormat(undefined, { weekday: "long", day: "numeric", month: "long" });
const SHORT = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short" });
const MONTH = new Intl.DateTimeFormat(undefined, { month: "long" });
const MONTH_SHORT = new Intl.DateTimeFormat(undefined, { month: "short" });
const DATED = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short", year: "numeric" });

export const instant = (at: string) => Date.parse(at);
/** Local midnight of the day `t` falls in. */
export function dayStart(t: number): number { const d = new Date(t); d.setHours(0, 0, 0, 0); return d.getTime(); }
/** Local midnight `days` days after the day `t` falls in, whatever the clocks did between. */
export function dayAfter(t: number, days: number): number { const d = new Date(dayStart(t)); d.setDate(d.getDate() + days); return d.getTime(); }
export const clock = (t: number) => { const d = new Date(t); return `${pad(d.getHours())}:${pad(d.getMinutes())}`; };
/** An hour of the day as a chart's ruler marks it: 00 to 23. */
export const hour = (h: number) => pad(h);
/** A date with the time on it, as every screen writes the two together: "28 Nov, 01:13". */
const timed = (date: string, t: number) => `${date}, ${clock(t)}`;
export const sameDay = (a: number, b: number) => dayStart(a) === dayStart(b);
export const dayLabel = (t: number) => `${WEEKDAY.format(t)} ${new Date(t).getDate()}`;
export const longDay = (t: number) => LONG.format(t).replace(",", "");
export const shortDay = (t: number) => SHORT.format(t);
export const monthName = (t: number) => MONTH.format(t);
export const monthShort = (t: number) => MONTH_SHORT.format(t);
/** A day by its weekday and its date: "Sat 21 Nov". */
export const dayDate = (t: number) => `${dayLabel(t)} ${monthShort(t)}`;
/** A day that may be years off, with its year: "21 Nov 2026". */
export const yearDay = (t: number) => DATED.format(t);
/** A calendar date as a view writes one, `2026-11-21`, as any other day with its year. Words that aren't such a date
    are kept as they are: a memory's date is its writer's own. */
export function calendar(date: string): string {
  const [, y, m, d] = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date) ?? [];
  return y ? yearDay(new Date(Number(y), Number(m) - 1, Number(d)).getTime()) : date;
}
/** An instant that may be years old: its date with the year, and its time. */
export const stamp = (t: number) => timed(yearDay(t), t);

/** An instant near `now` in the fewest words: its time today, its weekday this week, else its date. */
export function when(t: number, now: number): string {
  if (sameDay(t, now)) return clock(t);
  return thisWeek(t, now) ? `${WEEKDAY.format(t)} ${clock(t)}` : timed(SHORT.format(t), t);
}
/** The same instant at a glance, where there's room for a word: its time today, else its weekday, else its date. */
export const soon = (t: number, now: number) => (sameDay(t, now) ? clock(t) : thisWeek(t, now) ? WEEKDAY.format(t) : SHORT.format(t));
/** Whether a weekday alone names the day `t` falls in, from `now`. */
function thisWeek(t: number, now: number) { const days = Math.round((dayStart(t) - dayStart(now)) / DAY); return days < 7 && days > -6; }
/** A span of time, as long as it is. */
export function ago(span: number): string {
  const mins = Math.max(0, Math.round(span / 60000));
  if (mins < 1) return "now";
  if (mins < 60) return `${mins}m`;
  if (mins < 1440) return `${Math.floor(mins / 60)}h ${pad(mins % 60)}m`;
  return `${Math.floor(mins / 1440)}d ${Math.floor((mins % 1440) / 60)}h`;
}
export const took = (secs: number) => (secs < 60 ? `${Math.round(secs)} s` : secs < 3600 ? `${Math.floor(secs / 60)}m ${pad(Math.round(secs % 60))}s` : `${Math.floor(secs / 3600)}h ${pad(Math.floor((secs % 3600) / 60))}m`);
export const ms = (n: number | null | undefined) => (n == null ? "" : n < 1000 ? `${Math.round(n)} ms` : n < 60000 ? `${(n / 1000).toFixed(1)} s` : took(n / 1000));
export const tok = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e4 ? `${Math.round(n / 1e3)}k` : n >= 1e3 ? `${(n / 1e3).toFixed(1)}k` : String(n));
export const num = (n: number) => n.toLocaleString();
export { DAY };
