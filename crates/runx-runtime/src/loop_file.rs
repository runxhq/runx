//! A loop's file, `loops/<name>.yaml` in the workspace (the loop contract
//! §4): which method it calls, its brief and inputs, what wakes it, the
//! authority it runs under and its policies. It's read here, below every
//! door that makes a loop, so a loop a package ships is checked as a
//! workspace's own is.

use std::fmt;
use std::path::{Path, PathBuf};

use chrono::{Duration, NaiveTime, Weekday};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{Timestamp, ZonedDateTime, civil};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

/// Why a loop file is refused, in its own words.
#[derive(Debug, thiserror::Error)]
pub enum LoopFileError {
    /// Something written doesn't validate.
    #[error("{0}")]
    Invalid(String),
    /// What's written is refused at one of its fields: a JSON pointer into
    /// the file, `/calls` or `/on/2`, and `/loop` for its name.
    #[error("{why}")]
    At { field: String, why: String },
    #[error("loop time: {0}")]
    Time(#[from] jiff::Error),
    /// runx's own connector, which its commands are checked against, can't
    /// be read.
    #[error("{0}")]
    Runtime(String),
}

impl LoopFileError {
    /// Refused at `field`, a JSON pointer into the file.
    pub fn at(field: impl Into<String>, why: impl std::fmt::Display) -> Self {
        Self::At {
            field: field.into(),
            why: why.to_string(),
        }
    }

    /// The field of the file this refuses, when it's one.
    #[must_use]
    pub fn field(&self) -> Option<&str> {
        match self {
            Self::At { field, .. } => Some(field),
            _ => None,
        }
    }
}

/// The directory beside `skills/` that holds a workspace's loops.
pub const LOOPS_DIR: &str = "loops";

/// A loop's name, its file's: lowercase letters, digits and hyphens,
/// starting with a letter, at most 64 characters. It names the loop's
/// streams and the scope its runs keep their skill's records under.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LoopName(String);

impl LoopName {
    pub fn new(name: &str) -> Result<Self, LoopFileError> {
        let named = !name.is_empty()
            && name.len() <= 64
            && name.starts_with(|first: char| first.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if named {
            Ok(Self(name.to_owned()))
        } else {
            Err(LoopFileError::Invalid(format!(
                "{name} isn't a loop name: lowercase letters, digits and hyphens, starting with a letter, at most 64 characters"
            )))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The loop's file in the workspace at `cwd`.
    #[must_use]
    pub fn path(&self, cwd: &Path) -> PathBuf {
        cwd.join(LOOPS_DIR).join(format!("{}.yaml", self.0))
    }
}

impl fmt::Display for LoopName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for LoopName {
    type Error = LoopFileError;
    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(&name)
    }
}

impl From<LoopName> for String {
    fn from(name: LoopName) -> Self {
        name.0
    }
}

/// The method a loop calls: a skill and one of its entry methods, written
/// `<skill>#<method>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calls {
    pub skill: String,
    pub method: String,
}

impl Calls {
    pub fn parse(calls: &str) -> Result<Self, LoopFileError> {
        match calls.split_once('#') {
            Some((skill, method)) if !skill.is_empty() && !method.is_empty() => Ok(Self {
                skill: skill.to_owned(),
                method: method.to_owned(),
            }),
            _ => Err(LoopFileError::Invalid(format!(
                "calls: {calls} names no method: write it <skill>#<method>, such as acme/outreach#cycle"
            ))),
        }
    }
}

impl fmt::Display for Calls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.skill, self.method)
    }
}

/// A length of time, written as a whole number and a unit: `30s`, `10m`,
/// `2h`, `1d`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Span(pub Duration);

impl Span {
    pub fn parse(text: &str) -> Result<Self, LoopFileError> {
        let invalid = || {
            LoopFileError::Invalid(format!(
                "{text} isn't a length of time: write a whole number and s, m, h or d, such as 10m or 1d"
            ))
        };
        let split = text
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(invalid)?;
        let (number, unit) = text.split_at(split);
        let number: i64 = number.parse().map_err(|_| invalid())?;
        let duration = match unit {
            "s" => Duration::try_seconds(number),
            "m" => Duration::try_minutes(number),
            "h" => Duration::try_hours(number),
            "d" => Duration::try_days(number),
            _ => None,
        }
        .filter(|duration| *duration > Duration::zero())
        .ok_or_else(invalid)?;
        Ok(Self(duration))
    }

    fn minutes(minutes: i64) -> Self {
        Self(Duration::minutes(minutes))
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seconds = self.0.num_seconds();
        let (number, unit) = [(86_400, "d"), (3_600, "h"), (60, "m")]
            .into_iter()
            .find(|(size, _)| seconds % size == 0)
            .map_or((seconds, "s"), |(size, unit)| (seconds / size, unit));
        write!(f, "{number}{unit}")
    }
}

impl<'de> Deserialize<'de> for Span {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

impl Serialize for Span {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// What wakes a loop, besides the person's messages and "run now", which
/// always do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// A time every `every`, counted from the revision that activated it.
    Every(Span),
    /// A time of day on the days given, every day when none are, in an IANA
    /// zone.
    At {
        at: NaiveTime,
        days: Vec<Weekday>,
        tz: TimeZone,
    },
    /// A cron schedule, five fields, in an IANA zone: as written, and parsed
    /// once when the file is read.
    Cron {
        cron: String,
        schedule: Box<croner::Cron>,
        tz: TimeZone,
    },
    /// A connector's feed, `<connector>/<feed>` (the loop contract's E4).
    Feed { connector: String, feed: String },
    /// A request to the loop's address with its token (§5.2), named, and the
    /// header its sender names each delivery by, when it names one: a
    /// delivery sent again is then the same event, whatever its body.
    Webhook {
        name: String,
        delivery: Option<String>,
    },
}

impl Trigger {
    /// The trigger's identity, which names its occurrences and its frontier.
    #[must_use]
    pub fn id(&self) -> String {
        digest(self.to_string().as_bytes())[7..23].to_owned()
    }

    /// Whether the trigger is a time, which runx appends when it comes.
    #[must_use]
    pub const fn is_clock(&self) -> bool {
        matches!(self, Self::Every(_) | Self::At { .. } | Self::Cron { .. })
    }

