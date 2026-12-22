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
use runx_runtime::run_record::RunWaits;
use runx_runtime::{HostEvents, HostName};
use serde_json::{Map, Value, json};

use crate::file::{CHECK_INPUTS, Calls, Goal, LoopFile, LoopName, Met, digest};
use crate::pass::{Bound, Driven, Judged, Passed, declared_inputs, stamp};
use crate::records::{Ending, GoalRun, RecordEvent, Window};
use crate::state::{GoalFailure, LastCheck, LoopState, Status};
use crate::store::{Claim, Decision};
use crate::{LoopError, Loops, context};

/// The input a goal's `revise` may declare to be given the miss that
/// started it: the window, the goal's words and the last check's failures.
const MISSED: &str = "missed";
/// The most failures a notice names; the loop's view holds them all.
const TOLD_FAILURES: usize = 5;

/// The output a check reads its verdict from.
const VERDICT: &str = "verdict";
/// The output a check reads the verdict's criteria set from.
const CRITERIA: &str = "criteria";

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
    pub(crate) fn evaluator(&self, file: &LoopFile, goal: &Goal) -> Result<Bound, String> {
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
        let authority = self
            .check_authority(
                file,
                goal,
                &bound,
                file.policy.spend.per_day_micro_usd(),
                crate::now(),
            )
            .map_err(refuse)?;
        self.evaluator_models(&bound, &inputs, authority.as_ref())
            .map_err(refuse)?;
        if let Some(revise) = &goal.revise {
            self.revise_ready(file, revise)
                .map_err(|why| format!("its goal's revise {}#{revise}: {why}", file.calls.skill))?;
        }
        Ok(bound)
    }

    fn check_authority(
        &self,
        file: &LoopFile,
        goal: &Goal,
        bound: &Bound,
        reserved: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<Option<runx_runtime::RunAuthority>, String> {
        let owner = (goal.evaluator.skill == file.calls.skill).then_some(bound.owner.as_str());
        Ok(self
            .authority(file, owner, reserved, now)?
            .map(|mut authority| {
                authority.effects = Effects::None;
                authority
            }))
    }

    fn evaluator_models(
        &self,
        bound: &Bound,
        inputs: &runx_contracts::JsonObject,
        authority: Option<&runx_runtime::RunAuthority>,
    ) -> Result<(), String> {
        let setup = self
            .launch_requirements(bound, inputs, authority, true)
            .map_err(|error| error.to_string())?;
        for requirement in setup.requirements {
            if let runx_contracts::SetupRequirement::Model { guidance } = requirement {
                return Err(format!("it opens a model's turn, and {guidance}"));
            }
        }
        Ok(())
    }

    /// Whether the goal's `revise`, a method of the loop's skill, can start
    /// as a person's run on the loop: an action on it, taking the loop's
    /// inputs it declares and, when it declares it, the miss.
    fn revise_ready(&self, file: &LoopFile, method: &str) -> Result<(), String> {
        let calls = Calls {
            skill: file.calls.skill.clone(),
            method: method.to_owned(),
        };
        let skill = self.skill_path(&calls)?;
        runx_runtime::check_method_launch(&skill, method, SkillLaunch::LoopAction)?;
        let declared = declared_inputs(&skill, method)?;
        let mut inputs = file.inputs.clone();
        inputs.retain(|key, _| declared.contains(key.as_str()));
        if declared.contains(MISSED) {
            let example = Window {
                from: "2026-01-01T00:00:00.000Z".to_owned(),
                until: "2026-01-15T00:00:00.000Z".to_owned(),
            };
            inputs.insert(MISSED.to_owned(), missed_input(&example, "", &[]));
        }
        let inputs = crate::pass::stored_inputs(&inputs).map_err(|error| error.to_string())?;
        runx_runtime::check_method_inputs(&skill, method, &inputs)
            .map_err(|why| format!("its inputs don't validate: {why}"))
    }

    /// End check run `run` where it stands, as runx: it changed nothing, so
    /// nothing is left half done.
    pub(crate) fn close_check(&self, run: &str) -> Result<(), LoopError> {
        if matches!(self.judge(run)?, Judged::Ended { .. }) {
            return Ok(());
        }
        let result = self
            .orchestrator
            .resume(&runx_runtime::orchestrator::ResumeRequest {
                run_id: run.to_owned(),
                answers: runx_runtime::Answers {
                    document: runx_contracts::ResumeDocument {
                        close: Some(runx_contracts::RunClose {
                            outcome: runx_contracts::CloseOutcome::Declined,
                        }),
                        ..runx_contracts::ResumeDocument::default()
                    },
                    by: runx_contracts::Answerers::runx(),
                },
                receipt_dir: None,
                env: self.env.clone(),
                cwd: self.cwd.clone(),
                drive: DrivePolicy::HostDriven,
                package_digest: None,
                closure_digest: None,
            })
            .map(|_| ())
            .map_err(|error| LoopError::Runtime(format!("closing check {run}: {error}")));
        // Another host may have sealed it since the read. A real close
        // failure still propagates while the run remains open.
        if result.is_err() && matches!(self.judge(run)?, Judged::Ended { .. }) {
            return Ok(());
        }
        result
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
        if let Some(delay) = &state.goal.admission {
            return Some(delay.retry_at);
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
            let ended = state
                .goal
                .last
                .as_ref()
                .and_then(|check| instant(&check.at))
                .unwrap_or(last);
            return Some(ended + file.policy.retry_after(state.goal.couldnts));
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
        if file.end()?.is_some_and(|end| end <= now)
            || Self::check_due(state, file).is_none_or(|due| due > now)
        {
            return Ok(());
        }
        let revision = state.active_token();
        let began = std::time::Instant::now();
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
                    now + crate::pass::since(began),
                )
            });
        match started {
            Ok(Some(_)) => self.settle_check(name, state, now + crate::pass::since(began), passed),
            Ok(None) => Ok(()),
            Err(LoopError::Refused(why)) => {
                let (recorded, _) = self.decide(name, state, |state| {
                    let now = now + crate::pass::since(began);
                    if revision.is_none()
                        || file.end()?.is_some_and(|end| end <= now)
                        || state.active_token() != revision
                        || state.status != Status::Running
                        || Self::check_due(state, file).is_none_or(|due| due > now)
                    {
                        return Ok(Decision::answer(false));
                    }
                    let tries = state
                        .goal
                        .admission
                        .as_ref()
                        .map_or(1, |failed| failed.attempts.saturating_add(1));
                    Ok(Decision::commit(
                        vec![RecordEvent::Couldnt {
                            why: why.clone(),
                            at: stamp(now),
                            retry_at: stamp(now + file.policy.retry_after(tries)),
                            through: None,
                            check: true,
                            file: false,
                        }],
                        true,
                    ))
                })?;
                if recorded {
                    passed.couldnt = Some(why);
                }
                Ok(())
            }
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
        let began = std::time::Instant::now();
        self.require(name)?;
        let mut state = self.state_now(name)?;
        self.take_revision(name, &mut state, now + crate::pass::since(began))?;
        let mut passed = Passed::default();
        let superseded = || {
            LoopError::Refused(format!(
                "loop {name}'s check was superseded: check its current goal again"
            ))
        };
        let revision = state.active_token();
        let run = if let Some(check) = &state.goal.checking {
            check.run.clone()
        } else {
            let file = state.active_file().transpose()?.ok_or_else(|| {
                LoopError::Refused(format!("loop {name}'s file doesn't validate"))
            })?;
            let goal = file.goal.as_ref().ok_or_else(|| {
                // A goal its file gained widens the loop, and waits for a start.
                let pending = state
                    .pending
                    .as_ref()
                    .and_then(|pending| state.revisions.get(pending))
                    .and_then(|(bytes, _)| LoopFile::parse(bytes.as_bytes()).ok())
                    .is_some_and(|pending| pending.goal.is_some());
                LoopError::Refused(if pending {
                    format!("loop {name}'s goal waits for a start: `runx start {name}` takes it")
                } else {
                    format!(
                        "loop {name} has no goal to check: its file's goal says what success looks like"
                    )
                })
            })?;
            let evaluator = self.evaluator(&file, goal).map_err(LoopError::Refused)?;
            self.start_check(
                name,
                &mut state,
                &file,
                goal,
                &evaluator,
                by,
                now + crate::pass::since(began),
            )?
            .or_else(|| {
                state
                    .goal
                    .checking
                    .as_ref()
                    .map(|checking| checking.run.clone())
            })
            .ok_or_else(superseded)?
        };
        self.settle_check(
            name,
            &mut state,
            now + crate::pass::since(began),
            &mut passed,
        )?;
        if revision.is_none() || state.active_token() != revision {
            return Err(superseded());
        }
        if let Some(checking) = &state.goal.checking {
            return if checking.run == run && state.current_check().is_some() {
                Ok(None)
            } else {
                Err(superseded())
            };
        }
        state
            .goal
            .last
            .filter(|check| check.run == run)
            .map(Some)
            .ok_or_else(superseded)
    }

    /// Start a check of `goal` over the window ending now, in the commit
    /// that records its `ran`, and drive it here, then settle it if it
    /// ended. Whether it started: none starts while one is under way, or on
    /// a loop running no revision.
    #[allow(clippy::too_many_arguments)]
    fn start_check(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        goal: &Goal,
        evaluator: &Bound,
        by: &Actor,
        now: DateTime<Utc>,
    ) -> Result<Option<String>, LoopError> {
        let expected = state.active_token();
        let began = std::time::Instant::now();
        let (started, _) = self.decide(name, state, |state| {
            let origin = now;
            let now = origin + crate::pass::since(began);
            if expected.is_none()
                || state.active_token() != expected
                || (!by.is_person()
                    && (file.end()?.is_some_and(|end| end <= now)
                        || Self::check_due(state, file).is_none_or(|due| due > now)))
            {
                return Ok(Decision::answer(None));
            }
            // None starts while one is under way, or on a loop running no
            // revision; and runx's own starts none on a loop stopped or
            // paused meanwhile, as a person's may.
            let Some(revision) = state
                .active
                .clone()
                .filter(|_| state.goal.checking.is_none())
                .filter(|_| by.is_person() || state.status == Status::Running)
            else {
                return Ok(Decision::answer(None));
            };
            let window = Window {
                from: stamp(now - goal.window.0),
                until: stamp(now),
            };
            let subject = subject(name, state.version, &window)?;
            let (day, _, day_end) = file.day_zone().day_bounds(now)?;
            // A run of the loop's own skill reads the memory its file
            // declares; another skill's evaluator acts under the loop's
            // authority alone. Either way it changes nothing, and, where the
            // loop's day limit meters its runs, it's held to what's left of
            // the day as they are.
            let reserved = file
                .policy
                .spend
                .per_day_micro_usd()
                .map(|limit| state.left_today(limit, &day));
            let authority = self
                .check_authority(file, goal, evaluator, reserved, now)
                .map_err(LoopError::Refused)?;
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
                revision,
                reserved_micro_usd: reserved,
                day,
                at: stamp(now),
                goal: Some(GoalRun::Check {
                    window: window.clone(),
                    subject: subject.clone(),
                }),
            };
            let now_text = stamp(now);
            let mut current_context = vec![context::check(
                name.as_str(),
                &file.brief,
                goal,
                (&window, &subject),
                &now_text,
            )?];
            current_context.extend(last_checked(name, state, file, &now_text)?);
            let mut inputs = goal.inputs.clone();
            inputs.extend(check_inputs(
                &window,
                (subject.reference.as_str(), subject.revision.as_str()),
            ));
            self.evaluator_models(
                evaluator,
                &crate::pass::stored_inputs(&inputs)?,
                authority.as_ref(),
            )
            .map_err(LoopError::Refused)?;
            let request = self.request(
                &evaluator.skill_path,
                &run,
                &inputs,
                current_context,
                authority,
                DrivePolicy::Inline { max_rounds: None },
            )?;
            let limit = crate::pass::claim_limit(
                began,
                origin,
                day_end,
                if by.is_person() { None } else { file.end()? },
            );
            let claim = HostEvents {
                valid_before: Some(limit),
                host: HostName::new(crate::records::HOST)?,
                appends: Self::record_append(name, state, &[ran])?
                    .into_iter()
                    .collect(),
            };
            let started = self.driving(|| {
                self.orchestrator
                    .run_claimed(
                        &request,
                        Some(&goal.evaluator.method),
                        claim,
                        evaluator.registry.as_ref(),
                    )
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            });
            Ok(
                match self.claim(
                    name,
                    state.version,
                    started,
                    |fact| matches!(fact, RecordEvent::Ran { run: ran, .. } if *ran == run),
                )? {
                    (Claim::Landed(_), after) => Decision::Claimed {
                        after,
                        answer: Some(run),
                    },
                    (Claim::Overtaken, _) => Decision::Overtaken,
                    (Claim::Failed(_), _) if std::time::Instant::now() >= limit => {
                        Decision::Overtaken
                    }
                    (Claim::Failed(why), _) => {
                        return Err(LoopError::Refused(format!(
                            "its goal's check couldn't start: {why}"
                        )));
                    }
                },
            )
        })?;
        Ok(started)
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
        // The pass may have begun before a removal. Decide whether to
        // continue using the owner and the run from the same store read.
        let (current, judged) = self.moment(|read| {
            let current = self.state(read, name)?;
            let same = current
                .goal
                .checking
                .as_ref()
                .is_some_and(|pending| pending.run == checking.run);
            let judged = same
                .then(|| self.judge_at(read, &checking.run))
                .transpose()?;
            Ok((current, judged))
        })?;
        *state = std::sync::Arc::unwrap_or_clone(current);
        let Some(mut judged) = judged else {
            return Ok(());
        };
        if state.retired_check() && matches!(judged, Judged::Open(_)) {
            self.close_check(&checking.run)?;
            judged = self.judge(&checking.run)?;
        }
        let mut ended = now;
        let mut deferred = false;
        if let Judged::Open(waiting) = &judged
            && !state.retired_check()
            && self.drives_on(waiting, now)
        {
            let began = std::time::Instant::now();
            deferred = !self.drive_on(&checking.run)?;
            ended += chrono::Duration::from_std(began.elapsed()).unwrap_or_default();
            judged = self.judge(&checking.run)?;
        }
        // A check never waits on anyone, and one that can't be taken on
        // would hold every check after it: either is closed where it stands,
        // and couldn't check, saying why.
        let stuck = matches!(judged, Judged::Open(RunWaits::Person | RunWaits::Stranded))
            .then(|| "it waited on a person, and a check runs with nobody watching".to_owned());
        if stuck.is_some() {
            self.close_check(&checking.run)?;
            judged = self.judge(&checking.run)?;
        }
        passed.recheck_driver(&judged, ended);
        let (ending, spent) = match judged {
            Judged::Open(waiting) => {
                if let RunWaits::Until(at) = waiting
                    && (!deferred || at > now)
                {
                    passed.people_until = Some(passed.people_until.map_or(at, |next| next.min(at)));
                }
                return Ok(());
            }
            Judged::Ended { ending, spent, .. } => (ending, spent),
        };
        let outcome: Outcome = match (&ending, stuck) {
            (_, Some(why)) => Err(why),
            (Ending::Answered { .. }, None) => self.decide_verdict(state, &checking),
            (ending, None) => Err(format!("its evaluator's run {}", ended_why(ending))),
        };
        let at = stamp(ended);
        let settled = self
            .decide(name, state, |state| {
                // Settled once, by whoever reads it ended first.
                if state
                    .goal
                    .checking
                    .as_ref()
                    .is_none_or(|now| now.run != checking.run)
                {
                    return Ok(Decision::answer(false));
                }
                let settlement = RecordEvent::Settled {
                    run: checking.run.clone(),
                    ending: ending.clone(),
                    through: None,
                    changed: false,
                    spent_micro_usd: spent,
                    retry_at: None,
                    at: at.clone(),
                };
                // Accounting belongs to this run. Its decision belongs only
                // to the revision that commissioned the check.
                if state.current_check().is_none() {
                    return Ok(Decision::commit(vec![settlement], true));
                }
                let (verdict, decided, couldnt) = match outcome.clone() {
                    Ok((verdict, decided)) => (Some(verdict), Some(decided), None),
                    Err(why) => (None, None, Some(why)),
                };
                // A met goal stops a loop that runs on it; one never started, or
                // the person stopped, stays as it is.
                let stops = decided == Some(VerdictAnswer::Met)
                    && goal.met == Met::Stop
                    && matches!(state.status, Status::Running | Status::Paused { .. });
                // That it couldn't check is told once, until a check answers: its
                // view says why each time. A goal met is told when it's news: the
                // first met of this goal, or the first since a miss.
                let told = match &couldnt {
                Some(why) => (state.goal.couldnts == 0)
                    .then(|| format!("{name} couldn't check its goal: {why}")),
                None if decided == Some(VerdictAnswer::Met) && !stops => met_news(state, &goal)
                    .map(|again| {
                        if again {
                            format!(
                                "{name} meets its goal again, after missing it: {}",
                                goal.says
                            )
                        } else {
                            format!(
                                "{name} met its goal: {}. It keeps working: stop it if it's done.",
                                goal.says.trim_end_matches('.')
                            )
                        }
                    }),
                None => None,
            };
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
                let mut record = vec![settlement, checked.clone()];
                let mut after = state.clone();
                after.apply(state.version + 1, &record[0]);
                after.apply(state.version + 1, &checked);
                // A check counts at the end of the window it judged, however
                // long it took to finish.
                let counts_at = instant(&checking.window.until).unwrap_or(ended);
                let mut over = over_window(name, &goal, &after, &checking.run, counts_at);
                // Missed again, as `on_miss` counts: a running loop pauses and
                // asks the person, rather than revising its plan once more.
                let in_a_row = after.goal.missed_in_a_row.saturating_add(1);
                if let Some(RecordEvent::Missed { revises, told, .. }) = &mut over
                    && state.status == Status::Running
                    && file
                        .policy
                        .on_miss
                        .pause_after
                        .is_some_and(|after| in_a_row >= after)
                {
                    *revises = false;
                    let ask = "keep it going, change the goal, or stop it";
                    told.push_str(&format!(
                        " That's {in_a_row} windows in a row, so runx paused it: {ask}."
                    ));
                    record.extend(over.take());
                    record.push(RecordEvent::Paused {
                        why: format!("it missed its goal over {in_a_row} windows in a row: {ask}"),
                        at: at.clone(),
                        run: Some(checking.run.clone()),
                        asks: None,
                    });
                }
                record.extend(over);
                if stops {
                    record.push(RecordEvent::Stopped {
                        by: Actor::Runx,
                        why: format!("its goal is met: {}", goal.says),
                        at: at.clone(),
                        told: Some(format!("{name} met its goal and stopped: {}", goal.says)),
                    });
                }
                Ok(Decision::commit(record, true))
            })?
            .0;
        if settled {
            passed.settled.push((checking.run, ending));
        }
        Ok(())
    }

    /// The verdict check run `run` returned, decided by the one rule against
    /// the subject it was given and the criteria set its revision answers:
    /// the one its first check fixed, else this one's.
    fn decide_verdict(&self, state: &LoopState, checking: &crate::state::Checking) -> Outcome {
        let run = &checking.run;
        let method = runx_runtime::skill_front::admitted_method(&self.env, &self.cwd, run)
            .map_err(|error| error.to_string())?;
        let read = |output: &str| -> Result<Value, String> {
            let (step_id, value) = self
                .last_output(run, output)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("its evaluator returned no {output}"))?;
            let step = method
                .workflow
                .steps
                .iter()
                .find(|step| step.id == step_id)
                .ok_or_else(|| format!("its evaluator has no step {step_id}"))?;
            let packet = step
                .artifacts
                .as_ref()
                .and_then(|artifacts| artifacts.packets.get(output));
            if output == VERDICT && packet.map(|schema| schema.as_str()) != Some(VERDICT_SCHEMA) {
                return Err(format!(
                    "its evaluator's step {step_id} declared no {VERDICT_SCHEMA} verdict"
                ));
            }
            Ok(if packet.is_some() {
                value.get("data").cloned().unwrap_or(Value::Null)
            } else {
                value
            })
        };
        let verdict: Verdict = serde_json::from_value(read(VERDICT)?).map_err(|error| {
            format!("its evaluator's verdict isn't a {VERDICT_SCHEMA}: {error}")
        })?;
        let criteria: Criteria = serde_json::from_value(read(CRITERIA)?).map_err(|error| {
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
    /// host drives (§10), told the miss, and given it when it declares
    /// `missed`. What it proposes waits for the person. A miss of a goal
    /// edited since owes nothing; one whose revise can't start says why
    /// once and is owed no longer.
    pub(crate) fn revise_when_owed(
        &self,
        name: &LoopName,
        state: &mut LoopState,
        file: &LoopFile,
        now: DateTime<Utc>,
    ) -> Result<(), LoopError> {
        let began = std::time::Instant::now();
        let (Some(owed), Some(goal)) = (state.goal.revise_owed.clone(), &file.goal) else {
            return Ok(());
        };
        let Some(method) = &goal.revise else {
            return Ok(());
        };
        if owed.goal != goal.digest() {
            return Ok(());
        }
        // One already open takes the miss up when it ends.
        if state.people.contains_key(method) {
            return Ok(());
        }
        let Some(revision) = state.active_token() else {
            return Ok(());
        };
        let failures = state
            .goal
            .last
            .as_ref()
            .map(|last| last.failures.clone())
            .unwrap_or_default();
        let now_text = stamp(now);
        let mut told = vec![context::missed(
            name.as_str(),
            goal,
            &owed.window,
            &failures,
            &now_text,
        )?];
        told.extend(last_checked(name, state, file, &now_text)?);
        let started = self
            .revise_ready(file, method)
            .map_err(LoopError::Refused)
            .and_then(|()| {
                let skill = self
                    .skill_path(&Calls {
                        skill: file.calls.skill.clone(),
                        method: method.clone(),
                    })
                    .map_err(LoopError::Refused)?;
                let mut given = Map::new();
                if declared_inputs(&skill, method)
                    .map_err(LoopError::Refused)?
                    .contains(MISSED)
                {
                    given.insert(
                        MISSED.to_owned(),
                        missed_input(&owed.window, &goal.says, &failures),
                    );
                }
                self.start_person_run_for(
                    name,
                    method,
                    &given,
                    &Actor::Runx,
                    now + crate::pass::since(began),
                    Driven::ByItsHost,
                    (told, Some((&revision, &owed))),
                )
            });
        match started {
            // The run it started is the record's now.
            Ok(_) => *state = self.state_now(name)?,
            Err(
                error @ (LoopError::Refused(_)
                | LoopError::Invalid(_)
                | LoopError::At { .. }
                | LoopError::Unknown(_)),
            ) => {
                let why = error.to_string();
                self.decide(name, state, |state| {
                    // Owed once: one another writer settled is owed no longer.
                    if state.active_token().as_ref() != Some(&revision)
                        || state.goal.revise_owed.as_ref() != Some(&owed)
                    {
                        return Ok(Decision::answer(()));
                    }
                    Ok(Decision::commit(
                        vec![RecordEvent::Unrevised {
                            run: owed.run.clone(),
                            window: owed.window.clone(),
                            told: format!(
                                "{name} missed its goal, and its revise {method} couldn't start: {why}"
                            ),
                            why: why.clone(),
                            at: now_text.clone(),
                        }],
                        (),
                    ))
                })?;
            }
            Err(error) => return Err(error),
        }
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

/// Whether a check of `goal` that says met is news, as `state` stood before
/// it (§19.3): `Some(false)` for the goal's first met, `Some(true)` for its
/// first since a miss, none for a met like the last.
fn met_news(state: &LoopState, goal: &Goal) -> Option<bool> {
    // A goal edited since its last check is judged afresh.
    if state.goal.of.as_deref() != Some(goal.digest().as_str()) {
        return Some(false);
    }
    let Some(last_met) = state.goal.last_met.as_deref().and_then(instant) else {
        return Some(false);
    };
    state
        .goal
        .missed
        .as_ref()
        .and_then(|missed| instant(&missed.until))
        .is_some_and(|missed| missed > last_met)
        .then_some(true)
}

/// The first failures in a line, what was expected and what happened, and
/// how many more there are: the loop's view holds them all.
fn failures_line(failures: &[GoalFailure]) -> String {
    let mut line = failures
        .iter()
        .take(TOLD_FAILURES)
        .map(|failure| match (&failure.expected, &failure.actual) {
            (Some(expected), Some(actual)) => {
                format!(" {}: expected {expected}, got {actual}.", failure.criterion)
            }
            _ => format!(" {}: couldn't tell.", failure.criterion),
        })
        .collect::<String>();
    if failures.len() > TOLD_FAILURES {
        line.push_str(&format!(" And {} more.", failures.len() - TOLD_FAILURES));
    }
    line
}

/// The miss as a `revise` that declares `missed` is given it.
fn missed_input(window: &Window, says: &str, failures: &[GoalFailure]) -> Value {
    json!({
        "window": {"from": window.from, "until": window.until},
        "says": says,
        "failures": failures,
    })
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

/// The goal as the person wrote it, as a wake's mandate holds it (§6): its
/// words and its window; none when the loop's file has no goal.
pub(crate) fn goal_words(file: &LoopFile) -> Option<Value> {
    let goal = file.goal.as_ref()?;
    Some(json!({
        "says": goal.says,
        "window": goal.window.to_string(),
    }))
}

/// How the goal's last check came out, with since when, as its own context
/// entry: what a check found is evidence from a run, never the person's
/// mandate, and its failures can quote what came from outside. None before
/// the goal, as its file has it now, is checked.
pub(crate) fn last_checked(
    name: &LoopName,
    state: &LoopState,
    file: &LoopFile,
    now: &str,
) -> Result<Option<runx_contracts::ContextEntry>, LoopError> {
    let Some(goal) = &file.goal else {
        return Ok(None);
    };
    // A check of a goal edited since says nothing of this one.
    if state.goal.of.as_deref() != Some(goal.digest().as_str()) {
        return Ok(None);
    }
    let Some(last) = &state.goal.last else {
        return Ok(None);
    };
    context::checked(
        name.as_str(),
        &json!({
            "answer": last.answer(),
            "at": last.at,
            "since": state.goal.since,
            "window": last.window,
            "failures": last.failures,
            "couldnt": last.couldnt,
        }),
        now,
    )
    .map(Some)
}
