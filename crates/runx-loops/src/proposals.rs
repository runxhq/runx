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
use crate::records::{Action, Proposal, RecordEvent, Writes};
use crate::state::LoopState;
use crate::store::Decision;
use crate::{Edit, LoopError, Loops};

/// What a proposal without its reason is refused with: the field, and what
/// goes in it.
pub const GIVE_WHY: &str = "give why too: a sentence, in the person's terms, of why you propose it, which they read as they answer it";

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
    /// What the run says back to the person's messages its wake took.
    #[serde(default)]
    reply: Option<String>,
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

/// A change to a loop's brief or inputs, as a run asks it.
struct Change<'a> {
    brief: Option<&'a str>,
    inputs: Option<&'a JsonObject>,
}

/// A new loop, as a person or a run makes it and its file is written.
#[derive(Clone, Debug, PartialEq)]
pub struct NewLoop {
    pub calls: String,
    pub name: String,
    pub brief: String,
    pub inputs: JsonObject,
    pub on: Vec<JsonValue>,
    pub why: String,
    /// The skill whose loop it starts as, when it names one.
    pub from: Option<String>,
    /// What that loop's file writes besides the above: its goal, end,
    /// commands, memory and policy.
    pub template: JsonObject,
}

/// What `loop.new` asks for: a loop named `name`, starting as the loop skill
/// `from` ships when it names one, with the `calls`, `brief`, `inputs` and
/// `on` it gives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AskedLoop {
    pub name: String,
    pub from: Option<String>,
    pub calls: Option<String>,
    pub brief: Option<String>,
    pub inputs: JsonObject,
    pub on: Option<Vec<JsonValue>>,
    /// The person's memory its runs read and keep, as a loop's file writes
    /// it, in place of the memory a skill's loop ships with: where its runs
    /// work, said once, as the loop is made.
    pub memory: Option<JsonObject>,
    pub why: String,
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

/// What a run's result says to its loop: whether it changed anything, and
/// each proposal, checked and recorded.
pub(crate) struct Checked {
    pub changed: bool,
    pub events: Vec<RecordEvent>,
}

impl Checked {
    /// Keep the run's reply and its historical proposals, without letting
    /// another lifetime of the same loop act on them.
    pub(crate) fn retired(&self) -> impl Iterator<Item = RecordEvent> + '_ {
        self.events.iter().cloned().map(|mut event| {
            if let RecordEvent::Proposed {
                proposal, refused, ..
            } = &mut event
                && !matches!(proposal, Proposal::Reply { .. })
                && refused.is_none()
            {
                *refused = Some("the loop that requested this was removed".to_owned());
            }
            event
        })
    }
}

/// The run being checked: its id, and whether its wake took a message from
/// the person.
pub(crate) struct Ran<'a> {
    pub run: &'a str,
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
        let end = file.end()?;
        let parsed_at = DateTime::parse_from_rfc3339(&wake.at).map(|at| at.with_timezone(&Utc));
        let (at, refused) = match parsed_at {
            Err(_) => {
                let refused = format!("{} isn't a time with its offset", wake.at);
                (wake.at, Some(refused))
            }
            // A loop whose job is over wakes no more (§20).
            Ok(at) if end.is_some_and(|end| at.max(earliest) >= end) => (
                wake.at,
                Some(format!(
                    "the loop ends first, at {}",
                    file.ends
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default()
                )),
            ),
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
    if let Some(done) = parsed.done {
        // A run says what it found; whether the loop's job is over is the
        // person's (§20). Its loop pauses on it, asking them.
        let refused = done.why.trim().is_empty().then(|| GIVE_WHY.to_owned());
        events.push(proposed("done", Proposal::Done { why: done.why }, refused));
    }
    Ok(Checked {
        changed: parsed.changed,
        events,
    })
}

/// Loop `target`'s file as written now and its digest: a change to it is
/// proposed against that file, and only to a loop here whose file validates.
fn written_file(loops: &Loops, target: &LoopName) -> Result<(LoopFile, String), LoopError> {
    let path = target.path(loops.cwd());
    let bytes = std::fs::read(&path)
        .map_err(|_| LoopError::at("/loop", format!("there's no loop named {target} here")))?;
    let file = LoopFile::parse(&bytes).map_err(|error| {
        LoopError::at(
            "/loop",
            format!("loop {target}'s file doesn't validate: {error}"),
        )
    })?;
    Ok((file, digest(&bytes)))
}

/// Whether loop `state` is running on the file whose digest is `written`, so
/// a start of it starts nothing.
fn running_on(state: &crate::LoopState, written: &str) -> bool {
    state.status == crate::state::Status::Running
        && state.active.as_deref() == Some(written)
        && state.pending.is_none()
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
    runx_runtime::check_method_launch(
        &skill,
        &calls.method,
        runx_contracts::views::SkillLaunch::LoopAction,
    )?;
    let declared = crate::pass::declared_inputs(&skill, &calls.method)?;
    let mut inputs = object(&file.inputs)?;
    inputs.retain(|key, _| declared.contains(key.as_str()));
    inputs.extend(action.inputs.clone());
    runx_runtime::check_method_inputs(&skill, &calls.method, &inputs)
        .map_err(|why| format!("its action's inputs don't validate: {why}"))
}

