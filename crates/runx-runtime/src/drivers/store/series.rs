//! A series (`store.md`): a stream whose keys are UTC days, `YYYY-MM-DD`,
//! each day's events the measures a refresh took of it, read over any span.
//!
//! An event's data is `{version, final?, values?, hours?, items?}`:
//! `values` a measure's value for the day, a number or a list of ids;
//! `hours` its 24 UTC hours, where its source gives times; `items` small
//! lists of events, each with its instant `at`. A day's events fold in
//! version order, the newest that gives a value, an hour or a list winning,
//! so a refresh appends only what it measured and loses nothing measured
//! before. Only events of the version asked fold: a view that changes what
//! its measures mean never mixes the two. A day is final once an event says
//! so, and its hours are measured to its newest event's whole hour until
//! then.
//!
//! A read names any span. Each measure is taken from whole closed days
//! where the span covers them and from hours where it covers part of a day,
//! compared with the span of the same length just before, and said in words
//! that name what it covered and what isn't kept, so a reply quotes its
//! dates and works none out.

use std::collections::{BTreeMap, BTreeSet};

use runx_contracts::{JsonNumber, JsonObject, JsonValue};

use super::StoreError;
use super::model::{EventRecord, text};

pub(super) const HOUR: i64 = 3_600_000;
pub(super) const DAY: i64 = 24 * HOUR;
/// The longest span read, in days; the span before it is as long again.
const MOST_DAYS: i64 = 400;
/// The most items a list gives from one span, the newest first.
const MOST_ITEMS: usize = 500;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// How a measure adds up over a span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Sum,
    Distinct,
    Average,
    Standing,
    Share,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Sum => "sum",
            Self::Distinct => "distinct",
            Self::Average => "average",
            Self::Standing => "standing",
            Self::Share => "share",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Grain {
    Hour,
    Day,
}

/// A span to the last one measured: whole hours, or whole UTC days.
#[derive(Clone, Copy, Debug)]
pub(super) enum Last {
    Hours(i64),
    Days(i64),
}

pub(super) struct Measure<'a> {
    pub key: &'a str,
    pub kind: Kind,
    /// A share's sums: `of` among `among`.
    pub of: Option<&'a str>,
    pub among: Option<&'a str>,
}

/// What a read asks, its inputs checked.
pub(super) struct Asked<'a> {
    pub version: u64,
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
    pub last: Option<Last>,
    pub measures: Vec<Measure<'a>>,
    pub items: Vec<&'a str>,
    pub grain: Option<Grain>,
}

/// One day, its events folded.
#[derive(Clone, Debug, Default)]
pub(super) struct Day {
    pub start: i64,
    pub closed: bool,
    pub measured_at: i64,
    pub values: BTreeMap<String, JsonValue>,
    pub hours: BTreeMap<String, Vec<JsonValue>>,
    pub items: BTreeMap<String, Vec<JsonValue>>,
}

impl Day {
    /// Up to when it's measured in whole hours: its end once closed, else its newest measure's hour.
    pub(super) fn through(&self) -> i64 {
        if self.closed {
            self.start + DAY
        } else {
            floor_hour(self.measured_at).min(self.start + DAY)
        }
    }
}

const fn floor_hour(at: i64) -> i64 {
    at.div_euclid(HOUR) * HOUR
}

const fn start_of_day(at: i64) -> i64 {
    at.div_euclid(DAY) * DAY
}

/// The day a key names, as its midnight: none for a key that isn't a UTC date.
pub(super) fn day_of(key: &str) -> Option<i64> {
    let date: jiff::civil::Date = key.parse().ok()?;
    (date.to_string() == key).then(|| {
        date.to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .ok()
            .map(|at| at.timestamp().as_millisecond())
    })?
}

/// A day's key: its date.
pub(super) fn key_of(start: i64) -> String {
    let (year, month, day, ..) = civil(start);
    format!("{year:04}-{month:02}-{day:02}")
}

