//! An attached host's session (`plans/0.12/contracts/surface.md` §4): one run
//! of `runx/agent#session`, held by the `runx mcp` process that serves it.
//! Its host is given the projection of the session's one turn, fixed for the
//! session, and each call goes through that turn: admitted, executed and
//! recorded by the run, and read back as runx's own driver reads it.
//!
//! A call that outlasts the host's tool deadline is answered with how to read
//! it, and goes on until it settles. The same call sent again while it runs
//! is answered with the first, since a host's retry carries no id of it. The
//! session ends when its process does: once each call has settled, its turn
//! is answered with what it made, and a turn still waiting on the person is
//! left open for whoever takes it further.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use runx_contracts::{
    JsonObject, JsonValue, ResolutionRequest, TurnCallResult, TurnCallViewOutcome, TurnHost,
    TurnReadPage, TurnTool,
};

use super::types::{McpContent, McpServerTool, McpServerToolBehavior, McpToolResult};
use crate::RuntimeError;
use crate::execution::engine::turn::TURN_READ_TOOL;
use crate::execution::engine::turn::projection::{
    self, Offered, Read, SKILL_CALL_TOOL, TurnCaller, wire_tool_name,
};
use crate::execution::orchestrator::RunResult;
use crate::execution::skill_front::{SkillRunError, TurnSession};

/// How long a call is waited on before its host is answered with how to read
/// it: inside Codex's documented default tool deadline of 60 seconds.
pub const SESSION_ANSWER_WITHIN: Duration = Duration::from_secs(45);

pub struct McpSession {
    session: TurnSession,
    /// The session's one turn, by its address.
    turn: String,
    offered: Offered,
    orientation: String,
    /// The manuals its host has been given, by digest, each given once.
    given: Mutex<BTreeSet<String>>,
    /// The calls made, for each its own id.
    made: AtomicU64,
    /// Each call still running, by its tool and input.
    running: Mutex<BTreeMap<String, Arc<Answer>>>,
    /// Each call that last came back waiting, by its tool and input, as it
    /// was made: sent again, it is that call, read as it now stands, never a
    /// second one.
    waiting: Mutex<BTreeMap<String, Made>>,
    /// The last call that completed and may have changed something, by its
    /// tool and input, as it was made. Sent again before any other call is
    /// made, it is that call, never a second one: a host sends a call again
    /// when it lost the reply (surface.md, T10). A repeat it means is a call
    /// with other inputs.
    completed: Mutex<Option<(String, Made)>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// The host, as its initialize named it, which the session's answer
    /// records.
    host: Mutex<Option<TurnHost>>,
}

impl std::fmt::Debug for McpSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpSession")
            .field("run", &self.session.run_id())
            .field("turn", &self.turn)
            .finish_non_exhaustive()
    }
}

/// A call as it was made: the id it was made under, and which of the
/// session's calls it was.
#[derive(Clone)]
struct Made {
    id: String,
    number: u64,
}

/// A call's answer, once it settles, for every request that waits on it.
#[derive(Default)]
struct Answer {
    result: Mutex<Option<McpToolResult>>,
    settled: Condvar,
}

impl Answer {
    fn give(&self, result: McpToolResult) {
        *lock(&self.result) = Some(result);
        self.settled.notify_all();
    }

