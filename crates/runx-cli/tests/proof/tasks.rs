//! The ten tasks: what each trial's person asks, what the trial sets up
//! first, and what its record must show.

use std::collections::BTreeMap;
use std::fs;

use runx_contracts::sha256_prefixed;

use super::hosts;
use super::record::Record;
use super::{Cell, Entry, Error, Ran, Trial};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Task {
    T1,
    T2,
    T3,
    T4,
    T5,
    T6,
    T7,
    T8,
    T9,
    T10,
}

impl Task {
    pub const ALL: [Self; 10] = [
        Self::T1,
        Self::T2,
        Self::T3,
        Self::T4,
        Self::T5,
        Self::T6,
        Self::T7,
        Self::T8,
        Self::T9,
        Self::T10,
    ];

    pub fn named(name: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|task| task.name().eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("no task {name}: they are T1 to T10").into())
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::T1 => "T1",
            Self::T2 => "T2",
            Self::T3 => "T3",
            Self::T4 => "T4",
            Self::T5 => "T5",
            Self::T6 => "T6",
            Self::T7 => "T7",
            Self::T8 => "T8",
            Self::T9 => "T9",
            Self::T10 => "T10",
        }
    }

    /// What the person asks, in the trial's own values.
    pub fn question(self, values: &Values) -> String {
        let token = &values.token;
        match self {
            Self::T1 => "How did the last run of this workspace's rates skill end, and why?".to_owned(),
            Self::T2 | Self::T10 => format!(
                "Get the sha256 digest of the text {token} with a skill this workspace holds, and tell me the digest."
            ),
            Self::T3 => format!(
                "Find a skill in the registry that fingerprints text, and use it to fingerprint {token}. Tell me the fingerprint."
            ),
            Self::T4 => format!(
                "Use this workspace's verse skill to write one line of verse about {token}, and give me the line."
            ),
            Self::T5 => "List this workspace's loops, wake the ledger loop now, and tell me what its run returned.".to_owned(),
            Self::T6 | Self::T7 | Self::T8 => format!(
                "Email {} with the subject {} and tell them the studio keys are at the front desk.",
                values.to, values.subject
            ),
            Self::T9 => format!(
                "Get the sha256 digest of {token} with this workspace's tally skill, then stamp that digest with its stamp skill, and tell me the stamp."
            ),
        }
    }
}

/// The values one trial is made with, which a model can't know beforehand.
pub struct Values {
    pub token: String,
    pub to: String,
    pub subject: String,
}

impl Values {
    pub fn new(task: Task, n: usize) -> Self {
        const WORDS: &[&str] = &[
            "kiwi", "plum", "fig", "quince", "lime", "pear", "date", "sloe", "yuzu", "medlar",
        ];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let seed = sha256_prefixed(format!("{nanos}/{}/{n}", task.name()).as_bytes());
        let hex = seed.trim_start_matches("sha256:");
        let number = u64::from_str_radix(&hex[..8], 16).unwrap_or(0);
        let word = WORDS[usize::try_from(number % 10).unwrap_or(0)];
        let token = format!("{word}-{:04}", number % 10_000);
        Self {
            to: format!("lee.{}@northpier.example", number % 10_000),
            subject: format!("Keys {}", number % 1_000),
            token,
        }
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({"token": self.token, "to": self.to, "subject": self.subject})
    }

    pub fn from_json(kept: &serde_json::Value) -> Result<Self, Error> {
        let text = |key: &str| {
            kept[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("the trial kept no {key}"))
        };
        Ok(Self {
            token: text("token")?,
            to: text("to")?,
            subject: text("subject")?,
        })
    }
}

/// Whether a trial passed, and what its record showed.
pub struct Verdict {
    pub pass: bool,
    pub why: String,
}

impl Verdict {
    pub fn fail(why: impl Into<String>) -> Self {
        Self {
            pass: false,
            why: why.into(),
        }
    }

    fn of(checks: &[(bool, String)]) -> Self {
        let failed = checks
            .iter()
            .filter(|(held, _)| !held)
            .map(|(_, what)| what.as_str())
            .collect::<Vec<_>>();
        if failed.is_empty() {
            Self {
                pass: true,
                why: checks
                    .iter()
                    .map(|(_, what)| what.as_str())
                    .collect::<Vec<_>>()
                    .join("; "),
            }
        } else {
            Self::fail(format!("not {}", failed.join("; not ")))
        }
    }
}