fn civil(at: i64) -> (i16, i8, i8, i8, i8) {
    let zoned = jiff::Timestamp::from_millisecond(at)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    (
        zoned.year(),
        zoned.month(),
        zoned.day(),
        zoned.hour(),
        zoned.minute(),
    )
}

fn version_of(data: &JsonObject) -> Option<u64> {
    data.get("version").and_then(JsonValue::as_u64)
}

/// A day's events, in version order, folded under `version`: none when none is of it.
pub(super) fn fold(start: i64, events: &[EventRecord], version: u64) -> Option<Day> {
    let mut day: Option<Day> = None;
    for event in events
        .iter()
        .filter(|event| version_of(&event.data) == Some(version))
    {
        let held = day.get_or_insert_with(|| Day {
            start,
            ..Day::default()
        });
        held.measured_at = crate::time::millis_of(&event.committed_at)
            .unwrap_or(held.measured_at)
            .max(held.measured_at);
        if event.data.get("final").and_then(JsonValue::as_bool) == Some(true) {
            held.closed = true;
        }
        if let Some(values) = event.data.get("values").and_then(JsonValue::as_object) {
            for (key, value) in values
                .iter()
                .filter(|(_, value)| !matches!(value, JsonValue::Null))
            {
                held.values.insert(key.clone(), value.clone());
            }
        }
        if let Some(hours) = event.data.get("hours").and_then(JsonValue::as_object) {
            for (key, list) in hours {
                let Some(list) = list.as_array() else {
                    continue;
                };
                let slots = held
                    .hours
                    .entry(key.clone())
                    .or_insert_with(|| vec![JsonValue::Null; 24]);
                for (slot, value) in slots.iter_mut().zip(list) {
                    if !matches!(value, JsonValue::Null) {
                        *slot = value.clone();
                    }
                }
            }
        }
        if let Some(items) = event.data.get("items").and_then(JsonValue::as_object) {
            for (name, list) in items {
                if let Some(list) = list.as_array() {
                    held.items.insert(name.clone(), list.clone());
                }
            }
        }
    }
    day
}

/// The span measured, in whole hours, with the span before it and the offset its words are in.
#[derive(Clone, Copy, Debug)]
pub(super) struct Span {
    pub from: i64,
    pub to: i64,
    pub previous: (i64, i64),
    offset: i64,
    year: i16,
}

/// The instant `text` names, and the offset it names: a UTC date is its
/// midnight, the next one when it ends a span; an ISO 8601 date-time naming
/// no offset is UTC.
fn instant(text: &str, end: bool, name: &str) -> Result<(i64, Option<i64>), StoreError> {
    let said = text.trim();
    let neither = || {
        StoreError::invalid(format!(
            "{name} is neither a UTC date (YYYY-MM-DD) nor an ISO 8601 instant: {said}"
        ))
    };
    if let Some(start) = day_of(said) {
        return Ok((start + if end { DAY } else { 0 }, None));
    }
    let offset = if said.ends_with(['Z', 'z']) {
        Some(0)
    } else {
        said.get(said.len().saturating_sub(6)..)
            .filter(|tail| tail.starts_with(['+', '-']) && tail.as_bytes().get(3) == Some(&b':'))
            .and_then(|tail| {
                let hours: i64 = tail.get(1..3)?.parse().ok()?;
                let minutes: i64 = tail.get(4..6)?.parse().ok()?;
                Some(if tail.starts_with('-') { -1 } else { 1 } * (hours * HOUR + minutes * 60_000))
            })
    };
    let at = match offset {
        Some(_) => said
            .parse::<jiff::Timestamp>()
            .map_err(|_| neither())?
            .as_millisecond(),
        None => said
            .parse::<jiff::civil::DateTime>()
            .ok()
            .and_then(|civil| civil.to_zoned_datetime(jiff::tz::TimeZone::UTC).ok())
            .ok_or_else(neither)?
            .timestamp()
            .as_millisecond(),
    };
    Ok((at, offset))
}