    pub fn parse(value: &Value) -> Result<Self, LoopFileError> {
        let invalid = |why: &str| LoopFileError::Invalid(format!("on: {why}"));
        let entry = value.as_object().ok_or_else(|| {
            invalid("each trigger is a map, such as {every: 1d} or {at: \"08:00\", tz: Australia/Hobart}")
        })?;
        let text = |key: &str| -> Result<&str, LoopFileError> {
            entry
                .get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| invalid(&format!("{key} takes a string")))
        };
        let only = |keys: &[&str]| -> Result<(), LoopFileError> {
            match entry.keys().find(|key| !keys.contains(&key.as_str())) {
                Some(key) => Err(invalid(&format!("{key} doesn't belong with {}", keys[0]))),
                None => Ok(()),
            }
        };
        let tz = || -> Result<TimeZone, LoopFileError> {
            let zone = text("tz")?;
            named_zone(zone).ok_or_else(|| {
                invalid(&format!(
                    "tz: {zone} isn't an IANA time zone, such as Australia/Hobart"
                ))
            })
        };
        if entry.contains_key("every") {
            only(&["every"])?;
            Ok(Self::Every(Span::parse(text("every")?)?))
        } else if entry.contains_key("at") {
            only(&["at", "days", "tz"])?;
            let written = text("at")?;
            let at = NaiveTime::parse_from_str(written, "%H:%M").map_err(|_| {
                invalid(&format!(
                    "at: {written} isn't a time of day: write it HH:MM, such as 08:00"
                ))
            })?;
            let mut days = Vec::new();
            if let Some(listed) = entry.get("days") {
                let listed = listed
                    .as_array()
                    .ok_or_else(|| invalid("days takes a list, such as [mon, tue]"))?;
                for day in listed {
                    let day = day
                        .as_str()
                        .and_then(|day| day.parse::<Weekday>().ok())
                        .ok_or_else(|| invalid("days: each is a day, mon to sun"))?;
                    if !days.contains(&day) {
                        days.push(day);
                    }
                }
                days.sort_by_key(Weekday::num_days_from_monday);
            }
            Ok(Self::At {
                at,
                days,
                tz: tz()?,
            })
        } else if entry.contains_key("cron") {
            only(&["cron", "tz"])?;
            let cron = text("cron")?;
            if cron.split_whitespace().count() != 5 {
                return Err(invalid(&format!(
                    "cron: {cron} isn't five fields: minute, hour, day of month, month, day of week"
                )));
            }
            let schedule = cron
                .parse::<croner::Cron>()
                .map_err(|error| invalid(&format!("cron: {cron}: {error}")))?;
            Ok(Self::Cron {
                cron: cron.to_owned(),
                schedule: Box::new(schedule),
                tz: tz()?,
            })
        } else if entry.contains_key("feed") {
            only(&["feed"])?;
            let written = text("feed")?;
            // A connector's name may hold a slash; a feed's never does.
            let (connector, feed) = written
                .rsplit_once('/')
                .filter(|(connector, feed)| !connector.is_empty() && !feed.is_empty())
                .ok_or_else(|| {
                    invalid(&format!(
                        "feed: {written} names no feed: write it <connector>/<feed>, the connector's name and then one of the feeds its manifest declares"
                    ))
                })?;
            Ok(Self::Feed {
                connector: connector.to_owned(),
                feed: feed.to_owned(),
            })
        } else if entry.contains_key("webhook") {
            only(&["webhook", "delivery"])?;
            let name = text("webhook")?;
            LoopName::new(name).map_err(|_| {
                invalid(&format!(
                    "webhook: {name} isn't a name: lowercase letters, digits and hyphens"
                ))
            })?;
            let delivery = if entry.contains_key("delivery") {
                let header = text("delivery")?;
                let token = !header.is_empty()
                    && header.len() <= 64
                    && header.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&byte)
                    });
                if !token {
                    return Err(invalid(&format!(
                        "delivery: {header} isn't a header name, such as X-GitHub-Delivery"
                    )));
                }
                Some(header.to_ascii_lowercase())
            } else {
                None
            };
            Ok(Self::Webhook {
                name: name.to_owned(),
                delivery,
            })
        } else {
            Err(invalid(
                "each trigger is one of every, at, cron, feed or webhook",
            ))
        }
    }
}

impl fmt::Display for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Every(span) => write!(f, "every {span}"),
            Self::At { at, days, tz } => {
                write!(f, "at {}", at.format("%H:%M"))?;
                if !days.is_empty() {
                    let days = days.iter().map(ToString::to_string).collect::<Vec<_>>();
                    write!(f, " on {}", days.join(", ").to_lowercase())?;
                }
                write!(f, " in {}", tz.iana_name().ok_or(fmt::Error)?)
            }
            Self::Cron { cron, tz, .. } => {
                write!(f, "cron {cron} in {}", tz.iana_name().ok_or(fmt::Error)?)
            }
            Self::Feed { connector, feed } => write!(f, "feed {connector}/{feed}"),
            Self::Webhook {
                name,
                delivery: None,
            } => write!(f, "webhook {name}"),
            Self::Webhook {
                name,
                delivery: Some(header),
            } => write!(f, "webhook {name}, each delivery by its {header} header"),
        }
    }
}

/// What three failures in a row do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnFailure {
    /// How many failures in a row pause the loop; absent, it never pauses.
    #[serde(default)]
    pub pause_after: Option<u32>,
}

/// What a goal's misses in a row do (§19.3): pause the loop and ask the
/// person, rather than revise its plan again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnMiss {
    /// How many misses in a row pause the loop; absent, it never pauses.
    #[serde(default)]
    pub pause_after: Option<u32>,
}

/// When a loop's job is over (§20): through a day, which ends at the next
/// midnight in the loop's day zone, or at a time with its offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ends {
    Through(jiff::civil::Date),
    At(chrono::DateTime<chrono::Utc>),
}

impl Ends {
    pub fn parse(text: &str) -> Result<Self, LoopFileError> {
        if let Ok(at) = chrono::DateTime::parse_from_rfc3339(text) {
            return Ok(Self::At(at.with_timezone(&chrono::Utc)));
        }
        text.parse::<jiff::civil::Date>()
            .map(Self::Through)
            .map_err(|_| {
                LoopFileError::at(
                    "/ends",
                    format!(
                        "ends: {text} isn't a date, such as 2027-03-31, or a time with its offset, such as 2027-03-31T17:00:00+11:00"
                    ),
                )
            })
    }

