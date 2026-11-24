//! A trial's record, as `runx history` reads it: the session's run, each
//! call its turn made with how it ended, each child run a call started, and
//! what the run still waits on.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::{Error, Trial};

/// One session run's record.
pub struct Record {
    pub waiting: Vec<Value>,
    pub events: Vec<Value>,
    run_id: String,
}

/// A call the session's turn made, by what it named.
#[derive(Clone, Debug)]
pub struct Call {
    pub index: u64,
    pub target: Value,
}

impl Call {
    /// The tool, skill or operation it named, as one word: `skill.search`,
    /// `skills/tally`, `runx/loop.run_now`, `load`.
    pub fn named(&self) -> String {
        let text = |key: &str| self.target[key].as_str().unwrap_or("").to_owned();
        match self.target["kind"].as_str() {
            Some("tool") => text("tool"),
            Some("skill") => text("skill"),
            Some("operation") => format!("{}/{}", text("requirement"), text("operation")),
            Some(kind) => kind.to_owned(),
            None => String::new(),
        }
    }
}

/// A run a call started, by its stream.
#[derive(Clone, Debug, Default)]
pub struct Child {
    /// The skill its call named, by its name alone: `tally` for
    /// `skills/tally`, `fingerprint` for `acme/fingerprint@1.0.0`. The
    /// child's own record names it by the method it runs.
    pub skill: String,
    pub outcome: Option<String>,
    pub outputs: Vec<Value>,
    pub model_calls: Vec<Value>,
}

impl Record {
    /// `run`'s whole record, every page of it.
    pub fn read(trial: &Trial, run: &str) -> Result<Self, Error> {
        let mut events = Vec::new();
        let mut cursor: Option<String> = None;
        let waiting = loop {
            let mut args = vec!["history", run, "--json"];
            if let Some(cursor) = cursor.as_deref() {
                args.extend(["--after", cursor]);
            }
            let page = trial.runx_json(&args, &BTreeMap::new())?;
            events.extend(page["events"].as_array().cloned().unwrap_or_default());
            if page["more"].as_bool() == Some(true) {
                cursor = page["cursor"].as_str().map(str::to_owned);
                continue;
            }
            break page["waiting"].as_array().cloned().unwrap_or_default();
        };
        Ok(Self {
            waiting,
            events,
            run_id: run.to_owned(),
        })
    }

    /// The session run this record is of.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Each call of the session's own turn, as it last stood, in order.
    pub fn calls(&self) -> Vec<Call> {
        let own = format!("{}/session@", self.run_id);
        let mut calls: BTreeMap<u64, Call> = BTreeMap::new();
        for record in &self.events {
            let event = &record["event"];
            if event["kind"] != "call"
                || !record["stream"]
                    .as_str()
                    .is_some_and(|stream| stream.starts_with(&own))
            {
                continue;
            }
            let Some(index) = event["index"].as_u64() else {
                continue;
            };
            calls.insert(
                index,
                Call {
                    index,
                    target: event["target"].clone(),
                },
            );
        }
        calls.into_values().collect()
    }

    /// Each child run a call of the session's turn started, by its stream,
    /// which its call's index names.
    pub fn children(&self) -> Vec<Child> {
        let prefix = format!("{}/session/", self.run_id);
        let named = self
            .calls()
            .into_iter()
            .map(|call| {
                let skill = call.target["skill"].as_str().unwrap_or("");
                let name = skill.split('@').next().unwrap_or(skill);
                (
                    call.index.to_string(),
                    name.rsplit('/').next().unwrap_or(name).to_owned(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let mut children: BTreeMap<String, Child> = BTreeMap::new();
        for record in &self.events {
            let Some(stream) = record["stream"].as_str() else {
                continue;
            };
            let Some(rest) = stream.strip_prefix(&prefix) else {
                continue;
            };
            // A child's own stream, and its steps' streams below it.
            let key = rest.split(['/', '@']).next().unwrap_or(rest).to_owned();
            let event = &record["event"];
            let child = children.entry(key.clone()).or_default();
            match event["kind"].as_str() {
                Some("child_started") => {
                    child.skill = named.get(&key).cloned().unwrap_or_default();
                }
                Some("step") => child.outputs.push(event["output"].clone()),
                Some("model_call") => child.model_calls.push(event["call"].clone()),
                Some("sealed") if !rest.contains(['/', '@']) => {
                    child.outcome = event["outcome"].as_str().map(str::to_owned);
                }
                _ => {}
            }
        }
        children
            .into_values()
            .filter(|child| !child.skill.is_empty())
            .collect()
    }

    /// The model calls of the session's own turn.
    pub fn model_calls(&self) -> Vec<&Value> {
        let own = format!("{}/session@", self.run_id);
        self.events
            .iter()
            .filter(|record| {
                record["event"]["kind"] == "model_call"
                    && record["stream"]
                        .as_str()
                        .is_some_and(|stream| stream.starts_with(&own))
            })
            .map(|record| &record["event"]["call"])
            .collect()
    }

    /// The session turn's answer, where runx's own driver gave one.
    pub fn summary(&self) -> Option<String> {
        self.events.iter().find_map(|record| {
            (record["stream"] == self.run_id.as_str()
                && record["event"]["kind"] == "step"
                && record["event"]["step_id"] == "session")
                .then(|| {
                    record["event"]["output"]["summary"]
                        .as_str()
                        .map(str::to_owned)
                })
                .flatten()
        })
    }

    /// What the run still waits on, but its own session turn: each request's
    /// kind, and an approval's gate type.
    pub fn waits(&self) -> Vec<(String, String)> {
        self.waiting
            .iter()
            .filter(|wait| wait["address"] != "session")
            .map(|wait| {
                (
                    wait["request"]["kind"].as_str().unwrap_or("").to_owned(),
                    wait["request"]["gate"]["type"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned(),
                )
            })
            .collect()
    }

    /// The whole record as text, for finding a word in it.
    pub fn text(&self) -> String {
        serde_json::to_string(&(&self.events, &self.waiting)).unwrap_or_default()
    }
}
