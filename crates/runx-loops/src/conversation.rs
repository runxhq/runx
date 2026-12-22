//! The workspace's conversation (control §10): the loop its host names, which
//! "Talk to runx" messages. Its method answers the person's messages, and so
//! does any loop's whose method declares `answers: messages`. A message to a
//! loop whose method answers none goes to the conversation instead, about
//! that loop, so nothing the person says is dropped. Its host makes it, the
//! first time anything goes to it; these loops keep one fact of it, each
//! message's answer: the run that took it, and that run's reply.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use runx_contracts::views::{HostStatus, MessageAnswer, RunCounts};
use runx_contracts::{Actor, ContextEntry, JsonObject};
use serde_json::{Value, json};

use crate::file::LoopName;
use crate::pass::{fresh, stamp};
use crate::records::{Ending, InboxEvent, Proposal};
use crate::{LoopError, Loops, context};
use runx_runtime::Read;

/// The most exchanges a wake that answers the person is given.
const EXCHANGES: usize = 40;

/// What `returned` adds to a loop's entry around its result: its key, the
/// run's id, and the object holding them.
const RETURNED_WRAP: usize = 96;

/// Where a message went: the loop whose run answers it, and the loop it's
/// about when that's another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub to: LoopName,
    pub about: Option<LoopName>,
    origin: u64,
    destination: u64,
}

impl Loops {
    /// A message from `by` to loop `name`. A loop whose method answers
    /// messages takes it, and it wakes the loop as theirs. Any other loop's
    /// goes to the workspace's conversation, about `name`, which answers it;
    /// its host makes the conversation before it's told anything.
    ///
    /// # Errors
    ///
    /// Returns why there's no loop `name`, no loop to answer it, or the
    /// message couldn't be kept.
    pub fn message(&self, name: &LoopName, by: &Actor, text: &str) -> Result<Told, LoopError> {
        self.message_with(name, by, text, None, None)
    }

    /// A message from `by` to loop `name`, as [`Loops::message`] sends one,
    /// said while they looked at run `run`: the run that answers it is given
    /// that run, which is what "this run" means in their words.
    ///
    /// # Errors
    ///
    /// As [`Loops::message`].
    pub fn message_about_run(
        &self,
        name: &LoopName,
        by: &Actor,
        text: &str,
        run: &str,
    ) -> Result<Told, LoopError> {
        self.message_with(name, by, text, None, Some(run))
    }

    /// Resolve a command before setup, binding both loops to their lifetimes.
    pub fn message_route(&self, name: &LoopName) -> Result<Told, LoopError> {
        let _locks = self.lock_route(name)?;
        self.route(name)
    }

    fn route(&self, name: &LoopName) -> Result<Told, LoopError> {
        let to = self.messages_to(name)?;
        let origin = self.file_state(name)?.last_removal;
        let destination = if to == *name {
            origin
        } else {
            self.file_state(&to)?.last_removal
        };
        Ok(Told {
            about: (to != *name).then(|| name.clone()),
            to,
            origin,
            destination,
        })
    }

    /// Submit on the route the command authorized before performing setup.
    pub fn message_on(
        &self,
        route: &Told,
        by: &Actor,
        text: &str,
        run: Option<&str>,
    ) -> Result<Told, LoopError> {
        self.message_with(
            route.about.as_ref().unwrap_or(&route.to),
            by,
            text,
            Some(route),
            run,
        )
    }

    fn message_with(
        &self,
        name: &LoopName,
        by: &Actor,
        text: &str,
        expected: Option<&Told>,
        run: Option<&str>,
    ) -> Result<Told, LoopError> {
        let _locks = self.lock_route(name)?;
        let (told, message) = self.routed(name, by, text, None, run)?;
        if expected.is_some_and(|route| *route != told) {
            return Err(LoopError::Moved(name.to_string()));
        }
        if let Actor::Run { id } = by
            && (told.to != *name
                || self
                    .loop_of(id.as_str())?
                    .is_some_and(|(owner, _)| owner == told.to))
        {
            return Err(LoopError::at(
                "/loop",
                "a run can only message another answering loop",
            ));
        }
        self.put(&told.to, &message)?;
        Ok(told)
    }

    // Hold both possible destinations through the inbox commit.
    pub(crate) fn lock_route(
        &self,
        name: &LoopName,
    ) -> Result<(std::fs::File, Option<std::fs::File>), LoopError> {
        self.lock_files(name, self.conversation.as_ref().unwrap_or(name))
    }

    /// Where a message from `by` to loop `name` goes, and the message, not
    /// yet kept.
    pub(crate) fn routed(
        &self,
        name: &LoopName,
        by: &Actor,
        text: &str,
        changes_to: Option<Box<crate::records::ChangesTo>>,
        run: Option<&str>,
    ) -> Result<(Told, InboxEvent), LoopError> {
        if text.trim().is_empty() {
            return Err(LoopError::at(
                "/text",
                "say something: the message is empty",
            ));
        }
        if self.conversation.as_ref() != Some(name) {
            self.require(name)?;
        }
        let told = self.route(name)?;
        let to = told.to.clone();
        if self.conversation.as_ref() == Some(&to) && self.state_now(&to)?.removed {
            self.require(&to)?;
        }
        if to == *name && self.conversation.as_ref() != Some(name) && !self.answers(name)? {
            return Err(LoopError::Refused(format!(
                "loop {name} answers no messages, and its host names no conversation to answer for it"
            )));
        }
        let message = InboxEvent::Message {
            identity: fresh("message")?,
            by: by.clone(),
            text: text.to_owned(),
            about: told.about.as_ref().map(|about| about.as_str().to_owned()),
            run: run.map(str::to_owned),
            changes_to,
        };
        Ok((told, message))
    }