    /// The instant it comes, with a day counted in `zone`.
    pub fn instant(&self, zone: DayZone) -> Result<chrono::DateTime<chrono::Utc>, LoopFileError> {
        match self {
            Self::At(at) => Ok(*at),
            Self::Through(date) => {
                let zone = match zone {
                    DayZone::Zone(zone) => zone,
                    DayZone::Machine => TimeZone::system(),
                };
                Ok(resolve(
                    &zone,
                    date.tomorrow()?.to_datetime(jiff::civil::Time::MIN),
                )?)
            }
        }
    }
}

impl fmt::Display for Ends {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Through(date) => write!(f, "{date}"),
            Self::At(at) => f.write_str(&at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        }
    }
}

/// A clock time missed while runx was off: run once, marked late, or skip
/// it when it's past `grace`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Late {
    #[default]
    Run,
    Skip,
}

/// What the loop may spend in a day: above zero, a limit that meters its
/// runs, and zero or none, which meters nothing (control.md §3).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spend {
    /// In US dollars, as its file says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_day_usd: Option<f64>,
}

impl Spend {
    /// The day's limit in millionths of a dollar, when it meters the loop's
    /// runs: none when its file says zero or nothing.
    #[must_use]
    pub fn per_day_micro_usd(&self) -> Option<u64> {
        self.per_day_usd.map(micro_usd).filter(|&micro| micro > 0)
    }

    /// Whether `next` lets the loop spend more: a higher limit, or none, which
    /// turns metering off. A lower limit, or one where there was none, narrows
    /// what it may spend.
    #[must_use]
    pub fn widened_by(&self, next: &Self) -> bool {
        match (self.per_day_micro_usd(), next.per_day_micro_usd()) {
            (Some(limit), Some(next)) => next > limit,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    /// Refuses an amount no day's limit is: below zero, not a finite number,
    /// above zero by less than a millionth of a dollar, which would meter
    /// nothing, or more millionths of a dollar than a count of them holds.
    fn check(&self) -> Result<(), LoopFileError> {
        match self.per_day_usd {
            Some(usd)
                if !usd.is_finite()
                    || usd < 0.0
                    || usd * 1_000_000.0 >= u64::MAX as f64
                    || (usd > 0.0 && micro_usd(usd) == 0) =>
            {
                Err(LoopFileError::at(
                    "/policy/spend/per_day_usd",
                    format!(
                        "policy.spend.per_day_usd is a day's limit in US dollars, zero, which meters nothing, or from 0.000001, and {usd} isn't one"
                    ),
                ))
            }
            _ => Ok(()),
        }
    }
}

/// `usd` US dollars in millionths of a dollar, to the nearest.
fn micro_usd(usd: f64) -> u64 {
    (usd * 1_000_000.0).round() as u64
}

/// A loop's policies (the loop contract §12), each with its default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Policy {
    pub on_failure: OnFailure,
    /// When a failed or unrunnable wake is tried again: each step of the
    /// ladder in turn, then its last, again and again.
    pub retry: Vec<Span>,
    pub late: Late,
    /// How late still counts as on time.
    pub grace: Span,
    /// The shortest gap between clock times, and before a proposed wake.
    pub min_interval: Span,
    /// The furthest a proposed wake may be.
    pub horizon: Span,
    /// The most events one wake takes.
    pub batch: u32,
    /// The most bytes of events one wake takes.
    pub batch_bytes: u64,
    pub spend: Spend,
    /// The IANA zone a spending day is counted in: absent, the first
    /// time-of-day or cron trigger's, else the machine's.
    pub day: Option<String>,
    /// The shortest gap between a goal's checks (§19).
    pub check_interval: Span,
    pub on_miss: OnMiss,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            on_failure: OnFailure {
                pause_after: Some(3),
            },
            retry: [1, 5, 15, 60].into_iter().map(Span::minutes).collect(),
            late: Late::Run,
            grace: Span::minutes(10),
            min_interval: Span::minutes(5),
            horizon: Span(Duration::days(30)),
            batch: 100,
            batch_bytes: 1024 * 1024,
            spend: Spend::default(),
            day: None,
            check_interval: Span(Duration::hours(1)),
            on_miss: OnMiss {
                pause_after: Some(2),
            },
        }
    }
}

/// What a met goal does to its loop, as its file writes it and its views say.
pub use runx_contracts::loops::GoalMet as Met;

/// What a loop is for (§19): checks a run apart from the work answers, over
/// a window ending at each check. Without one, a loop is a playbook on a
/// trigger.
#[derive(Clone, Debug, PartialEq)]
pub struct Goal {
    /// The goal in the person's words.
    pub says: String,
    /// The method that judges it, returning a `runx.verdict.v1` and changing
    /// nothing.
    pub evaluator: Calls,
    /// The evaluator's inputs, beside the window and subject runx gives it.
    pub inputs: Map<String, Value>,
    /// How far back each check looks, and the span a miss is counted over.
    pub window: Span,
    pub met: Met,
    /// A method of the loop's own skill, started as a person's run when the
    /// goal is missed over a window.
    pub revise: Option<String>,
}

