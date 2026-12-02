//! When a clock trigger's times fall (§5.3). `every` counts from its
//! anchor; a time of day and a cron schedule resolve in their IANA zone. A
//! local time that doesn't exist, when clocks go forward, runs at the first
//! instant after the gap; one that happens twice, when they go back, runs at
//! the first.

use chrono::{DateTime, Duration, Timelike, Utc};
use jiff::civil;
use std::time::SystemTime;

use crate::file::Trigger;

/// The time now as runx observes it: the wall clock, or in sim mode the due
/// time its clock stands at (contracts/sim-mode.md).
#[must_use]
pub fn now() -> DateTime<Utc> {
    runx_runtime::clock_now().into()
}

/// The most occurrences one catch-up counts. Past it, the count says "at
/// least" this many.
pub const COUNT_BOUND: u32 = 10_000;

/// The first time `trigger` falls strictly after `after`, counting `every`
/// from `anchor`. None for a trigger that isn't a time, or a schedule with
/// no time left.
#[must_use]
pub fn next_after(
    trigger: &Trigger,
    anchor: DateTime<Utc>,
    after: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    match trigger {
        Trigger::Every(span) => {
            let step = span.0.num_milliseconds();
            if step <= 0 {
                return None;
            }
            let elapsed = (after - anchor).num_milliseconds();
            let steps = if elapsed < 0 { 0 } else { elapsed / step + 1 };
            anchor.checked_add_signed(Duration::milliseconds(steps.checked_mul(step)?))
        }
        Trigger::At { at, days, tz } => {
            let local_after = zoned(after, tz).ok()?.date();
            let time = civil::Time::new(
                at.hour().try_into().ok()?,
                at.minute().try_into().ok()?,
                0,
                0,
            )
            .ok()?;
            (0..9).find_map(|offset| {
                let date = local_after
                    .checked_add(jiff::Span::new().days(offset))
                    .ok()?;
                if !days.is_empty()
                    && !days.iter().any(|day| {
                        day.num_days_from_monday() as i8 == date.weekday().to_monday_zero_offset()
                    })
                {
                    return None;
                }
                resolve(tz, date.to_datetime(time))
                    .ok()
                    .filter(|instant| *instant > after)
            })
        }
        Trigger::Cron { schedule, tz, .. } => {
            let next = schedule
                .find_next_occurrence(&zoned(after, tz).ok()?, false)
                .ok()?;
            SystemTime::try_from(next.timestamp()).ok().map(Into::into)
        }
        Trigger::Feed { .. } | Trigger::Webhook { .. } => None,
    }
}

/// The last time `trigger` falls at or before `at_most`, counting `every`
/// from `anchor`: the time [`next_after`] gives from just before it. None for
/// a trigger that isn't a time, or one with no time by then.
#[must_use]
pub fn last_at_or_before(
    trigger: &Trigger,
    anchor: DateTime<Utc>,
    at_most: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    match trigger {
        Trigger::Every(span) => {
            let step = span.0.num_milliseconds();
            let elapsed = (at_most - anchor).num_milliseconds();
            if step <= 0 || elapsed < 0 {
                return None;
            }
            anchor.checked_add_signed(Duration::milliseconds((elapsed / step).checked_mul(step)?))
        }
        Trigger::At { at, days, tz } => {
            let local_at_most = zoned(at_most, tz).ok()?.date();
            let time = civil::Time::new(
                at.hour().try_into().ok()?,
                at.minute().try_into().ok()?,
                0,
                0,
            )
            .ok()?;
            (0..9).find_map(|offset| {
                let date = local_at_most
                    .checked_sub(jiff::Span::new().days(offset))
                    .ok()?;
                if !days.is_empty()
                    && !days.iter().any(|day| {
                        day.num_days_from_monday() as i8 == date.weekday().to_monday_zero_offset()
                    })
                {
                    return None;
                }
                resolve(tz, date.to_datetime(time))
                    .ok()
                    .filter(|instant| *instant <= at_most)
            })
        }
        Trigger::Cron { schedule, tz, .. } => {
            let last = schedule
                .find_previous_occurrence(&zoned(at_most, tz).ok()?, true)
                .ok()?;
            SystemTime::try_from(last.timestamp()).ok().map(Into::into)
        }
        Trigger::Feed { .. } | Trigger::Webhook { .. } => None,
    }
}

pub(super) use crate::file::{resolve, zoned};

/// The times of a trigger that came due: those after its frontier and at or
/// before now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    /// The latest of them, however many came before it.
    pub latest: DateTime<Utc>,
    /// How many there were, at most [`COUNT_BOUND`].
    pub count: u32,
}