    /// The loop whose run answers what the person says to loop `name`: the
    /// conversation itself, a loop whose method answers messages, or else
    /// the conversation, about `name`.
    ///
    /// # Errors
    ///
    /// Returns why the loop's file couldn't be read.
    pub fn messages_to(&self, name: &LoopName) -> Result<LoopName, LoopError> {
        self.destination(name, || self.answers(name))
    }

    fn destination(
        &self,
        name: &LoopName,
        answers: impl FnOnce() -> Result<bool, LoopError>,
    ) -> Result<LoopName, LoopError> {
        match &self.conversation {
            Some(conversation) if conversation != name && !answers()? => Ok(conversation.clone()),
            _ => Ok(name.clone()),
        }
    }

    /// Views can only offer a route established without acquiring code.
    /// The message command checks the destination again under its locks.
    pub(crate) fn viewed_destination(&self, name: &LoopName) -> Result<LoopName, LoopError> {
        self.destination(name, || {
            let Some(written) = self.written(name)? else {
                return Ok(false);
            };
            let Ok(file) = written.file else {
                return Ok(false);
            };
            let method = runx_runtime::registry::resolve::available_skill_method(
                &file.calls.skill,
                &file.calls.method,
                &self.cwd,
                &self.env,
            )
            .map_err(LoopError::Runtime)?;
            Ok(method.answers == Some(runx_parser::Answers::Messages))
        })
    }

    /// Whether loop `name`'s method answers the person's messages, as its file
    /// is written now. A loop whose file doesn't validate or bind answers
    /// none: the conversation can say why.
    fn answers(&self, name: &LoopName) -> Result<bool, LoopError> {
        let Some(written) = self.written(name)? else {
            return Ok(false);
        };
        let Ok(file) = written.file else {
            return Ok(false);
        };
        Ok(self
            .package_path(&file.calls)
            .is_ok_and(|skill| method_answers(&skill, &file.calls.method).unwrap_or(false)))
    }

    /// Make loop `name` as skill `skill`'s own loop, with `inputs` in place
    /// of its own, as `loop.new` with `from` makes it: its file written, the
    /// loop not started.
    ///
    /// # Errors
    ///
    /// Returns why the skill ships no loop that's one, it can't be made, or
    /// the file couldn't be written.
    pub fn from_template(
        &self,
        skill: &str,
        name: &LoopName,
        inputs: JsonObject,
    ) -> Result<PathBuf, LoopError> {
        let new = self.asked_loop(crate::proposals::AskedLoop {
            name: name.as_str().to_owned(),
            from: Some(skill.to_owned()),
            inputs,
            ..crate::proposals::AskedLoop::default()
        })?;
        self.create(name, new)?;
        Ok(name.path(&self.cwd))
    }

    /// Whether the inbox events `from` to `through` of loop `name` hold a
    /// message from the person.
    pub(crate) fn took_message(
        &self,
        name: &LoopName,
        from: u64,
        through: u64,
    ) -> Result<bool, LoopError> {
        let count = u32::try_from(through.saturating_sub(from) + 1).unwrap_or(u32::MAX);
        Ok(self
            .inbox_after(self.store(), name, from.saturating_sub(1), count, u64::MAX)?
            .iter()
            .any(|(_, event)| crate::pass::person_message(event)))
    }

    /// The loops what the person said now is about, besides the one that
    /// answers it, each once: first the loop each message was said about, on
    /// its page or with `@`; then every loop a message names in its own
    /// words, by where it first names it. A loop is named by its whole name,
    /// so `reflect` isn't named by "reflection".
    pub(crate) fn about(
        &self,
        answering: &LoopName,
        said: &[Value],
    ) -> Result<Vec<LoopName>, LoopError> {
        let names = self.names_now()?;
        let mut about: Vec<LoopName> = Vec::new();
        let mut add = |name: &LoopName| {
            if name != answering && !about.contains(name) {
                about.push(name.clone());
            }
        };
        for message in said {
            if let Some(named) = message["about"]
                .as_str()
                .and_then(|named| names.iter().find(|name| name.as_str() == named))
            {
                add(named);
            }
        }
        for message in said {
            let Some(text) = message["text"].as_str() else {
                continue;
            };
            let mut named: Vec<(usize, &LoopName)> = names
                .iter()
                .filter_map(|name| named_at(text, name.as_str()).map(|at| (at, name)))
                .collect();
            named.sort_by_key(|(at, _)| *at);
            for (_, name) in named {
                add(name);
            }
        }
        Ok(about)
    }