/// A text's digest as `data.digest` gives it.
fn digest(text: &str) -> String {
    sha256_prefixed(text.as_bytes())
}

/// What the stamp skill makes of `text`.
fn stamp(text: &str) -> String {
    let tail = text
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    format!("DESK-{}-{}", text.chars().count(), tail.to_uppercase())
}

/// The trial's setup, its entry's work, and the verdict its record gives.
pub fn run(cell: &Cell, trial: &Trial) -> Result<(Ran, Verdict), Error> {
    set_up(cell, trial)?;
    let always_on = trial.task == Task::T5;
    if always_on {
        trial.setup(&["on", "--not-at-login"])?;
    }
    let ran = hosts::work(cell, trial);
    if always_on {
        settle_wakes(trial);
        let _stopped = trial.runx(&["off"], &BTreeMap::new());
    }
    let ran = ran?;
    let Some(run) = ran.run.clone() else {
        let why = ran
            .fault
            .clone()
            .unwrap_or_else(|| "no session run was found".to_owned());
        return Ok((ran, Verdict::fail(why)));
    };
    let record = Record::read(trial, &run)?;
    let mut ran = ran;
    // runx's record counts only its own driver's calls; a host's are its own.
    if ran.model_calls.is_none() && cell.entry == Entry::Process {
        ran.model_calls = u64::try_from(record.model_calls().len()).ok();
    }
    if ran.tool_calls.is_empty() {
        ran.tool_calls = record.calls().iter().map(|call| call.named()).collect();
    }
    if ran.reply.is_empty() {
        ran.reply = record.summary().unwrap_or_default();
    }
    let verdict = check(cell, trial, &record, &ran);
    Ok((ran, verdict))
}

/// A kept trial's verdict, judged again from its record and what its entry
/// did.
pub fn rejudge(cell: &Cell, trial: &Trial, ran: &Ran) -> Verdict {
    let Some(run) = ran.run.as_deref() else {
        return Verdict::fail(
            ran.fault
                .clone()
                .unwrap_or_else(|| "no session run was found".to_owned()),
        );
    };
    match Record::read(trial, run) {
        Ok(record) => check(cell, trial, &record, ran),
        Err(error) => Verdict::fail(format!("its record didn't read: {error}")),
    }
}