    fn within(&self, wait: Duration) -> Option<McpToolResult> {
        let until = Instant::now() + wait;
        let mut result = lock(&self.result);
        loop {
            if let Some(result) = result.as_ref() {
                return Some(result.clone());
            }
            let left = until.checked_duration_since(Instant::now())?;
            result = self
                .settled
                .wait_timeout(result, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl McpSession {
    /// Hold `session`, the run of `runx/agent#session` its process started,
    /// at its one open turn.
    ///
    /// # Errors
    ///
    /// Returns why its turn couldn't be read or offered.
    pub fn open(session: TurnSession) -> Result<Self, String> {
        let turn = session
            .waiting()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find_map(|request| match request {
                ResolutionRequest::Turn { id, .. } => Some(id.as_str().to_owned()),
                _ => None,
            })
            .ok_or_else(|| format!("session run {} has no open turn", session.run_id()))?;
        let status = session.status(&turn).map_err(|error| error.to_string())?;
        let envelope = &status.invocation.envelope;
        let unread =
            !envelope.current_context.is_empty() || !envelope.historical_context.is_empty();
        let holds = session.holds();
        let offered = Offered::new(&status.tools, None, unread, holds.as_deref())
            .map_err(|error| error.to_string())?;
        // The session turn's words are its manual section's alone, as every
        // entry is given them (runx_parser::SESSION_TASK).
        let orientation = envelope.instructions.as_str().to_owned();
        Ok(Self {
            session,
            turn,
            offered,
            orientation,
            given: Mutex::new(BTreeSet::new()),
            made: AtomicU64::new(0),
            running: Mutex::new(BTreeMap::new()),
            waiting: Mutex::new(BTreeMap::new()),
            completed: Mutex::new(None),
            threads: Mutex::new(Vec::new()),
            host: Mutex::new(None),
        })
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        self.session.run_id()
    }

    /// What its host is told when it connects: the session turn's words,
    /// the agent manual's session section.
    #[must_use]
    pub fn orientation(&self) -> &str {
        &self.orientation
    }

    /// The session's tools as its host lists them, each by its wire name.
    #[must_use]
    pub fn tools(self: &Arc<Self>) -> Vec<McpServerTool> {
        self.offered
            .map()
            .definitions()
            .iter()
            .map(|definition| McpServerTool {
                name: wire_tool_name(&definition.name),
                description: definition.description.clone(),
                input_schema: definition
                    .input_schema
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                result: McpServerToolBehavior::Session(McpSessionTool {
                    session: Arc::clone(self),
                }),
            })
            .collect()
    }

    /// Note the host that makes the session's calls, as its initialize named
    /// it. The first named is the one recorded.
    pub fn note_host(&self, host: Option<TurnHost>) {
        let mut noted = lock(&self.host);
        if noted.is_none() {
            *noted = host;
        }
    }

    /// Make the call `name` names with `input`, answered within `wait`, or
    /// with how to read it while it goes on.
    #[must_use]
    pub fn call(self: &Arc<Self>, name: &str, input: JsonObject, wait: Duration) -> McpToolResult {
        let key = format!(
            "{name}\n{}",
            serde_json::to_string(&input).unwrap_or_default()
        );
        // Which call it is, decided as it arrives: one still running, one
        // that waits or just completed, or a new one.
        let (answer, made) = {
            let mut running = lock(&self.running);
            match running.get(&key) {
                Some(answer) => (Arc::clone(answer), None),
                None => {
                    let answer = Arc::new(Answer::default());
                    running.insert(key.clone(), Arc::clone(&answer));
                    (answer, Some(self.made_as(&key)))
                }
            }
        };
        if let Some(made) = made {
            let session = Arc::clone(self);
            let settles = Arc::clone(&answer);
            let named = name.to_owned();
            let thread = std::thread::spawn(move || {
                let result = session.make(&key, &named, input, made);
                lock(&session.running).remove(&key);
                settles.give(result);
            });
            let mut threads = lock(&self.threads);
            threads.retain(|thread| !thread.is_finished());
            threads.push(thread);
        }
        answer
            .within(wait)
            .unwrap_or_else(|| self.still_running(name, wait))
    }

    /// End the session: wait for each call to settle, then answer its turn
    /// with what it made. A turn whose call waits on the person stays open,
    /// and is taken further when they answer.
    ///
    /// # Errors
    ///
    /// Returns why its turn couldn't be read or answered.
    pub fn end(&self) -> Result<Option<RunResult>, String> {
        let threads = std::mem::take(&mut *lock(&self.threads));
        for thread in threads {
            let _settled = thread.join();
        }
        let status = self
            .session
            .status(&self.turn)
            .map_err(|error| error.to_string())?;
        if status
            .calls
            .iter()
            .any(|call| matches!(call.outcome, TurnCallViewOutcome::Pending { .. }))
        {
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
        if let Some(host) = lock(&self.host).as_ref() {
            answer = crate::execution::outcome::with_stated_host(answer, host)?;
        }
        let JsonValue::Object(answer) = answer else {
            return Err("a session's answer is an object".to_owned());
        };
        self.session
            .complete(&self.turn, answer)
            .map(Some)
            .map_err(|error| error.to_string())
    }

    /// The call `key` names as it arrives: one that waits, or one that just
    /// completed with no call made since, is that call again; any other is a
    /// new call.
    fn made_as(&self, key: &str) -> Made {
        if let Some(waits) = lock(&self.waiting).get(key) {
            return waits.clone();
        }
        let made = self.made.load(Ordering::SeqCst);
        if let Some((_, completed)) = lock(&self.completed)
            .as_ref()
            .filter(|(completed, last)| completed == key && last.number == made)
        {
            return completed.clone();
        }
        let number = self.made.fetch_add(1, Ordering::SeqCst) + 1;
        Made {
            id: format!("session-{number}"),
            number,
        }
    }

    /// Whether a call of `name` may change something, so that sent again as
    /// the very next call it is the one it was: a skill's, or a tool's that
    /// doesn't only read.
    fn changes(&self, name: &str) -> bool {
        match self.offered.map().real_name(name) {
            Some(SKILL_CALL_TOOL) => true,
            Some(TURN_READ_TOOL) | None => false,
            Some(real) => self.offered.tool(real).is_some_and(|tool| !tool.reads),
        }
    }

    /// Make one call through the session's turn, as `made` says it is, and
    /// read it as its host reads it.
    fn make(&self, key: &str, name: &str, input: JsonObject, made: Made) -> McpToolResult {
        let id = made.id.clone();
        let waits = |result: &TurnCallResult| {
            matches!(
                result.outcome,
                runx_contracts::TurnCallOutcome::Pending { .. }
            )
        };
        let completes = |result: &TurnCallResult| {
            matches!(
                result.outcome,
                runx_contracts::TurnCallOutcome::Completed { .. }
            )
        };
        let mut waited = false;
        let mut completed = false;
        let mut caller = InSession {
            session: &self.session,
            turn: &self.turn,
        };
        let input = JsonValue::Object(input);
        let read = match self.offered.map().real_name(name) {
            Some(TURN_READ_TOOL) => projection::turn_read(&self.offered, &mut caller, &input),
            Some(SKILL_CALL_TOOL) => {
                projection::skill_call(&self.offered, &mut caller, &id, &input).and_then(|called| {
                    let (result, read) = projection::skill_called(called, &mut lock(&self.given))?;
                    waited = result.as_deref().is_some_and(waits);
                    completed = result.as_deref().is_some_and(completes);
                    Ok(read
                        .or_else(|| result.as_deref().and_then(projection::waited))
                        .unwrap_or_else(|| Read::unread(name)))
                })
            }
            Some(real) => match self.offered.tool(real) {
                Some(tool) => {
                    let JsonValue::Object(input) = input else {
                        return refused(format!("{name} takes an object"));
                    };
                    caller
                        .call(
                            id.clone(),
                            tool,
                            projection::meant(Some(&tool.input_schema), input),
                        )
                        .and_then(|result| {
                            waited = waits(&result);
                            completed = completes(&result);
                            self.read_of(&result, name)
                        })
                }
                None => return refused(format!("this session offers no tool {name}")),
            },
            None => return refused(format!("this session offers no tool {name}")),
        };
        if waited {
            lock(&self.waiting).insert(key.to_owned(), made.clone());
        } else {
            lock(&self.waiting).remove(key);
        }
        if completed && self.changes(name) {
            *lock(&self.completed) = Some((key.to_owned(), made));
        }
        match read {
            Ok(read) => answered(read),
            Err(error) => refused(error.to_string()),
        }
    }

    fn read_of(&self, result: &TurnCallResult, name: &str) -> Result<Read, RuntimeError> {
        if let Some(waited) = projection::waited(result) {
            return Ok(waited);
        }
        Ok(projection::presented(result, &mut lock(&self.given))?
            .unwrap_or_else(|| Read::unread(name)))
    }

    fn still_running(&self, name: &str, wait: Duration) -> McpToolResult {
        let run = self.run_id();
        McpToolResult {
            content: vec![McpContent {
                text: format!(
                    "{name} is still running after {} seconds, as a call of this session's run {run}. It goes on, and runx records its result when it settles: run_read with run {run} reads how it went. Sending the same call while it runs answers with this one.",
                    wait.as_secs()
                ),
            }],
            structured_content: None,
            is_error: false,
        }
    }
}

/// A tool of a host's session: calling it makes that call through the
/// session's turn.
#[derive(Clone)]
pub struct McpSessionTool {
    pub(super) session: Arc<McpSession>,
}

impl std::fmt::Debug for McpSessionTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.session.fmt(formatter)
    }
}

impl PartialEq for McpSessionTool {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.session, &other.session)
    }
}

/// The session's turn as the projection makes its calls: by the turn's
/// address, through the run.
struct InSession<'a> {
    session: &'a TurnSession,
    turn: &'a str,
}