    /// The runs what the person said now was said looking at, each once, in
    /// the order they said it.
    pub(crate) fn runs_about(said: &[Value]) -> Vec<String> {
        let mut runs: Vec<String> = Vec::new();
        for run in said.iter().filter_map(|message| message["run"].as_str()) {
            if !runs.iter().any(|held| held == run) {
                runs.push(run.to_owned());
            }
        }
        runs
    }

    /// What a wake of loop `name` that answers the person reads besides what
    /// they said now: each loop it's `about`, whole, as its view; the
    /// conversation before inbox event `from`; and the workspace's loops, a
    /// line each, those it's about first. The conversation and the loops'
    /// lines are each small enough that a turn is given them whole.
    pub(crate) fn answering_context(
        &self,
        name: &LoopName,
        from: u64,
        now: DateTime<Utc>,
        (about, runs): (&[LoopName], &[String]),
    ) -> Result<Vec<ContextEntry>, LoopError> {
        // What a turn is given is read at one moment.
        self.moment(|read| self.answering_context_at(read, name, from, now, (about, runs)))
    }

    /// The context [`Self::answering_context`] gives, at the moment `read`
    /// reads.
    fn answering_context_at(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        from: u64,
        now: DateTime<Utc>,
        (about, runs): (&[LoopName], &[String]),
    ) -> Result<Vec<ContextEntry>, LoopError> {
        let now_text = stamp(now);
        let host = crate::Host {
            status: HostStatus {
                on: true,
                status: "on".to_owned(),
            },
            troubles: Vec::new(),
        };
        let workspace = self.workspace_id.as_deref();
        let mut entries = Vec::new();
        // Its room is the window of the model its turn is worked on: the
        // one the person chose for its skill, else the default.
        let model = match self.state(read, name)?.active_file() {
            Some(Ok(file)) => {
                let bound = self.bind(&file.calls).map_err(LoopError::Invalid)?;
                runx_runtime::chosen_model(&self.env, &self.cwd, &bound.owner, &bound.method)
                    .map_err(|error| LoopError::Runtime(error.to_string()))?
            }
            _ => runx_runtime::ModelName::Default,
        };
        let room = runx_runtime::ConversationRoom::for_model(&self.env, &self.cwd, &model);
        // A view names its workspace by its id: one the home hasn't given
        // an id is read by its loops' lines alone.
        if let Some(workspace) = workspace {
            for loop_name in about {
                let view = crate::view::loop_view(self, read, workspace, loop_name, &host, now)?;
                let data = context::about_loop(loop_name.as_str(), &view)?;
                // What the loop found is what a person asks of it most, so
                // its last run's result comes with it, in the room the loop
                // leaves: the entry is given whole, or it's only named.
                let left = room
                    .about
                    .saturating_sub(data.to_string().len() + RETURNED_WRAP);
                let returned = match view.summary.last.as_ref() {
                    Some(last) => runx_runtime::run_record::returned(
                        read,
                        last.run.as_str(),
                        room.returned.min(left),
                    )
                    .map_err(|error| LoopError::Runtime(error.to_string()))?
                    .map(|returned| (last.run.as_str(), returned)),
                    None => None,
                };
                entries.push(context::about(
                    loop_name.as_str(),
                    workspace,
                    data,
                    returned,
                    &now_text,
                )?);
            }
            // Each run they were looking at as they said it, after the loops,
            // what it returned in the room a loop's last run is given.
            for run in runs {
                let view = match runx_runtime::run_record::run_view(read, &self.env, &self.cwd, run)
                {
                    Ok(view) => Some(view),
                    Err(runx_runtime::run_record::RunRecordError::UnknownRun { .. }) => None,
                    Err(error) => return Err(LoopError::Runtime(error.to_string())),
                };
                let held = match view {
                    Some(view) => {
                        let returned = runx_runtime::run_record::returned(read, run, room.returned)
                            .map_err(|error| LoopError::Runtime(error.to_string()))?;
                        Some((view, returned))
                    }
                    None => None,
                };
                entries.push(context::about_run(run, workspace, held, &now_text)?);
            }
        }
        let (exchanges, earlier) = self.exchanges(read, name, from, &room)?;
        entries.push(context::exchanges(
            name.as_str(),
            exchanges,
            earlier,
            from.saturating_sub(1),
            &now_text,
        )?);
        let (at, listed) = crate::view::summaries(self, read, &host, now)?;
        let mut lines = Vec::new();
        // Every loop but the one answering: what it said before is in its
        // exchanges, never a fact about the workspace to read back.
        for summary in listed
            .iter()
            .filter(|summary| summary.name.as_str() != name.as_str())
        {
            let value = serde_json::to_value(summary)
                .map_err(|error| LoopError::json("a loop's summary", &error))?;
            lines.push(loop_line(&value, now));
        }
        // The loops the message is about first, in its order, so one of
        // them is never the one cut to a name; then what wants the person,
        // then the rest, as many as fit whole; any past that by name, so the
        // turn knows they're there.
        let place = |loop_name: &str| {
            about
                .iter()
                .position(|named| named.as_str() == loop_name)
                .unwrap_or(about.len())
        };
        lines.sort_by_key(|(troubled, loop_name, _)| (place(loop_name), !troubled));
        let (mut shown, mut also, mut named, mut size) = (Vec::new(), Vec::new(), Vec::new(), 0);
        for (_, loop_name, line) in lines {
            named.push(loop_name.clone());
            if size + line.len() <= room.workspace {
                size += line.len() + 8;
                shown.push(line);
            } else {
                also.push(loop_name);
            }
        }
        let at = at.values().max().copied().unwrap_or_default();
        entries.push(context::workspace(
            workspace,
            (shown, also),
            &named,
            at,
            &now_text,
        )?);
        Ok(entries)
    }