/// What of `trigger` came due between `covered_until` and `now`.
#[must_use]
pub fn due(
    trigger: &Trigger,
    anchor: DateTime<Utc>,
    covered_until: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<Due> {
    let first = next_after(trigger, anchor, covered_until)?;
    if first > now {
        return None;
    }
    // The latest is found where it falls; only the count stops at its bound.
    let latest = last_at_or_before(trigger, anchor, now)
        .filter(|latest| *latest >= first)
        .unwrap_or(first);
    let (mut at, mut count) = (first, 1);
    while count < COUNT_BOUND && at < latest {
        match next_after(trigger, anchor, at) {
            Some(next) if next <= latest => {
                at = next;
                count += 1;
            }
            _ => break,
        }
    }
    Some(Due { latest, count })
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::{due, next_after};
    use crate::file::{LoopFile, Trigger};

    fn utc(text: &str) -> Result<DateTime<Utc>, chrono::ParseError> {
        Ok(DateTime::parse_from_rfc3339(text)?.with_timezone(&Utc))
    }

    fn trigger(on: &str) -> Result<Trigger, Box<dyn std::error::Error>> {
        let file = LoopFile::parse(format!("calls: a#b\nbrief: x\non: [{on}]\n").as_bytes())?;
        Ok(file.on.into_iter().next().ok_or("no trigger")?)
    }

    #[test]
    fn every_counts_from_its_anchor_and_catch_up_counts_what_it_missed()
    -> Result<(), Box<dyn std::error::Error>> {
        let every = trigger("{every: 1h}")?;
        let anchor = utc("2026-11-17T00:00:00Z")?;
        assert_eq!(
            next_after(&every, anchor, utc("2026-11-17T00:30:00Z")?),
            Some(utc("2026-11-17T01:00:00Z")?)
        );
        assert_eq!(
            next_after(&every, anchor, utc("2026-11-17T01:00:00Z")?),
            Some(utc("2026-11-17T02:00:00Z")?)
        );
        let missed = due(&every, anchor, anchor, utc("2026-11-17T05:10:00Z")?).ok_or("none due")?;
        assert_eq!(
            (missed.latest, missed.count),
            (utc("2026-11-17T05:00:00Z")?, 5)
        );
        assert!(
            due(
                &every,
                anchor,
                utc("2026-11-17T05:00:00Z")?,
                utc("2026-11-17T05:10:00Z")?
            )
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn a_time_of_day_runs_once_on_the_days_clocks_change() -> Result<(), Box<dyn std::error::Error>>
    {
        // Hobart: clocks go forward at 02:00 on 4 October 2026 and back at
        // 03:00 on 5 April 2026.
        let forward = trigger("{at: '02:30', tz: Australia/Hobart}")?;
        let anchor = utc("2026-10-01T00:00:00Z")?;
        let gap = next_after(&forward, anchor, utc("2026-10-03T15:00:00Z")?).ok_or("none")?;
        // 02:30 doesn't exist that day; it runs at 03:00 AEDT, 16:00 UTC.
        assert_eq!(gap, utc("2026-10-03T16:00:00Z")?);
        let back = trigger("{at: '02:30', tz: Australia/Hobart}")?;
        let twice = next_after(&back, anchor, utc("2026-04-04T14:00:00Z")?).ok_or("none")?;
        // 02:30 happens twice; it runs at the first, AEDT, 15:30 UTC.
        assert_eq!(twice, utc("2026-04-04T15:30:00Z")?);
        let after = next_after(&back, anchor, twice).ok_or("none")?;
        assert_eq!(after, utc("2026-04-05T16:30:00Z")?, "and once only");
        let weekdays = trigger("{at: '08:00', days: [mon], tz: UTC}")?;
        assert_eq!(
            next_after(&weekdays, anchor, utc("2026-11-17T09:00:00Z")?),
            Some(utc("2026-11-23T08:00:00Z")?)
        );
        Ok(())
    }

    #[test]
    fn a_catch_up_past_its_count_still_finds_the_latest_time_where_it_fell()
    -> Result<(), Box<dyn std::error::Error>> {
        // Away from New Year's Day to Sunday 28 December: the last weekday
        // wake fell on Friday, two days before, and more than the bound came
        // before it.
        let from = utc("2025-01-01T00:00:00Z")?;
        let sunday = utc("2025-12-28T12:00:00Z")?;
        let friday_close = utc("2025-12-26T16:55:00Z")?;
        for on in [
            "{cron: '*/5 9-16 * * 1-5', tz: UTC}",
            "{at: '16:55', days: [mon, tue, wed, thu, fri], tz: UTC}",
        ] {
            let weekdays = trigger(on)?;
            let missed = due(&weekdays, from, from, sunday).ok_or("none due")?;
            assert_eq!(missed.latest, friday_close, "{on}");
        }
        let cron = due(
            &trigger("{cron: '*/5 9-16 * * 1-5', tz: UTC}")?,
            from,
            from,
            sunday,
        )
        .ok_or("none due")?;
        assert_eq!(
            cron.count,
            super::COUNT_BOUND,
            "the count stops at its bound"
        );
        let every = trigger("{every: 7m}")?;
        let missed = due(&every, from, from, sunday).ok_or("none due")?;
        assert_eq!(
            missed.latest,
            super::last_at_or_before(&every, from, sunday).ok_or("none")?
        );
        assert!(missed.latest <= sunday && sunday - missed.latest < chrono::Duration::minutes(7));
        Ok(())
    }

    #[test]
    fn a_cron_schedule_resolves_in_its_zone() -> Result<(), Box<dyn std::error::Error>> {
        let cron = trigger("{cron: '0 9 * * 1-5', tz: Australia/Hobart}")?;
        let anchor = utc("2026-11-01T00:00:00Z")?;
        // Tuesday 17 November, 10:00 in Hobart: next is Wednesday 09:00 AEDT.
        assert_eq!(
            next_after(&cron, anchor, utc("2026-11-16T23:00:00Z")?),
            Some(utc("2026-11-17T22:00:00Z")?)
        );
        Ok(())
    }
}
