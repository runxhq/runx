//! A loop's goal (the loop contract §19): a check apart from the work judges
//! whether the loop is getting there, and its verdict steers the next wake
//! and reaches the person. A check is a run of its own beside the wakes, as
//! a person's run is: it takes no events, moves no position and changes
//! nothing (`effects: none`). Its verdict is `runx.verdict.v1`, decided by
//! the one rule against the subject runx gave it and the criteria set its
//! revision fixed.

use chrono::{DateTime, Utc};
use runx_contracts::views::SkillLaunch;
use runx_contracts::{Actor, Criteria, Effects, Pinned, VERDICT_SCHEMA, Verdict};
use runx_contracts::{VerdictAnswer, schema::BoundedString};
use runx_runtime::orchestrator::DrivePolicy;
use runx_runtime::{HostEvents, HostName, StreamScope};
use serde_json::{Map, Value, json};

use crate::file::{CHECK_INPUTS, Calls, Goal, LoopFile, LoopName, Met, digest};
use crate::pass::{Bound, Driven, Judged, Passed, Waiting, stamp};
use crate::records::{Ending, GoalRun, RecordEvent, Window};
use crate::state::{LastCheck, LoopState, Status};
use crate::{LoopError, Loops, context};

/// The output a check reads its verdict from.
const VERDICT: &str = "verdict";
/// The output a check reads the verdict's criteria set from.
const CRITERIA: &str = "criteria";

/// A goal's evaluator as a check starts it.
pub(crate) struct Evaluator {
    bound: Bound,
    /// Whether it returns its criteria set as a packet, held in its
    /// envelope: which outputs are packets is declared, never guessed.
    criteria_packet: bool,
}

/// How a check that ended came out: its verdict and what the one rule
/// decided, or why it couldn't check.
type Outcome = Result<(Verdict, VerdictAnswer), String>;

