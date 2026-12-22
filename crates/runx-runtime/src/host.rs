use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use runx_contracts::{
    ExecutionEvent, JsonObject, JsonValue, ResolutionRequest, ResolutionResponse, RunDriver,
};

use crate::RuntimeError;
use crate::execution::engine::turn::Turn;

pub trait Host {
    fn report(&mut self, event: ExecutionEvent) -> Result<(), RuntimeError>;

    fn resolve(
        &mut self,
        request: ResolutionRequest,
    ) -> Result<Option<ResolutionResponse>, RuntimeError>;

    fn log(&mut self, message: String) -> Result<(), RuntimeError>;

    /// Work a turn its host hasn't answered: settle the calls
    /// this host now answers, make calls, or hold the turn's answer for
    /// `resolve`. A host that drives no agent leaves the turn as it is.
    fn drive_turn(&mut self, turn: &mut dyn Turn) -> Result<(), RuntimeError> {
        let _ = turn;
        Ok(())
    }

    /// Whether the model that works this host's turns is known to run on
    /// this machine, so a turn may carry its `local_only` context entries.
    /// A host whose model may run anywhere never gets one (memory.md).
    fn reads_local_only(&self) -> bool {
        false
    }

    /// Whether this host's agent is handed each call's result as it settles:
    /// an attached session's, which answers the call with it. Its record is
    /// durable before it's handed over.
    fn answers_each_call(&self) -> bool {
        false
    }

    /// Whether this pass only records what a call already did. A stop keeps
    /// a driver from admitting any further step or call, never from
    /// recording what one did, so such a pass re-enters the step it is
    /// suspended at even after a stop.
    fn records(&self) -> bool {
        false
    }

    /// Whether this pass carries work on apart from the run's driver: it
    /// records nothing of a ledger's, a call's settlement or a step's hold,
    /// only what the child runs it goes on in write of their own.
    fn executes(&self) -> bool {
        false
    }

    /// Whether the call at `call`, an address in the run, is on this pass's
    /// way: every call is, but for a pass that executes or concludes one act,
    /// which goes only through the calls whose child runs hold it.
    fn leads_to(&self, call: &str) -> bool {
        let _ = call;
        true
    }

    /// Whether call `index` of the step at `step`, an address in the run,
    /// executes apart from this pass, which never takes it further.
    fn executing(&self, step: &str, index: u32) -> bool {
        let _ = (step, index);
        false
    }

    /// A host for one call that runs apart from the run's driver, on a
    /// thread of its own: it answers what this host would, by address, and
    /// keeps what the call reports for the driver to take back. `None` when
    /// this host can't serve a call apart, so its calls run on the driver.
    fn detached(&self) -> Option<DetachedHost> {
        None
    }

    /// Who works the turns of a new child running `package`'s `method`, and
    /// on which model, for it to record as it starts. None for a host that
    /// leaves it to the child's root.
    fn child_driver(
        &self,
        package: &str,
        method: &str,
    ) -> Result<Option<ChildDriver>, RuntimeError> {
        let _ = (package, method);
        Ok(None)
    }

    /// Work the child run running `package`'s `method` as `driver`, its
    /// recorded driver, says: absent, as its parent is worked. Returns how
    /// the parent was worked, for [`Host::leave_child`].
    fn enter_child(
        &mut self,
        driver: Option<ChildDriver>,
        package: &str,
        method: &str,
    ) -> Option<Working> {
        let _ = (driver, package, method);
        None
    }

    /// Work the parent again, as `parent` says, once its child returns.
    fn leave_child(&mut self, parent: Option<Working>) {
        let _ = parent;
    }
}

/// Who works the run the engine drives now (surface.md section 4): its
/// driver, the model runx's driver works its turns on, and, below the root,
/// the package and method that run runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Working {
    pub driver: RunDriver,
    pub model: crate::ModelName,
    pub child: Option<(String, String)>,
}