/// The span `asked` names, ending at `edge`, the last whole hour measured.
pub(super) fn resolve(asked: &Asked<'_>, edge: i64) -> Result<Span, StoreError> {
    let (mut from, mut to, mut offset) = (None, None, None);
    if let Some(text) = asked.from {
        let (at, named) = instant(text, false, "from")?;
        from = Some(at);
        offset = named;
    }
    if let Some(text) = asked.to {
        let (at, named) = instant(text, true, "to")?;
        to = Some(at);
        offset = offset.or(named);
    }
    let (from, to) = match (asked.last, from, to) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(StoreError::invalid(
                "a span is from and to, or last: not both",
            ));
        }
        (Some(Last::Hours(hours)), ..) => (edge - hours * HOUR, edge),
        (Some(Last::Days(days)), ..) => (start_of_day(edge) - days * DAY, start_of_day(edge)),
        (None, Some(from), to) => (from, to.unwrap_or(edge)),
        (None, None, _) => {
            return Err(StoreError::invalid(
                "a series read names its span: from, and to or not, or last",
            ));
        }
    };
    let from = floor_hour(from);
    let to = (to.div_euclid(HOUR) + i64::from(to.rem_euclid(HOUR) != 0)) * HOUR;
    let to = to.min(edge);
    if from >= to {
        return Err(StoreError::invalid(format!(
            "nothing is kept in that span yet: the series is measured to {}",
            describe(edge - HOUR, edge, 0, civil(edge).0)
        )));
    }
    if to - from > MOST_DAYS * DAY {
        return Err(StoreError::invalid(format!(
            "a span is at most {MOST_DAYS} days"
        )));
    }
    Ok(Span {
        from,
        to,
        previous: (from - (to - from), from),
        offset: offset.unwrap_or(0),
        year: civil(edge).0,
    })
}

fn day_words(at: i64, year: bool) -> String {
    let (y, month, day, ..) = civil(at);
    let month = MONTHS[usize::try_from(month - 1).unwrap_or(0)];
    if year {
        format!("{day} {month} {y}")
    } else {
        format!("{day} {month}")
    }
}

fn clock(at: i64) -> String {
    let (.., hour, minute) = civil(at);
    format!("{hour:02}:{minute:02}")
}

fn zone(offset: i64) -> String {
    if offset == 0 {
        return "UTC".to_owned();
    }
    let sign = if offset < 0 { '-' } else { '+' };
    let minutes = offset.abs() / 60_000;
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// A span as a person reads it, in the offset it was asked in: 22 to 28
/// Nov; 28 Nov; 29 Nov, 00:00 to 11:00 UTC; 28 Nov 11:00 to 29 Nov 11:00 UTC.
/// A year is named when the span leaves `this_year`.
pub(super) fn describe(from: i64, to: i64, offset: i64, this_year: i16) -> String {
    let (from, to) = (from + offset, to + offset);
    let last = to - 1;
    let year = civil(from).0 != this_year || civil(last).0 != this_year;
    let zoned = if offset == 0 {
        String::new()
    } else {
        format!(" ({})", zone(offset))
    };
    if from.rem_euclid(DAY) == 0 && to.rem_euclid(DAY) == 0 {
        let last_day = to - DAY;
        if last_day == from {
            return day_words(from, year) + &zoned;
        }
        let month = !year && civil(from).1 == civil(last_day).1;
        let first = if month {
            civil(from).2.to_string()
        } else {
            day_words(from, year)
        };
        return format!("{first} to {}{zoned}", day_words(last_day, year));
    }
    if start_of_day(from) == start_of_day(last) {
        let end = if to.rem_euclid(DAY) == 0 {
            "24:00".to_owned()
        } else {
            clock(to)
        };
        return format!(
            "{}, {} to {end} {}",
            day_words(from, year),
            clock(from),
            zone(offset)
        );
    }
    format!(
        "{} {} to {} {} {}",
        day_words(from, year),
        clock(from),
        day_words(to, year),
        clock(to),
        zone(offset)
    )
}

/// Why part of a span has nothing for a measure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    NotKept,
    ByDayOnly,
    NotByTheHour,
}