    /// The person's messages to loop `name` before inbox event `before`, its
    /// runs' replies and what else they proposed, and how the person
    /// answered each proposal, oldest first: the newest that fit, and how
    /// many earlier ones were left out. What a run said follows the last
    /// message its run took, by the inbox's order, not by any clock's; an
    /// answer comes before the first message sent after it, and a proposal
    /// no answer settles yet says it waits on the person.
    fn exchanges(
        &self,
        read: &Read<'_>,
        name: &LoopName,
        before: u64,
        room: &runx_runtime::ConversationRoom,
    ) -> Result<(Vec<Value>, usize), LoopError> {
        let history = self.history(read, name)?;
        let state = self.state(read, name)?;
        let mut actionable = std::collections::BTreeSet::new();
        for pending in state.proposals.values() {
            if !self.outdated_at(read, Some(name), &state, pending)? {
                actionable.insert(pending.id.as_str());
            }
        }
        Ok(exchanges_of(name, &history, before, room, |id| {
            actionable.contains(id)
        }))
    }
}

/// Loop `name`'s exchanges in `history` before its inbox's version `before`,
/// within `room`, as [`Loops::exchanges`] gives them.
fn exchanges_of(
    name: &LoopName,
    history: &crate::history::History,
    before: u64,
    room: &runx_runtime::ConversationRoom,
    pending: impl Fn(&str) -> bool,
) -> (Vec<Value>, usize) {
    // Each exchange's place: the inbox event it goes with, then a
    // person's answer before that event's message, the message, what
    // the person decided in the run that took it, and what that run
    // said, each kept in its record's order by a stable sort.
    const ANSWER: u8 = 0;
    const MESSAGE: u8 = 1;
    const DECIDED: u8 = 2;
    const RUN: u8 = 3;
    let mut all = Vec::new();
    // Each message by its inbox version and its place in the store's
    // commit order, which places an answer among them whatever their
    // times say.
    let mut sent = Vec::new();
    for message in &history.messages {
        if let InboxEvent::Message {
            text, about, by, ..
        } = &message.event
            && message.sequence > history.last_removal
            && message.version < before
        {
            sent.push((message.version, message.sequence));
            all.push((
                (message.version, MESSAGE),
                if by.is_person() {
                    json!({ "at": message.at, "from": "person", "text": text, "about": about })
                } else {
                    json!({ "at": message.at, "from": "run", "by": by, "text": text, "about": about })
                },
            ));
        }
    }
    // The last inbox event each wake took.
    let took = history
        .runs
        .iter()
        .filter(|woke| woke.sequence > history.last_removal)
        .map(|woke| {
            (
                woke.run.as_str(),
                woke.batch.map_or(u64::MAX, |(_, through)| through),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    for proposed in &history.proposed {
        if !proposed.exchange_since(history.last_removal) {
            continue;
        }
        // A reply is given only by a wake that took a message.
        let place = (proposed.through, RUN);
        let (at, run, id, proposal) = (
            &proposed.at,
            &proposed.run,
            &proposed.id,
            &proposed.proposal,
        );
        let exchange = match proposal {
            Proposal::Reply { text } => {
                json!({ "at": at, "from": name.as_str(), "run": run, "text": text })
            }
            Proposal::Change { .. }
            | Proposal::Start { .. }
            | Proposal::Remove { .. }
            | Proposal::NewLoop { .. }
            | Proposal::Done { .. } => {
                json!({ "at": at, "from": name.as_str(), "run": run, "proposed": id, "proposal": proposal })
            }
            Proposal::Wake { .. } | Proposal::Notice { .. } => continue,
        };
        all.push((place, exchange));
    }
    // What the person decided in a run's turns comes before what the
    // run said after it, so a later turn holds it as theirs: a decision
    // only the run that asked it held was lost to every turn after it
    // (control.md 5c).
    for (run, decisions) in &history.decided {
        if history.last_removal != 0 && !took.contains_key(run.as_str()) {
            continue;
        }
        let place = (took.get(run.as_str()).copied().unwrap_or(u64::MAX), DECIDED);
        for decision in decisions {
            all.push((
                place,
                json!({ "from": "person", "run": run, "decided": decision.said, "request": decision.request, "asked": decision.asked, "words": decision.words }),
            ));
        }
    }
    let mut answered = std::collections::BTreeSet::new();
    for answer in &history.answered {
        if answer.sequence <= history.last_removal {
            continue;
        }
        // An answer comes before the first message committed after it.
        let place = sent
            .iter()
            .find(|(_, sequence)| *sequence > answer.sequence)
            .map_or(u64::MAX, |(version, _)| *version);
        let mut said = json!({ "at": answer.at, "from": "person", "answered": answer.id, "accepted": answer.accepted, "words": answer.words });
        // A no that asked for changes says so: their words are what to
        // change, never why not (control.md 5b).
        if answer.changes {
            said["changes"] = json!(true);
        }
        all.push(((place, ANSWER), said));
        answered.insert(answer.id.clone());
    }
    for (_, exchange) in &mut all {
        if let Some(id) = exchange["proposed"].as_str()
            && !answered.contains(id)
            && pending(id)
        {
            exchange["waits"] = Value::String(format!(
                "on the person: `runx loop accept {name} {id}` takes it"
            ));
        }
    }
    all.sort_by_key(|(place, _)| *place);
    let mut all: Vec<Value> = all.into_iter().map(|(_, exchange)| exchange).collect();
    for exchange in &mut all {
        if let Some(object) = exchange.as_object_mut() {
            object.retain(|_, value| !value.is_null());
        }
    }
    let mut kept = Vec::new();
    let mut bytes = 0;
    for exchange in all.iter().rev() {
        let mut exchange = exchange.clone();
        if let Some(text) = exchange["text"].as_str()
            && text.len() > room.exchange_text
        {
            exchange["text"] = Value::String(format!(
                "{}… (cut: its run's record holds it whole)",
                cut(text, room.exchange_text)
            ));
        }
        let size = exchange.to_string().len();
        if kept.len() == EXCHANGES || bytes + size > room.exchanges {
            break;
        }
        bytes += size;
        kept.push(exchange);
    }
    // Those the history let go came earlier still.
    let earlier =
        all.len() - kept.len() + history.let_go.as_ref().map_or(0, |let_go| let_go.exchanges);
    kept.reverse();
    (kept, earlier)
}

/// How each message of loop `name`'s `history` is answered, by its
/// version: the run whose wake took it, and that run's reply once it
/// settled.
pub(crate) fn answers_in(
    name: &LoopName,
    history: &crate::history::History,
) -> std::collections::BTreeMap<u64, MessageAnswer> {
    let mut answers = std::collections::BTreeMap::new();
    for message in &history.messages {
        let version = &message.version;
        // The latest wake that took it: a failed one's batch is taken again.
        let Some(woke) = history.runs.iter().rev().find(|woke| {
            woke.batch
                .is_some_and(|(from, through)| (from..=through).contains(version))
        }) else {
            continue;
        };
        let (loop_name, run_text) = (name.as_str().into(), woke.run.clone().into());
        let reply = history
            .told
            .get(&woke.run)
            .and_then(|told| told.reply.as_ref());
        let answer = match (reply, &woke.ended) {
            (Some((at, text)), _) => MessageAnswer::Replied {
                loop_name,
                run: run_text,
                at: at.clone().into(),
                text: text.clone(),
            },
            (None, Some((_, ending))) => MessageAnswer::Unanswered {
                loop_name,
                run: run_text,
                why: unanswered(ending),
            },
            (None, None) => MessageAnswer::Answering {
                loop_name,
                run: run_text,
            },
        };
        answers.insert(*version, answer);
    }
    answers
}

/// Why a run that took the person's message ended without replying, in
/// their words: how it ended, never the receipt's label for it.
fn unanswered(ending: &Ending) -> String {
    let said = |why: &str| why.trim().trim_end_matches('.').to_owned();
    match ending {
        Ending::Closed { .. } => "You stopped it before it replied.".to_owned(),
        Ending::Refused { reason, .. } => format!("runx refused it: {}.", said(reason)),
        Ending::Failed { outcome, .. } | Ending::FailedAfterChange { outcome, .. }
            if outcome == "timed_out" =>
        {
            "It ran out of time before it replied.".to_owned()
        }
        Ending::Failed { why: Some(why), .. }
        | Ending::FailedAfterChange { why: Some(why), .. } => {
            format!("It failed before it replied: {}.", said(why))
        }
        Ending::Unavailable { why: Some(why), .. } => {
            format!(
                "Its model couldn't answer before it replied: {}.",
                said(why)
            )
        }
        _ => "It ended without a reply.".to_owned(),
    }
}

/// Whether method `method` of the package at `skill` answers messages.
pub(crate) fn method_answers(skill: &Path, method: &str) -> Result<bool, String> {
    let loaded =
        runx_runtime::load_validated_skill_package(skill).map_err(|error| error.to_string())?;
    loaded
        .package
        .profiles
        .values()
        .find_map(|profile| profile.methods.get(method))
        .map(|definition| definition.answers == Some(runx_parser::Answers::Messages))
        .ok_or_else(|| format!("{} has no method {method}", loaded.package.skill.name))
}

/// Where `text` first names loop `name` by its whole name, whatever its
/// case: a loop's name is letters, digits and hyphens, so one of those
/// either side makes it part of another word.
fn named_at(text: &str, name: &str) -> Option<usize> {
    let text = text.to_ascii_lowercase();
    let part = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    text.match_indices(name).map(|(at, _)| at).find(|at| {
        let before = text.as_bytes()[..*at].last().copied();
        let after = text.as_bytes().get(at + name.len()).copied();
        !before.is_some_and(part) && !after.is_some_and(part)
    })
}

/// `text` cut at `bytes` or the char boundary before it.
fn cut(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// How long ago, or how far ahead, `at` is from `now`, in the largest unit.
fn ago(at: &str, now: DateTime<Utc>) -> String {
    let Ok(at) = DateTime::parse_from_rfc3339(at) else {
        return at.to_owned();
    };
    let seconds = (now - at.with_timezone(&Utc)).num_seconds();
    let (count, ahead) = (seconds.unsigned_abs(), seconds < 0);
    let span = match count {
        0..60 => format!("{count}s"),
        60..3_600 => format!("{}m", count / 60),
        3_600..86_400 => format!("{}h", count / 3_600),
        _ => format!("{}d", count / 86_400),
    };
    if ahead {
        format!("in {span}")
    } else {
        format!("{span} ago")
    }
}

/// One loop as the conversation is told it, in one line: what it calls, how
/// it stands and why, how its latest runs ended, counted, then its last run
/// and what it said, in its words, when it next wakes, and what of it waits
/// on the person; with whether any of that wants them. The counts come
/// first: what a run said can be about other runs' trouble, never how its
/// own runs ended.
fn loop_line(summary: &Value, now: DateTime<Utc>) -> (bool, String, String) {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let name = text(&summary["name"]).unwrap_or_default();
    let state = text(&summary["state"]).unwrap_or_else(|| "unknown".to_owned());
    let mut line = name.clone();
    if let Some(calls) = text(&summary["calls"]) {
        line.push_str(&format!(" ({calls})"));
    }
    line.push_str(&format!(": {state}"));
    if let Some(why) = text(&summary["why"]) {
        line.push_str(&format!(", {}", cut(&why, 200)));
    }
    if let Ok(counts) = serde_json::from_value::<RunCounts>(summary["runs"].clone()) {
        line.push_str(&format!(". {}", counted(&counts, now)));
    }
    let last = &summary["last"];
    if let Some(run) = text(&last["run"]) {
        let ended = text(&last["ending"]["outcome"]).unwrap_or_else(|| "ended".to_owned());
        line.push_str(&format!(
            ". The last, {run}, {ended} {}",
            text(&last["at"])
                .map(|at| ago(&at, now))
                .unwrap_or_default()
        ));
        if let Some(said) = text(&last["line"]) {
            line.push_str(&format!(
                ", saying “{}”",
                cut(&said, 120).trim_end_matches('.')
            ));
        }
    }
    // What it's for, as its checks judge it; a loop with none repeats its
    // method, and says so.
    let goal = &summary["goal"];
    let standing = text(&goal["standing"]);
    match (text(&goal["says"]), standing.as_deref()) {
        (Some(says), Some(standing)) => {
            let standing = match standing {
                "met" => "met",
                "not_met" => "not met",
                "inconclusive" => "not one its check could tell",
                "couldnt_check" => "one it couldn't check",
                _ => "not checked yet",
            };
            line.push_str(&format!(". Its goal, “{}”, is {standing}", cut(&says, 120)));
            if let Some(since) = text(&goal["since"]) {
                line.push_str(&format!(" since {}", ago(&since, now)));
            }
        }
        _ if text(&summary["calls"]).is_some() => line.push_str(". It has no goal"),
        _ => {}
    }
    // When its job is over; one with no end runs until the person stops it.
    if state != "stopped"
        && let (Some(written), Some(at)) = (
            text(&summary["ends"]["written"]),
            text(&summary["ends"]["at"]),
        )
    {
        line.push_str(&format!(". It ends {}, {written}", ago(&at, now)));
    }
    if let Some(next) = text(&summary["next_wake"]) {
        line.push_str(&format!(". Next wakes {}", ago(&next, now)));
    }
    let waiting = summary["waiting"].as_u64().unwrap_or(0);
    if waiting > 0 {
        line.push_str(&format!(". {waiting} run(s) wait on the person"));
    }
    let proposals = summary["proposals"].as_array().map_or(0, Vec::len);
    if proposals > 0 {
        line.push_str(&format!(". {proposals} proposal(s) wait on the person"));
    }
    line.push('.');
    let troubled = state != "running"
        || waiting > 0
        || proposals > 0
        || standing.as_deref() == Some("couldnt_check")
        || summary["failing"]
            .as_array()
            .is_some_and(|failing| !failing.is_empty());
    (troubled, name, line)
}

/// How a loop's latest runs ended, in words: how many ended each way, most
/// first, by the outcome each run's receipt names, and when the latest of
/// them did, so a failure that stopped reads as past. "Its last 10" when the
/// loop has run more than its state keeps, else "Its 3", every one.
fn counted(counts: &RunCounts, now: DateTime<Utc>) -> String {
    let which = if counts.of as usize == crate::state::SETTLED {
        "Its last"
    } else {
        "Its"
    };
    let runs = if counts.of == 1 { "run" } else { "runs" };
    let mut ended: Vec<_> = counts.ended.iter().collect();
    ended.sort_by(|(a, many), (b, more)| more.count.cmp(&many.count).then(a.cmp(b)));
    let ended = ended
        .into_iter()
        .map(|(outcome, ended)| {
            format!(
                "{} {}, the latest {}",
                ended.count,
                outcome.replace('_', " "),
                ago(&ended.last, now)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    // Whether what came before still happens: how its latest runs have
    // ended since the last that ended otherwise.
    let held = &counts.holding;
    // Said when more than its last run, and less than all of them, hold.
    let holding = if held.count > 1 && held.count < counts.of {
        let how_many = if held.count == 2 {
            "both".to_owned()
        } else {
            format!("all {}", held.count)
        };
        format!(
            ". Since {}, {how_many} of its runs {}",
            ago(&held.since, now),
            held.outcome.replace('_', " ")
        )
    } else {
        String::new()
    };
    format!(
        "{which} {} {runs}, since {}: {ended}{holding}",
        counts.of,
        ago(&counts.since, now)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::RecordEvent;

    /// What the person decided in a run's turns is one of the conversation's
    /// exchanges, after the message the run took and before what it said:
    /// a turn after it holds the decision as the person's, never only the
    /// run that asked it (control.md 5c).
    #[test]
    fn what_the_person_decided_in_a_run_comes_between_their_message_and_its_reply()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::history::{History, Message, Proposed, Woke};
        let at = |minute: u32| format!("2026-11-29T10:{minute:02}:00Z");
        let decision = |said: &str, words: &str| runx_runtime::run_record::Decision {
            request: "approval".to_owned(),
            asked: "Keep these words".to_owned(),
            said: said.to_owned(),
            words: Some(words.to_owned()),
        };
        let mut history = History::default();
        history.messages = vec![Message {
            version: 1,
            sequence: 1,
            at: at(0),
            event: InboxEvent::Message {
                identity: "message/run_message_1".to_owned(),
                by: runx_contracts::Actor::person_at_terminal("kam".into()),
                text: "Remember that I prefer British English.".to_owned(),
                about: None,
                run: None,
                changes_to: None,
            },
        }];
        history.runs = vec![Woke {
            sequence: 2,
            run: "run_1".to_owned(),
            started: at(1),
            batch: Some((1, 1)),
            woken_by: runx_contracts::views::WokenBy {
                kind: runx_contracts::views::WakeKind::Person,
                name: None,
                by: None,
                events: 1,
                retried_by: None,
            },
            late: None,
            ended: None,
        }];
        history.proposed = vec![Proposed {
            origin: 2,
            through: 1,
            at: at(3),
            run: "run_1".to_owned(),
            id: "run_1/reply".to_owned(),
            revision: "sha256:file".to_owned(),
            proposal: Proposal::Reply {
                text: "I'll remember Australian English.".to_owned(),
            },
        }];
        history.decided = std::collections::BTreeMap::from([(
            "run_1".to_owned(),
            vec![
                decision("changes asked", "Say Australian English, not British."),
                decision("approved", "text: I prefer Australian English."),
            ],
        )]);
        let room = runx_runtime::ConversationRoom {
            exchanges: 1 << 20,
            exchange_text: 1 << 12,
            workspace: 1 << 12,
            returned: 1 << 12,
            about: 1 << 12,
        };
        let (exchanges, earlier) =
            exchanges_of(&LoopName::new("runx")?, &history, 2, &room, |_| false);
        history.last_removal = 1;
        history.runs.clear();
        let (later, _) = exchanges_of(&LoopName::new("runx")?, &history, 2, &room, |_| false);
        assert_eq!(later.len(), 1);
        assert_eq!(later[0]["run"], "run_1");
        history.last_removal = 3;
        assert_eq!(
            exchanges_of(&LoopName::new("runx")?, &history, 2, &room, |_| false),
            (Vec::new(), 0)
        );
        assert_eq!(earlier, 0);
        let said = exchanges
            .iter()
            .map(|exchange| {
                exchange["decided"]
                    .as_str()
                    .or_else(|| exchange["text"].as_str())
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            said,
            [
                "Remember that I prefer British English.",
                "changes asked",
                "approved",
                "I'll remember Australian English.",
            ]
        );
        assert_eq!(
            exchanges[1],
            json!({"from": "person", "run": "run_1", "decided": "changes asked", "request": "approval", "asked": "Keep these words", "words": "Say Australian English, not British."})
        );
        Ok(())
    }

    /// A loop is named by its whole name, whatever its case, and never by a
    /// longer word that holds it.
    #[test]
    fn a_loop_is_named_by_its_whole_name() {
        for (text, name, at) in [
            ("Why does Reflect fail?", "reflect", Some(9)),
            ("its reflection is slow", "reflect", None),
            ("pre-reflect it", "reflect", None),
            ("ask notes-daily, then notes", "notes", Some(22)),
            ("ask notes-daily", "notes-daily", Some(4)),
            ("reflect", "reflect", Some(0)),
        ] {
            assert_eq!(named_at(text, name), at, "{text}");
        }
    }

    /// A message its run ended without answering says how in the person's
    /// words, never the receipt's label for the ending.
    #[test]
    fn an_unanswered_message_says_how_its_run_ended_in_the_persons_words() {
        let failed = |outcome: &str, why: Option<&str>| Ending::Failed {
            outcome: outcome.to_owned(),
            why: why.map(str::to_owned),
        };
        let said = [
            (
                Ending::Closed {
                    outcome: "host_closed".to_owned(),
                },
                "You stopped it before it replied.",
            ),
            (
                failed("failed", Some("its model called no tool.")),
                "It failed before it replied: its model called no tool.",
            ),
            (
                failed("timed_out", Some("it ran 30 minutes")),
                "It ran out of time before it replied.",
            ),
            (
                Ending::Refused {
                    outcome: "refused".to_owned(),
                    reason: "its day budget is spent".to_owned(),
                },
                "runx refused it: its day budget is spent.",
            ),
            (
                Ending::Answered {
                    outcome: "completed".to_owned(),
                },
                "It ended without a reply.",
            ),
        ];
        for (ending, words) in said {
            assert_eq!(unanswered(&ending), words, "{ending:?}");
        }
    }

    /// A loop's line counts how its latest runs ended, by their receipts'
    /// outcomes, before what its last run said, which it quotes: a report
    /// about other runs' trouble never reads as the loop's own.
    #[test]
    fn a_loops_line_counts_how_its_runs_ended_before_what_its_last_said()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = crate::LoopState::default();
        for day in 1..=12_u64 {
            let ending = if day == 2 {
                Ending::Failed {
                    outcome: "timed_out".to_owned(),
                    why: None,
                }
            } else {
                Ending::Answered {
                    outcome: "completed".to_owned(),
                }
            };
            state.apply(
                day,
                &RecordEvent::Settled {
                    run: format!("run_{day}"),
                    ending,
                    through: None,
                    changed: false,
                    spent_micro_usd: 0,
                    retry_at: None,
                    at: format!("2026-11-{day:02}T00:00:00Z"),
                },
            );
        }
        let counts = crate::view::run_counts(&state).ok_or("its runs, counted")?;
        assert_eq!(
            (counts.of, counts.since.as_str()),
            (10, "2026-11-03T00:00:00Z")
        );
        assert_eq!(
            counts.ended,
            std::collections::BTreeMap::from([(
                "completed".to_owned(),
                runx_contracts::views::EndedCount {
                    count: 10,
                    last: "2026-11-12T00:00:00Z".to_owned()
                }
            )])
        );
        let summary = json!({
            "name": "reflect",
            "calls": "runx/reflect#reflect",
            "state": "running",
            "runs": counts,
            "last": {
                "run": "run_12",
                "at": "2026-11-12T00:00:00Z",
                "ending": {"as": "answered", "outcome": "completed"},
                "line": "The agent skill met refused memory reads.",
            },
        });
        let now = DateTime::parse_from_rfc3339("2026-11-13T00:00:00Z")?.with_timezone(&Utc);
        assert_eq!(
            loop_line(&summary, now).2,
            "reflect (runx/reflect#reflect): running. Its last 10 runs, since 10d ago: 10 completed, the latest 1d ago. \
             The last, run_12, completed 1d ago, saying “The agent skill met refused memory reads”. \
             It has no goal."
        );
        let mut few = crate::LoopState::default();
        for (version, outcome) in [(1, "completed"), (2, "timed_out"), (3, "completed")] {
            few.apply(
                version,
                &RecordEvent::Settled {
                    run: format!("run_{version}"),
                    ending: Ending::Failed {
                        outcome: outcome.to_owned(),
                        why: None,
                    },
                    through: None,
                    changed: false,
                    spent_micro_usd: 0,
                    retry_at: None,
                    at: format!("2026-11-{:02}T00:00:00Z", 9 + version),
                },
            );
        }
        let few = crate::view::run_counts(&few).ok_or("its runs, counted")?;
        assert_eq!(
            counted(&few, now),
            "Its 3 runs, since 3d ago: 2 completed, the latest 1d ago; 1 timed out, the latest 2d ago"
        );
        // Reflect's: six failed, then every run since completed. The count
        // says how often; how long the latest has held says it stopped.
        let after = |failed: u64, runs: u64| {
            let mut state = crate::LoopState::default();
            for hour in 1..=runs {
                state.apply(
                    hour,
                    &RecordEvent::Settled {
                        run: format!("run_{hour}"),
                        ending: Ending::Failed {
                            outcome: if hour <= failed {
                                "failed"
                            } else {
                                "completed"
                            }
                            .to_owned(),
                            why: None,
                        },
                        through: None,
                        changed: false,
                        spent_micro_usd: 0,
                        retry_at: None,
                        at: format!("2026-11-12T{:02}:00:00Z", hour + 10),
                    },
                );
            }
            crate::view::run_counts(&state).ok_or("its runs, counted")
        };
        assert_eq!(
            counted(&after(6, 9)?, now),
            "Its 9 runs, since 13h ago: 6 failed, the latest 8h ago; 3 completed, the latest 5h ago. Since 7h ago, all 3 of its runs completed"
        );
        // Two that held are both, never "all 2".
        assert_eq!(
            counted(&after(6, 8)?, now),
            "Its 8 runs, since 13h ago: 6 failed, the latest 8h ago; 2 completed, the latest 6h ago. Since 7h ago, both of its runs completed"
        );
        Ok(())
    }
}
