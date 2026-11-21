//! What a run proposes to its loop (§8), checked before it's recorded, and a
//! person's answer to a change or a new loop. A run never changes its loop:
//! only a checked proposal reaches the record, and only a person's accept
//! writes the loop's file.

use chrono::{DateTime, Utc};
use runx_contracts::{Actor, JsonObject, JsonValue};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::file::{Calls, LoopFile, LoopName, digest};
use crate::pass::stamp;
use crate::records::{Action, InboxEvent, Proposal, RecordEvent, Writes};
use crate::{LoopError, Loops};

/// A method's `loop` output, `runx/loop.result.v1`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoopResult {
    #[serde(default = "yes")]
    changed: bool,
    #[serde(default)]
    wake: Option<Wake>,
    /// What the person is told, each on its own, with its own action.
    #[serde(default)]
    notices: Vec<Notice>,
    #[serde(default)]
    done: Option<Why>,
    #[serde(default)]
    change: Option<Change>,
    #[serde(default)]
    new_loop: Option<NewLoop>,
    /// What the run says back to the person's messages its wake took.
    #[serde(default)]
    reply: Option<String>,
    /// Loops of the workspace to wake now: only the conversation's.
    #[serde(default)]
    run: Vec<RunLoop>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunLoop {
    #[serde(rename = "loop")]
    name: String,
    why: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wake {
    at: String,
    why: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Notice {
    text: String,
    #[serde(default)]
    action: Option<Action>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Why {
    why: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(default)]
    brief: Option<String>,
    #[serde(default)]
    inputs: Option<JsonObject>,
    why: String,
    /// Another loop of the workspace, for a change the conversation proposes.
    #[serde(rename = "loop", default)]
    target: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewLoop {
    pub(crate) calls: String,
    pub(crate) name: String,
    pub(crate) brief: String,
    #[serde(default)]
    pub(crate) inputs: JsonObject,
    #[serde(default)]
    pub(crate) on: Vec<JsonValue>,
    pub(crate) why: String,
}

const fn yes() -> bool {
    true
}

/// The `loop` output a run's result holds, a packet's envelope or plain.
fn loop_output(result: &Value) -> Option<&Value> {
    let value = result.get("loop")?;
    Some(match value.get("data") {
        Some(data) if value.get("schema").is_some() => data,
        _ => value,
    })
}

/// Why `result`'s loop output can't be read as `runx/loop.result.v1`, when
/// it can't: a run that answers its loop so has failed as the loop's run,
/// and nothing it says is enacted.
pub(crate) fn unreadable(result: &Value) -> Option<String> {
    let output = loop_output(result)?;
    serde_json::from_value::<LoopResult>(output.clone())
        .err()
        .map(|error| format!("its loop output isn't runx/loop.result.v1: {error}"))
}

/// What a run's result says to its loop: whether it changed anything, each
/// proposal, checked and recorded, and the loops it wakes now, each with the
/// identity its wake takes in that loop's inbox.
pub(crate) struct Checked {
    pub changed: bool,
    pub events: Vec<RecordEvent>,
    pub wakes: Vec<(LoopName, InboxEvent)>,
}

/// The run being checked: its id, the loop it's a run of, and whether its
/// wake took a message from the person.
pub(crate) struct Ran<'a> {
    pub run: &'a str,
    pub loop_name: &'a LoopName,
    pub told: bool,
}

/// Each proposal `ran`'s result holds, checked. `revision` is the revision
/// it ran under, and `file` that revision's file. A run that declares no loop
/// output proposes nothing, and is taken to have changed something.
pub(crate) fn checked(
    loops: &Loops,
    ran: &Ran<'_>,
    revision: &str,
    file: &LoopFile,
    result: &Value,
    now: DateTime<Utc>,
) -> Result<Checked, LoopError> {
    let run = ran.run;
    let Some(output) = loop_output(result) else {
        return Ok(Checked {
            changed: true,
            events: Vec::new(),
            wakes: Vec::new(),
        });
    };
    let proposed =
        |kind: &str, proposal: Proposal, refused: Option<String>| RecordEvent::Proposed {
            run: run.to_owned(),
            revision: revision.to_owned(),
            id: format!("{run}/{kind}"),
            proposal,
            refused,
            at: stamp(now),
        };
    // A run whose output doesn't read was judged failed (`unreadable`), so
    // it proposes nothing.
    let parsed: LoopResult = serde_json::from_value(output.clone()).map_err(|error| {
        LoopError::Invalid(format!(
            "its loop output isn't runx/loop.result.v1: {error}"
        ))
    })?;
    let mut events = Vec::new();
    if let Some(wake) = parsed.wake {
        // The loop's min_interval paces its wakes: one asked for sooner is
        // the soonest it allows. Only one past its horizon is refused.
        let earliest = now + file.policy.min_interval.0;
        let parsed_at = DateTime::parse_from_rfc3339(&wake.at).map(|at| at.with_timezone(&Utc));
        let (at, refused) = match parsed_at {
            Err(_) => {
                let refused = format!("{} isn't a time with its offset", wake.at);
                (wake.at, Some(refused))
            }
            Ok(at) if at > now + file.policy.horizon.0 => (
                wake.at,
                Some(format!(
                    "it's further than the loop's horizon of {}",
                    file.policy.horizon
                )),
            ),
            Ok(at) => (
                at.max(earliest)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                None,
            ),
        };
        events.push(proposed(
            "wake",
            Proposal::Wake { at, why: wake.why },
            refused,
        ));
    }
    for (index, notice) in parsed.notices.into_iter().enumerate() {
        let kind = format!("notice/{index}");
        let refused = match &notice.action {
            Some(action) => check_action(loops, file, action).err(),
            None => None,
        };
        events.push(proposed(
            &kind,
            Proposal::Notice {
                text: notice.text,
                action: notice.action,
            },
            refused,
        ));
    }
    if let Some(change) = parsed.change {
        // A change to another loop is the conversation's, proposed against
        // that loop's file as it's written now.
        let target = change
            .target
            .as_deref()
            .filter(|target| *target != ran.loop_name.as_str());
        let (refused, against) = match target {
            None => (
                check_change(loops, file, &change).err(),
                revision.to_owned(),
            ),
            Some(target) => match other_file(loops, ran.loop_name, target) {
                Ok((other, base)) => (check_change(loops, &other, &change).err(), base),
                Err(why) => (Some(why), revision.to_owned()),
            },
        };
        events.push(RecordEvent::Proposed {
            run: run.to_owned(),
            revision: against,
            id: format!("{run}/change"),
            proposal: Proposal::Change {
                brief: change.brief,
                inputs: change.inputs,
                why: change.why,
                target: target.map(str::to_owned),
            },
            refused,
            at: stamp(now),
        });
    }
    if let Some(new) = parsed.new_loop {
        let refused = check_new_loop(loops, &new)
            .err()
            .map(|error| error.to_string());
        events.push(proposed(
            "new_loop",
            Proposal::NewLoop {
                calls: new.calls,
                name: new.name,
                brief: new.brief,
                inputs: new.inputs,
                on: new.on,
                why: new.why,
            },
            refused,
        ));
    }
    if let Some(text) = parsed.reply {
        let refused = if !ran.told {
            Some("its run took no message from the person to reply to".to_owned())
        } else if text.trim().is_empty() {
            Some("the reply is empty".to_owned())
        } else {
            None
        };
        events.push(proposed("reply", Proposal::Reply { text }, refused));
    }
    let mut wakes = Vec::new();
    for (index, asked) in parsed.run.into_iter().enumerate() {
        let target = check_run(loops, ran.loop_name, &asked.name);
        let refused = target.as_ref().err().cloned();
        if let Ok(target) = target {
            // Its identity is the asking run's, so a settlement told again
            // wakes it once.
            wakes.push((
                target,
                InboxEvent::Manual {
                    identity: format!("run/{run}/{index}"),
                    by: Actor::run(run),
                },
            ));
        }
        events.push(proposed(
            &format!("run/{index}"),
            Proposal::Run {
                name: asked.name,
                why: asked.why,
            },
            refused,
        ));
    }
    if let Some(done) = parsed.done {
        // Stopping only narrows, so it takes effect at once.
        events.push(proposed(
            "done",
            Proposal::Done {
                why: done.why.clone(),
            },
            None,
        ));
        events.push(RecordEvent::Stopped {
            by: Actor::run(run),
            why: done.why,
            at: stamp(now),
        });
    }
    Ok(Checked {
        changed: parsed.changed,
        events,
        wakes,
    })
}

/// Loop `target`'s file as written now and its digest, for a change the
/// workspace's conversation proposes to it: only the conversation proposes
/// one, and only to a loop here whose file validates.
fn other_file(loops: &Loops, from: &LoopName, target: &str) -> Result<(LoopFile, String), String> {
    if from.as_str() != crate::CONVERSATION {
        return Err(
            "only the workspace's conversation proposes a change to another loop".to_owned(),
        );
    }
    let target = LoopName::new(target).map_err(|error| error.to_string())?;
    let path = target.path(loops.cwd());
    let bytes = std::fs::read(&path).map_err(|_| format!("there's no loop named {target} here"))?;
    let file = LoopFile::parse(&bytes)
        .map_err(|error| format!("loop {target}'s file doesn't validate: {error}"))?;
    Ok((file, digest(&bytes)))
}

/// Only the workspace's conversation wakes another loop, and only one that
/// exists here: it can't wake itself, which its next message does.
fn check_run(loops: &Loops, from: &LoopName, target: &str) -> Result<LoopName, String> {
    if from.as_str() != crate::CONVERSATION {
        return Err("only the workspace's conversation wakes another loop".to_owned());
    }
    let target = LoopName::new(target).map_err(|error| error.to_string())?;
    if &target == from {
        return Err("the conversation doesn't wake itself".to_owned());
    }
    let state = loops.state(&target).map_err(|error| error.to_string())?;
    if (!target.path(loops.cwd()).exists() && state.version == 0) || state.removed {
        return Err(format!("there's no loop named {target} here"));
    }
    Ok(target)
}

fn object(inputs: &Map<String, Value>) -> Result<JsonObject, String> {
    match serde_json::from_value(Value::Object(inputs.clone())) {
        Ok(JsonValue::Object(object)) => Ok(object),
        _ => Err("inputs aren't a map".to_owned()),
    }
}

fn value<T: serde::Serialize>(written: &T) -> Result<Value, String> {
    serde_json::to_value(written).map_err(|error| error.to_string())
}

/// A notice's action is a method of the loop's skill, taking the loop's
/// inputs it declares with the action's over them.
fn check_action(loops: &Loops, file: &LoopFile, action: &Action) -> Result<(), String> {
    let calls = Calls {
        skill: file.calls.skill.clone(),
        method: action.method.clone(),
    };
    let skill = loops.skill_path(&calls)?;
    let declared = crate::pass::declared_inputs(&skill, &calls.method)?;
    let mut inputs = object(&file.inputs)?;
    inputs.retain(|key, _| declared.contains(key.as_str()));
    inputs.extend(action.inputs.clone());
    runx_runtime::check_method_inputs(&skill, &calls.method, &inputs)
        .map_err(|why| format!("its action's inputs don't validate: {why}"))
}

/// A change touches only the brief and the inputs, the inputs it gives are
/// what the loop's method takes, and it leaves the loop's file other than
/// it is: one that would write what the file already holds is nothing for
/// the person to decide.
fn check_change(loops: &Loops, file: &LoopFile, change: &Change) -> Result<(), String> {
    if change
        .brief
        .as_deref()
        .is_some_and(|brief| brief.trim().is_empty())
    {
        return Err("its brief is empty".to_owned());
    }
    let same_brief = change
        .brief
        .as_deref()
        .is_none_or(|brief| brief.trim() == file.brief.trim());
    let same_inputs = change.inputs.as_ref().is_none_or(|inputs| {
        serde_json::to_value(inputs).ok() == Some(Value::Object(file.inputs.clone()))
    });
    if same_brief && same_inputs {
        return Err("it changes nothing: the loop's file already has it".to_owned());
    }
    if let Some(inputs) = &change.inputs {
        let skill = loops.skill_path(&file.calls)?;
        runx_runtime::check_method_inputs(&skill, &file.calls.method, inputs)
            .map_err(|why| format!("its inputs don't validate: {why}"))?;
    }
    Ok(())
}

/// A new loop's file validates, names no authority or policy, and takes a
/// name no loop here has.
pub(crate) fn check_new_loop(loops: &Loops, new: &NewLoop) -> Result<(), LoopError> {
    let name = LoopName::new(&new.name).map_err(|error| LoopError::at("/loop", error))?;
    // A loop the person removed leaves its name free; its record carries on.
    let state = loops.state(&name)?;
    if name.path(loops.cwd()).exists() || (state.version > 0 && !state.removed) {
        return Err(LoopError::at(
            "/loop",
            format!("a loop named {name} exists"),
        ));
    }
    let file = LoopFile::parse(&new_loop_bytes(new, None).map_err(LoopError::Invalid)?)?;
    let skill = loops
        .skill_path(&file.calls)
        .map_err(|why| LoopError::at("/calls", why))?;
    runx_runtime::check_method_inputs(
        &skill,
        &file.calls.method,
        &object(&file.inputs).map_err(LoopError::Invalid)?,
    )
    .map_err(|why| LoopError::at("/inputs", format!("its inputs don't validate: {why}")))
}

pub(crate) fn new_loop_bytes(new: &NewLoop, authority: Option<&str>) -> Result<Vec<u8>, String> {
    let mut written = Map::new();
    written.insert("calls".to_owned(), Value::String(new.calls.clone()));
    written.insert("brief".to_owned(), Value::String(new.brief.clone()));
    if !new.inputs.is_empty() {
        written.insert("inputs".to_owned(), value(&new.inputs)?);
    }
    if !new.on.is_empty() {
        written.insert("on".to_owned(), value(&new.on)?);
    }
    if let Some(authority) = authority {
        written.insert("authority".to_owned(), Value::String(authority.to_owned()));
    }
    runx_parser::write_yaml_document(&Value::Object(written))
        .map(String::into_bytes)
        .map_err(|error| error.to_string())
}

impl Loops {
    /// A person accepts proposal `id` of loop `name`. A change writes the
    /// loop's file as its next revision; a new loop writes its file, under
    /// the `authority` the person chooses, never started.
    pub fn accept(
        &self,
        name: &LoopName,
        id: &str,
        by: &Actor,
        authority: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let state = self.read(name)?;
        let pending =
            state.proposals.get(id).cloned().ok_or_else(|| {
                LoopError::Refused(format!("loop {name} has no open proposal {id}"))
            })?;
        // A change was proposed against the revision its run ran under. One
        // taken since, an accepted change or the person's own edit, would be
        // undone by it, so it can only be declined.
        if state.outdated(&pending)
            && !matches!(
                &pending.proposal,
                Proposal::Change {
                    target: Some(_),
                    ..
                }
            )
        {
            return Err(LoopError::Refused(format!(
                "proposal {id} was made against a revision loop {name} no longer runs, and accepting it would undo what changed since: decline it (`runx loop decline {name} {id}`), and the loop's next run proposes against it as it is"
            )));
        }
        // The answer is committed first, with the file it writes; the file is
        // written after, and a pass writes any the process stopped before.
        let (writes, revision) = match pending.proposal {
            Proposal::Change {
                brief,
                inputs,
                target,
                ..
            } => {
                // Another loop's, from the conversation, writes that loop's
                // file, which takes the revision in at its next pass.
                let other = target.as_deref().map(LoopName::new).transpose()?;
                let path = other.as_ref().unwrap_or(name).path(self.cwd());
                let bytes = std::fs::read_to_string(&path)
                    .map_err(|error| LoopError::io(format!("reading {}", path.display()), error))?;
                let base = digest(bytes.as_bytes());
                // The file as written is the revision it was proposed against;
                // one edited since and not yet taken in isn't.
                if pending.revision != base {
                    let changed = other.as_ref().unwrap_or(name);
                    return Err(LoopError::Refused(format!(
                        "loop {changed}'s file changed since proposal {id} was made: decline it (`runx loop decline {name} {id}`), and its next run proposes against the file as it is"
                    )));
                }
                let mut written: Value = runx_parser::parse_yaml_document(&bytes)
                    .map_err(|error| LoopError::Invalid(format!("the loop file: {error}")))?;
                let Some(map) = written.as_object_mut() else {
                    return Err(LoopError::Invalid("the loop file isn't a map".to_owned()));
                };
                if let Some(brief) = brief {
                    map.insert("brief".to_owned(), Value::String(brief));
                }
                if let Some(inputs) = inputs {
                    map.insert(
                        "inputs".to_owned(),
                        value(&inputs).map_err(LoopError::Invalid)?,
                    );
                }
                let next = runx_parser::write_yaml_document(&written)
                    .map_err(|error| LoopError::Invalid(error.to_string()))?;
                LoopFile::parse(next.as_bytes())?;
                let revision = RecordEvent::Revision {
                    digest: digest(next.as_bytes()),
                    bytes: next.clone(),
                    at: stamp(now),
                };
                (
                    Writes {
                        target: other.as_ref().map(|other| other.as_str().to_owned()),
                        bytes: next,
                        base: Some(base),
                    },
                    other.is_none().then_some(revision),
                )
            }
            Proposal::NewLoop {
                calls,
                name: new_name,
                brief,
                inputs,
                on,
                why,
            } => {
                let new = NewLoop {
                    calls,
                    name: new_name,
                    brief,
                    inputs,
                    on,
                    why,
                };
                check_new_loop(self, &new)?;
                LoopName::new(&new.name)?;
                let bytes =
                    String::from_utf8(new_loop_bytes(&new, authority).map_err(LoopError::Invalid)?)
                        .map_err(|error| {
                            LoopError::Invalid(format!("the new loop's file: {error}"))
                        })?;
                (
                    Writes {
                        target: Some(new.name),
                        bytes,
                        base: None,
                    },
                    None,
                )
            }
            _ => {
                return Err(LoopError::Refused(format!("proposal {id} takes no answer")));
            }
        };
        let mut record = vec![RecordEvent::Answered {
            id: id.to_owned(),
            accepted: true,
            by: by.clone(),
            words: None,
            writes: Some(writes),
            at: stamp(now),
        }];
        record.extend(revision);
        self.commit(name, &state, &record, None)?;
        self.write_accepted(name, now)
    }

    /// Write each file an accepted proposal writes that isn't on disk yet,
    /// only over the file it was accepted against, or where a new loop's
    /// isn't, and mark each written. A file the person edited since stands.
    pub(crate) fn write_accepted(
        &self,
        name: &LoopName,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let state = self.read(name)?;
        if state.unwritten.is_empty() {
            return Ok(());
        }
        let mut record = Vec::new();
        for writes in &state.unwritten {
            let target = match &writes.target {
                Some(other) => LoopName::new(other)?,
                None => name.clone(),
            };
            let path = target.path(self.cwd());
            let current = match std::fs::read(&path) {
                Ok(bytes) => Some(digest(&bytes)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(LoopError::io(format!("reading {}", path.display()), error));
                }
            };
            let over = match &writes.base {
                Some(base) => current.as_deref() == Some(base.as_str()),
                None => current.is_none(),
            };
            if over {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| LoopError::io("making loops/", error))?;
                }
                // Whole or not at all: bytes a crash left part-written would
                // read as the person's own edit and stand in the proposal's place.
                runx_runtime::durable::replace_file(&path, writes.bytes.as_bytes())
                    .map_err(|error| LoopError::io(format!("writing {}", path.display()), error))?;
            }
            record.push(RecordEvent::Written {
                target: writes.target.clone(),
                at: stamp(now),
            });
        }
        self.commit(name, &state, &record, None)?;
        Ok(())
    }

    /// A person declines proposal `id` of loop `name`, in their words, which
    /// the record keeps.
    pub fn decline(
        &self,
        name: &LoopName,
        id: &str,
        by: &Actor,
        words: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let state = self.read(name)?;
        if !state.proposals.contains_key(id) {
            return Err(LoopError::Refused(format!(
                "loop {name} has no open proposal {id}"
            )));
        }
        self.commit(
            name,
            &state,
            &[RecordEvent::Answered {
                id: id.to_owned(),
                accepted: false,
                by: by.clone(),
                words: words.map(str::to_owned),
                writes: None,
                at: stamp(now),
            }],
            None,
        )?;
        Ok(())
    }
}
