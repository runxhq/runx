//! The open turns of a paused run, held for an agent that works them from
//! outside the run. The run is bound once; each action drives the run to the
//! turn it names, by address, and acts there, so a call runs at the agent
//! step, under its runtime, at whatever depth the step runs. A turn a call
//! opens in a child skill is reached the same way.
//!
//! The session is the run's one driver, and holds the run's driver lock for
//! as long as it is open. A call is admitted and claimed in
//! order under the driver, executes apart from it, concurrently with the
//! session's other admitted calls, and is recorded under it again. Where a
//! call may reach the workspace it takes the workspace's lock, as every run's
//! steps do (`workspace_lock.rs`): a native read shares it, and a command, a
//! process runx waits on or a native file change holds it alone, inside a
//! child run too. A cancel acts on one call
//! while it executes, through the stops the run's calls register at any
//! depth, and waits for nothing. Completing or failing a turn's act waits
//! only for that turn's own calls, so one lead's completion goes ahead with
//! a sibling still running (D36). Every other action waits until no call is
//! executing, so it reads the run as its calls left it. A person's answer
//! brought while the session drives the run reaches it through the run's
//! inbox, which each action under the driver applies first.

use std::collections::BTreeSet;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use runx_contracts::{JsonObject, JsonValue, ResolutionRequest, TurnCallResult, TurnStatus};

use super::workflow::{RunHost, TurnAct, TurnActed, TurnAction};
use super::{BoundRun, SkillRunError, invalid};
use crate::RuntimeError;
use crate::execution::engine::turn::Admission;
use crate::execution::engine::{CallCancel, CallPool, CallStops, ReceiptTally};
use crate::execution::orchestrator::RunResult;

/// What a turn of the run's own is taken as executing while its run goes on
/// from its act's answer, in place of a call's index: the turn makes no
/// further call, and every action that waits for quiet waits for it.
const COMPLETING: u32 = u32::MAX;

pub struct TurnSession {
    run: BoundRun,
    /// Held while the session admits a call, records one, or does anything
    /// else that writes the run.
    driver: Mutex<()>,
    /// The calls executing apart from the driver, by turn and index.
    in_flight: Mutex<BTreeSet<(String, u32)>>,
    /// Signalled whenever a call's execution ends.
    settled: Condvar,
    /// Where each call the session's run executes is registered, at any
    /// depth, so its host can cancel it alone.
    stops: Arc<CallStops>,
    shared: SessionShared,
    /// The agent that works the run's turns, as its channel knows it.
    by: runx_contracts::Actor,
}

/// What every pass of a session draws from: the run's one receipt tally,
/// so no pass counts what another did and none takes what another took, and
/// its one pool of calls executing at once.
#[derive(Default)]
pub(super) struct SessionShared {
    pub(super) receipts: Arc<ReceiptTally>,
    pub(super) pool: Arc<CallPool>,
}

impl std::fmt::Debug for TurnSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TurnSession")
            .field("run", &self.run_id())
            .finish_non_exhaustive()
    }
}

impl TurnSession {
    /// Hold `run`'s open turns. The run must wait on one, and be one the host
    /// it is attached to drives.
    pub(crate) fn open(run: BoundRun, by: runx_contracts::Actor) -> Result<Self, SkillRunError> {
        let session = Self {
            run,
            by,
            driver: Mutex::new(()),
            in_flight: Mutex::new(BTreeSet::new()),
            settled: Condvar::new(),
            stops: Arc::new(CallStops::default()),
            shared: SessionShared::default(),
        };
        let turn = session
            .waiting()?
            .into_iter()
            .find_map(|request| match request {
                ResolutionRequest::Turn { id, .. } => Some(id),
                _ => None,
            })
            .ok_or_else(|| invalid(format!("run {} has no open turn", session.run_id())))?;
        session.status(turn.as_str())?;
        Ok(session)
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        self.run.run_id()
    }

    /// Where the run's receipts go, when its host named a directory.
    #[must_use]
    pub fn receipt_dir(&self) -> Option<&std::path::Path> {
        self.run.request.receipt_dir.as_deref()
    }

    /// Everything the run waits on, by address: each open turn's act, and
    /// each ask, approval or retry beneath them.
    pub fn waiting(&self) -> Result<Vec<ResolutionRequest>, SkillRunError> {
        let _driver = self.quiet();
        self.run
            .waiting()?
            .iter()
            .map(|request| {
                serde_json::to_value(&request.value)
                    .and_then(serde_json::from_value)
                    .map_err(|source| {
                        RuntimeError::json("reading a pending request", source).into()
                    })
            })
            .collect()
    }

    /// What the session's workspace holds, as `skill_call`'s words tell
    /// its host: none where it holds nothing.
    pub fn holds(&self) -> Option<String> {
        crate::tools::native::holds(self.run.workspace.env(), self.run.workspace.cwd())
    }

    /// The address of the run's own open turn, which an attached host's
    /// session works: the run's turn, never a child's.
    pub fn own_turn(&self) -> Result<Option<String>, SkillRunError> {
        Ok(self
            .waiting()?
            .into_iter()
            .find_map(|request| match request {
                ResolutionRequest::Turn { id, .. } if !id.as_str().contains('#') => {
                    Some(id.as_str().to_owned())
                }
                _ => None,
            }))
    }

