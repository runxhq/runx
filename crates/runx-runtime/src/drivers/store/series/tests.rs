#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use runx_contracts::{JsonNumber, JsonObject, JsonValue};

use super::*;
use crate::drivers::store::model::{EventRecord, Writer};

fn ms(at: &str) -> i64 {
    crate::time::millis_of(at).unwrap()
}

fn n(value: i64) -> JsonValue {
    JsonValue::Number(JsonNumber::I64(value))
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonObject {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// Ten closed days, 20 to 29 Nov, each an event an hour; and 30 Nov, open, measured at 10:20.
fn kept() -> (BTreeMap<i64, Day>, i64) {
    let mut days = BTreeMap::new();
    for date in 20..=29 {
        let start = ms(&format!("2026-11-{date}T00:00:00Z"));
        days.insert(
            start,
            Day {
                start,
                closed: true,
                measured_at: start + DAY,
                values: object(vec![
                    ("events", n(24)),
                    (
                        "ids",
                        JsonValue::Array(vec![
                            JsonValue::String("a".into()),
                            JsonValue::String("b".into()),
                        ]),
                    ),
                    ("users", n(100)),
                    ("open", n(5)),
                ])
                .into_iter()
                .collect(),
                hours: [("events".to_owned(), vec![n(1); 24])]
                    .into_iter()
                    .collect(),
                items: BTreeMap::new(),
            },
        );
    }
    let start = ms("2026-11-30T00:00:00Z");
    let mut hours = vec![JsonValue::Null; 24];
    for slot in hours.iter_mut().take(11) {
        *slot = n(1);
    }
    days.insert(
        start,
        Day {
            start,
            closed: false,
            measured_at: ms("2026-11-30T10:20:00Z"),
            values: object(vec![("open", n(7))]).into_iter().collect(),
            hours: [("events".to_owned(), hours)].into_iter().collect(),
            items: BTreeMap::new(),
        },
    );
    (days, ms("2026-11-30T10:00:00Z"))
}

fn asked<'a>(
    from: Option<&'a str>,
    to: Option<&'a str>,
    last: Option<Last>,
    measures: Vec<Measure<'a>>,
) -> Asked<'a> {
    Asked {
        version: 1,
        from,
        to,
        last,
        measures,
        items: Vec::new(),
        grain: None,
    }
}

fn sum(key: &str) -> Measure<'_> {
    Measure {
        key,
        kind: Kind::Sum,
        of: None,
        among: None,
    }
}

fn first(answer: &JsonObject) -> &JsonObject {
    answer["measures"].as_array().unwrap()[0]
        .as_object()
        .unwrap()
}

#[test]
fn any_span_is_measured_to_the_last_whole_hour() {
    let (days, edge) = kept();
    let read = |from, to| {
        answer(
            &asked(from, to, None, vec![sum("events")]),
            &days,
            Some(edge),
            None,
            None,
            &[],
        )
        .unwrap()
    };
    let days_only = read(Some("2026-11-24"), Some("2026-11-26"));
    assert_eq!(first(&days_only)["value"], n(72));
    assert_eq!(
        days_only["span"].as_object().unwrap()["words"],
        JsonValue::String("24 to 26 Nov".into())
    );
    let since = read(Some("2026-11-29T18:00"), None);
    assert_eq!(
        since["span"].as_object().unwrap()["words"],
        JsonValue::String("29 Nov 18:00 to 30 Nov 10:00 UTC".into())
    );
    assert_eq!(first(&since)["value"], n(16));
    let zoned = read(
        Some("2026-11-30T09:00:00+09:00"),
        Some("2026-11-30T06:30:00Z"),
    );
    assert_eq!(
        zoned["span"].as_object().unwrap()["words"],
        JsonValue::String("30 Nov, 09:00 to 16:00 UTC+09:00".into())
    );
    assert_eq!(first(&zoned)["value"], n(7));
    assert!(
        answer(
            &asked(Some("last tuesday"), None, None, vec![]),
            &days,
            Some(edge),
            None,
            None,
            &[]
        )
        .is_err()
    );
    assert!(
        answer(
            &asked(Some("2026-12-05"), None, None, vec![]),
            &days,
            Some(edge),
            None,
            None,
            &[]
        )
        .is_err()
    );
    assert!(
        answer(
            &asked(None, None, None, vec![]),
            &days,
            Some(edge),
            None,
            None,
            &[]
        )
        .is_err()
    );
}