impl Why {
    fn name(self) -> &'static str {
        match self {
            Self::NotKept => "not_kept",
            Self::ByDayOnly => "by_day_only",
            Self::NotByTheHour => "not_by_the_hour",
        }
    }

    fn words(self) -> &'static str {
        match self {
            Self::NotKept => "has no reading",
            Self::ByDayOnly => "is counted by whole UTC day only",
            Self::NotByTheHour => "has no hourly reading",
        }
    }
}

/// A measure's parts over part of a span: numbers, or ids.
#[derive(Default)]
struct Over {
    numbers: Vec<f64>,
    ids: BTreeSet<String>,
    distinct: bool,
    covered: i64,
    gaps: Vec<(i64, i64, Why)>,
}

impl Over {
    fn gap(&mut self, from: i64, to: i64, why: Why) {
        match self.gaps.last_mut() {
            Some(last) if last.1 == from && last.2 == why => last.1 = to,
            _ => self.gaps.push((from, to, why)),
        }
    }

    fn part(&mut self, value: &JsonValue, hour: i64) -> bool {
        if let Some(list) = value.as_array() {
            self.distinct = true;
            self.ids.extend(list.iter().filter_map(id));
        } else if let Some(number) = number(value) {
            self.numbers.push(number);
        } else {
            return false;
        }
        self.covered += hour;
        true
    }

    fn value(&self, kind: Kind) -> Option<f64> {
        if self.covered == 0 {
            return None;
        }
        Some(match kind {
            Kind::Distinct => self.ids.len() as f64,
            Kind::Average => self.numbers.iter().sum::<f64>() / self.numbers.len().max(1) as f64,
            _ => self.numbers.iter().sum(),
        })
    }
}

fn number(value: &JsonValue) -> Option<f64> {
    match value {
        JsonValue::Number(number) => number.as_f64(),
        _ => None,
    }
}

fn id(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(text) => Some(text.clone()),
        JsonValue::Number(number) => number.as_f64().map(|number| number.to_string()),
        _ => None,
    }
}

/// A measure over [from, to): a closed day's value where the span covers
/// the whole day, else the day's hours; an average takes whole closed days only.
fn over(days: &BTreeMap<i64, Day>, from: i64, to: i64, key: &str, kind: Kind) -> Over {
    let mut out = Over::default();
    let mut day = start_of_day(from);
    while day < to {
        let (start, end) = (from.max(day), to.min(day + DAY));
        day += DAY;
        let Some(held) = days.get(&(day - DAY)) else {
            out.gap(start, end, Why::NotKept);
            continue;
        };
        let whole = start == held.start && end == held.start + DAY;
        if whole && held.closed && held.values.get(key).is_some_and(|value| out.part(value, 0)) {
            out.covered += end - start;
            continue;
        }
        let hours = if kind == Kind::Average {
            None
        } else {
            held.hours.get(key)
        };
        let Some(hours) = hours else {
            // A day that holds the measure only whole is kept by the day; one that holds none of it isn't kept.
            out.gap(
                start,
                end,
                if held.values.contains_key(key) || kind == Kind::Average {
                    Why::ByDayOnly
                } else {
                    Why::NotKept
                },
            );
            continue;
        };
        let mut at = start;
        while at < end {
            let value = (at < held.through())
                .then(|| &hours[usize::try_from((at - held.start) / HOUR).unwrap_or(0)]);
            if !value.is_some_and(|value| out.part(value, HOUR)) {
                out.gap(at, at + HOUR, Why::NotByTheHour);
            }
            at += HOUR;
        }
    }
    out
}