/// A change's brief says something, and the inputs it gives, written into the
/// loop's own, are what the loop's method takes.
fn check_change(loops: &Loops, file: &LoopFile, change: &Change<'_>) -> Result<(), String> {
    if change.brief.is_some_and(|brief| brief.trim().is_empty()) {
        return Err("its brief is empty".to_owned());
    }
    if let Some(inputs) = change.inputs {
        let skill = loops.skill_path(&file.calls)?;
        // A field of the edit itself, given among the method's inputs that
        // don't declare it, goes beside them.
        let declared = crate::pass::declared_inputs(&skill, &file.calls.method)?;
        let edit = runx_contracts::control::Kind::LoopEdit.arguments();
        if let Some(field) = inputs.keys().find(|field| {
            !declared.contains(field.as_str())
                && edit.pointer(&format!("/properties/{field}")).is_some()
        }) {
            return Err(format!(
                "{field} is the edit's own field, not one of {}'s inputs: give it beside inputs",
                file.calls.method
            ));
        }
        // The inputs it gives are written into the loop's own: those are
        // what the method takes.
        let merged = crate::edits::merged_inputs(file.inputs.clone(), inputs)
            .map_err(|error| error.to_string())?;
        let merged = serde_json::from_value::<JsonObject>(Value::Object(merged))
            .map_err(|_| "its inputs aren't a map".to_owned())?;
        runx_runtime::check_method_inputs(&skill, &file.calls.method, &merged)
            .map_err(|why| format!("its inputs don't validate: {why}"))?;
    }
    Ok(())
}

/// A new loop's file validates, names no authority or policy, and takes a
/// name no loop here has.
pub(crate) fn check_new_loop(
    loops: &Loops,
    new: &mut NewLoop,
    use_profile: bool,
) -> Result<crate::LoopState, LoopError> {
    let name = LoopName::new(&new.name).map_err(|error| LoopError::at("/loop", error))?;
    // A loop the person removed leaves its name free; its record carries on.
    let state = loops.file_state(&name)?;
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
    runx_runtime::check_method_launch(
        &skill,
        &file.calls.method,
        runx_contracts::views::SkillLaunch::Loop,
    )
    .map_err(|why| LoopError::at("/calls", why))?;
    let paths =
        use_profile.then(|| runx_runtime::paths::RunxPaths::resolve(&loops.env, loops.cwd()));
    new.inputs = runx_runtime::setup_method_inputs(
        &skill,
        &file.calls.method,
        &object(&file.inputs).map_err(LoopError::Invalid)?,
        paths.as_ref(),
    )
    .map_err(input_refusal)?;
    Ok(state)
}

pub(crate) fn input_refusal(error: runx_runtime::RuntimeError) -> LoopError {
    match error {
        runx_runtime::RuntimeError::InputContract { path, message, .. } if path != "/" => {
            LoopError::at(format!("/inputs{path}"), message)
        }
        _ => LoopError::at("/inputs", error),
    }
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
    for (key, value) in &new.template {
        if !matches!(
            key.as_str(),
            "calls" | "brief" | "inputs" | "on" | "authority"
        ) {
            written.insert(key.clone(), self::value(value)?);
        }
    }
    if let Some(authority) = authority {
        written.insert("authority".to_owned(), Value::String(authority.to_owned()));
    }
    runx_parser::write_yaml_document(&Value::Object(written))
        .map(String::into_bytes)
        .map_err(|error| error.to_string())
}

impl Loops {
    /// The loop here run `run` is a wake or a person's run of, and the
    /// revision of its file it runs under; none for a run no loop here holds.
    /// A loop's record names each run it starts, which is the one place that
    /// says so: a run's own record knows no loop.
    ///
    /// # Errors
    ///
    /// Returns why a loop's record couldn't be read.
    pub fn loop_of(&self, run: &str) -> Result<Option<(LoopName, String)>, LoopError> {
        self.moment(|read| {
            for name in self.recorded_names(read)? {
                let state = self.state(read, &name)?;
                let revision = state
                    .open_wakes()
                    .filter(|live| live.run == run)
                    .map(|live| live.revision.clone())
                    .chain(
                        state
                            .people
                            .values()
                            .filter(|person| person.run == run)
                            .map(|person| person.revision.clone()),
                    )
                    .chain(
                        state
                            .goal
                            .checking
                            .iter()
                            .filter(|check| check.run == run)
                            .map(|check| check.revision.clone()),
                    )
                    .next();
                if let Some(revision) = revision {
                    return Ok(Some((name, revision)));
                }
            }
            Ok(None)
        })
    }

    /// Whether `pending`, a proposal of the loop `state` is, was made against
    /// a file that's no longer what it changes: a change, start or removal of
    /// another loop against that loop's file as written now, any other
    /// against the revision its own loop runs. A start of a loop that runs on
    /// that file since has nothing left to start.
    ///
    /// # Errors
    ///
    /// Returns why the other loop's file couldn't be read.
    pub fn outdated(
        &self,
        state: &crate::LoopState,
        pending: &crate::state::Pending,
    ) -> Result<bool, LoopError> {
        self.moment(|read| {
            if matches!(pending.proposal, Proposal::Change { target: None, .. }) {
                for name in self.recorded_names(read)? {
                    let current = self.state(read, &name)?;
                    if current.proposals.get(&pending.id) == Some(pending) {
                        return self.outdated_at(read, Some(&name), &current, pending);
                    }
                }
                return Ok(true);
            }
            self.outdated_at(read, None, state, pending)
        })
    }