fn instant(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

impl Loops {
    /// The goal's evaluator, when it can judge: an entry method of a skill
    /// here that declares `effects: none`, takes the `window` and `subject`
    /// each check gives it with the goal's inputs, and returns its verdict as
    /// `verdict`, a `runx.verdict.v1`, with the criteria set it answers as
    /// `criteria`; and the goal's `revise`, when it names one, an action on
    /// the loop. Why not, otherwise: the loop isn't ready until it can.
    pub(crate) fn evaluator(&self, file: &LoopFile, goal: &Goal) -> Result<Evaluator, String> {
        let named = goal.evaluator.to_string();
        let refuse = |why: String| format!("its goal's evaluator {named}: {why}");
        let bound = self.bind(&goal.evaluator).map_err(refuse)?;
        let loaded = runx_runtime::load_validated_skill_package(&bound.skill_path)
            .map_err(|error| refuse(error.to_string()))?;
        let definition = loaded
            .package
            .profiles
            .values()
            .find_map(|profile| profile.methods.get(&goal.evaluator.method))
            .ok_or_else(|| {
                refuse(format!(
                    "{} has no method {}",
                    loaded.package.skill.name, goal.evaluator.method
                ))
            })?;
        definition
            .require_launch(SkillLaunch::Loop)
            .map_err(refuse)?;
        if definition.workflow.effects != Some(Effects::None) {
            return Err(refuse(
                "it must declare effects: none, since a check changes nothing".to_owned(),
            ));
        }
        for input in CHECK_INPUTS {
            if !definition.inputs.contains_key(input) {
                return Err(refuse(format!(
                    "it must take {input}, which each check gives it"
                )));
            }
        }
        let steps = &definition.workflow.steps;
        let packet = |output: &str| {
            steps.iter().find_map(|step| {
                step.artifacts
                    .as_ref()
                    .and_then(|artifacts| artifacts.packets.get(output))
                    .map(|packet| packet.as_str().to_owned())
            })
        };
        if packet(VERDICT).as_deref() != Some(VERDICT_SCHEMA) {
            return Err(refuse(format!(
                "it must return {VERDICT} as a {VERDICT_SCHEMA}"
            )));
        }
        let criteria_packet = packet(CRITERIA).is_some();
        if !criteria_packet
            && !steps.iter().any(|step| {
                step.outputs
                    .as_ref()
                    .is_some_and(|outputs| outputs.contains_key(CRITERIA))
            })
        {
            return Err(refuse(format!(
                "it must return {CRITERIA}, the runx.criteria.v1 set its verdict answers"
            )));
        }
        // The goal's inputs, beside a window and subject of the shape each
        // check gives.
        let example = Window {
            from: "2026-01-01T00:00:00.000Z".to_owned(),
            until: "2026-01-15T00:00:00.000Z".to_owned(),
        };
        let mut inputs = goal.inputs.clone();
        inputs.extend(check_inputs(&example, ("runx:loop:example", &digest(b""))));
        let inputs =
            crate::pass::stored_inputs(&inputs).map_err(|error| refuse(error.to_string()))?;
        runx_runtime::check_method_inputs(&bound.skill_path, &goal.evaluator.method, &inputs)
            .map_err(|why| refuse(format!("its inputs don't validate: {why}")))?;
        if let Some(revise) = &goal.revise {
            let calls = Calls {
                skill: file.calls.skill.clone(),
                method: revise.clone(),
            };
            let skill = self
                .skill_path(&calls)
                .map_err(|why| format!("its goal's revise {calls}: {why}"))?;
            runx_runtime::check_method_launch(&skill, revise, SkillLaunch::LoopAction)
                .map_err(|why| format!("its goal's revise {calls}: {why}"))?;
        }
        Ok(Evaluator {
            bound,
            criteria_packet,
        })
    }

    /// When loop `name`'s goal is next checked, at `state`: once
    /// `check_interval` has passed since the last check started, after a wake
    /// that settled with its own answer; at least once a window; and on the
    /// retry ladder after one that couldn't check. None while one is under
    /// way, or before the loop has started.
    pub(crate) fn check_due(state: &LoopState, file: &LoopFile) -> Option<DateTime<Utc>> {
        let goal = file.goal.as_ref()?;
        if state.goal.checking.is_some() {
            return None;
        }
        let answered = state.last_answered_at.as_deref().and_then(instant);
        let Some(last) = state.goal.last_started.as_deref().and_then(instant) else {
            // Never checked: once a wake has answered, or a window after the
            // loop started, so a loop that never wakes is still judged.
            return match answered {
                Some(answered) => Some(answered),
                None => state
                    .started_at
                    .as_deref()
                    .and_then(instant)
                    .map(|started| started + goal.window.0),
            };
        };
        if state.goal.couldnts > 0 {
            return Some(last + file.policy.retry_after(state.goal.couldnts));
        }
        Some(if answered.is_some_and(|answered| answered > last) {
            last + file.policy.check_interval.0
        } else {
            last + goal.window.0
        })
    }

    /// Check loop `name`'s goal when it's due, driving the check here and
    /// settling it. A goal that can't be checked leaves the loop unable to
    /// run, saying why once.
    pub(crate) fn check_when_due(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
        passed: &mut Passed,
    ) -> Result<(), LoopError> {
        let Some(goal) = &file.goal else {
            return Ok(());
        };
        // A check after a wake this pass settled starts when that wake ended,
        // which its real running time put past the pass's now.
        let now = state
            .last()
            .and_then(|last| instant(&last.at))
            .map_or(now, |ended| ended.max(now));
        if Self::check_due(state, file).is_none_or(|due| due > now) {
            return Ok(());
        }
        let started = self
            .evaluator(file, goal)
            .map_err(LoopError::Refused)
            .and_then(|evaluator| {
                self.start_check(
                    name,
                    state,
                    file,
                    goal,
                    &evaluator,
                    &Actor::Runx,
                    now,
                    passed,
                )
            });
        match started {
            // The loop can't run until it can be checked, said once.
            Err(LoopError::Refused(why)) if state.couldnt.as_deref() != Some(why.as_str()) => {
                self.couldnt(name, state, file, now, why, passed)
            }
            Err(LoopError::Refused(_)) | Ok(_) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// The person's ask to check loop `name`'s goal now, whatever its state:
    /// one under way is taken to its end instead. Driven here, as a person at
    /// a terminal drives their run, on a model that costs nothing. How the
    /// check came out, when it ended.
    ///
    /// # Errors
    ///
    /// Returns that there's no such loop, that it has no goal, or why its
    /// goal can't be checked.
    pub fn check_now(
        &self,
        name: &LoopName,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<Option<LastCheck>, LoopError> {
        self.require(name)?;
        self.take_revision(name, now)?;
        let mut state = self.read(name)?;
        let mut passed = Passed::default();
        if state.goal.checking.is_none() {
            let file = state.active_file().transpose()?.ok_or_else(|| {
                LoopError::Refused(format!("loop {name}'s file doesn't validate"))
            })?;
            let goal = file.goal.as_ref().ok_or_else(|| {
                LoopError::Refused(format!(
                    "loop {name} has no goal to check: its file's goal says what success looks like"
                ))
            })?;
            let evaluator = self.evaluator(&file, goal).map_err(LoopError::Refused)?;
            let started = self.start_check(
                name,
                &mut state,
                &file,
                goal,
                &evaluator,
                by,
                now,
                &mut passed,
            )?;
            if !started {
                state = self.read(name)?;
            }
        }
        self.settle_check(name, &mut state, now, &mut passed)?;
        Ok(if state.goal.checking.is_some() {
            None
        } else {
            state.goal.last.clone()
        })
    }

    /// Start a check of `goal` over the window ending now, in the commit
    /// that records its `ran`, and drive it here. Whether it started: a
    /// record that moved under it starts none, for the next pass to decide.
    #[allow(clippy::too_many_arguments)]
    fn start_check(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        goal: &Goal,
        evaluator: &Evaluator,
        by: &Actor,
        now: DateTime<Utc>,
        passed: &mut Passed,
    ) -> Result<bool, LoopError> {
        let Some(revision) = state.active.clone() else {
            return Ok(false);
        };
        let window = Window {
            from: stamp(now - goal.window.0),
            until: stamp(now),
        };
        let subject = subject(name, state.version, &window)?;
        let (day, _, _) = file.day_zone().day_bounds(now)?;
        let reserved = state.left_today(file.policy.spend.per_day_micro_usd(), &day);
        // A run of the loop's own skill reads the memory its file declares;
        // another skill's evaluator acts under the loop's authority alone.
        let owner =
            (goal.evaluator.skill == file.calls.skill).then_some(evaluator.bound.owner.as_str());
        let authority = self
            .authority(file, owner, reserved, now)
            .map_err(LoopError::Refused)?
            .map(|mut authority| {
                authority.effects = Effects::None;
                authority
            });
        let reserved = authority
            .as_ref()
            .and_then(|authority| authority.max_spend_micro_usd)
            .unwrap_or_default();
        let run = runx_runtime::run_record::mint_run_id(&goal.evaluator.skill)
            .map_err(|error| LoopError::Runtime(error.to_string()))?;
        let ran = RecordEvent::Ran {
            run: run.clone(),
            method: goal.evaluator.method.clone(),
            by: by.clone(),
            revision: revision.clone(),
            reserved_micro_usd: reserved,
            day,
            at: stamp(now),
            goal: Some(GoalRun::Check {
                window: window.clone(),
                subject: subject.clone(),
            }),
        };
        let now_text = stamp(now);
        let current_context = vec![context::check(
            name.as_str(),
            &file.brief,
            goal,
            (&window, &subject),
            goal_context(state, file),
            &now_text,
        )?];
        let mut inputs = goal.inputs.clone();
        inputs.extend(check_inputs(
            &window,
            (subject.reference.as_str(), subject.revision.as_str()),
        ));
        let request = self.request(
            &evaluator.bound,
            &run,
            &inputs,
            current_context,
            authority,
            DrivePolicy::unattended(),
        )?;
        let claim = HostEvents {
            host: HostName::new(crate::records::HOST)?,
            appends: Self::record_append(name, state, &[ran])?
                .into_iter()
                .collect(),
        };
        let scope =
            StreamScope::new(&evaluator.bound.owner, name.as_str()).map_err(LoopError::Invalid)?;
        let version = state.version;
        let started = self.driving(|| {
            self.orchestrator
                .run_claimed(&request, Some(&goal.evaluator.method), (claim, Some(scope)))
                .map(|_| ())
                .map_err(|error| error.to_string())
        });
        *state = self.read(name)?;
        let ours = state
            .goal
            .checking
            .as_ref()
            .is_some_and(|checking| checking.run == run);
        match started {
            // The record moved before the claim committed: no check started.
            Err(_) if !ours && state.version != version => return Ok(false),
            Err(error) if !ours => {
                return Err(LoopError::Refused(format!(
                    "its goal's check couldn't start: {error}"
                )));
            }
            _ => {}
        }
        self.settle_check(name, state, now, passed)?;
        Ok(true)
    }

    /// Settle the goal's check under way when it ended, driving it on first
    /// as a person's run is taken on. Its verdict is decided
    /// by the one rule against the subject it was given and its revision's
    /// criteria set; one that answers another, or none, couldn't check. A
    /// met goal whose loop stops on it stops, and one missed over a window
    /// is told once.
    pub(crate) fn settle_check(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        now: DateTime<Utc>,
        passed: &mut Passed,
    ) -> Result<(), LoopError> {
        let Some(checking) = state.goal.checking.clone() else {
            return Ok(());
        };
        let Some(file) = state
            .revisions
            .get(&checking.revision)
            .map(|(bytes, _)| LoopFile::parse(bytes.as_bytes()))
            .transpose()?
        else {
            return Err(LoopError::Runtime(format!(
                "loop {name}'s check names a revision its record doesn't hold"
            )));
        };
        let Some(goal) = file.goal.clone() else {
            return Err(LoopError::Runtime(format!(
                "loop {name}'s check names a revision with no goal"
            )));
        };
        let evaluator = self.evaluator(&file, &goal);
        let mut judged = self.judge(&checking.run)?;
        let mut ended = now;
        if let (Judged::Open(waiting), Ok(evaluator)) = (&judged, &evaluator)
            && self.drives_on(waiting, now)
        {
            let began = std::time::Instant::now();
            self.drive_on(&checking.run, &evaluator.bound, waiting)?;
            ended += chrono::Duration::from_std(began.elapsed()).unwrap_or_default();
            judged = self.judge(&checking.run)?;
        }
        let (ending, spent) = match judged {
            Judged::Open(waiting) => {
                if let Waiting::Until(at) = waiting {
                    passed.people_until = Some(passed.people_until.map_or(at, |next| next.min(at)));
                }
                return Ok(());
            }
            Judged::Ended { ending, spent, .. } => (ending, spent),
        };
        let outcome: Outcome = match (&ending, &evaluator) {
            (_, Err(why)) => Err(why.clone()),
            (Ending::Answered { .. }, Ok(evaluator)) => {
                self.decide(&checking.run, evaluator, state, &checking)
            }
            (ending, Ok(_)) => Err(format!("its evaluator's run {}", ended_why(ending))),
        };
        let at = stamp(ended);
        let (verdict, decided, couldnt) = match outcome {
            Ok((verdict, decided)) => (Some(verdict), Some(decided), None),
            Err(why) => (None, None, Some(why)),
        };
        // That it couldn't check is told once, until a check answers: its
        // view says why each time.
        let told = couldnt
            .as_ref()
            .filter(|_| state.goal.couldnts == 0)
            .map(|why| format!("{name} couldn't check its goal: {why}"));
        let checked = RecordEvent::Checked {
            run: checking.run.clone(),
            revision: checking.revision.clone(),
            window: checking.window.clone(),
            verdict,
            decided,
            couldnt,
            told,
            at: at.clone(),
        };
        let mut record = vec![
            RecordEvent::Settled {
                run: checking.run.clone(),
                ending: ending.clone(),
                through: None,
                changed: false,
                spent_micro_usd: spent,
                retry_at: None,
                at: at.clone(),
            },
            checked.clone(),
        ];
        let mut after = state.clone();
        after.apply(state.version + 1, &record[0]);
        after.apply(state.version + 2, &checked);
        record.extend(over_window(name, &goal, &after, &checking.run, ended));
        if decided == Some(VerdictAnswer::Met)
            && goal.met == Met::Stop
            && !matches!(state.status, Status::Stopped { .. })
        {
            record.push(RecordEvent::Stopped {
                by: Actor::Runx,
                why: format!("its goal is met: {}", goal.says),
                at: at.clone(),
            });
        }
        self.commit(name, state, &record, None)?;
        *state = self.read(name)?;
        passed.settled.push((checking.run, ending));
        Ok(())
    }

    /// The verdict check run `run` returned, decided by the one rule against
    /// the subject it was given and the criteria set its revision answers:
    /// the one its first check fixed, else this one's.
    fn decide(
        &self,
        run: &str,
        evaluator: &Evaluator,
        state: &LoopState,
        checking: &crate::state::Checking,
    ) -> Outcome {
        let read = |output: &str, packet: bool| -> Result<Value, String> {
            let value = self
                .last_output(run, output)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("its evaluator returned no {output}"))?;
            Ok(if packet {
                value.get("data").cloned().unwrap_or(Value::Null)
            } else {
                value
            })
        };
        let verdict: Verdict = serde_json::from_value(read(VERDICT, true)?).map_err(|error| {
            format!("its evaluator's verdict isn't a {VERDICT_SCHEMA}: {error}")
        })?;
        let criteria: Criteria = serde_json::from_value(read(CRITERIA, evaluator.criteria_packet)?)
            .map_err(|error| {
                format!("its evaluator's criteria aren't a runx.criteria.v1 set: {error}")
            })?;
        let fixed = state
            .goal
            .criteria
            .get(&checking.revision)
            .unwrap_or(&verdict.criteria_set);
        if criteria.revision.as_str() != fixed.revision.as_str() {
            return Err(format!(
                "its evaluator answered criteria set {}, and this revision's checks answer {}",
                criteria.revision,
                fixed.revision.as_str()
            ));
        }
        let decided = verdict
            .decide(&checking.subject, fixed.reference.as_str(), &criteria)
            .map_err(|refused| format!("its verdict was refused: {refused}"))?;
        Ok((verdict, decided.verdict))
    }

    /// Start the goal's `revise` a miss owes, once, as a person's run its
    /// host drives (§10), told the miss. What it proposes waits for the
    /// person.
    pub(crate) fn revise_when_owed(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let (Some(window), Some(goal)) = (state.goal.revise_owed.clone(), &file.goal) else {
            return Ok(());
        };
        let Some(method) = &goal.revise else {
            return Ok(());
        };
        // One already open takes the miss up when it ends.
        if state.people.contains_key(method) {
            return Ok(());
        }
        let told = context::missed(
            name.as_str(),
            goal,
            &window,
            goal_context(state, file),
            &stamp(now),
        )?;
        self.start_person_run_for(
            name,
            method,
            &Map::new(),
            &Actor::Runx,
            now,
            Driven::ByItsHost,
            (vec![told], Some(GoalRun::Revise { window })),
        )?;
        *state = self.read(name)?;
        Ok(())
    }
}

/// What a miss or a window nobody could judge appends, after `after`'s
/// latest check: once the checks counted span a whole window, a miss when no
/// check in it said met and one said not met, and a window nobody could
/// judge when none said either.
fn over_window(
    name: &LoopName,
    goal: &Goal,
    after: &LoopState,
    run: &str,
    at: DateTime<Utc>,
) -> Option<RecordEvent> {
    let counted = after.goal.counting_from.as_deref().and_then(instant)?;
    if at - counted < goal.window.0 {
        return None;
    }
    let from = at - goal.window.0;
    let within = |when: &Option<String>| {
        when.as_deref()
            .and_then(instant)
            .is_some_and(|when| when > from)
    };
    let window = Window {
        from: stamp(from),
        until: stamp(at),
    };
    let over = format!(
        "the {} ending {}",
        goal.window,
        at.format("%Y-%m-%d %H:%M UTC")
    );
    if !within(&after.goal.last_met) && within(&after.goal.last_not_met) {
        let failures = after
            .goal
            .last
            .as_ref()
            .map(|last| failures_line(&last.failures))
            .unwrap_or_default();
        return Some(RecordEvent::Missed {
            run: run.to_owned(),
            window,
            revises: goal.revise.is_some(),
            told: format!(
                "{name} missed its goal over {over}: {}{failures}",
                goal.says
            ),
            at: stamp(at),
        });
    }
    (!within(&after.goal.last_judged)).then(|| RecordEvent::Unjudged {
        run: run.to_owned(),
        window,
        told: format!(
            "{name}'s goal couldn't be judged over {over}: no check said whether it's met"
        ),
        at: stamp(at),
    })
}

/// Each failure in a line: what was expected, and what happened.
fn failures_line(failures: &[crate::state::GoalFailure]) -> String {
    failures
        .iter()
        .map(|failure| match (&failure.expected, &failure.actual) {
            (Some(expected), Some(actual)) => {
                format!(" {}: expected {expected}, got {actual}.", failure.criterion)
            }
            _ => format!(" {}: couldn't tell.", failure.criterion),
        })
        .collect()
}

/// Why a run that didn't answer ended, in a phrase.
fn ended_why(ending: &Ending) -> String {
    match ending {
        Ending::Failed { why: Some(why), .. }
        | Ending::FailedAfterChange { why: Some(why), .. }
        | Ending::Unavailable { why: Some(why), .. }
        | Ending::Refused { reason: why, .. } => format!("{}: {why}", ending.outcome()),
        other => other.outcome().to_owned(),
    }
}

/// What a check answers for: the loop over its window, by the digest of its
/// name, the record's version when the check starts and the window.
fn subject(name: &LoopName, version: u64, window: &Window) -> Result<Pinned, LoopError> {
    let revision =
        digest(format!("{name}\0{version}\0{}\0{}", window.from, window.until).as_bytes());
    Ok(Pinned {
        reference: bounded(&format!("runx:loop:{name}"))?,
        revision: bounded(&revision)?,
    })
}

fn bounded<const N: usize>(text: &str) -> Result<BoundedString<N>, LoopError> {
    serde_json::from_value(Value::String(text.to_owned()))
        .map_err(|error| LoopError::json("a check's subject", &error))
}

/// The inputs a check gives its evaluator itself: the window it judges, and
/// the subject its verdict answers for, by its ref and revision.
fn check_inputs(window: &Window, (reference, revision): (&str, &str)) -> Map<String, Value> {
    Map::from_iter([
        (
            "window".to_owned(),
            json!({"from": window.from, "until": window.until}),
        ),
        (
            "subject".to_owned(),
            json!({"ref": reference, "revision": revision}),
        ),
    ])
}

/// The goal as a wake is told it (§6): its words, its window, and how its
/// last check came out, with since when; none when the loop's file has no
/// goal.
pub(crate) fn goal_context(state: &LoopState, file: &LoopFile) -> Option<Value> {
    let goal = file.goal.as_ref()?;
    // A check of a goal edited since says nothing of this one.
    let current = state.goal.of.as_deref() == Some(goal.digest().as_str());
    let last = state.goal.last.as_ref().filter(|_| current).map(|last| {
        json!({
            "answer": last.answer(),
            "at": last.at,
            "since": state.goal.since,
            "window": last.window,
            "failures": last.failures,
            "couldnt": last.couldnt,
        })
    });
    Some(json!({
        "says": goal.says,
        "window": goal.window.to_string(),
        "last_check": last,
    }))
}