/// The inputs a check gives its evaluator itself, which a goal's own
/// `inputs` can't name.
pub const CHECK_INPUTS: [&str; 2] = ["subject", "window"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenGoal {
    says: String,
    evaluator: String,
    #[serde(default)]
    inputs: Map<String, Value>,
    window: Span,
    #[serde(default)]
    met: Met,
    #[serde(default)]
    revise: Option<String>,
}

impl Goal {
    /// The goal's digest, over everything that says what it is and how it's
    /// judged: an edit to any of it is another goal, judged afresh.
    #[must_use]
    pub fn digest(&self) -> String {
        let whole = serde_json::json!({
            "says": self.says,
            "evaluator": self.evaluator.to_string(),
            "inputs": self.inputs,
            "window": self.window.to_string(),
            "met": self.met,
            "revise": self.revise,
        });
        digest(whole.to_string().as_bytes())
    }

    fn parse(written: WrittenGoal, calls: &Calls, policy: &Policy) -> Result<Self, LoopFileError> {
        if written.says.trim().is_empty() {
            return Err(LoopFileError::at(
                "/goal/says",
                "goal.says: say what success looks like, in words",
            ));
        }
        let evaluator = Calls::parse(&written.evaluator).map_err(|error| {
            LoopFileError::at("/goal/evaluator", format!("goal.evaluator: {error}"))
        })?;
        if let Some(input) = CHECK_INPUTS
            .iter()
            .find(|input| written.inputs.contains_key(**input))
        {
            return Err(LoopFileError::at(
                format!("/goal/inputs/{input}"),
                format!("goal.inputs: {input} is runx's to give each check"),
            ));
        }
        if written.window < policy.check_interval {
            return Err(LoopFileError::at(
                "/goal/window",
                format!(
                    "goal.window: {} is shorter than the loop's check_interval of {}",
                    written.window, policy.check_interval
                ),
            ));
        }
        let revise = match written.revise {
            Some(revise) => {
                let revise = Calls::parse(&revise).map_err(|error| {
                    LoopFileError::at("/goal/revise", format!("goal.revise: {error}"))
                })?;
                if revise.skill != calls.skill {
                    return Err(LoopFileError::at(
                        "/goal/revise",
                        format!(
                            "goal.revise: a method of the loop's own skill, {}",
                            calls.skill
                        ),
                    ));
                }
                Some(revise.method)
            }
            None => None,
        };
        Ok(Self {
            says: written.says,
            evaluator,
            inputs: written.inputs,
            window: written.window,
            met: written.met,
            revise,
        })
    }
}

impl Policy {
    /// How long after `failures` failures in a row the wake is tried again.
    #[must_use]
    pub fn retry_after(&self, failures: u32) -> Duration {
        let step = usize::try_from(failures.saturating_sub(1)).unwrap_or(usize::MAX);
        self.retry
            .get(step)
            .or_else(|| self.retry.last())
            .map_or_else(|| Duration::minutes(60), |span| span.0)
    }

    /// Whether `next` widens these policies: changes any but the spending
    /// limit, or lets the loop spend more.
    #[must_use]
    pub fn widened_by(&self, next: &Self) -> bool {
        let others = Self {
            spend: next.spend.clone(),
            ..self.clone()
        };
        others != *next || self.spend.widened_by(&next.spend)
    }
}

/// A loop's file as written.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopFile {
    pub calls: Calls,
    pub brief: String,
    pub inputs: Map<String, Value>,
    pub on: Vec<Trigger>,
    pub authority: Option<String>,
    pub memory: Memory,
    pub commands: Commands,
    pub policy: Policy,
    pub goal: Option<Goal>,
    /// When its job is over (§20); none, it runs until the person stops it.
    pub ends: Option<Ends>,
}

/// What a loop's runs may ask of its workspace's runx (control.md §7), as its
/// file writes it, none when absent: the operations of runx's own `runx`
/// connector they give, each a command or a view read as the run, and the
/// loops whose files they may write outright. runx makes it the run's terms
/// on that connector, for the loop's skill alone. A loop edit or a new loop
/// from a run is a proposal the person accepts, unless `write` names the
/// loop it edits: a new loop is always one, its authority the person's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commands {
    /// The operations, such as `loop.read`, `loop.message` or `loop.edit`.
    #[serde(default)]
    pub give: Vec<String>,
    /// The loops whose files its runs' `loop.edit` writes outright.
    #[serde(default)]
    pub write: Vec<LoopName>,
}

/// runx's own connector, as the runtime embeds it: what a loop's commands
/// can be, and each one's verb and scopes.
fn runx_connector()
-> Result<std::sync::Arc<crate::kernel::connectors::LoadedConnector>, LoopFileError> {
    crate::kernel::connectors::ConnectorScope::runtime_capabilities()
        .map_err(|error| LoopFileError::Runtime(error.to_string()))?
        .into_iter()
        .find(|connector| connector.name.as_str() == runx_parser::CONTROL_CONNECTOR)
        .ok_or_else(|| {
            LoopFileError::Runtime(format!(
                "this runx embeds no {} connector",
                runx_parser::CONTROL_CONNECTOR
            ))
        })
}

impl Commands {
    fn check(&self) -> Result<(), LoopFileError> {
        if self.give.is_empty() && self.write.is_empty() {
            return Ok(());
        }
        let connector = runx_connector()?;
        for (index, operation) in self.give.iter().enumerate() {
            if connector.operation(operation).is_none() {
                let operations = connector
                    .manifest
                    .operations
                    .keys()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(LoopFileError::at(
                    format!("/commands/give/{index}"),
                    format!(
                        "commands.give: runx has no operation {operation}; it has {operations}"
                    ),
                ));
            }
            if self.give[..index].contains(operation) {
                return Err(LoopFileError::at(
                    format!("/commands/give/{index}"),
                    "commands.give: an operation is listed twice",
                ));
            }
        }
        if !self.write.is_empty() && !self.give.iter().any(|operation| operation == "loop.edit") {
            return Err(LoopFileError::at(
                "/commands/write",
                "commands.write names loops a run edits outright: give loop.edit too",
            ));
        }
        Ok(())
    }

    /// Whether its runs write loop `name`'s file outright.
    #[must_use]
    pub fn writes(&self, name: &LoopName) -> bool {
        self.write.contains(name)
    }

    /// The terms on runx's own connector that let a run of package `owner`
    /// give what this declares, each with the verb and scopes its operation
    /// declares; none when it declares nothing.
    ///
    /// # Errors
    ///
    /// Returns why runx's own connector can't be read, or that it has no
    /// operation the file gives, which its parse refuses first.
    pub fn terms(&self, owner: &str) -> Result<Vec<Value>, LoopFileError> {
        if self.give.is_empty() {
            return Ok(Vec::new());
        }
        let connector = runx_connector()?;
        self.give
            .iter()
            .map(|operation| {
                let (_, declared, _) = connector.operation(operation).ok_or_else(|| {
                    LoopFileError::Invalid(format!("runx has no operation {operation}"))
                })?;
                // Each operation is its own permission, given alone: a file
                // that gives the loops' read gives no read of the day.
                Ok(serde_json::json!({"verbs": [declared.verb.as_str()], "bounds": {
                    "operations": [format!("{}/{operation}", runx_parser::CONTROL_CONNECTOR)],
                    "scopes": declared.scopes.iter().map(|scope| scope.as_str()).collect::<Vec<_>>(),
                    "targets": ["*"],
                    "packages": [owner],
                }}))
            })
            .collect()
    }
}

