use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Where runx's clock stands in sim mode (contracts/sim-mode.md), in
/// milliseconds since the epoch; `i64::MIN` while it reads the wall clock.
static STANDS_AT: AtomicI64 = AtomicI64::new(i64::MIN);

/// Stand runx's clock at `millis` since the epoch, as an instance in sim mode
/// does at each due time; none returns it to the wall clock. Every time runx
/// observes, a run's events, receipts, admission and a store's commits,
/// then reads that instant. Elapsed time and timeouts stay on the real clock.
pub fn stand_at(millis: Option<i64>) {
    STANDS_AT.store(millis.unwrap_or(i64::MIN), Ordering::SeqCst);
}

/// The instant runx's clock stands at in sim mode, if it does.
#[must_use]
pub fn standing() -> Option<i64> {
    let at = STANDS_AT.load(Ordering::SeqCst);
    (at != i64::MIN).then_some(at)
}

/// The time now as runx observes it: the wall clock, or in sim mode the
/// instant its clock stands at. A provider's signature or an HTTP wait needs
/// the real time, and reads the wall clock itself.
#[must_use]
pub fn now() -> SystemTime {
    match standing() {
        Some(millis) => u64::try_from(millis)
            .ok()
            .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
            .unwrap_or(UNIX_EPOCH),
        None => SystemTime::now(),
    }
}

/// The time now as a turn is told it: the day, the date and the time of day
/// where this machine is, with its zone, as a person there would say it. A
/// turn told the instant in UTC reads the wrong day for half of every day
/// east or west of it, and one told nothing takes the date from its
/// training.
#[cfg(feature = "agent")]
#[must_use]
pub(crate) fn now_in_words() -> String {
    in_words(now(), &jiff::tz::TimeZone::system())
}

/// The instant `at` in `zone`, in words: `Saturday 28 November 2026, 08:30,
/// Australia/Hobart (UTC+11)`. A zone with no name, a fixed offset, is its
/// offset alone.
#[cfg(any(feature = "agent", test))]
pub(crate) fn in_words(at: SystemTime, zone: &jiff::tz::TimeZone) -> String {
    let Ok(instant) = jiff::Timestamp::try_from(at) else {
        let millis = at.duration_since(UNIX_EPOCH).map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        });
        return iso8601_from_unix_millis(millis);
    };
    let there = instant.to_zoned_datetime(zone.clone());
    let when = there.strftime("%A %-d %B %Y, %H:%M");
    // Its offset from UTC, a whole hour said without its minutes.
    let seconds = there.offset().seconds();
    let (sign, behind) = if seconds < 0 {
        ('-', -seconds)
    } else {
        ('+', seconds)
    };
    let (hours, minutes) = (behind / 3600, behind % 3600 / 60);
    let offset = if minutes == 0 {
        format!("UTC{sign}{hours}")
    } else {
        format!("UTC{sign}{hours}:{minutes:02}")
    };
    match zone.iana_name() {
        Some(name) if name != "UTC" => format!("{when}, {name} ({offset})"),
        _ if seconds == 0 => format!("{when}, UTC"),
        _ => format!("{when}, {offset}"),
    }
}

/// Deterministic fixture timestamp for test and oracle callers that must
/// keep receipt content stable. Live runtime paths should call [`now_iso8601`].
pub(crate) const DEFAULT_CREATED_AT: &str = "2026-05-18T00:00:00Z";

pub fn now_iso8601() -> String {
    iso8601_from_unix_millis(now_millis())
}

/// The milliseconds since the epoch now.
pub(crate) fn now_millis() -> i64 {
    standing().unwrap_or_else(wall_millis)
}