    /// Close a session's turn at `turn`, once every call it made has
    /// settled: answer it with what its host, `host` where it is known,
    /// made, and the run seals completed. One with a call still waiting
    /// stays open, and is taken further and closed once that settles
    /// (surface.md section 4).
    pub fn close(
        &self,
        turn: &str,
        host: Option<&runx_contracts::TurnHost>,
    ) -> Result<Option<RunResult>, SkillRunError> {
        let status = self.status(turn)?;
        if status.calls.iter().any(|call| {
            matches!(
                call.outcome,
                runx_contracts::TurnCallViewOutcome::Pending { .. }
            )
        }) {
            return Ok(None);
        }
        let summary = match status.calls.len() {
            0 => "Its host attached and made no call.".to_owned(),
            1 => "Its host made 1 call.".to_owned(),
            made => format!("Its host made {made} calls."),
        };
        let mut answer = JsonValue::Object(JsonObject::from([(
            "summary".to_owned(),
            JsonValue::String(summary),
        )]));
        if let Some(host) = host {
            answer = crate::execution::outcome::with_stated_host(answer, host).map_err(invalid)?;
        }
        let JsonValue::Object(answer) = answer else {
            return Err(invalid("a session's answer is an object"));
        };
        self.complete(turn, answer).map(Some)
    }

    /// The turn at `turn` as its agent reads it: its act, its tools and its
    /// calls.
    pub fn status(&self, turn: &str) -> Result<TurnStatus, SkillRunError> {
        let driver = self.quiet();
        match self.pass(&driver, turn, TurnAction::Status)?.0 {
            TurnActed::Status(status) => Ok(*status),
            _ => Err(invalid("reading a turn did something else")),
        }
    }

    #[cfg(feature = "mcp")]
    pub(crate) fn inspect_call(
        &self,
        turn: &str,
        index: u32,
    ) -> Result<Option<runx_contracts::TurnCallView>, SkillRunError> {
        let driver = self.quiet();
        match self.pass(&driver, turn, TurnAction::InspectCall(index))?.0 {
            TurnActed::InspectedCall(call) => Ok(call.map(|call| *call)),
            _ => Err(invalid("reading a turn's call did something else")),
        }
    }

    /// A page of what `locator` names in the turn at `turn`: an entry of
    /// its act's context, an input of its act, or a call it made.
    pub fn read(
        &self,
        turn: &str,
        locator: &str,
        offset: u64,
        limit: Option<u64>,
    ) -> Result<runx_contracts::TurnReadPage, SkillRunError> {
        let driver = self.quiet();
        let action = TurnAction::Read {
            locator: locator.to_owned(),
            offset,
            limit,
        };
        match self.pass(&driver, turn, action)?.0 {
            TurnActed::Read(page) => Ok(*page),
            _ => Err(invalid("reading a turn did something else")),
        }
    }

    /// Make the call the turn at `turn` offers as `tool`; the run admits,
    /// executes and records it. A `call_id` pins the call: made again with
    /// it, the recorded call returns rather than running twice. Calls made
    /// at once execute at once, each taking the workspace's lock where it may
    /// reach the workspace.
    pub fn call(
        &self,
        turn: &str,
        tool: &str,
        call_id: Option<&str>,
        input: JsonObject,
    ) -> Result<TurnCallResult, SkillRunError> {
        let admitted = {
            let driver = self.lock(&self.driver);
            if self
                .lock(&self.in_flight)
                .contains(&(turn.to_owned(), COMPLETING))
            {
                return Err(invalid(format!(
                    "the act of turn {turn} is being answered; it makes no further call"
                )));
            }
            let action = TurnAction::Admit {
                tool: tool.to_owned(),
                call_id: call_id.map(str::to_owned),
                input,
            };
            let admission = match self.pass(&driver, turn, action)?.0 {
                TurnActed::Admitted(admission) => *admission,
                _ => return Err(invalid("a turn call did something else")),
            };
            match admission {
                Admission::Settled(result) => return Ok(*result),
                Admission::Admitted(admitted) => {
                    self.lock(&self.in_flight)
                        .insert((turn.to_owned(), admitted.index()));
                    *admitted
                }
            }
        };
        let index = admitted.index();
        let executed = self.execute(turn, admitted);
        let concluded = executed.and_then(|executed| {
            let driver = self.lock(&self.driver);
            match self
                .pass(&driver, turn, TurnAction::Conclude(Box::new(executed)))?
                .0
            {
                TurnActed::Call(result) => Ok(*result),
                _ => Err(invalid("a turn call did something else")),
            }
        });
        self.lock(&self.in_flight).remove(&(turn.to_owned(), index));
        self.settled.notify_all();
        concluded
    }

    /// Answer the act of the turn at `turn` with `output`; the run continues
    /// as far as it goes.
    pub fn complete(&self, turn: &str, output: JsonObject) -> Result<RunResult, SkillRunError> {
        self.finish(turn, JsonValue::Object(output))
    }

    /// End the act of the turn at `turn` as failed, saying why, and naming
    /// the requirement its agent harness couldn't meet when that's why; its step
    /// fails and the run continues as far as that goes.
    pub fn fail(
        &self,
        turn: &str,
        reason: &str,
        unsupported: Option<runx_contracts::TurnRequirement>,
    ) -> Result<RunResult, SkillRunError> {
        if reason.trim().is_empty() {
            return Err(invalid("a failed act says why"));
        }
        self.finish(
            turn,
            crate::execution::outcome::failed_answer(reason.to_owned(), unsupported),
        )
    }