/// The person's memory a loop's runs may read and keep (memory.md), as its
/// file writes it, none when absent: runx makes it the run's terms on memory's
/// own streams, in the loop's workspace, for the person's own code, the loop's
/// skill and each package it names. The levels it reads are its runs' place
/// (memory-scope.md): what they read when a call names no levels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    /// The levels its runs read: what the person said and what was observed
    /// there.
    #[serde(default)]
    pub read: Vec<MemoryLevel>,
    /// What its runs keep: `said`, the person's words at the levels it
    /// reads, only as memory's own gate has them confirm; and `observed`,
    /// what a run found, in the workspace's and each brand's or project's it
    /// reads, never the person's own.
    #[serde(default)]
    pub keep: Vec<MemoryKind>,
    /// Other publishers' packages its runs compose that read and keep it
    /// too, as the person's own code does: `acme/writer`, or `acme/*` for
    /// every one of acme's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<runx_contracts::PackagePattern>,
}

/// A level of memory a loop reads: the person's own, the workspace's, or a
/// brand's or a project's in the workspace, by its name. `*` names every
/// brand or every project in the workspace, as the conversation, which
/// answers about every loop there, reads and keeps them; it's no place a run
/// reads by default, since it names no one stream.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MemoryLevel {
    Personal,
    Workspace,
    Brand(String),
    Project(String),
}

/// Every brand's or every project's in the workspace.
const EVERY: &str = "*";

/// The package whose streams hold the person's memory: the one runx bundles.
pub(crate) const MEMORY_PACKAGE: &str = "runx/memory";

/// The person's own code, which reads their memory wherever a run of theirs
/// composes it: runx's packages and the workspace's.
const OWN_CODE: [&str; 2] = ["runx/*", "project:*"];

/// The longest name memory takes for a brand or a project.
const MEMORY_NAME_LENGTH: usize = 64;

/// Whether `name` is a brand's or project's name as memory takes it:
/// `[A-Za-z0-9][A-Za-z0-9._-]*`, at most 64 characters, or `*`.
fn memory_name(name: &str) -> bool {
    name == EVERY
        || (name.len() <= MEMORY_NAME_LENGTH
            && name
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character)))
}

impl MemoryLevel {
    /// The level as memory takes it, `{level: brand, brand: <name>}`: how a
    /// run's place is given to its steps, and how a loop's view shows it.
    #[must_use]
    pub fn as_memory(&self) -> Value {
        match self {
            Self::Personal => serde_json::json!({"level": "personal"}),
            Self::Workspace => serde_json::json!({"level": "workspace"}),
            Self::Brand(name) => serde_json::json!({"level": "brand", "brand": name}),
            Self::Project(name) => serde_json::json!({"level": "project", "project": name}),
        }
    }

    /// Whether the level names one stream a run reads by default: not `*`.
    #[must_use]
    pub fn is_place(&self) -> bool {
        !matches!(self, Self::Brand(name) | Self::Project(name) if name == EVERY)
    }

    /// Memory's `kind` stream at this level in the workspace whose id is
    /// `workspace`, as memory names it (memory.md): the person's own is one
    /// stream, every other level is the workspace's. A level of a workspace
    /// with no id has none.
    pub(crate) fn stream(&self, kind: &str, workspace: Option<&str>) -> Option<String> {
        Some(match (self, workspace) {
            (Self::Personal, _) => format!("{kind}:personal"),
            (Self::Workspace, Some(workspace)) => format!("{kind}:workspace:{workspace}"),
            (Self::Brand(name), Some(workspace)) => format!("{kind}:brand:{workspace}:{name}"),
            (Self::Project(name), Some(workspace)) => {
                format!("{kind}:project:{workspace}:{name}")
            }
            (_, None) => return None,
        })
    }

    /// The target of memory's `kind` stream at this level, under memory's
    /// own package, as a term names it.
    fn target(&self, kind: &str, workspace: Option<&str>) -> Option<String> {
        self.stream(kind, workspace)
            .map(|stream| format!("{MEMORY_PACKAGE}/{stream}"))
    }
}

impl Serialize for MemoryLevel {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Personal => serializer.serialize_str("personal"),
            Self::Workspace => serializer.serialize_str("workspace"),
            Self::Brand(name) => serde_json::json!({"brand": name}).serialize(serializer),
            Self::Project(name) => serde_json::json!({"project": name}).serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for MemoryLevel {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let written = Value::deserialize(deserializer)?;
        let named = |name: &Value, level: fn(String) -> Self| match name.as_str() {
            Some(name) if memory_name(name) => Ok(level(name.to_owned())),
            _ => Err(serde::de::Error::custom(
                "a brand's or a project's name is letters, digits, `.`, `_` and `-`, at most 64, starting with a letter or digit, or `*` for every one in the workspace",
            )),
        };
        match &written {
            Value::String(level) if level == "personal" => Ok(Self::Personal),
            Value::String(level) if level == "workspace" => Ok(Self::Workspace),
            Value::Object(level) if level.len() == 1 => match level.iter().next() {
                Some((key, name)) if key == "brand" => named(name, Self::Brand),
                Some((key, name)) if key == "project" => named(name, Self::Project),
                _ => Err(serde::de::Error::custom(LEVELS)),
            },
            _ => Err(serde::de::Error::custom(LEVELS)),
        }
    }
}

/// The levels a loop's memory reads, as its file writes them.
const LEVELS: &str =
    "a level of memory is personal, workspace, {brand: <name>} or {project: <name>}";

/// What a loop keeps in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Said,
    Observed,
}

impl MemoryKind {
    /// The kind by its name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Said => "said",
            Self::Observed => "observed",
        }
    }
}

impl Memory {
    /// Refuses packages that name no publisher, since `*` would hand the
    /// person's memory to anyone's code, and packages with nothing read or
    /// kept for them to reach.
    fn check(&self) -> Result<(), LoopFileError> {
        if !self.packages.is_empty() && self.read.is_empty() && self.keep.is_empty() {
            return Err(LoopFileError::at(
                "/memory/packages",
                "memory: packages reach what it reads and keeps, and it reads and keeps nothing",
            ));
        }
        for (index, pattern) in self.packages.iter().enumerate() {
            if pattern.as_str().starts_with("*/") {
                return Err(LoopFileError::at(
                    format!("/memory/packages/{index}"),
                    format!(
                        "memory: packages name the publisher whose code reaches the person's memory, as `acme/*`, and {pattern} names none"
                    ),
                ));
            }
        }
        Ok(())
    }

    /// The levels its runs read when a call names none: those it reads but
    /// `*`, which names no one stream.
    #[must_use]
    pub fn place(&self) -> Vec<MemoryLevel> {
        self.read
            .iter()
            .filter(|level| level.is_place())
            .cloned()
            .collect()
    }