/// Who works a new child's turns, as its first record keeps it: its driver,
/// and the model runx's driver works them on, fixed as it starts (surface.md
/// section 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildDriver {
    pub driver: RunDriver,
    pub model: crate::ModelName,
}

/// What works an attached session's children (surface.md section 4): the
/// person's drivers for them, read from a rooted home as each starts, and
/// runx's own drive for those its record gives runx, which ends a turn it
/// can't work saying why.
pub(crate) struct SessionChildren {
    pub(crate) paths: crate::RunxPaths,
    /// The session's environment, which the person's settings, read again,
    /// fill as each child starts.
    pub(crate) env: BTreeMap<String, String>,
    #[cfg(feature = "agent")]
    pub(crate) drive: Arc<crate::adapters::drive::Drive>,
}

/// What works a tree's turns, which every host of a pass carries: the drive
/// its root consents to, what works an attached session's children, and
/// who works the run the engine drives now.
#[derive(Clone)]
pub(crate) struct TurnWork {
    #[cfg(feature = "agent")]
    pub(crate) root: Option<Arc<crate::adapters::drive::Drive>>,
    pub(crate) session: Option<Arc<SessionChildren>>,
    /// A managed run can reach a new child on a pass with no inline
    /// worker. The pass still selects the child's model from its workspace.
    pub(crate) model_source: Option<Arc<crate::WorkspaceEnv>>,
    pub(crate) working: Working,
}

/// What a host does with a turn it hasn't answered.
pub(crate) enum Worker {
    /// runx's drive works it, on this model.
    #[cfg(feature = "agent")]
    Drive(Arc<crate::adapters::drive::Drive>, crate::ModelName),
    /// It ends failed, saying why nothing here works it.
    Ends(String),
    /// Nothing here works it: its host does, or it waits.
    None,
}

impl Worker {
    /// The answer this gives `turn`, worked through `host`: the drive's,
    /// once nothing in it waits on a human; a failed one, saying why nothing
    /// here works it; or none, so it waits.
    pub(crate) fn answer(
        self,
        turn: &mut dyn Turn,
        host: &mut dyn Host,
    ) -> Result<Option<JsonValue>, RuntimeError> {
        #[cfg(not(feature = "agent"))]
        let _ = (turn, host);
        match self {
            #[cfg(feature = "agent")]
            Self::Drive(drive, model) => drive.drive(turn, host, &model),
            Self::Ends(why) => Ok(Some(crate::execution::outcome::failed_answer(why, None))),
            Self::None => Ok(None),
        }
    }
}

impl TurnWork {
    /// The turns of a root `driver` works, with no drive yet: a run that
    /// consents to one has it set as its pass begins, and the model its
    /// record keeps.
    pub(crate) fn of_root(driver: RunDriver) -> Self {
        Self {
            #[cfg(feature = "agent")]
            root: None,
            session: None,
            model_source: None,
            working: Working {
                driver,
                model: crate::ModelName::Default,
                child: None,
            },
        }
    }

    /// Whether the root's drive works this pass.
    pub(crate) fn drives_root(&self) -> bool {
        #[cfg(feature = "agent")]
        {
            self.root.is_some()
        }
        #[cfg(not(feature = "agent"))]
        {
            false
        }
    }

    /// What works the turn of the run the engine drives now.
    pub(crate) fn worker(&self) -> Worker {
        match (&self.working.driver, &self.working.child) {
            #[cfg(feature = "agent")]
            (RunDriver::Managed, _) => self
                .root
                .clone()
                .or_else(|| {
                    self.session
                        .as_ref()
                        .map(|session| Arc::clone(&session.drive))
                })
                .map_or(Worker::None, |drive| {
                    Worker::Drive(drive, self.working.model.clone())
                }),
            (RunDriver::Unassigned, Some((package, method))) => Worker::Ends(format!(
                "no driver here is set to work this turn of {package}#{method}: `runx config set driver.skill.{package}#{method} default`, or `runx config set driver.attached default` for every skill, lets runx's model work the turns of the calls made after it"
            )),
            _ => Worker::None,
        }
    }