    /// End the act of the turn at `turn` with `answer`, in the phases a call
    /// takes (D36). Under the driver, once the turn's own calls are quiet,
    /// the run's continuation from the act is taken as executing at the
    /// call whose child run holds the turn, so no other pass takes that call
    /// further meanwhile. Apart from the driver, the run goes on from the
    /// answer as far as it goes, recording nothing above that child run, so
    /// a sibling's calls are admitted and recorded while it does. Under the
    /// driver again, the calls above it record what it came to. A turn of
    /// the run's own has no call above it: its run goes on apart from the
    /// driver, and there is nothing left to record.
    fn finish(&self, turn: &str, answer: JsonValue) -> Result<RunResult, SkillRunError> {
        let leading = super::workflow::leading_call(turn);
        let executing = leading
            .clone()
            .unwrap_or_else(|| (turn.to_owned(), COMPLETING));
        {
            let _driver = self.quiet_at(turn);
            self.lock(&self.in_flight).insert(executing.clone());
        }
        let continued = self.continue_from(turn, answer, leading.is_some(), &executing);
        self.lock(&self.in_flight).remove(&executing);
        self.settled.notify_all();
        let continued = continued?;
        if leading.is_none() {
            return Ok(continued);
        }
        let _driver = self.lock(&self.driver);
        let mut host = RunHost::acting(TurnAct {
            turn: turn.to_owned(),
            by: self.by.clone(),
            action: TurnAction::Settle,
        })
        .in_session(Arc::clone(&self.stops), &self.shared, self.in_flight_now());
        self.run.advance(&mut host)
    }

    /// Go on from the act of the turn at `turn` with `answer`, apart from
    /// the driver: `apart` for a turn in a child run, whose pass records
    /// nothing above that run.
    fn continue_from(
        &self,
        turn: &str,
        answer: JsonValue,
        apart: bool,
        executing: &(String, u32),
    ) -> Result<RunResult, SkillRunError> {
        let mut in_flight = self.in_flight_now();
        in_flight.remove(executing);
        let mut host = RunHost::acting(TurnAct {
            turn: turn.to_owned(),
            by: self.by.clone(),
            action: TurnAction::Continue { answer, apart },
        })
        .in_session(Arc::clone(&self.stops), &self.shared, in_flight);
        let result = self.run.advance(&mut host)?;
        match host.acted() {
            Some(_) => Ok(result),
            None => Err(invalid(format!(
                "run {} did not reach turn {turn}",
                self.run_id()
            ))),
        }
    }

    /// Cancel the call at `address`, `<step>/<n>` in its run, a turn's or a
    /// script's, at any depth of the run, while it executes. One that hasn't
    /// started, or only reads, settles `cancelled`, and a read in flight is
    /// stopped; an effect in flight settles as it actually ends, with the
    /// cancel recorded beside it. A skill call's cancel reaches its child run
    /// by the same rule, and the child seals killed. It waits for nothing:
    /// whichever driver records the call records the cancel.
    pub fn cancel(&self, address: &str) -> Result<CallCancel, SkillRunError> {
        self.stops.cancel(address).ok_or_else(|| {
            invalid(format!(
                "run {} is executing no call {address}; a call that waits on a person is answered, or declined",
                self.run_id()
            ))
        })
    }

    /// Execute an admitted call apart from the driver.
    fn execute(
        &self,
        turn: &str,
        admitted: crate::execution::engine::turn::AdmittedCall,
    ) -> Result<crate::execution::engine::turn::ExecutedCall, SkillRunError> {
        let mut host = RunHost::acting(TurnAct {
            turn: turn.to_owned(),
            by: self.by.clone(),
            action: TurnAction::Execute(Box::new(admitted)),
        })
        .in_session(Arc::clone(&self.stops), &self.shared, self.in_flight_now());
        self.run.advance(&mut host)?;
        match host.acted() {
            Some(TurnActed::Executed(executed)) => Ok(*executed),
            Some(_) => Err(invalid("a turn call did something else")),
            None => Err(invalid(format!(
                "run {} did not reach turn {turn}",
                self.run_id()
            ))),
        }
    }

    /// Drive the run to the turn at `turn` and do `action` there, under the
    /// driver.
    fn pass(
        &self,
        _driver: &MutexGuard<'_, ()>,
        turn: &str,
        action: TurnAction,
    ) -> Result<(TurnActed, RunResult), SkillRunError> {
        let mut host = RunHost::acting(TurnAct {
            turn: turn.to_owned(),
            by: self.by.clone(),
            action,
        })
        .in_session(Arc::clone(&self.stops), &self.shared, self.in_flight_now());
        let result = self.run.advance(&mut host)?;
        let acted = host
            .acted()
            .ok_or_else(|| invalid(format!("run {} did not reach turn {turn}", self.run_id())))?;
        Ok((acted, result))
    }

    /// The driver, once no call of the turn at `turn` is executing: a turn
    /// still waits for its own calls, and never for another turn's, so one
    /// lead's completion goes ahead with a sibling still running (D36).
    fn quiet_at(&self, turn: &str) -> MutexGuard<'_, ()> {
        let mut in_flight = self.lock(&self.in_flight);
        while in_flight.iter().any(|(of, _)| of == turn) {
            in_flight = self
                .settled
                .wait(in_flight)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(in_flight);
        self.lock(&self.driver)
    }

    /// The driver, once no call is executing.
    fn quiet(&self) -> MutexGuard<'_, ()> {
        let mut in_flight = self.lock(&self.in_flight);
        while !in_flight.is_empty() {
            in_flight = self
                .settled
                .wait(in_flight)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(in_flight);
        self.lock(&self.driver)
    }

    fn in_flight_now(&self) -> BTreeSet<(String, u32)> {
        self.lock(&self.in_flight).clone()
    }