    /// The terms on the private store that let a run of package `owner`, and
    /// the person's own code it composes, read and keep what this declares,
    /// in the workspace whose id is `workspace`: never another workspace's,
    /// and, with none, the person's own alone. None when it declares nothing.
    /// The person's own code is runx's and the workspace's (`runx/*`,
    /// `project:*`), at any depth: a writer composed three skills down reads
    /// their memory as the loop's own skill does. Another publisher's package
    /// reads it as the loop's own skill, which the person chose, or as one
    /// its `packages` name.
    #[must_use]
    pub fn terms(&self, owner: &str, workspace: Option<&str>) -> Vec<Value> {
        let mut packages: Vec<runx_contracts::PackagePattern> = Vec::new();
        let own = OWN_CODE
            .iter()
            .filter_map(|own| runx_contracts::PackagePattern::new(*own));
        let owner = runx_contracts::PackagePattern::new(owner);
        for pattern in owner
            .into_iter()
            .chain(own)
            .chain(self.packages.iter().cloned())
        {
            if !packages.iter().any(|held| held.covers(&pattern)) {
                packages.retain(|held| !pattern.covers(held));
                packages.push(pattern);
            }
        }
        let packages = serde_json::json!(packages);
        let read: Vec<String> = self
            .read
            .iter()
            .flat_map(|level| {
                ["said", "observed"]
                    .into_iter()
                    .filter_map(|kind| level.target(kind, workspace))
            })
            .collect();
        let mut kept = Vec::new();
        if self.keep.contains(&MemoryKind::Said) {
            kept.extend(
                self.read
                    .iter()
                    .filter_map(|level| level.target("said", workspace)),
            );
        }
        // What a run found is kept in the workspace's, and in each brand's or
        // project's it reads, never as the person's own.
        if self.keep.contains(&MemoryKind::Observed) {
            kept.extend(MemoryLevel::Workspace.target("observed", workspace));
            kept.extend(
                self.read
                    .iter()
                    .filter(|level| {
                        matches!(level, MemoryLevel::Brand(_) | MemoryLevel::Project(_))
                    })
                    .filter_map(|level| level.target("observed", workspace)),
            );
        }
        let term = |verb: &str, scope: &str, targets: &[String]| serde_json::json!({"verbs": [verb], "bounds": {"operations": ["private/*"], "scopes": [scope], "targets": targets, "packages": packages}});
        let mut terms = Vec::new();
        if !read.is_empty() {
            terms.push(term("read", "store.read", &read));
        }
        if !kept.is_empty() {
            terms.push(term("write", "store.append", &kept));
        }
        terms
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    calls: String,
    brief: String,
    #[serde(default)]
    inputs: Map<String, Value>,
    #[serde(default)]
    on: Vec<Value>,
    #[serde(default)]
    authority: Option<String>,
    #[serde(default)]
    memory: Memory,
    #[serde(default)]
    commands: Commands,
    #[serde(default)]
    policy: Policy,
    #[serde(default)]
    goal: Option<WrittenGoal>,
    #[serde(default)]
    ends: Option<String>,
}

impl LoopFile {
    /// Parse a loop file's bytes, refusing it in its own words.
    pub fn parse(bytes: &[u8]) -> Result<Self, LoopFileError> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| LoopFileError::Invalid("the loop file isn't UTF-8 text".to_owned()))?;
        let written: Written = runx_parser::parse_yaml_document(text)
            .map_err(|error| LoopFileError::Invalid(format!("the loop file: {error}")))?;
        if written.brief.trim().is_empty() {
            return Err(LoopFileError::at("/brief", "brief: say the job in words"));
        }
        let mut on = Vec::with_capacity(written.on.len());
        for (index, trigger) in written.on.iter().enumerate() {
            let trigger = Trigger::parse(trigger)
                .map_err(|error| LoopFileError::at(format!("/on/{index}"), error))?;
            if on.contains(&trigger) {
                return Err(LoopFileError::at(
                    format!("/on/{index}"),
                    "on: a trigger is listed twice",
                ));
            }
            on.push(trigger);
        }
        let calls =
            Calls::parse(&written.calls).map_err(|error| LoopFileError::at("/calls", error))?;
        let goal = written
            .goal
            .map(|goal| Goal::parse(goal, &calls, &written.policy))
            .transpose()?;
        let ends = written.ends.as_deref().map(Ends::parse).transpose()?;
        let file = Self {
            calls,
            brief: written.brief,
            inputs: written.inputs,
            on,
            authority: written.authority,
            memory: written.memory,
            commands: written.commands,
            policy: written.policy,
            goal,
            ends,
        };
        file.commands.check()?;
        file.memory.check()?;
        file.policy.spend.check()?;
        for (index, trigger) in file.on.iter().enumerate() {
            if let Trigger::Every(span) = trigger
                && *span < file.policy.min_interval
            {
                return Err(LoopFileError::at(
                    format!("/on/{index}"),
                    format!(
                        "on: every {span} is sooner than the loop's min_interval of {}",
                        file.policy.min_interval
                    ),
                ));
            }
        }
        if let Some(zone) = &file.policy.day {
            named_zone(zone).ok_or_else(|| {
                LoopFileError::Invalid(format!(
                    "policy.day: {zone} isn't an IANA time zone, such as Australia/Hobart"
                ))
            })?;
        }
        if file.policy.retry.is_empty() {
            return Err(LoopFileError::Invalid(
                "policy.retry: give at least one length of time".to_owned(),
            ));
        }
        if file.policy.batch == 0 || file.policy.batch_bytes == 0 {
            return Err(LoopFileError::Invalid(
                "policy.batch and policy.batch_bytes take at least one".to_owned(),
            ));
        }
        if let Some(ends) = &file.ends {
            ends.instant(file.day_zone()).map_err(|error| {
                LoopFileError::at("/ends", format!("ends: {ends} isn't a time: {error}"))
            })?;
        }
        Ok(file)
    }

    /// When the loop's job is over, counting a day in its day zone: none
    /// when it runs until the person stops it.
    pub fn end(&self) -> Result<Option<chrono::DateTime<chrono::Utc>>, LoopFileError> {
        self.ends
            .as_ref()
            .map(|ends| ends.instant(self.day_zone()))
            .transpose()
    }

    /// The zone the loop's spending day is counted in.
    #[must_use]
    pub fn day_zone(&self) -> DayZone {
        if let Some(zone) = self.policy.day.as_deref().and_then(named_zone) {
            return DayZone::Zone(zone);
        }
        self.on
            .iter()
            .find_map(|trigger| match trigger {
                Trigger::At { tz, .. } | Trigger::Cron { tz, .. } => {
                    Some(DayZone::Zone(tz.clone()))
                }
                _ => None,
            })
            .unwrap_or(DayZone::Machine)
    }

    /// Whether `next` would widen what this file lets the loop do: another
    /// method, authority, memory, commands or policy, a spending limit that
    /// lets it spend more, another method its goal runs under the loop's
    /// authority, or a later end or none, which waits for a start by someone
    /// whose authority covers it.
    #[must_use]
    pub fn widened_by(&self, next: &Self) -> bool {
        let runs = |file: &Self| {
            file.goal
                .as_ref()
                .map(|goal| (goal.evaluator.clone(), goal.revise.clone()))
        };
        // An end that can't be read is held for a start rather than trusted.
        let later = match (self.end(), next.end()) {
            (Ok(None), Ok(_)) => false,
            (Ok(Some(_)), Ok(None)) => true,
            (Ok(Some(before)), Ok(Some(after))) => after > before,
            _ => true,
        };
        self.calls != next.calls
            || self.authority != next.authority
            || self.memory != next.memory
            || self.commands != next.commands
            || self.policy.widened_by(&next.policy)
            || runs(self) != runs(next)
            || later
    }
}