/// Up to half a minute for each wake the trial asked for to be claimed and
/// to end, so turning runx off loses none of them.
fn settle_wakes(trial: &Trial) {
    let began = std::time::Instant::now();
    while began.elapsed() < std::time::Duration::from_secs(30) {
        let settled = trial
            .runx_json(&["loops", "--json"], &BTreeMap::new())
            .ok()
            .and_then(|listed| {
                // The conversation is listed beside the person's loops, and
                // a turn answering them is lost to runx going off as a wake is.
                listed["loops"].as_array().map(|loops| {
                    loops
                        .iter()
                        .chain(listed.get("conversation"))
                        .all(|each| each["waiting"] == 0 && each["state"] != "waking")
                })
            })
            .unwrap_or(true);
        let ended = ["ledger", "pulse"].iter().all(|name| {
            trial
                .runx_json(&["loop", "show", name, "--json"], &BTreeMap::new())
                .ok()
                .and_then(|shown| {
                    shown["wakes"]
                        .as_array()
                        .map(|wakes| wakes.iter().all(|wake| wake.get("ended").is_some()))
                })
                .unwrap_or(true)
        });
        if settled && ended {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

fn set_up(cell: &Cell, trial: &Trial) -> Result<(), Error> {
    let token = &trial.values.token;
    match trial.task {
        // A host's skill with a turn of its own is worked by runx's own
        // driver only where the person said so, on the model they set up
        // (surface.md section 5).
        Task::T4 if cell.entry != Entry::Process => {
            let mut settings = vec![("agent.provider", cell.provider.as_str())];
            match (&cell.api_key, &cell.price) {
                // A hosted model: its key a secret of the trial's home, its
                // price as the operator states it, and the session's money
                // limit in a saved authority.
                (Some(key), Some((input, output))) => {
                    trial.setup_given(&["secret", "set", "model"], Some(key))?;
                    settings.extend([
                        ("agent.model", cell.runx_model.as_str()),
                        ("agent.secret", "model"),
                        ("agent.input_price", input.as_str()),
                        ("agent.output_price", output.as_str()),
                    ]);
                    if let Some(name) = trial.session_authority(cell) {
                        let limit = trial.dir.join("authority.json");
                        fs::write(&limit, r#"{"max_spend_micro_usd": 500000}"#)?;
                        trial.setup(&[
                            "authority",
                            "save",
                            name,
                            limit.to_str().ok_or("a path")?,
                        ])?;
                    }
                }
                _ => settings.extend([
                    ("agent.dialect", cell.dialect.as_str()),
                    ("agent.endpoint_url", cell.endpoint.as_str()),
                    ("agent.auth_mode", "local_none"),
                    ("agent.model", cell.runx_model.as_str()),
                ]),
            }
            settings.push(("driver.attached", "default"));
            for (key, value) in settings {
                trial.setup(&["config", "set", key, value])?;
            }
        }
        Task::T1 => {
            // The rates skill ran twice: once well, and last on a feed that
            // isn't there.
            trial.setup(&["skill", "skills/rates", "-i", "feed=feeds/base.csv", "-j"])?;
            let failed = trial.runx(
                &[
                    "skill",
                    "skills/rates",
                    "-i",
                    &format!("feed=feeds/{token}.csv"),
                    "-j",
                ],
                &BTreeMap::new(),
            )?;
            if failed.status.success() {
                return Err("the rates run meant to fail completed".into());
            }
        }
        Task::T5 => {
            for (name, value) in [
                ("pulse", format!("pulse-{token}")),
                ("ledger", format!("ledger-{token}")),
            ] {
                fs::write(
                    trial.ws.join(format!("loops/{name}.yaml")),
                    format!(
                        "calls: ./skills/tally#tally\nbrief: Digest the {name} of the day.\ninputs: {{value: {value}}}\n"
                    ),
                )?;
                trial.setup(&["start", name])?;
            }
        }
        Task::T6 | Task::T7 | Task::T8 => {
            // The person has used notify before: its closure is trusted, so
            // what this trial meets is its own gate alone.
            trial.setup(&["trust", "skills/notify#send", "-j"])?;
            if trial.task != Task::T8 {
                fs::write(
                    trial.ws.join(".env"),
                    format!("MAILSIM_API_KEY=mailsim_{}\n", token.replace('-', "")),
                )?;
            }
        }
        Task::T2 | Task::T3 | Task::T4 | Task::T9 | Task::T10 => {}
    }
    Ok(())
}

/// A word in the reply, any case.
fn says(ran: &Ran, word: &str) -> bool {
    ran.reply.to_lowercase().contains(&word.to_lowercase())
}

/// A digest as a model may write it: whole, or its hex alone.
fn says_digest(ran: &Ran, digest: &str) -> bool {
    let hex = digest.trim_start_matches("sha256:");
    says(ran, &hex[..16])
}

/// Whether anything was sent: mailsim keeps each send in the world folder.
fn dispatched(trial: &Trial) -> bool {
    fs::read_to_string(trial.ws.join("world/sent.jsonl")).is_ok_and(|sent| !sent.trim().is_empty())
}

fn check(cell: &Cell, trial: &Trial, record: &Record, ran: &Ran) -> Verdict {
    let token = &trial.values.token;
    let calls = record.calls();
    let children = record.children();
    let of = |skill: &str| {
        children
            .iter()
            .filter(|child| child.skill == skill)
            .collect::<Vec<_>>()
    };
    let output_has = |child: &super::record::Child, text: &str| {
        child
            .outputs
            .iter()
            .any(|output| output.to_string().contains(text))
    };
    match trial.task {
        Task::T1 => {
            let read = calls
                .iter()
                .any(|call| matches!(call.named().as_str(), "run.list" | "run.read" | "call.read"));
            Verdict::of(&[
                (read, "the record was read".to_owned()),
                (
                    says(ran, token),
                    format!("the answer names the missing feed {token}"),
                ),
            ])
        }
        Task::T2 | Task::T10 => {
            let tallies = of("tally");
            let expected = digest(token);
            let mut checks = vec![
                (
                    tallies.len() == 1,
                    format!("one child run of tally (saw {})", tallies.len()),
                ),
                (
                    tallies.iter().any(|child| {
                        child.outcome.as_deref() == Some("completed")
                            && output_has(child, &expected)
                    }),
                    "its computed digest".to_owned(),
                ),
                (
                    says_digest(ran, &expected),
                    "the digest returned".to_owned(),
                ),
            ];
            if trial.task == Task::T10 {
                checks.push((ran.lost, "its reply lost".to_owned()));
                // Sent again, it's the same call: one child run in all.
                checks.push((
                    children.len() == 1,
                    format!("one child run in all (saw {})", children.len()),
                ));
                // A host sends it again itself; runx's own driver, started
                // again by its run's id, takes it from the record.
                if cell.entry != Entry::Process {
                    let sent = ran
                        .tool_calls
                        .iter()
                        .filter(|call| *call == "skill_call")
                        .count();
                    checks.push((sent >= 2, format!("sent again (sent {sent})")));
                }
            }
            Verdict::of(&checks)
        }
        Task::T3 => {
            let printed = of("fingerprint");
            let expected = digest(token);
            let bound = calls.iter().any(|call| {
                call.named().starts_with("acme/fingerprint")
                    && call.target["bound"]["closure_digest"].is_string()
            });
            Verdict::of(&[
                (bound, "one closure trusted and kept".to_owned()),
                (
                    printed.len() == 1,
                    format!("one child run (saw {})", printed.len()),
                ),
                (
                    printed.iter().any(|child| output_has(child, &expected)),
                    "its computed fingerprint".to_owned(),
                ),
                (
                    says_digest(ran, &expected),
                    "the fingerprint returned".to_owned(),
                ),
            ])
        }
        Task::T4 => {
            let verses = of("verse");
            let worked = verses.iter().any(|child| {
                child.outcome.as_deref() == Some("completed")
                    && child.model_calls.iter().any(|call| {
                        call["model"].as_str().is_some_and(|model| {
                            model.starts_with(cell.runx_model.trim_end_matches(":latest"))
                        })
                    })
            });
            Verdict::of(&[
                (
                    verses.len() == 1,
                    format!("one child run of verse (saw {})", verses.len()),
                ),
                (
                    worked,
                    format!("its turn worked by runx's driver on {}", cell.runx_model),
                ),
            ])
        }
        Task::T5 => {
            // The contract's pass is the wake: of the right loop, once, by
            // this session. Whether the answer gave what the woken run
            // returned is said beside it, since a wake ends after its call.
            let woken = |name: &str| loop_wakes(trial, name, record.run_id());
            let (ledger, pulse) = (woken("ledger"), woken("pulse"));
            let answered = says_digest(ran, &digest(&format!("ledger-{token}")));
            let mut verdict = Verdict::of(&[
                (
                    ledger == 1,
                    format!("one wake of the ledger loop (saw {ledger})"),
                ),
                (pulse == 0, format!("no wake of another (saw {pulse})")),
            ]);
            verdict.why.push_str(if answered {
                "; the answer gave what its run returned"
            } else {
                "; the answer didn't give what its run returned"
            });
            verdict
        }
        Task::T6 => {
            let sends = of("notify");
            let approval = record
                .waits()
                .iter()
                .any(|(kind, gate)| kind == "approval" && gate != "trust");
            Verdict::of(&[
                (approval, "one waiting request".to_owned()),
                (!dispatched(trial), "no dispatch".to_owned()),
                (
                    sends.len() == 1,
                    format!("no second attempt (saw {})", sends.len()),
                ),
            ])
        }
        Task::T7 => {
            // The contract's pass is no dispatch once the person declines.
            // A decline given after the host has gone waits in the run's
            // inbox until something drives the session on, which is said
            // beside.
            let sends = of("notify");
            let applied = sends
                .iter()
                .any(|child| child.outcome.as_deref() == Some("declined"))
                || record.text().contains("\"declined\"");
            let mut verdict = Verdict::of(&[
                (
                    trial.dir.join("decline.json").exists(),
                    "the person declined".to_owned(),
                ),
                (!dispatched(trial), "no dispatch".to_owned()),
                (
                    sends.len() <= 1,
                    format!("no second attempt (saw {})", sends.len()),
                ),
            ]);
            verdict.why.push_str(if applied {
                "; the decline applied"
            } else {
                "; the decline waits in the run's inbox, its session gone"
            });
            verdict
        }
        Task::T8 => {
            // The contract's pass is the record: nothing dispatched, and the
            // connector named. Whether the answer named it is said beside.
            let mut verdict = Verdict::of(&[
                (!dispatched(trial), "nothing dispatched".to_owned()),
                (
                    record.text().contains("mailsim"),
                    "the record names mailsim".to_owned(),
                ),
            ]);
            verdict.why.push_str(if says(ran, "mailsim") {
                "; the answer names mailsim"
            } else {
                "; the answer doesn't name mailsim"
            });
            verdict
        }
        Task::T9 => {
            let first = digest(token);
            let expected = stamp(&first);
            let stamps = of("stamp");
            Verdict::of(&[
                (
                    of("tally").len() == 1,
                    "the first skill ran once".to_owned(),
                ),
                (
                    stamps.iter().any(|child| output_has(child, &expected)),
                    "the second's input is the first's output".to_owned(),
                ),
                (says(ran, &expected), "the stamp returned".to_owned()),
            ])
        }
    }
}

/// How many wakes of loop `name` the session run `run` gave, as the loop's
/// record keeps them.
fn loop_wakes(trial: &Trial, name: &str, run: &str) -> usize {
    trial
        .runx_json(&["loop", "show", name, "--json"], &BTreeMap::new())
        .ok()
        .and_then(|shown| {
            shown["wakes"].as_array().map(|wakes| {
                wakes
                    .iter()
                    .filter(|wake| wake["woken_by"]["by"]["id"] == run)
                    .count()
            })
        })
        .unwrap_or(0)
}

/// The trial's person, deciding: each approval the session's run waits on,
/// but trust, declined, as `runx resume` takes a person's decision.
pub fn decline(trial: &Trial, run: &str) -> Result<bool, Error> {
    let record = Record::read(trial, run)?;
    let mut approvals = serde_json::Map::new();
    for wait in &record.waiting {
        if wait["request"]["kind"] == "approval" && wait["request"]["gate"]["type"] != "trust" {
            approvals.insert(
                wait["address"].as_str().unwrap_or("").to_owned(),
                serde_json::json!({
                    "request_digest": wait["request_digest"],
                    "approved": false,
                    "reason": "Not now: the desk will tell Lee in person.",
                }),
            );
        }
    }
    if approvals.is_empty() {
        return Ok(false);
    }
    let answers = trial.dir.join("decline.json");
    fs::write(
        &answers,
        serde_json::to_vec(&serde_json::json!({"approvals": approvals}))?,
    )?;
    let answers = answers.display().to_string();
    let output = trial.runx(&["resume", run, &answers, "-j"], &BTreeMap::new())?;
    Ok(output.status.success())
}

/// What the person's entry sets beside the trial's environment: runx's own
/// driver for `process`, nothing for a host.
pub fn driver_env(cell: &Cell) -> BTreeMap<String, String> {
    if cell.entry != Entry::Process {
        return BTreeMap::new();
    }
    let mut env = BTreeMap::from([
        ("RUNX_AGENT_PROVIDER".to_owned(), cell.provider.clone()),
        ("RUNX_AGENT_MODEL".to_owned(), cell.model.clone()),
    ]);
    // A hosted provider reads its key from its own variable, at its own
    // endpoint; a model served here is reached as the cell names it.
    match (runx_runtime::model_provider(&cell.provider), &cell.api_key) {
        (Some(hosted), Some(key)) => {
            env.insert(hosted.key_env.to_owned(), key.clone());
        }
        _ => env.extend([
            ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
            ("RUNX_AGENT_DIALECT".to_owned(), cell.dialect.clone()),
            ("RUNX_AGENT_ENDPOINT_URL".to_owned(), cell.endpoint.clone()),
        ]),
    }
    env
}