    fn lock<'a, T>(&self, mutex: &'a Mutex<T>) -> MutexGuard<'a, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;

    use runx_contracts::{
        CallTarget, CloseOutcome, JsonObject, JsonValue, ResolutionRequest, ResumeDocument,
        RunClose, RunOutcome, SealReason, TurnCallOutcome,
    };

    use crate::execution::orchestrator::{
        DrivePolicy, LocalOrchestrator, ResumeRequest, RunResult, SkillRunRequest, TurnRequest,
    };
    use crate::execution::run_record::{
        CallOutcome, CallRecord, PendingRequest, RunLog, request_digest, waiting_requests,
    };
    use crate::kernel::store::KernelStore;
    use crate::paths::{RUNX_CWD_ENV, RunxPaths};

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn env(root: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([(RUNX_CWD_ENV.to_owned(), root.display().to_string())])
    }

    /// Answer the request run `run_id` waits on at `address` with `value`
    /// in `lane`, bound to that request's digest.
    fn answer(
        root: &Path,
        run_id: &str,
        lane: &str,
        address: &str,
        value: serde_json::Value,
    ) -> TestResult<RunResult> {
        let store = KernelStore::for_project(&RunxPaths::resolve(&env(root), root))?;
        let digest = waiting_requests(&store, run_id)?
            .into_iter()
            .find(|request| request.id == address)
            .ok_or("the run waits on no such request")?
            .digest;
        Ok(LocalOrchestrator::default().resume(&ResumeRequest {
            run_id: run_id.to_owned(),
            answers: crate::execution::orchestrator::Answers {
                document: serde_json::from_value(serde_json::json!({
                    lane: { address: { "request_digest": digest, "value": value } }
                }))?,
                by: runx_contracts::Answerers::terminal("person".into()),
            },
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })?)
    }

    #[test]
    fn a_close_seals_the_run_and_leaves_its_unsettled_call_unconfirmed() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let (run_id, log) = paused_with_unsettled_call(root)?;
        LocalOrchestrator::default().resume(&ResumeRequest {
            run_id,
            answers: crate::execution::orchestrator::Answers {
                document: ResumeDocument {
                    close: Some(RunClose {
                        outcome: CloseOutcome::Superseded,
                    }),
                    ..ResumeDocument::default()
                },
                by: runx_contracts::Answerers::terminal("person".into()),
            },
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })?;
        let record = log.load()?.ok_or("the run has a record")?;
        let sealed = record.sealed.ok_or("the close seals the run")?;
        assert_eq!(sealed.receipt.seal.outcome, RunOutcome::Superseded);
        assert_eq!(sealed.receipt.seal.reason, Some(SealReason::HostClosed));
        assert!(
            matches!(log.calls("answer", 1)?.as_slice(), [call] if matches!(call.outcome, CallOutcome::Claimed(_))),
            "the claimed call stays unconfirmed"
        );
        Ok(())
    }

    #[test]
    fn a_close_seals_a_run_that_stopped_between_steps_under_a_changed_package() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let (run_id, log) = paused_with_unsettled_call(root)?;
        // The package changed since the run started, and its driver stopped
        // between steps.
        fs::write(
            root.join("turn-demo/SKILL.md"),
            "---\nname: turn-demo\ndescription: Digests, then answers.\n---\n# Turn demo\n\nChanged since.\n",
        )?;
        log.load()?;
        log.record_skipped(vec!["elsewhere".to_owned()])?;
        let close = |document: serde_json::Value| {
            LocalOrchestrator::default()
                .resume(&ResumeRequest {
                    run_id: run_id.clone(),
                    answers: crate::execution::orchestrator::Answers {
                        document: serde_json::from_value(document)?,
                        by: runx_contracts::Answerers::terminal("person".into()),
                    },
                    receipt_dir: Some(root.join("receipts")),
                    env: env(root),
                    cwd: root.to_path_buf(),
                    drive: DrivePolicy::HostDriven,
                    package_digest: None,
                    closure_digest: None,
                })
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
        };
        let alone = close(serde_json::json!({
            "close": {"outcome": "declined"},
            "approvals": {"answer/0/retry": {"request_digest": "sha256:r", "value": {"retry": true}}}
        }))
        .err()
        .ok_or("a close comes alone")?;
        assert!(alone.to_string().contains("comes alone"), "{alone}");

        let closed = close(serde_json::json!({"close": {"outcome": "declined"}}))?;
        assert!(!closed.succeeded());
        let sealed = log
            .load()?
            .ok_or("the run has a record")?
            .sealed
            .ok_or("the close seals the run")?;
        assert_eq!(sealed.receipt.seal.outcome, RunOutcome::Declined);
        assert_eq!(sealed.receipt.seal.reason, Some(SealReason::HostClosed));
        let again = close(serde_json::json!({"close": {"outcome": "declined"}}))
            .err()
            .ok_or("a sealed run does not close again")?;
        assert!(again.to_string().contains("is sealed"), "{again}");
        Ok(())
    }

    #[test]
    fn a_stopped_call_admits_nothing_and_the_next_call_runs() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let (run_id, log) = paused_with_unsettled_call(root)?;
        let session = LocalOrchestrator::default().open_turns(&TurnRequest {
            run_id,
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
        })?;
        let input = || {
            serde_json::from_value::<JsonObject>(
                serde_json::json!({"value": "again", "encoding": "utf8_text"}),
            )
        };
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let stopped = crate::interrupt::while_working(&cancelled, || {
            session
                .call("answer", "data_digest", Some("stopped"), input()?)
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
        })
        .err()
        .ok_or("a stopped driver admits no call")?;
        assert!(stopped.to_string().contains("stopped before"), "{stopped}");
        let record = log.load()?.ok_or("the run has a record")?;
        assert_eq!(
            log.calls("answer", 1)?.len(),
            1,
            "the stop recorded nothing"
        );
        assert!(record.sealed.is_none());

        let next = session.call("answer", "data_digest", Some("next"), input()?)?;
        assert_eq!(next.index, 1);
        Ok(())
    }

    /// A run paused at its turn, whose call 0 a driver claimed and stopped
    /// before it settled.
    fn paused_with_unsettled_call(root: &Path) -> TestResult<(String, RunLog)> {
        let skill = root.join("turn-demo");
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: turn-demo\ndescription: Digests, then answers.\n---\n# Turn demo\n\n## Agent task: answer\n\nDigest, then answer.\n",
        )?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [data.digest]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
        )?;
        let started = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env(root),
                cwd: root.to_path_buf(),
                drive: DrivePolicy::HostDriven,
            },
            None,
            None,
            None,
        )?;
        let run_id = started
            .output
            .as_object()
            .and_then(|output| output.get("run_id"))
            .and_then(JsonValue::as_str)
            .ok_or("missing run_id")?
            .to_owned();

        // A driver claimed call 0 and stopped before it settled.
        let store = KernelStore::for_project(&RunxPaths::resolve(&env(root), root))?;
        let log = RunLog::open(Arc::clone(&store), run_id.clone())?;
        log.load()?;
        let turn = waiting_requests(&store, &run_id)?.remove(0);
        let retry = ResolutionRequest::Retry {
            id: "answer/0/retry".into(),
            reason: "call 0 has not settled".into(),
            retry_after_seconds: 0,
            resend: runx_contracts::RetryResend::Safe,
        };
        log.record_call(&CallRecord {
            step_id: "answer",
            attempt: 1,
            turn: Some(&turn),
            index: 0,
            call_id: None,
            target: &CallTarget::Tool {
                tool: "data.digest".into(),
            },
            context: &[],
            input: &serde_json::from_value(
                serde_json::json!({"value": "hello", "encoding": "utf8_text"}),
            )?,
            outcome: &CallOutcome::Claimed(PendingRequest {
                id: "answer/0/retry".to_owned(),
                value: serde_json::from_value(serde_json::to_value(&retry)?)?,
                digest: request_digest(&retry)?,
                changes: false,
            }),
            outputs: &[],
            standing: None,
            answers: &[],
            cancelled: false,
            inline_bound: None,
            reuse: None,
            reuse_identity: None,
            durability: crate::kernel::store::Durability::Ordered,
            effect: crate::execution::run_record::Leaves::World,
            links: false,
            given: runx_contracts::ArtifactLabels::CONFIGURED_MODEL,
        })?;
        Ok((run_id, log))
    }

    #[test]
    fn a_call_that_did_not_settle_runs_again_only_on_its_acknowledgement() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let (run_id, log) = paused_with_unsettled_call(root)?;

        let session = LocalOrchestrator::default().open_turns(&TurnRequest {
            run_id: run_id.clone(),
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
        })?;
        let address = "answer";
        assert!(matches!(
            &session.status(address)?.calls[0].outcome,
            runx_contracts::TurnCallViewOutcome::Pending { waiting, .. } if matches!(waiting.as_slice(), [ResolutionRequest::Retry { .. }])
        ));
        let early = session
            .complete(
                address,
                JsonObject::from([("answer".to_owned(), JsonValue::String("early".to_owned()))]),
            )
            .err()
            .ok_or("a turn with an unsettled call cannot complete")?;
        assert!(
            early
                .to_string()
                .contains("each of its calls has settled, and call 0 has not"),
            "{early}"
        );
        // A person's answer reaches the open session through the run's
        // inbox, checked as it's delivered: anything but `{"retry": true}`
        // or `{"retry": false}` is refused there (changed 11 November: an
        // open session refused any answer as a second driver's, and then
        // anything but the acknowledgement, until `{"retry": false}` was
        // ruled a person's way to leave the call failed).
        let held = answer(
            root,
            &run_id,
            "approvals",
            "answer/0/retry",
            serde_json::json!({"retry": "again"}),
        )
        .err()
        .ok_or("only a retry's answer is delivered")?;
        assert!(held.to_string().contains(r#"{"retry": false}"#), "{held}");
        drop(session);

        let refused = answer(
            root,
            &run_id,
            "approvals",
            "answer/0/retry",
            serde_json::json!({"retry": "again"}),
        )
        .err()
        .ok_or("only the acknowledgement runs the call again")?;
        assert!(
            refused.to_string().contains(r#"{"retry": false}"#),
            "{refused}"
        );
        let agent = answer(
            root,
            &run_id,
            "answers",
            "answer/0/retry",
            serde_json::json!({"retry": true}),
        )
        .err()
        .ok_or("a retry is the person's to acknowledge")?;
        assert!(agent.to_string().contains("under approvals"), "{agent}");

        let settled = answer(
            root,
            &run_id,
            "approvals",
            "answer/0/retry",
            serde_json::json!({"retry": true}),
        )?;
        assert!(settled.needs_resolution());
        let session = open(root, &run_id)?;
        assert!(matches!(
            &session.status(address)?.calls[0].outcome,
            runx_contracts::TurnCallViewOutcome::Completed { .. }
        ));
        // The acknowledgement is recorded once.
        let record = log.load()?.ok_or("the run has a record")?;
        assert_eq!(
            record
                .answers
                .iter()
                .filter(|answer| answer.request_id == "answer/0/retry")
                .count(),
            1
        );
        let sealed = session.complete(
            address,
            JsonObject::from([(
                "answer".to_owned(),
                JsonValue::String("digested".to_owned()),
            )]),
        )?;
        assert!(sealed.succeeded(), "{:?}", sealed.output);
        Ok(())
    }

    #[test]
    fn an_answer_admitted_before_a_crash_is_used_by_the_next_resume() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let skill = root.join("asks");
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: asks\ndescription: Asks, then answers.\n---\n# Asks\n\n## Agent task: answer\n\nAsk, then answer.\n",
        )?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          ask: true\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
        )?;
        let started = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env(root),
                cwd: root.to_path_buf(),
                drive: DrivePolicy::HostDriven,
            },
            None,
            None,
            None,
        )?;
        let run_id = started
            .output
            .as_object()
            .and_then(|output| output.get("run_id"))
            .and_then(JsonValue::as_str)
            .ok_or("missing run_id")?
            .to_owned();
        let session = LocalOrchestrator::default().open_turns(&TurnRequest {
            run_id: run_id.clone(),
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
        })?;
        session.call(
            "answer",
            "ask_human",
            Some("ask-1"),
            serde_json::from_value(serde_json::json!({"reason": "Go on?"}))?,
        )?;
        drop(session);

        // A resume admitted the person's approval and stopped before the
        // call went further.
        let store = KernelStore::for_project(&RunxPaths::resolve(&env(root), root))?;
        let ask = waiting_requests(&store, &run_id)?
            .into_iter()
            .find(|request| request.id == "answer/0")
            .ok_or("the call waits on its ask")?;
        let log = RunLog::open(Arc::clone(&store), run_id.clone())?;
        log.record_answer(&crate::execution::run_record::Answer {
            request_id: ask.id.clone(),
            request_digest: ask.digest.clone(),
            value: serde_json::from_value(serde_json::json!({"approved": true}))?,
            by: runx_contracts::Actor::person_at_terminal("person".into()),
            input_digest: None,
            gate: None,
        })?;
        let read =
            crate::execution::run_record::test_reads::read_run(&env(root), root, &run_id, None)?;
        assert!(read.events.iter().any(|record| matches!(
            &record.event,
            runx_contracts::RunEventFact::Answered { address, by, .. }
                if by.is_person() && address.as_str() == "answer/0"
        )));
        assert_eq!(read.run.state, runx_contracts::RunState::Paused);

        // The next resume brings nothing and uses the recorded answer.
        let resume = |document: serde_json::Value| {
            LocalOrchestrator::default()
                .resume(&ResumeRequest {
                    run_id: run_id.clone(),
                    answers: crate::execution::orchestrator::Answers {
                        document: serde_json::from_value(document)?,
                        by: runx_contracts::Answerers::terminal("person".into()),
                    },
                    receipt_dir: Some(root.join("receipts")),
                    env: env(root),
                    cwd: root.to_path_buf(),
                    drive: DrivePolicy::HostDriven,
                    package_digest: None,
                    closure_digest: None,
                })
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
        };
        resume(serde_json::json!({}))?;
        assert!(log.admitted()?.is_empty(), "the call used the answer");
        let session = LocalOrchestrator::default().open_turns(&TurnRequest {
            run_id: run_id.clone(),
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
        })?;
        assert!(matches!(
            &session.status("answer")?.calls[0].outcome,
            runx_contracts::TurnCallViewOutcome::Completed { .. }
        ));
        drop(session);

        // Delivered again, it's the answer the run took: accepted, and
        // nothing applies twice.
        resume(serde_json::json!({
            "approvals": {"answer/0": {"request_digest": ask.digest, "approved": true}}
        }))?;
        let session = LocalOrchestrator::default().open_turns(&TurnRequest {
            run_id: run_id.clone(),
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
        })?;
        assert!(matches!(
            session.status("answer")?.calls.as_slice(),
            [call] if matches!(call.outcome, runx_contracts::TurnCallViewOutcome::Completed { .. })
        ));
        drop(session);

        // A different answer to it answers nothing the run still waits on.
        let declined = resume(serde_json::json!({
            "approvals": {"answer/0": {"request_digest": ask.digest, "approved": false}}
        }))
        .err()
        .ok_or("the request is answered")?;
        assert!(
            declined.to_string().contains("names no request"),
            "{declined}"
        );
        Ok(())
    }

    #[test]
    fn a_skill_calls_act_is_its_child_runs_act() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let child = root.join("child");
        fs::create_dir_all(&child)?;
        fs::write(
            child.join("SKILL.md"),
            "---\nname: child\ndescription: Digests.\n---\n# Child\n\nDigest.\n",
        )?;
        fs::write(
            child.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  digest:\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: child\n          encoding: utf8_text\n",
        )?;
        let skill = root.join("parent");
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: parent\ndescription: Calls its child.\n---\n# Parent\n\n## Agent task: answer\n\nCall the child, then answer.\n",
        )?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          skills: [../child]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
        )?;
        let started = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env(root),
                cwd: root.to_path_buf(),
                drive: DrivePolicy::HostDriven,
            },
            None,
            None,
            None,
        )?;
        let run_id = started
            .output
            .as_object()
            .and_then(|output| output.get("run_id"))
            .and_then(JsonValue::as_str)
            .ok_or("missing run_id")?
            .to_owned();
        let session = LocalOrchestrator::default().open_turns(&TurnRequest {
            run_id: run_id.clone(),
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
        })?;
        let input = |value: serde_json::Value| serde_json::from_value::<JsonObject>(value);

        let called = session.call(
            "answer",
            "skill__child",
            None,
            input(serde_json::json!({"act": {"purpose": "check the release notes"}}))?,
        )?;
        assert!(
            matches!(called.outcome, TurnCallOutcome::Completed { .. }),
            "{called:?}"
        );
        let store = KernelStore::for_project(&RunxPaths::resolve(&env(root), root))?;
        let child = RunLog::open(store, format!("{run_id}/answer/0"))?
            .load()?
            .ok_or("the call started its child run")?;
        assert_eq!(
            child.act.map(|act| act.purpose.as_str().to_owned()),
            Some("check the release notes".to_owned())
        );

        let malformed = session.call(
            "answer",
            "skill__child",
            None,
            input(serde_json::json!({"act": {"purpose": ""}}))?,
        )?;
        assert!(
            matches!(&malformed.outcome, TurnCallOutcome::Refused { reason } if reason.as_str().contains("act")),
            "{malformed:?}"
        );
        Ok(())
    }

    /// A run of a one-turn skill that reads and writes files, waiting on its
    /// turn, and the session that works it.
    fn files_session(root: &Path) -> TestResult<(String, Arc<super::TurnSession>)> {
        session_offering(root, "files-demo", "[fs.read, fs.write]")
    }

    /// The session of a run of package `name` at its turn `answer`, which
    /// offers `tools`.
    fn session_offering(
        root: &Path,
        name: &str,
        tools: &str,
    ) -> TestResult<(String, Arc<super::TurnSession>)> {
        let skill = root.join(name);
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Works a turn.\n---\n# {name}\n\n## Agent task: answer\n\nWork the turn, then answer.\n"
            ),
        )?;
        fs::write(
            skill.join("run.yaml"),
            format!(
                "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: {tools}\n        inputs: $input\n        outputs:\n          answer: {{type: string}}\n"
            ),
        )?;
        let started = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: None,
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env(root),
                cwd: root.to_path_buf(),
                drive: DrivePolicy::HostDriven,
            },
            None,
            None,
            None,
        )?;
        let run_id = started
            .output
            .as_object()
            .and_then(|output| output.get("run_id"))
            .and_then(JsonValue::as_str)
            .ok_or("missing run_id")?
            .to_owned();
        let session = open(root, &run_id)?;
        Ok((run_id, session))
    }

    fn open(root: &Path, run_id: &str) -> TestResult<Arc<super::TurnSession>> {
        Ok(Arc::new(LocalOrchestrator::default().open_turns(
            &TurnRequest {
                run_id: run_id.to_owned(),
                by: runx_contracts::Actor::mcp_agent(),
                receipt_dir: Some(root.join("receipts")),
                env: env(root),
                cwd: root.to_path_buf(),
            },
        )?))
    }

    fn input(value: serde_json::Value) -> TestResult<JsonObject> {
        Ok(serde_json::from_value(value)?)
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_call_at_a_turn_reads_what_moved_not_the_turn() {
        let test = concat!(
            module_path!(),
            "::a_call_at_a_turn_reads_what_moved_not_the_turn"
        );
        // The rows the last of `calls` digests made at one turn reads.
        let last = |calls: u32| -> u64 {
            let temp = tempfile::tempdir().unwrap();
            let (_, session) =
                session_offering(temp.path(), "digest-demo", "[data.digest]").unwrap();
            let mut rows = 0;
            for index in 0..calls {
                let digest = input(
                    serde_json::json!({"value": format!("call {index}"), "encoding": "utf8_text"}),
                )
                .unwrap();
                let before = crate::work_counts::snapshot().store_rows_read;
                session.call("answer", "data_digest", None, digest).unwrap();
                rows = crate::work_counts::snapshot().store_rows_read - before;
            }
            rows
        };
        let (small, large) = crate::work_counts::alone(test, || (last(10), last(100)));
        assert_eq!(
            small, large,
            "a call at a turn reads what moved since the call before it, not the turn"
        );
    }

    #[test]
    fn an_edit_whose_file_changed_after_the_person_was_asked_is_refused_naming_it() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::write(root.join("note.txt"), "one\n")?;
        let skill = root.join("edits-demo");
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: edits-demo\ndescription: Edits a file.\n---\n# Edits demo\n\n## Agent task: answer\n\nEdit, answer.\n",
        )?;
        fs::write(
            skill.join("run.yaml"),
            "minimum_runx: 0.12.0\nmethods:\n  answer:\n    steps:\n      - id: answer\n        agent: answer\n        calls:\n          tools: [fs.edit]\n        inputs: $input\n        outputs:\n          answer: {type: string}\n",
        )?;
        let started = LocalOrchestrator::default().run_skill_with_binding(
            &SkillRunRequest {
                current_context: Vec::new(),
                historical_context: Vec::new(),
                run_authority: Some(serde_json::from_value(
                    serde_json::json!({"effects": "ask", "reach": "workspace"}),
                )?),
                act: None,
                skill_path: skill,
                receipt_dir: Some(root.join("receipts")),
                run_id: None,
                answers: None,
                inputs: JsonObject::new(),
                env: env(root),
                cwd: root.to_path_buf(),
                drive: DrivePolicy::HostDriven,
            },
            None,
            None,
            None,
        )?;
        let run_id = started
            .output
            .as_object()
            .and_then(|output| output.get("run_id"))
            .and_then(JsonValue::as_str)
            .ok_or("missing run_id")?
            .to_owned();
        let session = open(root, &run_id)?;
        let waiting = session.call(
            "answer",
            "fs_edit",
            Some("edit"),
            input(
                serde_json::json!({"path": "note.txt", "edits": [{"old": "one", "new": "two"}]}),
            )?,
        )?;
        assert!(
            matches!(waiting.outcome, TurnCallOutcome::Pending { .. }),
            "{waiting:?}"
        );
        drop(session);

        // The person changes the file while the edit waits on them, then approves the edit they saw.
        fs::write(root.join("note.txt"), "one, changed\n")?;
        let store = KernelStore::for_project(&RunxPaths::resolve(&env(root), root))?;
        let digest = waiting_requests(&store, &run_id)?
            .into_iter()
            .find(|request| request.id == "answer/0/tool")
            .ok_or("the edit waits on no approval")?
            .digest;
        LocalOrchestrator::default().resume(&ResumeRequest {
            run_id: run_id.clone(),
            answers: crate::execution::orchestrator::Answers {
                document: serde_json::from_value(serde_json::json!({
                    "approvals": {"answer/0/tool": {"request_digest": digest, "approved": true}}
                }))?,
                by: runx_contracts::Answerers::terminal("person".into()),
            },
            receipt_dir: Some(root.join("receipts")),
            env: env(root),
            cwd: root.to_path_buf(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })?;

        let status = open(root, &run_id)?.status("answer")?;
        assert!(
            matches!(&status.calls[0].outcome, runx_contracts::TurnCallViewOutcome::Refused { reason } if reason.contains("note.txt") && reason.contains("read it again")),
            "{:?}",
            status.calls[0]
        );
        assert_eq!(fs::read_to_string(root.join("note.txt"))?, "one, changed\n");
        Ok(())
    }

    #[test]
    fn calls_made_at_once_execute_at_once_and_a_change_waits_to_run_alone() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        for index in 0..8 {
            fs::write(
                root.join(format!("note-{index}.txt")),
                format!("note {index}\n"),
            )?;
        }
        let (_run_id, session) = files_session(root)?;

        // While another holds the workspace's lock alone, no call reaches
        // the workspace: every call made at once is admitted, claimed and
        // executing, and none waits on another's execution to be admitted.
        let held = crate::workspace_lock::WorkspaceLock::take(
            &crate::paths::RunxPaths::resolve(&env(root), root),
            &env(root),
            crate::workspace_lock::LockMode::Alone,
        )?;
        let mut calls = Vec::new();
        for index in 0..8 {
            let session = Arc::clone(&session);
            calls.push(std::thread::spawn(move || {
                session.call(
                    "answer",
                    "fs_read",
                    Some(&format!("read-{index}")),
                    input(serde_json::json!({"path": format!("note-{index}.txt")}))
                        .map_err(|error| super::invalid(error.to_string()))?,
                )
            }));
        }
        let writer = {
            let session = Arc::clone(&session);
            std::thread::spawn(move || {
                session.call(
                    "answer",
                    "fs_write",
                    Some("write"),
                    input(serde_json::json!({"path": "out.txt", "contents": "done\n", "create": true}))
                        .map_err(|error| super::invalid(error.to_string()))?,
                )
            })
        };
        // Each call is admitted and then held at the lock, or fails before
        // it's admitted and ends, so this reads until all nine are in flight
        // or one has ended.
        while session.in_flight_now().len() < 9 {
            assert!(
                !calls
                    .iter()
                    .chain(std::iter::once(&writer))
                    .any(std::thread::JoinHandle::is_finished),
                "nine calls admitted at once: {:?}",
                session.in_flight_now()
            );
            std::thread::yield_now();
        }
        assert!(
            !root.join("out.txt").exists(),
            "nothing ran while the lock was held"
        );
        drop(held);

        for call in calls.into_iter().chain(std::iter::once(writer)) {
            let called = call.join().map_err(|_| "a call panicked")??;
            assert!(
                matches!(called.outcome, TurnCallOutcome::Completed { .. }),
                "{called:?}"
            );
        }
        assert_eq!(fs::read_to_string(root.join("out.txt"))?, "done\n");

        // The record holds each call once, by its id.
        let status = session.status("answer")?;
        let mut ids = status
            .calls
            .iter()
            .map(|call| call.call_id.as_ref().map(|id| id.as_str().to_owned()))
            .collect::<Option<Vec<_>>>()
            .ok_or("every call is pinned")?;
        ids.sort();
        let mut expected = (0..8)
            .map(|index| format!("read-{index}"))
            .collect::<Vec<_>>();
        expected.push("write".to_owned());
        expected.sort();
        assert_eq!(ids, expected);
        let mut indices = status
            .calls
            .iter()
            .map(|call| call.index)
            .collect::<Vec<_>>();
        indices.sort_unstable();
        assert_eq!(indices, (0..9).collect::<Vec<_>>());
        Ok(())
    }

    #[test]
    fn calls_a_crashed_session_admitted_are_recovered_by_their_ids() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::write(root.join("note.txt"), "note\n")?;
        let (run_id, session) = files_session(root)?;

        // Two calls admitted and claimed, and the session gone before either
        // was recorded as executed.
        for id in ["first", "second"] {
            let driver = session.lock(&session.driver);
            let admitted = session
                .pass(
                    &driver,
                    "answer",
                    super::TurnAction::Admit {
                        tool: "fs_read".to_owned(),
                        call_id: Some(id.to_owned()),
                        input: input(serde_json::json!({"path": "note.txt"}))?,
                    },
                )?
                .0;
            assert!(matches!(
                admitted,
                super::TurnActed::Admitted(admission)
                    if matches!(*admission, super::Admission::Admitted(_))
            ));
        }
        drop(session);

        // The next session finds each by its id, and a call made again with
        // its id returns it rather than making another. Each is a safe read,
        // so it reran with nobody asked and completed (D33; changed 10
        // November: before D33 each waited on its retry).
        let session = open(root, &run_id)?;
        let again = session.call(
            "answer",
            "fs_read",
            Some("second"),
            input(serde_json::json!({"path": "note.txt"}))?,
        )?;
        assert_eq!(again.index, 1);
        assert!(
            matches!(again.outcome, TurnCallOutcome::Completed { .. }),
            "it reran by itself: {again:?}"
        );
        let status = session.status("answer")?;
        assert_eq!(
            status
                .calls
                .iter()
                .map(|call| (
                    call.call_id.as_ref().map(|id| id.as_str().to_owned()),
                    matches!(
                        call.outcome,
                        runx_contracts::TurnCallViewOutcome::Completed { .. }
                    )
                ))
                .collect::<Vec<_>>(),
            [
                (Some("first".to_owned()), true),
                (Some("second".to_owned()), true)
            ]
        );
        Ok(())
    }
}