/// The zone a loop's day is counted in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DayZone {
    Zone(TimeZone),
    Machine,
}

impl DayZone {
    /// The day containing `at` and its half-open UTC bounds. A skipped
    /// midnight starts at the transition, including a whole skipped date.
    pub fn day_bounds(
        self,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<
        (
            String,
            chrono::DateTime<chrono::Utc>,
            chrono::DateTime<chrono::Utc>,
        ),
        LoopFileError,
    > {
        let zone = match self {
            Self::Zone(zone) => zone,
            Self::Machine => TimeZone::system(),
        };
        let date = zoned(at, &zone)?.date();
        let midnight =
            |day: jiff::civil::Date| resolve(&zone, day.to_datetime(jiff::civil::Time::MIN));
        Ok((
            date.to_string(),
            midnight(date)?,
            midnight(date.tomorrow()?)?,
        ))
    }
}

/// `sha256:` over `bytes`.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let mut hex = String::with_capacity(71);
    hex.push_str("sha256:");
    for byte in hash {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// The zone IANA names `name`, from the time zone data runx ships, never the
/// host's: a loop file means the same on every machine, whatever zones its
/// host's packages hold. A host's own data can lack a name, as Ubuntu 24.04's
/// leaves `US/Eastern` to `tzdata-legacy`.
pub fn named_zone(name: &str) -> Option<TimeZone> {
    static SHIPPED: std::sync::LazyLock<jiff::tz::TimeZoneDatabase> =
        std::sync::LazyLock::new(jiff::tz::TimeZoneDatabase::bundled);
    SHIPPED.get(name).ok()
}

/// The moment `at` is in `zone`.
pub fn zoned(
    at: chrono::DateTime<chrono::Utc>,
    zone: &TimeZone,
) -> Result<ZonedDateTime, jiff::Error> {
    Ok(Timestamp::try_from(std::time::SystemTime::from(at))?.to_zoned_datetime(zone.clone()))
}

/// The instant `local` is in `zone`: the first occurrence in a fold, and
/// the transition itself in a gap.
pub fn resolve(
    zone: &TimeZone,
    local: civil::DateTime,
) -> Result<chrono::DateTime<chrono::Utc>, jiff::Error> {
    let instant = zone.to_ambiguous_timestamp(local);
    let earlier = instant.earlier()?;
    let resolved = match instant.offset() {
        AmbiguousOffset::Gap { .. } => zone
            .following(earlier)
            .next()
            .ok_or_else(|| {
                jiff::Error::from_args(format_args!("no transition for the gap at {local}"))
            })?
            .timestamp(),
        _ => earlier,
    };
    Ok(std::time::SystemTime::try_from(resolved)?.into())
}

#[cfg(test)]
mod tests {
    use super::{LoopFile, LoopName, Span, Trigger};

    /// A day's limit above zero meters the loop's runs, to the millionth of
    /// a dollar; zero, or none, meters nothing, and none is written as none.
    #[test]
    fn a_days_limit_above_zero_meters_and_zero_or_none_meters_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let file = |policy: &str| {
            LoopFile::parse(format!("calls: acme/outreach#cycle\nbrief: Win.\n{policy}").as_bytes())
        };
        let unset = file("")?;
        assert_eq!(unset.policy.spend.per_day_micro_usd(), None);
        assert!(
            serde_json::to_value(&unset.policy.spend)?
                .get("per_day_usd")
                .is_none()
        );
        let named = |amount: &str| file(&format!("policy: {{spend: {{per_day_usd: {amount}}}}}\n"));
        assert_eq!(
            named("2.5")?.policy.spend.per_day_micro_usd(),
            Some(2_500_000)
        );
        assert_eq!(
            named("0.3")?.policy.spend.per_day_micro_usd(),
            Some(300_000)
        );
        assert_eq!(named("0")?.policy.spend.per_day_micro_usd(), None);
        for refused in ["-1", ".inf", ".nan", "1e300", "0.0000001"] {
            assert!(named(refused).is_err(), "{refused} is no day's limit");
        }
        Ok(())
    }

    #[test]
    fn a_lower_spending_limit_or_a_new_one_narrows_and_a_higher_one_or_none_widens()
    -> Result<(), Box<dyn std::error::Error>> {
        let file = |policy: &str| {
            LoopFile::parse(
                format!("calls: acme/outreach#cycle\nbrief: Win.\npolicy: {policy}\n").as_bytes(),
            )
        };
        let limit = |usd: &str| file(&format!("{{spend: {{per_day_usd: {usd}}}}}"));
        let none = LoopFile::parse(b"calls: acme/outreach#cycle\nbrief: Win.\n")?;
        let (zero, one, three) = (limit("0")?, limit("1")?, limit("3")?);

        // Lowered, or turned on, it's the limit the loop runs from now.
        assert!(!three.widened_by(&one));
        assert!(!none.widened_by(&three));
        assert!(!zero.widened_by(&one));
        // Zero and none both meter nothing.
        assert!(!none.widened_by(&zero) && !zero.widened_by(&none));
        // Raised, or turned off, it waits for a start.
        assert!(one.widened_by(&three));
        assert!(three.widened_by(&zero) && three.widened_by(&none));
        // Any other policy still waits, whatever the limit does.
        assert!(three.widened_by(&file("{spend: {per_day_usd: 1}, batch: 1}")?));
        Ok(())
    }

    #[test]
    fn a_loops_end_is_a_day_it_runs_through_or_a_time_and_a_later_one_widens_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let file = |ends: &str| {
            LoopFile::parse(
                format!("calls: acme/outreach#cycle\nbrief: Win.\npolicy: {{day: Australia/Hobart}}\nends: {ends}\n")
                    .as_bytes(),
            )
        };
        // Through the 17th in Hobart, eleven hours ahead in November: it
        // ends at the 18th's midnight there.
        let through = file("2026-11-17")?;
        assert_eq!(
            through.end()?.map(|end| end.to_rfc3339()),
            Some("2026-11-17T13:00:00+00:00".to_owned())
        );
        let at = file("2026-11-17T09:30:00+11:00")?;
        assert_eq!(
            at.end()?.map(|end| end.to_rfc3339()),
            Some("2026-11-16T22:30:00+00:00".to_owned())
        );
        // A later end widens it, as does none; an earlier one doesn't.
        let none = LoopFile::parse(
            b"calls: acme/outreach#cycle\nbrief: Win.\npolicy: {day: Australia/Hobart}\n",
        )?;
        assert!(at.widened_by(&through));
        assert!(through.widened_by(&none));
        assert!(!through.widened_by(&at));
        assert!(!none.widened_by(&at));
        // One that isn't a date or a time is refused at its key.
        let refused = file("next march").err().map(|error| error.to_string());
        assert!(
            refused
                .as_deref()
                .is_some_and(|why| why.contains("ends: next march isn't a date")),
            "{refused:?}"
        );
        Ok(())
    }