/// A standing measure's state at `at`, and when it was read, as a measure
/// leads with it and as it's compared against: the newest measure's, the
/// close of the hour before, or the close of the day before.
fn standing(
    days: &BTreeMap<i64, Day>,
    edge: i64,
    at: i64,
    key: &str,
    year: i16,
) -> (Option<f64>, String, String) {
    let named = |at: i64| day_words(at, civil(at).0 != year);
    let close = |at: i64| {
        if at.rem_euclid(DAY) == 0 {
            (
                format!("at the close of {}", named(at - 1)),
                format!("the close of {}", named(at - 1)),
            )
        } else {
            (
                format!("at {} {} UTC", named(at), clock(at)),
                format!("{} {} UTC", named(at), clock(at)),
            )
        }
    };
    // A moment nothing was kept for is said in the words a kept one would be.
    let unkept = || (None, format!("no reading {}", close(at).0), String::new());
    let Some(held) = days.get(&start_of_day(at - 1)) else {
        return unkept();
    };
    if at >= edge
        && !held.closed
        && let Some(value) = held.values.get(key).and_then(number)
    {
        return (
            Some(value),
            format!(
                "now ({} {} UTC)",
                named(held.measured_at),
                clock(held.measured_at)
            ),
            "now".to_owned(),
        );
    }
    let hourly = held
        .hours
        .get(key)
        .and_then(|hours| hours.get(usize::try_from((at - 1 - held.start) / HOUR).unwrap_or(0)))
        .and_then(number);
    let value = hourly.filter(|_| at <= held.through()).or_else(|| {
        (at.rem_euclid(DAY) == 0 && held.closed)
            .then(|| held.values.get(key).and_then(number))
            .flatten()
    });
    match value {
        Some(value) => {
            let (lead, against) = close(at);
            (Some(value), lead, against)
        }
        None => unkept(),
    }
}

fn gap_words(gaps: &[(i64, i64, Why)], span: &Span) -> String {
    if gaps.is_empty() {
        return String::new();
    }
    let named = gaps
        .iter()
        .take(2)
        .map(|(from, to, why)| {
            format!(
                "{} {}",
                describe(*from, *to, span.offset, span.year),
                why.words()
            )
        })
        .collect::<Vec<_>>();
    let more = if gaps.len() > 2 {
        format!(", and {} more gaps", gaps.len() - 2)
    } else {
        String::new()
    };
    format!("; {}{more}", named.join(", "))
}

fn float(value: Option<f64>) -> JsonValue {
    match value {
        Some(value)
            if value.is_finite()
                && value.fract() == 0.0
                && value.abs() < 9_007_199_254_740_992.0 =>
        {
            JsonValue::Number(JsonNumber::I64(value as i64))
        }
        Some(value) if value.is_finite() => JsonValue::Number(JsonNumber::F64(value)),
        _ => JsonValue::Null,
    }
}