    /// Whether the model that works the turn of the run driven now runs on
    /// this machine. An attached host's never is known to.
    pub(crate) fn reads_local_only(&self) -> bool {
        #[cfg(feature = "agent")]
        if let Worker::Drive(drive, model) = self.worker() {
            return drive.is_local(&model);
        }
        false
    }

    /// Who works a new child running `package`'s `method`, and on which
    /// model: runx, in a tree runx drives, on the model the person chose for
    /// that method or package, else the default; the host an ordinary
    /// attached run's children are its own; and, below an attached session,
    /// runx on the model the person chose for it, else on the default where
    /// `driver.attached` says so, else nobody (surface.md section 5).
    pub(crate) fn child_driver(
        &self,
        package: &str,
        method: &str,
    ) -> Result<ChildDriver, RuntimeError> {
        let choosing =
            |error: String| RuntimeError::effect_state("choosing who works a child's turns", error);
        Ok(match (&self.session, self.working.driver) {
            (_, RunDriver::Managed) => ChildDriver {
                driver: RunDriver::Managed,
                model: self
                    .chosen_model(package, method)
                    .map_err(|error| choosing(error.to_string()))?,
            },
            (None, driver) => ChildDriver {
                driver,
                model: crate::ModelName::Default,
            },
            (Some(session), RunDriver::Attached | RunDriver::Unassigned) => {
                match crate::config::DriverChoices::read(&session.paths, &session.env)
                    .map_err(|error| choosing(error.to_string()))?
                    .for_session_child(package, method)
                    .map_err(|error| choosing(error.to_string()))?
                {
                    Some(model) => ChildDriver {
                        driver: RunDriver::Managed,
                        model,
                    },
                    None => ChildDriver {
                        driver: RunDriver::Unassigned,
                        model: crate::ModelName::Default,
                    },
                }
            }
        })
    }

    /// The model the person chose for `package`'s `method`, in a tree runx
    /// drives: read from the home its drive reads, as each child starts.
    fn chosen_model(
        &self,
        package: &str,
        method: &str,
    ) -> Result<crate::ModelName, crate::ConfigError> {
        #[cfg(feature = "agent")]
        if let Some(drive) = self
            .root
            .as_ref()
            .or_else(|| self.session.as_ref().map(|session| &session.drive))
        {
            return drive.chosen_model(package, method);
        }
        if let Some(source) = &self.model_source {
            return crate::agent_config::chosen_model(source.env(), source.cwd(), package, method);
        }
        Ok(crate::ModelName::Default)
    }

    /// Work the child running `package`'s `method` as `driver` says, absent
    /// as its parent is, returning how the parent was worked.
    pub(crate) fn enter_child(
        &mut self,
        driver: Option<ChildDriver>,
        package: &str,
        method: &str,
    ) -> Working {
        let (driver, model) = match driver {
            Some(ChildDriver { driver, model }) => (driver, model),
            None => (self.working.driver, self.working.model.clone()),
        };
        let child = Working {
            driver,
            model,
            child: Some((package.to_owned(), method.to_owned())),
        };
        std::mem::replace(&mut self.working, child)
    }
}

/// What answers a request for a call that runs apart from its driver.
pub type DetachedAnswers =
    Box<dyn FnMut(ResolutionRequest) -> Result<Option<ResolutionResponse>, RuntimeError> + Send>;

/// A host serving one call apart from the run's driver. What the call
/// reports and logs is kept, and the driver hands it to its own host when it
/// records the call. A call it serves that runs calls of its own, a child
/// script's, serves each apart too, from the same answers. The managed
/// agent a run consents to works the turns the call opens here, as it works
/// the driver's, so turns opened at once are worked at once.
pub struct DetachedHost {
    answers: Arc<Mutex<DetachedAnswers>>,
    /// What works the call's turns, as it works its driver's.
    work: TurnWork,
    /// The answers the drive gave the call's turns, by address.
    given: JsonObject,
    reported: Vec<ExecutionEvent>,
    logged: Vec<String>,
}