#[test]
fn a_change_only_when_both_spans_are_kept_whole() {
    let (days, edge) = kept();
    let whole = answer(
        &asked(
            Some("2026-11-27"),
            Some("2026-11-28"),
            None,
            vec![sum("events")],
        ),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    let measure = first(&whole);
    assert_eq!(
        (
            measure["value"].clone(),
            measure["previous"].clone(),
            measure["change"].clone()
        ),
        (n(48), n(48), n(0))
    );
    assert_eq!(
        measure["words"],
        JsonValue::String("27 to 28 Nov, against 25 to 26 Nov".into())
    );
    assert_eq!(
        (
            measure["value_words"].clone(),
            measure["previous_words"].clone()
        ),
        (
            JsonValue::String("27 to 28 Nov".into()),
            JsonValue::String("25 to 26 Nov".into())
        )
    );
    let early = answer(
        &asked(
            Some("2026-11-20"),
            Some("2026-11-21"),
            None,
            vec![sum("events")],
        ),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(first(&early)["previous"], JsonValue::Null);
    let distinct = answer(
        &asked(
            Some("2026-11-20"),
            Some("2026-11-29"),
            None,
            vec![Measure {
                key: "ids",
                kind: Kind::Distinct,
                of: None,
                among: None,
            }],
        ),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(first(&distinct)["value"], n(2));
    let daily = answer(
        &asked(
            Some("2026-11-29T12:00Z"),
            None,
            None,
            vec![Measure {
                key: "users",
                kind: Kind::Average,
                of: None,
                among: None,
            }],
        ),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(first(&daily)["value"], JsonValue::Null);
    let words = first(&daily)["words"].as_str().unwrap().to_owned();
    assert!(
        words.starts_with("nothing kept for 29 Nov 12:00 to 30 Nov 10:00 UTC: ")
            && words.contains("is counted by whole UTC day only"),
        "{words}"
    );
}

#[test]
fn a_standing_measure_is_read_at_the_spans_ends() {
    let (days, edge) = kept();
    let open = Measure {
        key: "open",
        kind: Kind::Standing,
        of: None,
        among: None,
    };
    let closed = answer(
        &asked(Some("2026-11-25"), Some("2026-11-27"), None, vec![open]),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(
        first(&closed)["words"],
        JsonValue::String("at the close of 27 Nov, against the close of 24 Nov".into())
    );
    // Each side worded to stand beside its own value.
    assert_eq!(
        (
            first(&closed)["value_words"].clone(),
            first(&closed)["previous_words"].clone()
        ),
        (
            JsonValue::String("at the close of 27 Nov".into()),
            JsonValue::String("at the close of 24 Nov".into())
        )
    );
    let open = Measure {
        key: "open",
        kind: Kind::Standing,
        of: None,
        among: None,
    };
    let now = answer(
        &asked(None, None, Some(Last::Hours(24)), vec![open]),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(first(&now)["value"], n(7));
    assert!(
        first(&now)["words"]
            .as_str()
            .unwrap()
            .starts_with("now (30 Nov 10:20 UTC)")
    );
}

#[test]
fn last_spans_points_and_a_share() {
    let (days, edge) = kept();
    let hours = answer(
        &asked(None, None, Some(Last::Hours(24)), vec![sum("events")]),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    let span = hours["span"].as_object().unwrap();
    assert_eq!(
        span["words"],
        JsonValue::String("29 Nov 10:00 to 30 Nov 10:00 UTC".into())
    );
    assert_eq!(span["grain"], JsonValue::String("hour".into()));
    let points = hours["points"].as_object().unwrap()["events"]
        .as_array()
        .unwrap();
    assert_eq!(points.len(), 24);
    assert_eq!(
        points[0].as_object().unwrap()["at"],
        JsonValue::String("2026-11-29T10".into())
    );
    let week = answer(
        &asked(None, None, Some(Last::Days(7)), vec![sum("events")]),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(
        week["span"].as_object().unwrap()["words"],
        JsonValue::String("23 to 29 Nov".into())
    );
    assert_eq!(
        first(&week)["previous"],
        JsonValue::Null,
        "16 to 22 Nov is kept in part"
    );
    let share = Measure {
        key: "per_user",
        kind: Kind::Share,
        of: Some("events"),
        among: Some("users"),
    };
    let shared = answer(
        &asked(Some("2026-11-27"), Some("2026-11-28"), None, vec![share]),
        &days,
        Some(edge),
        None,
        None,
        &[],
    )
    .unwrap();
    assert_eq!(
        (
            first(&shared)["value"].clone(),
            first(&shared)["change"].clone()
        ),
        (n(24), n(0))
    );
}

#[test]
fn a_days_events_fold_the_newest_that_gives_each_value_and_hour() {
    let start = ms("2026-11-29T00:00:00Z");
    let event = |version: u64, at: &str, data: Vec<(&str, JsonValue)>| EventRecord {
        id: format!("e{version}"),
        version,
        event_type: "view.day_measured".into(),
        data: object(data),
        digest: String::new(),
        idempotency_key: String::new(),
        committed_at: at.into(),
        writer: Writer {
            package: "p".into(),
            digest: String::new(),
        },
        standing: false,
        valid_until: None,
        searchable: None,
    };
    let events = vec![
        event(
            1,
            "2026-11-29T10:05:00Z",
            vec![
                ("version", n(4)),
                (
                    "values",
                    JsonValue::Object(object(vec![("open", n(3)), ("events", n(9))])),
                ),
                (
                    "hours",
                    JsonValue::Object(object(vec![(
                        "events",
                        JsonValue::Array(vec![n(1), n(2), JsonValue::Null]),
                    )])),
                ),
            ],
        ),
        event(
            2,
            "2026-11-29T11:05:00Z",
            vec![
                ("version", n(3)),
                ("values", JsonValue::Object(object(vec![("open", n(99))]))),
            ],
        ),
        event(
            3,
            "2026-11-30T00:05:00Z",
            vec![
                ("version", n(4)),
                ("final", JsonValue::Bool(true)),
                (
                    "values",
                    JsonValue::Object(object(vec![("open", JsonValue::Null), ("events", n(4))])),
                ),
                (
                    "hours",
                    JsonValue::Object(object(vec![(
                        "events",
                        JsonValue::Array(vec![JsonValue::Null, n(5), n(6)]),
                    )])),
                ),
            ],
        ),
    ];
    let day = fold(start, &events, 4).unwrap();
    assert!(day.closed);
    assert_eq!(
        (day.values["open"].clone(), day.values["events"].clone()),
        (n(3), n(4))
    );
    assert_eq!(day.hours["events"][..3], [n(1), n(5), n(6)]);
    assert_eq!(day.through(), start + DAY);
    assert!(fold(start, &events, 2).is_none());
}

#[test]
fn words_name_a_year_only_off_this_one() {
    assert_eq!(
        describe(
            ms("2025-12-30T00:00:00Z"),
            ms("2026-01-02T00:00:00Z"),
            0,
            2026
        ),
        "30 Dec 2025 to 1 Jan 2026"
    );
    assert_eq!(
        describe(
            ms("2026-11-28T00:00:00Z"),
            ms("2026-11-29T00:00:00Z"),
            0,
            2026
        ),
        "28 Nov"
    );
    assert_eq!(
        describe(
            ms("2026-11-27T13:00:00Z"),
            ms("2026-11-28T13:00:00Z"),
            11 * HOUR,
            2026
        ),
        "28 Nov (UTC+11:00)"
    );
}