fn rounded(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn instant_text(at: i64) -> JsonValue {
    text(&crate::time::iso8601_from_unix_millis(at))
}

/// One measure over the span against the span before it.
fn measured(days: &BTreeMap<i64, Day>, span: &Span, edge: i64, measure: &Measure<'_>) -> JsonValue {
    let words = describe(span.from, span.to, span.offset, span.year);
    let before = describe(span.previous.0, span.previous.1, span.offset, span.year);
    let (value, previous, change, whole, said, gaps, (value_words, previous_words)) =
        match measure.kind {
            Kind::Standing => {
                let (now, now_words, _) = standing(days, edge, span.to, measure.key, span.year);
                let (then, then_lead, then_words) =
                    standing(days, edge, span.from, measure.key, span.year);
                let change = now
                    .zip(then)
                    .filter(|(_, then)| *then != 0.0)
                    .map(|(now, then)| rounded((now - then) / then * 100.0));
                let said = if then.is_some() {
                    format!("{now_words}, against {then_words}")
                } else {
                    now_words.clone()
                };
                (
                    now,
                    then,
                    change,
                    now.is_some() && then.is_some(),
                    said,
                    Vec::new(),
                    (now_words, then.map(|_| then_lead)),
                )
            }
            Kind::Share => {
                let (of, among) = (
                    measure.of.unwrap_or(measure.key),
                    measure.among.unwrap_or(measure.key),
                );
                let current = (
                    over(days, span.from, span.to, of, Kind::Sum),
                    over(days, span.from, span.to, among, Kind::Sum),
                );
                let prior = (
                    over(days, span.previous.0, span.previous.1, of, Kind::Sum),
                    over(days, span.previous.0, span.previous.1, among, Kind::Sum),
                );
                let share = |(of, among): &(Over, Over)| {
                    of.value(Kind::Sum)
                        .zip(among.value(Kind::Sum))
                        .filter(|(_, among)| *among > 0.0)
                        .map(|(of, among)| rounded(of / among * 100.0))
                };
                let mut gaps = current.0.gaps.clone();
                gaps.extend(
                    current
                        .1
                        .gaps
                        .iter()
                        .filter(|gap| !current.0.gaps.contains(gap)),
                );
                let whole = gaps.is_empty() && prior.0.gaps.is_empty() && prior.1.gaps.is_empty();
                let (value, previous) = (share(&current), if whole { share(&prior) } else { None });
                let said = if value.is_none() {
                    format!("nothing kept for {words}")
                } else {
                    format!(
                        "{words}{}{}",
                        if whole {
                            format!(", against {before}")
                        } else {
                            String::new()
                        },
                        gap_words(&gaps, span)
                    )
                };
                (
                    value,
                    previous,
                    value.zip(previous).map(|(now, then)| rounded(now - then)),
                    whole,
                    said,
                    gaps,
                    (words.clone(), previous.map(|_| before.clone())),
                )
            }
            kind => {
                let current = over(days, span.from, span.to, measure.key, kind);
                let prior = over(days, span.previous.0, span.previous.1, measure.key, kind);
                let whole = current.gaps.is_empty() && prior.gaps.is_empty();
                let value = current.value(kind);
                let previous = if whole { prior.value(kind) } else { None };
                let change = value
                    .zip(previous)
                    .filter(|(_, then)| *then != 0.0)
                    .map(|(now, then)| rounded((now - then) / then * 100.0));
                let said = if value.is_none() {
                    format!(
                        "nothing kept for {words}{}",
                        gap_words(&current.gaps, span).replacen("; ", ": ", 1)
                    )
                } else {
                    format!(
                        "{}{words}{}{}",
                        if kind == Kind::Average {
                            "on average, "
                        } else {
                            ""
                        },
                        if whole {
                            format!(", against {before}")
                        } else {
                            String::new()
                        },
                        gap_words(&current.gaps, span)
                    )
                };
                let lead = if kind == Kind::Average {
                    "on average, "
                } else {
                    ""
                };
                (
                    value,
                    previous,
                    change,
                    whole,
                    said,
                    current.gaps,
                    (
                        format!("{lead}{words}"),
                        previous.map(|_| format!("{lead}{before}")),
                    ),
                )
            }
        };
    JsonValue::Object(JsonObject::from([
        ("key".to_owned(), text(measure.key)),
        ("kind".to_owned(), text(measure.kind.name())),
        ("value".to_owned(), float(value)),
        ("previous".to_owned(), float(previous)),
        ("change".to_owned(), float(change)),
        ("whole".to_owned(), JsonValue::Bool(whole)),
        ("words".to_owned(), text(&said)),
        ("value_words".to_owned(), text(&value_words)),
        (
            "previous_words".to_owned(),
            previous_words.as_deref().map_or(JsonValue::Null, text),
        ),
        (
            "gaps".to_owned(),
            JsonValue::Array(
                gaps.iter()
                    .map(|(from, to, why)| {
                        JsonValue::Object(JsonObject::from([
                            ("from".to_owned(), instant_text(*from)),
                            ("to".to_owned(), instant_text(*to)),
                            ("why".to_owned(), text(why.name())),
                        ]))
                    })
                    .collect(),
            ),
        ),
    ]))
}

/// The grain a span is charted in, unless asked: each hour up to two days, else each UTC day.
fn grain(span: &Span, asked: Option<Grain>) -> Grain {
    asked.unwrap_or(if span.to - span.from <= 2 * DAY {
        Grain::Hour
    } else {
        Grain::Day
    })
}

/// A measure's points over the span: null where a point isn't kept whole.
fn points(
    days: &BTreeMap<i64, Day>,
    span: &Span,
    edge: i64,
    measure: &Measure<'_>,
    grain: Grain,
) -> JsonValue {
    let step = if grain == Grain::Hour { HOUR } else { DAY };
    let mut at = if grain == Grain::Hour {
        span.from
    } else {
        start_of_day(span.from)
    };
    let mut out = Vec::new();
    while at < span.to {
        let (from, to) = (span.from.max(at), span.to.min(at + step));
        let label = if grain == Grain::Hour {
            crate::time::iso8601_from_unix_millis(at)
                .get(..13)
                .unwrap_or_default()
                .to_owned()
        } else {
            key_of(at)
        };
        let value = match measure.kind {
            Kind::Standing => standing(days, edge, to, measure.key, span.year).0,
            Kind::Share => {
                let (of, among) = (
                    over(days, from, to, measure.of.unwrap_or(measure.key), Kind::Sum),
                    over(
                        days,
                        from,
                        to,
                        measure.among.unwrap_or(measure.key),
                        Kind::Sum,
                    ),
                );
                (of.gaps.is_empty() && among.gaps.is_empty())
                    .then(|| {
                        of.value(Kind::Sum)
                            .zip(among.value(Kind::Sum))
                            .filter(|(_, among)| *among > 0.0)
                            .map(|(of, among)| rounded(of / among * 100.0))
                    })
                    .flatten()
            }
            kind => {
                let part = over(days, from, to, measure.key, kind);
                if part.gaps.is_empty() {
                    part.value(kind)
                } else {
                    None
                }
            }
        };
        out.push(JsonValue::Object(JsonObject::from([
            ("at".to_owned(), text(&label)),
            ("value".to_owned(), float(value)),
        ])));
        at += step;
    }
    JsonValue::Array(out)
}

/// The items of each list asked within the span, the newest first.
fn items(days: &BTreeMap<i64, Day>, span: &Span, names: &[&str]) -> JsonObject {
    names
        .iter()
        .map(|name| {
            let mut held = days
                .values()
                .filter_map(|day| day.items.get(*name))
                .flatten()
                .filter_map(|item| {
                    let at = item
                        .as_object()?
                        .get("at")?
                        .as_str()
                        .and_then(crate::time::millis_of)?;
                    (span.from <= at && at < span.to).then(|| (at, item.clone()))
                })
                .collect::<Vec<_>>();
            held.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
            (
                (*name).to_owned(),
                JsonValue::Array(
                    held.into_iter()
                        .take(MOST_ITEMS)
                        .map(|(_, item)| item)
                        .collect(),
                ),
            )
        })
        .collect()
}

/// How each day from `from` to `to` is kept, with its key's version.
pub(super) struct Kept {
    pub start: i64,
    pub version: u64,
    pub state: &'static str,
}

/// The answer's fields past its common ones: what's measured, over the span
/// when one is kept, and how each day asked is kept.
pub(super) fn answer(
    asked: &Asked<'_>,
    days: &BTreeMap<i64, Day>,
    edge: Option<i64>,
    as_of: Option<i64>,
    first_day: Option<i64>,
    kept: &[Kept],
) -> Result<JsonObject, StoreError> {
    let mut out = JsonObject::new();
    out.insert(
        "measured_through".to_owned(),
        edge.map_or(JsonValue::Null, instant_text),
    );
    out.insert(
        "as_of".to_owned(),
        as_of.map_or(JsonValue::Null, instant_text),
    );
    out.insert(
        "first_day".to_owned(),
        first_day.map_or(JsonValue::Null, |start| text(&key_of(start))),
    );
    let span = edge
        .map(|edge| resolve(asked, edge).map(|span| (span, edge)))
        .transpose()?;
    let (mut measures, mut charted, mut listed) =
        (Vec::new(), JsonObject::new(), JsonObject::new());
    match &span {
        Some((span, edge)) => {
            let grain = grain(span, asked.grain);
            out.insert(
                "span".to_owned(),
                JsonValue::Object(JsonObject::from([
                    ("from".to_owned(), instant_text(span.from)),
                    ("to".to_owned(), instant_text(span.to)),
                    (
                        "words".to_owned(),
                        text(&describe(span.from, span.to, span.offset, span.year)),
                    ),
                    (
                        "grain".to_owned(),
                        text(if grain == Grain::Hour { "hour" } else { "day" }),
                    ),
                    (
                        "previous".to_owned(),
                        JsonValue::Object(JsonObject::from([
                            ("from".to_owned(), instant_text(span.previous.0)),
                            ("to".to_owned(), instant_text(span.previous.1)),
                            (
                                "words".to_owned(),
                                text(&describe(
                                    span.previous.0,
                                    span.previous.1,
                                    span.offset,
                                    span.year,
                                )),
                            ),
                        ])),
                    ),
                ])),
            );
            for measure in &asked.measures {
                measures.push(measured(days, span, *edge, measure));
                charted.insert(
                    measure.key.to_owned(),
                    points(days, span, *edge, measure, grain),
                );
            }
            listed = items(days, span, &asked.items);
        }
        None => {
            out.insert("span".to_owned(), JsonValue::Null);
            listed.extend(
                asked
                    .items
                    .iter()
                    .map(|name| ((*name).to_owned(), JsonValue::Array(Vec::new()))),
            );
        }
    }
    out.insert("measures".to_owned(), JsonValue::Array(measures));
    out.insert("points".to_owned(), JsonValue::Object(charted));
    out.insert("items".to_owned(), JsonValue::Object(listed));
    out.insert(
        "days".to_owned(),
        JsonValue::Array(
            kept.iter()
                .map(|day| {
                    JsonValue::Object(JsonObject::from([
                        ("day".to_owned(), text(&key_of(day.start))),
                        ("state".to_owned(), text(day.state)),
                        (
                            "version".to_owned(),
                            JsonValue::Number(JsonNumber::U64(day.version)),
                        ),
                    ]))
                })
                .collect(),
        ),
    );
    Ok(out)
}

/// The days a read folds: the span and the span before it, and the day
/// before both, whose close a standing measure is read against.
pub(super) fn needed(
    asked: &Asked<'_>,
    edge: Option<i64>,
    now: i64,
) -> Result<(i64, i64, i64, i64), StoreError> {
    let Some(edge) = edge else {
        let (from, to) = planned(asked, now)?;
        return Ok((from, to, from, to));
    };
    let span = resolve(asked, edge)?;
    let (plan_from, plan_to) = planned(asked, now)?;
    Ok((
        start_of_day(span.previous.0.min(span.from) - 1),
        span.to,
        plan_from,
        plan_to,
    ))
}

/// The days whose state a read gives: those of the span asked, before it's
/// cut at the last hour measured, up to today.
fn planned(asked: &Asked<'_>, now: i64) -> Result<(i64, i64), StoreError> {
    let today = start_of_day(now) + DAY;
    let (from, to) = match asked.last {
        Some(Last::Hours(hours)) => (now - hours * HOUR, today),
        Some(Last::Days(days)) => (start_of_day(now) - days * DAY, start_of_day(now)),
        None => (
            asked
                .from
                .map(|from| instant(from, false, "from"))
                .transpose()?
                .map_or(start_of_day(now), |(at, _)| at),
            asked
                .to
                .map(|to| instant(to, true, "to"))
                .transpose()?
                .map_or(today, |(at, _)| at.min(today)),
        ),
    };
    if to - from > MOST_DAYS * DAY {
        return Err(StoreError::invalid(format!(
            "a span is at most {MOST_DAYS} days"
        )));
    }
    Ok((start_of_day(from), to))
}

#[cfg(test)]
mod tests;