impl DetachedHost {
    /// A host answering a call apart from its driver from `answers`, which
    /// works no turn itself.
    #[must_use]
    pub fn new(answers: DetachedAnswers) -> Self {
        Self::working(answers, TurnWork::of_root(RunDriver::Attached))
    }

    /// A host answering a call apart from its driver from `answers`, its
    /// turns worked as `work` says, as its driver's are.
    pub(crate) fn working(answers: DetachedAnswers, work: TurnWork) -> Self {
        Self {
            answers: Arc::new(Mutex::new(answers)),
            work,
            given: JsonObject::new(),
            reported: Vec::new(),
            logged: Vec::new(),
        }
    }

    /// Hand what the call reported and logged to the driver's `host`.
    pub(crate) fn hand_back(self, host: &mut dyn Host) -> Result<(), RuntimeError> {
        for event in self.reported {
            host.report(event)?;
        }
        for message in self.logged {
            host.log(message)?;
        }
        Ok(())
    }
}

impl Host for DetachedHost {
    fn report(&mut self, event: ExecutionEvent) -> Result<(), RuntimeError> {
        self.reported.push(event);
        Ok(())
    }

    fn resolve(
        &mut self,
        request: ResolutionRequest,
    ) -> Result<Option<ResolutionResponse>, RuntimeError> {
        if let ResolutionRequest::Turn { id, .. } = &request
            && let Some(answer) = self.given.shift_remove(id.as_str())
        {
            // Only runx's own drive gives this host's turns their answers.
            return Ok(Some(ResolutionResponse {
                by: runx_contracts::Actor::Runx,
                payload: answer,
            }));
        }
        let mut answers = self
            .answers
            .lock()
            .map_err(|_| RuntimeError::EngineInvariant {
                context: "answering a call apart from its driver",
                message: "a call answered from the same answers panicked".to_owned(),
            })?;
        (answers)(request)
    }

    fn log(&mut self, message: String) -> Result<(), RuntimeError> {
        self.logged.push(message);
        Ok(())
    }

    /// A call of the call this host serves runs apart from it on the same
    /// answers and the same drive, and what it reports comes back to
    /// this host.
    fn detached(&self) -> Option<DetachedHost> {
        Some(Self {
            answers: Arc::clone(&self.answers),
            work: self.work.clone(),
            given: JsonObject::new(),
            reported: Vec::new(),
            logged: Vec::new(),
        })
    }

    /// The drive works a turn of a run runx works, once nothing in it waits
    /// on a human, and a turn nothing here works ends saying why.
    fn drive_turn(&mut self, turn: &mut dyn Turn) -> Result<(), RuntimeError> {
        if let Some(output) = self.work.worker().answer(turn, self)? {
            self.given
                .insert(turn.invocation().id.as_str().to_owned(), output);
        }
        Ok(())
    }

    /// Only a drive at a loopback endpoint is known to run here, working a
    /// run runx works.
    fn reads_local_only(&self) -> bool {
        self.work.reads_local_only()
    }

    fn child_driver(
        &self,
        package: &str,
        method: &str,
    ) -> Result<Option<crate::host::ChildDriver>, RuntimeError> {
        self.work.child_driver(package, method).map(Some)
    }

    fn enter_child(
        &mut self,
        driver: Option<crate::host::ChildDriver>,
        package: &str,
        method: &str,
    ) -> Option<Working> {
        Some(self.work.enter_child(driver, package, method))
    }

    fn leave_child(&mut self, parent: Option<Working>) {
        if let Some(parent) = parent {
            self.work.working = parent;
        }
    }
}

#[derive(Default)]
pub struct NoopHost;

impl Host for NoopHost {
    fn report(&mut self, _event: ExecutionEvent) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn resolve(
        &mut self,
        _request: ResolutionRequest,
    ) -> Result<Option<ResolutionResponse>, RuntimeError> {
        Ok(None)
    }

    fn log(&mut self, _message: String) -> Result<(), RuntimeError> {
        Ok(())
    }
}