impl TurnCaller for InSession<'_> {
    fn call(
        &mut self,
        id: String,
        tool: &TurnTool,
        input: JsonObject,
    ) -> Result<TurnCallResult, RuntimeError> {
        self.session
            .call(self.turn, tool.name.as_str(), Some(&id), input)
            .map_err(runtime_error)
    }

    fn read(
        &mut self,
        locator: &str,
        offset: u64,
        limit: Option<u64>,
    ) -> Result<TurnReadPage, RuntimeError> {
        self.session
            .read(self.turn, locator, offset, limit)
            .map_err(runtime_error)
    }
}

/// A session's refusal as the projection reads one: what the run refused is
/// its model's to correct.
fn runtime_error(error: SkillRunError) -> RuntimeError {
    match error {
        SkillRunError::Runtime(error) => error,
        SkillRunError::Invalid(reason) => RuntimeError::ContinuationRejected { reason },
        other => RuntimeError::effect_state("a session's call", other.to_string()),
    }
}

fn answered(read: Read) -> McpToolResult {
    let mut content = vec![McpContent { text: read.content }];
    if let Some(guidance) = read.guidance {
        content.push(McpContent { text: guidance });
    }
    McpToolResult {
        content,
        structured_content: None,
        is_error: read.is_error,
    }
}

fn refused(reason: String) -> McpToolResult {
    McpToolResult {
        content: vec![McpContent { text: reason }],
        structured_content: None,
        is_error: true,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(result: &McpToolResult) -> &str {
        result
            .content
            .first()
            .map_or("", |content| content.text.as_str())
    }

    /// An answer waits a bounded time for its call, and every request that
    /// waits on the same call is given what it settled to.
    #[test]
    fn an_answer_waits_a_bounded_time_and_gives_each_waiter_what_settled() {
        let answer = Arc::new(Answer::default());
        assert_eq!(answer.within(Duration::from_millis(20)), None);
        let settles = Arc::clone(&answer);
        let waiter = std::thread::spawn(move || settles.within(Duration::from_secs(30)));
        answer.give(refused("settled".to_owned()));
        let waited = waiter.join().ok().flatten();
        assert_eq!(waited.as_ref().map(text), Some("settled"));
        assert_eq!(
            answer.within(Duration::ZERO).as_ref().map(text),
            Some("settled")
        );
    }
}