    #[test]
    fn a_loop_file_reads_as_written_and_is_refused_in_its_own_words()
    -> Result<(), Box<dyn std::error::Error>> {
        let file = LoopFile::parse(
            b"calls: acme/outreach#cycle\nbrief: Win design partners.\ninputs: {company: {name: Acme}}\non: [{every: 1d}, {feed: acme/mail/inbox}]\npolicy: {retry: [1m, 1h]}\n",
        )?;
        assert_eq!(file.calls.to_string(), "acme/outreach#cycle");
        assert_eq!(file.on[0], Trigger::Every(Span::parse("1d")?));
        assert_eq!(
            file.on[1],
            Trigger::Feed {
                connector: "acme/mail".to_owned(),
                feed: "inbox".to_owned()
            }
        );
        assert_eq!(file.policy.batch, 100);
        assert_eq!(file.policy.retry_after(5).num_minutes(), 60);
        let refused = |bytes: &[u8]| LoopFile::parse(bytes).err().map(|error| error.to_string());
        assert!(
            refused(b"calls: acme/outreach\nbrief: x\n")
                .is_some_and(|why| why.contains("names no method"))
        );
        assert!(
            refused(b"calls: a#b\nbrief: x\non: [{every: 1m}]\n")
                .is_some_and(|why| why.contains("min_interval"))
        );
        assert!(
            refused(b"calls: a#b\nbrief: x\non: [{cron: '* * *'}]\n")
                .is_some_and(|why| why.contains("five fields"))
        );
        assert!(
            refused(b"calls: a#b\nbrief: x\non: [{at: '08:00', tz: Mars/Olympus}]\n")
                .is_some_and(|why| why.contains("IANA"))
        );
        let at = LoopFile::parse(b"calls: a#b\nbrief: x\non: [{at: '08:00', days: [tue, mon], tz: Australia/Hobart}, {cron: '0 9 * * 1-5', tz: UTC}]\n")?;
        assert_eq!(
            at.on[0].to_string(),
            "at 08:00 on mon, tue in Australia/Hobart"
        );
        assert!(refused(b"calls: a#b\nbrief: x\nsurprise: 1\n").is_some());
        assert!(LoopName::new("Acme").is_err());
        assert_eq!(Span::parse("90m")?.to_string(), "90m");
        assert_eq!(Span::parse("120m")?.to_string(), "2h");
        Ok(())
    }

    #[test]
    fn time_zone_names_keep_saved_trigger_identities() -> Result<(), Box<dyn std::error::Error>> {
        for name in ["UTC", "Etc/UTC", "US/Eastern", "Australia/Hobart"] {
            let source = format!(
                "calls: a#b\nbrief: x\non: [{{at: '08:00', tz: {name}}}, {{cron: '0 9 * * *', tz: {name}}}]\n"
            );
            let file = LoopFile::parse(source.as_bytes())?;
            for (trigger, rendered) in file.on.iter().zip([
                format!("at 08:00 in {name}"),
                format!("cron 0 9 * * * in {name}"),
            ]) {
                assert_eq!(trigger.to_string(), rendered);
                assert_eq!(trigger.id(), super::digest(rendered.as_bytes())[7..23]);
            }
        }
        Ok(())
    }

    #[test]
    fn a_skipped_calendar_date_ends_the_previous_day_at_the_transition()
    -> Result<(), Box<dyn std::error::Error>> {
        let at = chrono::DateTime::parse_from_rfc3339("2011-12-29T20:00:00Z")?.to_utc();
        let zone = super::DayZone::Zone(super::named_zone("Pacific/Apia").ok_or("no Apia")?);
        let (day, start, end) = zone.day_bounds(at)?;
        assert_eq!(day, "2011-12-29");
        assert_eq!(start.to_rfc3339(), "2011-12-29T10:00:00+00:00");
        assert_eq!(end.to_rfc3339(), "2011-12-30T10:00:00+00:00");
        Ok(())
    }

    /// A loop's day is its zone's: in Hobart's daylight time, 20:00 UTC is
    /// the next morning there, and that day began at 13:00 UTC.
    #[test]
    fn a_day_is_bounded_in_the_loops_own_zone() -> Result<(), Box<dyn std::error::Error>> {
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-17T20:00:00Z")?
            .with_timezone(&chrono::Utc);
        let (date, start, end) =
            super::DayZone::Zone(super::named_zone("Australia/Hobart").ok_or("no Hobart")?)
                .day_bounds(at)?;
        assert_eq!(date, "2026-11-18");
        assert_eq!(start.to_rfc3339(), "2026-11-17T13:00:00+00:00");
        assert_eq!(end.to_rfc3339(), "2026-11-18T13:00:00+00:00");
        Ok(())
    }
}
