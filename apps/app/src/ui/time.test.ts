import { describe, expect, it } from "vitest";

import { calendar, clock, dayAfter, dayStart, shortDay, stamp, when, yearDay } from "./time.js";

describe("times as a person reads them", () => {
  const now = new Date(2026, 10, 21, 17, 9).getTime(), at = (days: number, h: number, m: number) => dayAfter(now, days) + (h * 60 + m) * 60000;

  it("says an instant near now in the fewest words, and a date with its time one way", () => {
    expect(when(at(0, 17, 13), now)).toBe("17:13");
    expect(when(at(1, 1, 13), now)).toMatch(/^\S+ 01:13$/);
    expect(when(at(7, 1, 13), now)).toBe(`${shortDay(at(7, 1, 13))}, 01:13`);
    expect(stamp(at(-400, 18, 4))).toBe(`${yearDay(at(-400, 18, 4))}, ${clock(at(-400, 18, 4))}`);
  });

  it("writes a view's calendar date as any other day, and keeps words that aren't one", () => {
    expect(calendar("2026-11-21")).toBe(yearDay(dayStart(now)));
    expect(calendar("last March")).toBe("last March");
  });
});