/// Epoch milliseconds for external protocol timestamps and expiry.
pub(crate) fn wall_millis() -> i64 {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The milliseconds since the epoch an RFC 3339 time `at` names; none for
/// one that isn't a time.
pub(crate) fn millis_of(at: &str) -> Option<i64> {
    let (days, seconds, nanos) = runx_core::policy::parse_rfc3339_moment(at)?;
    days.checked_mul(86_400_000)?
        .checked_add(seconds.checked_mul(1_000)?)?
        .checked_add(i64::from(nanos / 1_000_000))
}

/// The instant `millis` since the epoch names, as the store writes a time:
/// UTC, to the millisecond, so two of them order as text.
pub(crate) fn iso8601_from_unix_millis(millis: i64) -> String {
    let (year, month, day, hour, minute, second) =
        civil_from_unix_seconds(millis.div_euclid(1_000));
    let millis = millis.rem_euclid(1_000);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

pub(crate) fn iso8601_from_unix_seconds(seconds: i64) -> String {
    let (year, month, day, hour, minute, second) = civil_from_unix_seconds(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_unix_seconds(seconds: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = u32::try_from(day_seconds / 3_600).unwrap_or(0);
    let minute = u32::try_from((day_seconds % 3_600) / 60).unwrap_or(0);
    let second = u32::try_from(day_seconds % 60).unwrap_or(0);
    (year, month, day, hour, minute, second)
}

fn civil_from_days(days_since_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096).div_euclid(365);
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2).div_euclid(153);
    let day = doy - (153 * mp + 2).div_euclid(5) + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(month <= 2);
    (
        i32::try_from(year).unwrap_or(i32::MAX),
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// The instant a relative lookback such as `7d` or `24h` starts, counted back
/// from `as_of` (an RFC 3339 instant) or from now.
pub(crate) fn lookback_since(period: &str, as_of: Option<&str>) -> Result<String, String> {
    let period = period.trim();
    let (amount, unit_seconds) = if let Some(amount) = period.strip_suffix(['d', 'D']) {
        (amount, 86_400)
    } else if let Some(amount) = period.strip_suffix(['h', 'H']) {
        (amount, 3_600)
    } else {
        return Err("period must use d or h units".to_owned());
    };
    let amount = amount
        .parse::<i64>()
        .ok()
        .filter(|amount| *amount > 0)
        .ok_or("period must be a positive duration such as 7d or 24h")?;
    let as_of = as_of.map_or_else(now_iso8601, str::to_owned);
    let (days, seconds, _) = runx_core::policy::parse_rfc3339_moment(&as_of)
        .ok_or("as_of must be an RFC3339 timestamp")?;
    let epoch_seconds = days
        .checked_mul(86_400)
        .and_then(|value| value.checked_add(seconds))
        .and_then(|value| value.checked_sub(amount.saturating_mul(unit_seconds)))
        .ok_or("period is outside the supported timestamp range")?;
    Ok(iso8601_from_unix_seconds(epoch_seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn is told the time where the person is, with its zone: the
    /// instant that is Friday evening in UTC is Saturday morning in Hobart.
    #[test]
    fn the_time_is_said_as_a_person_in_its_zone_would_say_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let at = UNIX_EPOCH + Duration::from_secs(1_795_815_000);
        assert_eq!(
            iso8601_from_unix_seconds(1_795_815_000),
            "2026-11-27T21:30:00Z"
        );
        let hobart = crate::loop_file::named_zone("Australia/Hobart").ok_or("no Hobart")?;
        assert_eq!(
            in_words(at, &hobart),
            "Saturday 28 November 2026, 08:30, Australia/Hobart (UTC+11)"
        );
        assert_eq!(
            in_words(at, &jiff::tz::TimeZone::UTC),
            "Friday 27 November 2026, 21:30, UTC"
        );
        let kolkata = crate::loop_file::named_zone("Asia/Kolkata").ok_or("no Kolkata")?;
        assert_eq!(
            in_words(at, &kolkata),
            "Saturday 28 November 2026, 03:00, Asia/Kolkata (UTC+5:30)"
        );
        let new_york = crate::loop_file::named_zone("America/New_York").ok_or("no New York")?;
        assert_eq!(
            in_words(at, &new_york),
            "Friday 27 November 2026, 16:30, America/New_York (UTC-5)"
        );
        Ok(())
    }
}