    /// A view must retain a pending proposal even when its target cannot
    /// be checked. Acceptance still calls outdated_at and requires a read.
    pub(crate) fn proposal_status(
        &self,
        read: &runx_runtime::Read<'_>,
        source: &LoopName,
        state: &crate::LoopState,
        pending: &crate::state::Pending,
    ) -> Result<(bool, Option<LoopError>), LoopError> {
        match self.outdated_at(read, Some(source), state, pending) {
            Ok(outdated) => Ok((outdated, None)),
            Err(error @ LoopError::Io { .. }) => Ok((true, Some(error))),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn outdated_at(
        &self,
        read: &runx_runtime::Read<'_>,
        source: Option<&LoopName>,
        state: &crate::LoopState,
        pending: &crate::state::Pending,
    ) -> Result<bool, LoopError> {
        let (target, starts) = match &pending.proposal {
            Proposal::Change { target: None, .. } => {
                let Some(name) = source else {
                    return Ok(true);
                };
                if state.outdated(pending) {
                    return Ok(true);
                }
                (name.as_str(), false)
            }
            Proposal::Change {
                target: Some(target),
                ..
            }
            | Proposal::Remove { target, .. } => (target.as_str(), false),
            Proposal::Start { target, .. } => (target.as_str(), true),
            _ => return Ok(state.outdated(pending)),
        };
        let target = LoopName::new(target)?;
        let state = self.state(read, &target)?;
        if state.removing() {
            return Ok(true);
        }
        let path = target.path(self.cwd());
        match std::fs::read(&path) {
            Ok(bytes) => {
                let base = digest(&bytes);
                if matches!(pending.proposal, Proposal::Change { target: None, .. }) {
                    return Ok(base != pending.revision);
                }
                Ok(state.revision_token(&base) != pending.revision
                    || (starts && running_on(&state, &base)))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(LoopError::io(format!("reading {}", path.display()), error)),
        }
    }

    /// Whether loop `from`, under its revision `revision`, lets its runs
    /// write loop `target`'s file outright, as its `commands.write` names it.
    ///
    /// # Errors
    ///
    /// Returns why loop `from`'s file at that revision can't be read.
    pub fn writes(
        &self,
        from: &LoopName,
        revision: &str,
        target: &LoopName,
    ) -> Result<bool, LoopError> {
        let state = self.state_now(from)?;
        let (bytes, _) = state.revisions.get(revision).ok_or_else(|| {
            LoopError::Runtime(format!(
                "loop {from}'s record holds no revision {revision} its run runs under"
            ))
        })?;
        Ok(LoopFile::parse(bytes.as_bytes())?.commands.writes(target))
    }

    /// Run `run` of loop `from`'s change to loop `target`'s file, given as a
    /// command: a proposal of `from`, against `target`'s file as it was read
    /// at `revision`, which the person accepts or declines. It holds what the
    /// file would write that it doesn't now, written as the person's own edit
    /// writes it ([`Loops::next_file`]). A change that wouldn't validate, or
    /// changes nothing, is refused. Its id.
    ///
    /// # Errors
    ///
    /// Returns why the change can't be proposed, and the argument it's
    /// about.
    pub fn propose_change(
        &self,
        (from, run): (&LoopName, &str),
        target: &LoopName,
        revision: &str,
        edit: &Edit<'_>,
        why: &str,
        now: DateTime<Utc>,
    ) -> Result<String, LoopError> {
        let _change = self.lock_files(from, target)?;
        let state = self.file_state(target)?;
        let (file, base) = written_file(self, target)?;
        let token = state.revision_token(&base);
        if token != revision {
            return Err(LoopError::at(
                "/revision",
                format!("loop {target}'s file changed since it was read: read its view again"),
            ));
        }
        if why.trim().is_empty() {
            return Err(LoopError::at("/why", GIVE_WHY));
        }
        check_change(
            self,
            &file,
            &Change {
                brief: edit.brief,
                inputs: edit.inputs.as_ref(),
            },
        )
        .map_err(LoopError::Refused)?;
        // The file as written, held to the revision it was read at.
        let now_written = self
            .read_written_file(target)?
            .filter(|written| written.revision == base)
            .ok_or_else(|| {
                LoopError::at(
                    "/revision",
                    format!("loop {target}'s file changed since it was read: read its view again"),
                )
            })?
            .document;
        let (next, _) = self.next_file(now_written.clone(), edit)?;
        let next = runx_parser::parse_yaml_document(&next)
            .map_err(|error| LoopError::Invalid(format!("the loop file: {error}")))?;
        if same(Some(&now_written), Some(&next)) {
            return Err(LoopError::Refused(
                "it changes nothing: the loop's file already has it".to_owned(),
            ));
        }
        let changes = |at: &str| !same(now_written.pointer(at), next.pointer(at));
        let goal = edit.goal.as_ref().filter(|_| changes("/goal")).map(|goal| {
            goal.as_ref()
                .and_then(|goal| serde_json::from_value(Value::Object(goal.clone())).ok())
                .unwrap_or_default()
        });
        // One change to a loop for each run: a second the run gives replaces
        // its first, the latest being what it asks.
        let id = crate::pass::fresh("change")?;
        self.submit_proposal(
            from,
            run,
            vec![RecordEvent::Proposed {
                run: run.to_owned(),
                revision: if from == target { base } else { token },
                id: id.clone(),
                proposal: Proposal::Change {
                    brief: edit.brief.filter(|_| changes("/brief")).map(str::to_owned),
                    inputs: edit.inputs.clone().filter(|_| changes("/inputs")),
                    on: edit.on.clone().filter(|_| changes("/on")).map(|on| {
                        on.into_iter()
                            .map(runx_contracts::loops::WakeText)
                            .collect()
                    }),
                    authority: edit
                        .authority
                        .filter(|_| changes("/authority"))
                        .map(str::to_owned),
                    per_day_usd: edit
                        .per_day_usd
                        .filter(|_| changes("/policy/spend/per_day_usd")),
                    goal,
                    ends: edit
                        .ends
                        .filter(|_| changes("/ends"))
                        .map(|ends| ends.unwrap_or_default().to_owned()),
                    why: why.to_owned(),
                    target: (target != from).then(|| target.as_str().to_owned()),
                },
                refused: None,
                at: stamp(now),
            }],
        )?;
        Ok(id)
    }

    /// The new loop `asked` asks for. Starting as skill `from`'s own loop,
    /// it's that loop's file, its methods named as `from`, with the brief,
    /// inputs and wakes asked for in place of its own, each input on its
    /// own; otherwise it's the method it calls, its brief and its wakes,
    /// each needed.
    ///
    /// # Errors
    ///
    /// Returns why it can't be made, at the field it's about.
    pub fn asked_loop(&self, asked: AskedLoop) -> Result<NewLoop, LoopError> {
        let AskedLoop {
            name,
            from,
            calls,
            brief,
            inputs,
            on,
            memory,
            why,
        } = asked;
        // Where its runs work in memory, as the loop's file writes it.
        let with_memory = |mut template: JsonObject| {
            if let Some(memory) = &memory {
                template.insert("memory".to_owned(), JsonValue::Object(memory.clone()));
            }
            template
        };
        let Some(from) = from else {
            let needed = |field: &str, says: &str| {
                LoopError::at(
                    field,
                    format!("{says}, unless it starts as a skill's own loop, with from"),
                )
            };
            return Ok(NewLoop {
                calls: calls
                    .ok_or_else(|| needed("/calls", "a new loop names the method it calls"))?,
                brief: brief.ok_or_else(|| needed("/brief", "a new loop says what it's for"))?,
                on: on.ok_or_else(|| needed("/on", "a new loop says what wakes it"))?,
                name,
                inputs,
                why,
                from: None,
                template: with_memory(JsonObject::new()),
            });
        };
        let skill = self
            .skill_path(&Calls {
                skill: from.clone(),
                method: String::new(),
            })
            .map_err(|why| LoopError::at("/from", why))?;
        let loaded = runx_runtime::load_validated_skill_package(&skill)
            .map_err(|error| LoopError::at("/from", error))?;
        let shipped = runx_runtime::shipped_loop(&loaded.package, &from)
            .map_err(|error| LoopError::at("/from", format!("{from}: {error}")))?
            .ok_or_else(|| LoopError::at("/from", format!("{from} ships no loop")))?;
        let mut template: JsonObject = serde_json::from_value(Value::Object(shipped.document))
            .map_err(|error| LoopError::Invalid(error.to_string()))?;
        let text = |value: Option<JsonValue>| match value {
            Some(JsonValue::String(text)) => Some(text),
            _ => None,
        };
        let shipped_calls = text(template.shift_remove("calls")).unwrap_or_default();
        if let Some(calls) = calls
            && calls != shipped_calls
        {
            return Err(LoopError::at(
                "/calls",
                format!("{from}'s loop calls {shipped_calls}: leave calls out to start as it"),
            ));
        }
        let shipped_brief = text(template.shift_remove("brief"));
        let mut merged = match template.shift_remove("inputs") {
            Some(JsonValue::Object(inputs)) => inputs,
            _ => JsonObject::new(),
        };
        merged.extend(inputs);
        let shipped_on = match template.shift_remove("on") {
            Some(JsonValue::Array(on)) => on,
            _ => Vec::new(),
        };
        Ok(NewLoop {
            calls: shipped_calls,
            name,
            brief: brief.or(shipped_brief).unwrap_or_default(),
            inputs: merged,
            on: on.unwrap_or(shipped_on),
            why,
            from: Some(from),
            template: with_memory(template),
        })
    }

    /// Run `run` of loop `from`, under its revision `revision`, proposing a
    /// new loop as a command: a proposal of `from`, which the person accepts,
    /// choosing its authority, or declines. Its id. One whose file wouldn't
    /// validate, or whose name a loop here has, is refused.
    ///
    /// # Errors
    ///
    /// Returns why the loop can't be proposed, and the argument it's about.
    pub fn propose_new_loop(
        &self,
        (from, run, revision): (&LoopName, &str, &str),
        mut new: NewLoop,
        now: DateTime<Utc>,
    ) -> Result<String, LoopError> {
        if new.why.trim().is_empty() {
            return Err(LoopError::at("/why", GIVE_WHY));
        }
        let _change = self.lock_files(from, &LoopName::new(&new.name)?)?;
        check_new_loop(self, &mut new, true)?;
        let id = crate::pass::fresh("new_loop")?;
        self.submit_proposal(
            from,
            run,
            vec![RecordEvent::Proposed {
                run: run.to_owned(),
                revision: revision.to_owned(),
                id: id.clone(),
                proposal: Proposal::NewLoop {
                    calls: new.calls,
                    name: new.name,
                    brief: new.brief,
                    inputs: new.inputs,
                    on: new.on,
                    why: new.why,
                    from: new.from,
                    template: new.template,
                },
                refused: None,
                at: stamp(now),
            }],
        )?;
        Ok(id)
    }

    /// Run `run` of loop `from` asking to start loop `target` again or to
    /// remove it, as a command: a proposal of
    /// `from` against `target`'s file as written now, which the person
    /// accepts or declines. Its id. A run asks this of another loop only,
    /// one whose file was `expected` when it's given; a start, only of a
    /// loop that isn't running on that file.
    ///
    /// # Errors
    ///
    /// Returns why it can't be proposed, and the argument it's about.
    pub fn propose_start_or_removal(
        &self,
        (from, run): (&LoopName, &str),
        target: &LoopName,
        expected: Option<&str>,
        (removes, why): (bool, &str),
        now: DateTime<Utc>,
    ) -> Result<String, LoopError> {
        if target == from {
            return Err(LoopError::at(
                "/loop",
                format!("{target} is the run's own loop: a run doesn't start or remove itself"),
            ));
        }
        let _change = self.lock_files(from, target)?;
        let state = self.file_state(target)?;
        let (_, base) = written_file(self, target)?;
        if expected.is_some_and(|expected| expected != state.revision_token(&base)) {
            return Err(LoopError::at(
                "/expected_revision",
                format!("loop {target}'s file changed since it was read: read its view again"),
            ));
        }
        if why.trim().is_empty() {
            return Err(LoopError::at("/why", GIVE_WHY));
        }
        if !removes && running_on(&state, &base) {
            return Err(LoopError::at(
                "/loop",
                format!(
                    "{target} is running already, on its file as written: it has nothing to start"
                ),
            ));
        }
        let (kind, proposal) = if removes {
            (
                "remove",
                Proposal::Remove {
                    target: target.as_str().to_owned(),
                    why: why.to_owned(),
                },
            )
        } else {
            (
                "start",
                Proposal::Start {
                    target: target.as_str().to_owned(),
                    why: why.to_owned(),
                },
            )
        };
        let id = crate::pass::fresh(kind)?;
        self.submit_proposal(
            from,
            run,
            vec![RecordEvent::Proposed {
                run: run.to_owned(),
                // Against the file it starts or removes, as a change to
                // another loop is.
                revision: state.revision_token(&base),
                id: id.clone(),
                proposal,
                refused: None,
                at: stamp(now),
            }],
        )?;
        Ok(id)
    }

    fn submit_proposal(
        &self,
        from: &LoopName,
        run: &str,
        facts: Vec<RecordEvent>,
    ) -> Result<(), LoopError> {
        self.decide_now(from, |state| {
            if !state.owns_proposal(run) {
                return Err(LoopError::Moved(from.to_string()));
            }
            Ok(Decision::commit(facts.clone(), ()))
        })
        .map(drop)
    }

    // The destination lock serializes new decisions. The durable answer
    // protects the same base across a crash, even in a different proposer.
    pub(crate) fn ensure_unclaimed_file(&self, target: &LoopName) -> Result<(), LoopError> {
        self.moment(|read| {
            for source in self.recorded_names(read)? {
                let state = self.state(read, &source)?;
                if state.unwritten.iter().any(|write| {
                    write.target.as_deref().unwrap_or(source.as_str()) == target.as_str()
                }) {
                    return Err(LoopError::Refused(format!(
                        "loop {target} has an accepted edit awaiting publication by {source}"
                    )));
                }
            }
            Ok(())
        })
    }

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
        let selected =
            self.state_now(name)?.proposals.remove(id).ok_or_else(|| {
                LoopError::Refused(format!("loop {name} has no open proposal {id}"))
            })?;
        let target = match &selected.proposal {
            Proposal::Change {
                target: Some(target),
                ..
            }
            | Proposal::Start { target, .. }
            | Proposal::Remove { target, .. }
            | Proposal::NewLoop { name: target, .. } => LoopName::new(target)?,
            _ => name.clone(),
        };
        // Keep the selected answer exclusive through the action, including
        // the gap between a durable acceptance and writing the file.
        let _locks = self.lock_files(name, &target)?;
        let (mut state, accepted) = self.decide_now(name, |state| {
            if state.proposals.get(id) != Some(&selected) {
                return Err(LoopError::Moved(name.to_string()));
            }
            let pending = selected.clone();
            if matches!(pending.proposal,Proposal::Change{..}|Proposal::NewLoop{..}) {
                self.ensure_unclaimed_file(&target)?;
            }
            // A change was proposed against its loop's file as it was then.
            // One taken since, an accepted change or the person's own edit,
            // would be undone by it, so it can only be declined.
            if self.moment(|read|self.outdated_at(read,Some(name),state,&pending))? {
                return Err(LoopError::Refused(match &pending.proposal {
                    Proposal::Start { target, .. } => format!(
                        "proposal {id} no longer stands: loop {target}'s file changed since it was made, or it runs already: decline it (`runx loop decline {name} {id}`)"
                    ),
                    Proposal::Change {
                        target: Some(target),
                        ..
                    }
                    | Proposal::Remove { target, .. } => format!(
                        "proposal {id} was made against loop {target}'s file as it no longer is, and accepting it would undo what changed since: decline it (`runx loop decline {name} {id}`), and propose again against the file as it is"
                    ),
                    _ => format!(
                        "proposal {id} was made against a revision loop {name} no longer runs, and accepting it would undo what changed since: decline it (`runx loop decline {name} {id}`), and the loop's next run proposes against it as it is"
                    ),
                }));
            }
            let answered = |writes: Option<Writes>| RecordEvent::Answered {
                id: id.to_owned(),
                accepted: true,
                by: by.clone(),
                words: None,
                changes: false,
                writes,
                at: stamp(now),
            };
            // The answer is committed first, with the file it writes; the
            // file is written after, and a pass writes any the process
            // stopped before.
            match pending.proposal {
                Proposal::Change {
                    brief,
                    inputs,
                    on,
                    authority,
                    per_day_usd,
                    goal,
                    ends,
                    target,
                    ..
                } => {
                    // Another loop's, from the conversation, writes that
                    // loop's file, which takes the revision in at its next
                    // pass.
                    let other = target.as_deref().map(LoopName::new).transpose()?;
                    let path = other.as_ref().unwrap_or(name).path(self.cwd());
                    let bytes = std::fs::read_to_string(&path).map_err(|error| {
                        LoopError::io(format!("reading {}", path.display()), error)
                    })?;
                    let base = digest(bytes.as_bytes());
                    // The file as written is the revision it was proposed
                    // against; one edited since and not yet taken in isn't.
                    let reviewed = match &other {
                        Some(target) => self.state_now(target)?.revision_token(&base),
                        None => base.clone(),
                    };
                    if pending.revision != reviewed {
                        let changed = other.as_ref().unwrap_or(name);
                        return Err(LoopError::Refused(format!(
                            "loop {changed}'s file changed since proposal {id} was made: decline it (`runx loop decline {name} {id}`), and its next run proposes against the file as it is"
                        )));
                    }
                    let written: Value = runx_parser::parse_yaml_document(&bytes)
                        .map_err(|error| LoopError::Invalid(format!("the loop file: {error}")))?;
                    let goal = goal.map(|goal| {
                        serde_json::to_value(goal)
                            .ok()
                            .and_then(|goal| goal.as_object().cloned())
                            .filter(|goal| !goal.is_empty())
                    });
                    let (next, _) = self.next_file(
                        written,
                        &Edit {
                            brief: brief.as_deref(),
                            inputs,
                            on: on.map(|on| on.into_iter().map(|wake| wake.0).collect()),
                            authority: authority.as_deref(),
                            per_day_usd,
                            goal,
                            ends: ends
                                .as_deref()
                                .map(|ends| Some(ends).filter(|ends| !ends.is_empty())),
                        },
                    )?;
                    let revision = RecordEvent::Revision {
                        digest: digest(next.as_bytes()),
                        bytes: next.clone(),
                        at: stamp(now),
                    };
                    let mut record = vec![answered(Some(Writes {
                        target: other.as_ref().map(|other| other.as_str().to_owned()),
                        bytes: Some(next),
                        base: Some(base),
                    }))];
                    record.extend(other.is_none().then_some(revision));
                    Ok(Decision::commit(record, Accepted::Writes))
                }
                Proposal::NewLoop {
                    calls,
                    name: new_name,
                    brief,
                    inputs,
                    on,
                    why,
                    from,
                    template,
                } => {
                    let mut new = NewLoop {
                        calls,
                        name: new_name,
                        brief,
                        inputs,
                        on,
                        why,
                        from,
                        template,
                    };
                    check_new_loop(self, &mut new, false)?;
                    LoopName::new(&new.name)?;
                    let bytes = String::from_utf8(
                        new_loop_bytes(&new, authority).map_err(LoopError::Invalid)?,
                    )
                    .map_err(|error| LoopError::Invalid(format!("the new loop's file: {error}")))?;
                    Ok(Decision::commit(
                        vec![answered(Some(Writes {
                            target: Some(new.name),
                            bytes: Some(bytes),
                            base: None,
                        }))],
                        Accepted::Writes,
                    ))
                }
                // A start or removal commits the answer on this record
                // together with the action on the other loop's record.
                Proposal::Start { target, .. } => Ok(Decision::answer(Accepted::On {
                    target,
                    revision: pending.revision,
                    removes: false,
                })),
                Proposal::Remove { target, .. } => Ok(Decision::answer(Accepted::On {
                    target,
                    revision: pending.revision,
                    removes: true,
                })),
                // A run's done, accepted: the person ends the loop, with the
                // run's reason (§20).
                Proposal::Done { why } => Ok(Decision::commit(
                    vec![
                        answered(None),
                        RecordEvent::Stopped {
                            by: by.clone(),
                            why,
                            at: stamp(now),
                            told: None,
                        },
                    ],
                    Accepted::Done,
                )),
                _ => Err(LoopError::Refused(format!("proposal {id} takes no answer"))),
            }
        })?;
        match accepted {
            Accepted::Writes => self.write_accepted(name, &mut state, now, Some(&target)),
            Accepted::On {
                target,
                revision,
                removes,
            } => self.accept_on(name, id, by, now, (&target, &revision), removes),
            Accepted::Done => Ok(()),
        }
    }

    /// Proposal `id` of loop `name`, a run's start or removal of loop
    /// `target`, accepted by `by`: their own start or removal, on the file
    /// whose digest is `revision`, the one the run read. A start that needs
    /// setup first is the person's yes all the same: the answer is kept,
    /// and its error says what to set up.
    fn accept_on(
        &self,
        name: &LoopName,
        id: &str,
        by: &Actor,
        now: DateTime<Utc>,
        (target, revision): (&str, &str),
        removes: bool,
    ) -> Result<(), LoopError> {
        let target = LoopName::new(target)?;
        let event = RecordEvent::Answered {
            id: id.to_owned(),
            accepted: true,
            by: by.clone(),
            words: None,
            changes: false,
            writes: None,
            at: stamp(now),
        };
        let acceptance = Some((name, &event));
        if removes {
            self.remove_locked(&target, by, now, Some(revision), false, acceptance)
        } else {
            self.start_locked(&target, by, now, Some(revision), acceptance)
                .map(drop)
        }
    }

    /// Write each file an accepted proposal of loop `name`, at `state`,
    /// writes that isn't on disk yet, only over the file it was accepted
    /// against, or where a new loop's isn't, and mark each written. A file
    /// the person edited since stands. Deciding again writes nothing twice:
    /// one written is no longer over the file it was accepted against.
    pub(crate) fn write_accepted(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        now: DateTime<Utc>,
        locked_target: Option<&LoopName>,
    ) -> Result<(), LoopError> {
        let (superseded, _) = self.decide(name, state, |state| {
            let mut record = Vec::new();
            let mut superseded = None;
            for writes in &state.unwritten {
                let target = match &writes.target {
                    Some(other) => LoopName::new(other)?,
                    None => name.clone(),
                };
                if locked_target.is_some_and(|selected| selected != &target) {
                    continue;
                }
                let _change = locked_target
                    .is_none()
                    .then(|| self.lock_file_change(&target))
                    .transpose()?;
                // A crash may leave the accepted write in the record even
                // though it was published and the person removed the file.
                // Only store order is comparable across these two loops.
                let resolved = RecordEvent::Written {
                    target: writes.target.clone(),
                    at: stamp(now),
                };
                if self.publication_retired(name, &target, writes, state.version)? {
                    if locked_target.is_some() {
                        superseded = Some(target);
                    }
                    record.push(resolved);
                    continue;
                }
                let path = target.path(self.cwd());
                let Some(bytes) = &writes.bytes else {
                    if !state.removed || writes.target.is_some() || writes.base.is_none() {
                        return Err(LoopError::Invalid("missing accepted file contents".into()));
                    }
                    // Removed is committed together with the acceptance.
                    // Finish only the unlink it authorized, including on
                    // restart. A replacement belongs to a new lifetime.
                    if let Some(token) = &writes.base {
                        crate::edits::unlink_original(&path, token)?;
                    }
                    // Even an absent file may be the result of an unlink
                    // interrupted before the containing directory was synced.
                    let directory = path.parent().ok_or_else(|| {
                        LoopError::Invalid("loop file has no parent directory".into())
                    })?;
                    runx_runtime::durable::sync_directory(directory).map_err(|error| {
                        LoopError::io(format!("syncing {}", directory.display()), error)
                    })?;
                    record.push(resolved);
                    continue;
                };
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
                if over && writes.base.is_some() {
                    self.write_whole(&target, bytes.as_bytes())?;
                } else if (over && !self.write_new(&target, bytes.as_bytes())?)
                    || (!over && current.as_ref() != Some(&digest(bytes.as_bytes())))
                {
                    // The record retires the write in favour of the newer
                    // file. Never report this as a successful publication.
                    superseded = Some(target);
                }
                record.push(resolved);
            }
            Ok(Decision::commit(record, superseded))
        })?;
        if let Some(target) = superseded {
            return Err(LoopError::Moved(target.to_string()));
        }
        Ok(())
    }

    // Called under the destination file lock. Only a target that has been
    // removed needs the cross-stream comparison, including an identical
    // replacement. A newer publication decision supersedes a stale pass.
    fn publication_retired(
        &self,
        source: &LoopName,
        target: &LoopName,
        write: &Writes,
        version: u64,
    ) -> Result<bool, LoopError> {
        self.moment(|read| {
            if self.state(read, source)?.version != version {
                return Ok(true);
            }
            let removed = self.state(read, target)?.last_removal;
            if removed == 0 || source == target {
                return Ok(false);
            }
            let mut cutoff = 0;
            self.each_fact_after(read, target, removed - 1, |place, event| {
                if matches!(event, RecordEvent::Removed { .. }) {
                    cutoff = place.sequence;
                }
                Ok(())
            })?;
            let mut current = false;
            self.each_fact_after(read, source, 0, |place, event| {
                if let RecordEvent::Answered {
                    accepted: true,
                    writes: Some(saved),
                    ..
                } = event
                    && saved == *write
                {
                    current = place.sequence > cutoff;
                }
                Ok(())
            })?;
            Ok(!current)
        })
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
        self.answer_no(name, id, by, words, false, now)
    }

    /// A person asks for changes to proposal `id` of loop `name`, in their
    /// words (control.md 5b): it's answered as a no that asks, and what
    /// made it is told, as a message to where loop `name`'s messages go,
    /// carrying the proposal as it stood. A change or a new loop only: a
    /// start, a removal or a done holds nothing to change.
    ///
    /// # Errors
    ///
    /// Returns why the proposal can't take changes, or the answer or the
    /// message couldn't be kept.
    pub fn ask_changes(
        &self,
        name: &LoopName,
        id: &str,
        by: &Actor,
        words: &str,
        now: DateTime<Utc>,
    ) -> Result<crate::conversation::Told, LoopError> {
        self.ask_changes_on(&self.message_route(name)?, id, by, words, now)
    }

    /// Ask for changes on the same route the person set up.
    pub fn ask_changes_on(
        &self,
        route: &crate::Told,
        id: &str,
        by: &Actor,
        words: &str,
        now: DateTime<Utc>,
    ) -> Result<crate::Told, LoopError> {
        let name = route.about.as_ref().unwrap_or(&route.to);
        // The words reach what made it as the person's, so only they ask.
        if !by.is_person() {
            return Err(LoopError::Refused(
                "only the person asks for changes to a proposal".to_owned(),
            ));
        }
        if words.trim().is_empty() {
            return Err(LoopError::at("/changes", "say what to change"));
        }
        let _locks = self.lock_route(name)?;
        self.decide_now(name, |state| {
            let Some(pending) = state.proposals.get(id) else {
                return Err(LoopError::Refused(format!(
                    "loop {name} has no open proposal {id}"
                )));
            };
            if !matches!(
                pending.proposal,
                Proposal::Change { .. } | Proposal::NewLoop { .. }
            ) {
                return Err(LoopError::Refused(
                    "only a proposed change or a new loop can be asked to change: accept or decline this one".to_owned(),
                ));
            }
            let changes_to = crate::records::ChangesTo {
                loop_name: name.as_str().to_owned(),
                proposal: id.to_owned(),
                was: pending.proposal.clone(),
            };
            // The answer and the message to what made it land together: a
            // proposal answered so is never left with no one told.
            let (told, message) = self.routed(name, by, words, Some(Box::new(changes_to)), None)?;
            if told != *route {
                return Err(LoopError::Moved(name.to_string()));
            }
            Ok(Decision::Commit {
                acceptance:None,
                record: Self::no(id, by, Some(words), true, now),
                inbox: Some(Box::new((told.to.clone(), message))),
                answer: told,
            })
        })
        .map(|(_, told)| told)
    }

    /// A person's no to proposal `id` of loop `name`, which may ask for
    /// changes.
    fn answer_no(
        &self,
        name: &LoopName,
        id: &str,
        by: &Actor,
        words: Option<&str>,
        changes: bool,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let _change = self.lock_file_change(name)?;
        self.decide_now(name, |state| {
            if !state.proposals.contains_key(id) {
                return Err(LoopError::Refused(format!(
                    "loop {name} has no open proposal {id}"
                )));
            }
            Ok(Decision::commit(Self::no(id, by, words, changes, now), ()))
        })
        .map(drop)
    }

    /// What a person's no to proposal `id` of a loop standing at `state`
    /// records.
    fn no(
        id: &str,
        by: &Actor,
        words: Option<&str>,
        changes: bool,
        now: DateTime<Utc>,
    ) -> Vec<RecordEvent> {
        vec![RecordEvent::Answered {
            id: id.to_owned(),
            accepted: false,
            by: by.clone(),
            words: words.map(str::to_owned),
            changes,
            writes: None,
            at: stamp(now),
        }]
    }
}

/// What a person's yes to a proposal decided.
enum Accepted {
    /// The file it writes, which is written next.
    Writes,
    /// A run's start or removal of loop `target`, on the file it read:
    /// the person's own, done next.
    On {
        target: String,
        revision: String,
        removes: bool,
    },
    /// A run's done: the loop is stopped.
    Done,
}

/// Whether two values of a loop's file are the same, a number by its value:
/// a file read back from YAML writes `5` and `5.0` alike.
fn same(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(Value::Number(left)), Some(Value::Number(right))) => left.as_f64() == right.as_f64(),
        (Some(Value::Object(left)), Some(Value::Object(right))) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| same(Some(value), right.get(key)))
        }
        (Some(Value::Array(left)), Some(Value::Array(right))) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| same(Some(left), Some(right)))
        }
        (left, right) => left == right,
    }
}
