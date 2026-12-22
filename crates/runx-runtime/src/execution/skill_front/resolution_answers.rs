use std::collections::BTreeMap;

use runx_contracts::{
    Actor, Answerers, JsonObject, JsonValue, PurchaseMethod, ResolutionRequest, ResumeDocument,
    StandingApproval, schema::NonEmptyString,
};

use super::{SkillRunError, invalid};
use crate::execution::run_record::{Answer, PendingRequest};

/// What a host brings a paused run, by the address of the request each entry
/// answers: an agent's answers and a person's decisions, each in its own lane
/// and bound to the digest of the request it answers. Beside them, the
/// decisions the run's record holds that no step has used yet, which any
/// driver of the run uses. A close never reaches a driver: it seals the run
/// from its record.
#[derive(Clone, Debug, Default)]
pub(crate) struct ResolutionAnswers {
    entries: BTreeMap<String, Entry>,
    /// An explicit correction superseding conflicting inbox evidence
    /// must itself be recorded, even when it repeats an earlier value.
    corrected: std::collections::BTreeSet<String>,
    /// The person's new standing approvals, when this host brings them,
    /// and the person who gave them.
    standing: Option<(Vec<StandingApproval>, Actor)>,
}

#[derive(Clone, Debug)]
struct Entry {
    digest: String,
    value: JsonValue,
    /// Who gave it: the channel's person under approvals, its agent under
    /// answers.
    by: Actor,
    /// Brought by this host and not yet in the run's record.
    brought: bool,
}

impl Entry {
    /// Whether it's a person's decision, not an agent's answer.
    fn decided(&self) -> bool {
        self.by.is_person()
    }

    /// The words it asks for changes in, when it does, in either spelling of
    /// an approval's answer: as given, so words of spaces are refused.
    fn changes(&self) -> Option<&str> {
        self.value
            .as_object()
            .and_then(|value| value.get("changes"))
            .and_then(JsonValue::as_str)
    }
}

impl ResolutionAnswers {
    /// `document`'s entries, each by whom `by` says its lane comes from:
    /// a decision under approvals from the channel's person, refused when
    /// the channel carries none, and an answer from its agent.
    pub(super) fn from_document(
        document: ResumeDocument,
        by: &Answerers,
    ) -> Result<Self, SkillRunError> {
        for approval in document.standing_approvals.iter().flatten() {
            approval.check().map_err(invalid)?;
        }
        let person = || {
            by.person.clone().ok_or_else(|| {
                invalid(format!(
                    "{} can't carry a person's decision: the person answers at their terminal, with `runx resume`",
                    by.agent
                ))
            })
        };
        let mut entries = document
            .answers
            .into_iter()
            .map(|(address, answer)| {
                let entry = Entry {
                    digest: answer.request_digest.into_string(),
                    value: answer.value,
                    by: by.agent.clone(),
                    brought: true,
                };
                (address, entry)
            })
            .collect::<BTreeMap<_, _>>();
        for (address, approval) in document.approvals {
            let value = match (approval.approved, approval.value) {
                // A no that asks what made it to make it again, in the
                // person's words, and nothing beside them (control.md 5b).
                (Some(false), None) if approval.changes.is_some() => {
                    if approval.reason.is_some()
                        || approval.choice.is_some()
                        || approval.revise.is_some()
                    {
                        return Err(invalid(format!(
                            "{address} asks for changes in their words alone: no reason, choice or revision beside them"
                        )));
                    }
                    if approval
                        .changes
                        .as_ref()
                        .is_some_and(|changes| changes.trim().is_empty())
                    {
                        return Err(invalid(format!(
                            "{address} asks for changes in words: say what should change"
                        )));
                    }
                    let changes = approval.changes.map(NonEmptyString::into_string);
                    JsonValue::Object(JsonObject::from([
                        ("approved".to_owned(), JsonValue::Bool(false)),
                        (
                            "changes".to_owned(),
                            JsonValue::String(changes.unwrap_or_default()),
                        ),
                    ]))
                }
                (_, _) if approval.changes.is_some() => {
                    return Err(invalid(format!(
                        "{address} asks for changes only with approved: false"
                    )));
                }
                (Some(approved), None) => {
                    let mut decision =
                        JsonObject::from([("approved".to_owned(), JsonValue::Bool(approved))]);
                    if let Some(reason) = approval.reason {
                        decision
                            .insert("reason".to_owned(), JsonValue::String(reason.into_string()));
                    }
                    // A purchase's answer names the method it pays with (N10).
                    if let Some(choice) = approval.choice {
                        decision
                            .insert("choice".to_owned(), JsonValue::String(choice.into_string()));
                    }
                    // What the person changed before they approved, which only
                    // a yes carries (control.md §5).
                    match approval.revise {
                        Some(revise) if approved && !revise.is_empty() => {
                            decision.insert("revise".to_owned(), JsonValue::Object(revise));
                        }
                        Some(_) => {
                            return Err(invalid(format!(
                                "{address} revises only an approval it approves, naming at least one field"
                            )));
                        }
                        None => {}
                    }
                    JsonValue::Object(decision)
                }
                (None, Some(value))
                    if approval.reason.is_none()
                        && approval.choice.is_none()
                        && approval.revise.is_none() =>
                {
                    value
                }
                _ => {
                    return Err(invalid(format!(
                        "{address} takes approved, with a reason, a purchase's choice or a revision, for an approval, or a value alone for a retry"
                    )));
                }
            };
            let entry = Entry {
                digest: approval.request_digest.into_string(),
                value,
                by: person()?,
                brought: true,
            };
            if entries.insert(address.clone(), entry).is_some() {
                return Err(invalid(format!(
                    "request {address} is declared in both answers and approvals"
                )));
            }
        }
        let standing = match document.standing_approvals {
            Some(approvals) => Some((approvals, person()?)),
            None => None,
        };
        Ok(Self {
            entries,
            standing,
            ..Self::default()
        })
    }

    /// Keep only the entries that answer a request the run waits on now, by
    /// its address and its digest: one whose request was answered since, or
    /// changed, is passed over.
    pub(super) fn retain_waiting(&mut self, waiting: &[PendingRequest]) {
        self.entries.retain(|address, entry| {
            waiting
                .iter()
                .any(|request| request.id == *address && request.digest == entry.digest)
        });
    }

    /// Whether an entry answers a request the run doesn't wait on now, by
    /// its address.
    pub(super) fn names_unwaited(&self, waiting: &[PendingRequest]) -> bool {
        self.entries
            .keys()
            .any(|address| !waiting.iter().any(|request| request.id == *address))
    }

    /// Pass over each entry the run took already: one for a request it no
    /// longer waits on that is exactly an answer `applied` holds for it, the
    /// same request by its digest, the same value and the same lane. A host
    /// recovering a lapsed attempt can't know whether the attempt's answers
    /// reached the run, so sending them again applies nothing twice. A
    /// different answer to a request answered already is still refused.
    pub(super) fn pass_over_applied(&mut self, waiting: &[PendingRequest], applied: &[Answer]) {
        self.entries.retain(|address, entry| {
            waiting.iter().any(|request| request.id == *address)
                || !applied.iter().any(|answer| {
                    answer.request_id == *address
                        && answer.request_digest == entry.digest
                        && answer.value == entry.value
                        && answer.by.is_person() == entry.decided()
                })
        });
    }

    pub(super) fn after_decisions(
        &mut self,
        order: &crate::execution::run_record::inbox::DecisionOrder,
        sequence: u64,
    ) {
        self.entries.retain(|address, entry| {
            order
                .requests
                .get(&(address.clone(), entry.digest.clone()))
                .is_none_or(|value| *value < sequence)
        });
        if sequence <= order.standing {
            self.standing = None;
        }
    }

    /// Take `other`'s entries and its standing approvals: a later delivery's
    /// entry for an address replaces an earlier one's.
    pub(super) fn absorb(&mut self, other: Self) {
        for (id, entry) in &other.entries {
            if self
                .entries
                .get(id)
                .is_some_and(|old| old.digest == entry.digest && old.value != entry.value)
            {
                self.corrected.insert(id.clone());
            }
        }
        self.corrected.extend(other.corrected);
        self.entries.extend(other.entries);
        if other.standing.is_some() {
            self.standing = other.standing;
        }
    }

    /// The answer to the request at `address` whose digest is `digest`; a
    /// different request at that address is not answered.
    pub(super) fn get(&self, address: &str, digest: &str) -> Option<&JsonValue> {
        self.entries
            .get(address)
            .filter(|entry| entry.digest == digest)
            .map(|entry| &entry.value)
    }

    /// Who gave the entry at `address`.
    pub(super) fn by(&self, address: &str) -> Option<&Actor> {
        self.entries.get(address).map(|entry| &entry.by)
    }

    /// Whether this host brings agent work, not only a person's decisions.
    pub(super) fn answers_agents(&self) -> bool {
        self.agent_work().next().is_some()
    }

    /// The addresses of the agent work this host brings.
    pub(super) fn agent_work(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.brought && !entry.decided())
            .map(|(address, _)| address.as_str())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.standing.is_none()
    }

    /// The person's new standing approvals this host brings, and who gave
    /// them.
    pub(super) fn standing(&self) -> Option<(&[StandingApproval], &Actor)> {
        self.standing
            .as_ref()
            .map(|(approvals, by)| (approvals.as_slice(), by))
    }

    /// An explicit answer always takes precedence over a standing rule.
    /// Readiness and admission expand the same rules against the same gates.
    pub(super) fn resolve(
        &mut self,
        recorded: Vec<Answer>,
        waiting: &[PendingRequest],
        artifacts: &std::path::Path,
        store: &impl crate::kernel::store::Source,
        run_id: &str,
    ) -> Result<(), SkillRunError> {
        self.join_recorded(recorded);
        let rule = match &self.standing {
            Some(current) => Some(current.clone()),
            None => crate::execution::run_record::interrupted_standing(store, run_id)?,
        };
        if let Some((approvals, by)) = rule {
            for request in waiting {
                if self.get(&request.id, &request.digest).is_some() {
                    continue;
                }
                let value: ResolutionRequest = serde_json::to_value(&request.value)
                    .and_then(serde_json::from_value)
                    .map_err(|source| {
                        crate::RuntimeError::json("reading a waited request", source)
                    })?;
                if crate::execution::engine::floor::covers(&value, &approvals, artifacts)? {
                    self.grant(&request.id, &request.digest, &by);
                }
            }
        }
        Ok(())
    }

    /// Approve the request at `address` for `by`, as a standing approval
    /// they just granted covers it; a decision this host brings for it
    /// stands instead.
    pub(super) fn grant(&mut self, address: &str, digest: &str, by: &Actor) {
        self.entries
            .entry(address.to_owned())
            .or_insert_with(|| Entry {
                digest: digest.to_owned(),
                value: JsonValue::Object(JsonObject::from([
                    ("approved".to_owned(), JsonValue::Bool(true)),
                    (
                        "reason".to_owned(),
                        JsonValue::String("a standing approval covers it".to_owned()),
                    ),
                ])),
                by: by.clone(),
                brought: true,
            });
    }

    /// Every entry answers a request the run waits on now, by its address
    /// and its digest, in its lane: a person's approvals, purchases and
    /// retries in theirs, an agent's inputs and acts in the agent's. A
    /// request that changed since its host read it refuses the whole resume,
    /// and no entry reaches a request first asked during it.
    pub(super) fn check_waiting(
        &self,
        run_id: &str,
        waiting: &[PendingRequest],
    ) -> Result<(), SkillRunError> {
        for (address, entry) in &self.entries {
            let request = match waiting.iter().find(|request| request.id == *address) {
                Some(request) if request.digest == entry.digest => request,
                Some(request) => {
                    return Err(invalid(format!(
                        "the request at {address} changed since it was read; run {run_id} waits on {}",
                        request.digest
                    )));
                }
                None => {
                    return Err(invalid(format!(
                        "{address} names no request run {run_id} waits on; it waits on [{}]",
                        waiting
                            .iter()
                            .map(|request| request.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            };
            let takes_changes = request.changes;
            let request: ResolutionRequest = serde_json::to_value(&request.value)
                .and_then(serde_json::from_value)
                .map_err(|error| invalid(format!("the request at {address}: {error}")))?;
            // Changes reach only what can make itself again with them, as
            // the run recorded its wait, however an approval's answer spells
            // them. Another request's field of that name is its own.
            if let ResolutionRequest::Approval { .. } = &request
                && let Some(changes) = entry.changes()
            {
                if !takes_changes {
                    return Err(invalid(format!(
                        "{address} can't be asked to change: only a call a model made itself can be. Decline it, or edit it before approving"
                    )));
                }
                if changes.trim().is_empty() {
                    return Err(invalid(format!(
                        "{address} asks for changes in words: say what should change"
                    )));
                }
            }
            check_lane(address, entry, &request)?;
        }
        Ok(())
    }

    /// Join the answers the run's record holds that no step has used yet.
    /// One this host brings again is the same answer and is not recorded
    /// twice; a different one replaces it, as a corrected answer to a
    /// request that refused the first.
    pub(super) fn join_recorded(&mut self, recorded: Vec<Answer>) {
        for answer in recorded {
            match self.entries.get_mut(&answer.request_id) {
                Some(entry)
                    if !self.corrected.contains(&answer.request_id)
                        && entry.digest == answer.request_digest
                        && entry.value == answer.value
                        && entry.decided() == answer.by.is_person() =>
                {
                    entry.brought = false;
                }
                // This host's entry answers the request now.
                Some(_) => {}
                None => {
                    self.entries.insert(
                        answer.request_id,
                        Entry {
                            digest: answer.request_digest,
                            value: answer.value,
                            by: answer.by,
                            brought: false,
                        },
                    );
                }
            }
        }
    }

    /// The person's decisions this host brings that the run's record does
    /// not hold yet. Their lane checked each against its request, so no step
    /// refuses one; an agent's answer is checked by the step that uses it,
    /// and recorded only when used.
    pub(super) fn brought(&self) -> Vec<Answer> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.brought && entry.decided())
            .map(|(address, entry)| Answer {
                request_id: address.clone(),
                request_digest: entry.digest.clone(),
                value: entry.value.clone(),
                by: entry.by.clone(),
                input_digest: None,
                gate: None,
            })
            .collect()
    }
}

/// An entry answers its request in that request's lane, in the shape it
/// takes.
fn check_lane(
    address: &str,
    entry: &Entry,
    request: &ResolutionRequest,
) -> Result<(), SkillRunError> {
    match request {
        // A wait is runx's own, as a bounded retry is: nobody answers it.
        ResolutionRequest::Wait { until, .. } => Err(invalid(format!(
            "{address} is a wait, which takes no answer: a resume at or after {until}, in milliseconds since the epoch, settles it"
        ))),
        ResolutionRequest::Approval { .. }
        | ResolutionRequest::Retry { .. }
        | ResolutionRequest::Purchase { .. }
            if !entry.decided() =>
        {
            Err(invalid(format!(
                "{address} is a person's to answer, under approvals, and this came from {}",
                entry.by
            )))
        }
        ResolutionRequest::Turn { .. } if entry.decided() => Err(invalid(format!(
            "{address} is an agent's to answer, under answers"
        ))),
        // Questions are the person's, answered against them.
        ResolutionRequest::Input { .. } if !entry.decided() => Err(invalid(format!(
            "{address} is a person's to answer, under approvals, and this came from {}",
            entry.by
        ))),
        ResolutionRequest::Input { questions, .. } => {
            runx_contracts::check_answer(questions, &entry.value)
                .map_err(|reason| invalid(format!("the answer to {address} was refused: {reason}")))
        }
        ResolutionRequest::Approval { .. }
            if entry
                .value
                .as_object()
                .and_then(|decision| decision.get("approved"))
                .is_none() =>
        {
            Err(invalid(format!(
                "{address} is an approval: answer it with approved"
            )))
        }
        // A bounded retry is runx's own: it runs again after its delay.
        ResolutionRequest::Retry {
            retry_after_seconds,
            ..
        } if *retry_after_seconds > 0 => Err(invalid(format!(
            "runx runs {address} again itself {retry_after_seconds} seconds after it paused; resume with no entries then"
        ))),
        // A person answers a call's wait once nothing its act's evidence
        // holds settles it: run it again, or leave it failed.
        ResolutionRequest::Retry { .. }
            if crate::execution::engine::retry_answer(&entry.value).is_none() =>
        {
            Err(invalid(format!(
                "{address} is answered with value {{\"retry\": true}} to run it again or {{\"retry\": false}} to leave it failed"
            )))
        }
        // A purchase is declined, or approved with one of the methods the
        // person was shown (N10).
        ResolutionRequest::Purchase { purchase, .. } => {
            let decision = entry.value.as_object();
            let field = |name: &str| decision.and_then(|decision| decision.get(name));
            let offered = |choice: &str| {
                purchase
                    .methods
                    .iter()
                    .any(|method| method.choice() == choice)
            };
            match field("approved").and_then(JsonValue::as_bool) {
                Some(false) => Ok(()),
                Some(true)
                    if field("choice")
                        .and_then(JsonValue::as_str)
                        .is_some_and(offered) =>
                {
                    Ok(())
                }
                _ => Err(invalid(format!(
                    "{address} is a purchase: decline it with approved false, or approve it with the choice of one of its methods: {}",
                    purchase
                        .methods
                        .iter()
                        .map(PurchaseMethod::choice)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))),
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use runx_contracts::{ApprovalGate, ResolutionRequest, ResumeDocument, RetryResend};

    use super::ResolutionAnswers;
    use crate::execution::run_record::{Answer, PendingRequest};

    fn answers(value: serde_json::Value) -> Result<ResolutionAnswers, String> {
        let document: ResumeDocument =
            serde_json::from_value(value).map_err(|error| error.to_string())?;
        ResolutionAnswers::from_document(
            document,
            &runx_contracts::Answerers::terminal("person".into()),
        )
        .map_err(|error| error.to_string())
    }

    fn waiting(address: &str, digest: &str, request: ResolutionRequest) -> PendingRequest {
        PendingRequest {
            id: address.to_owned(),
            value: runx_contracts::JsonValue::from_serialize(&request)
                .unwrap_or(runx_contracts::JsonValue::Null),
            digest: digest.to_owned(),
            changes: false,
        }
    }

    fn input(address: &str) -> ResolutionRequest {
        ResolutionRequest::Input {
            id: address.into(),
            questions: Vec::new(),
            reason: None,
        }
    }

    fn approval(address: &str) -> ResolutionRequest {
        ResolutionRequest::Approval {
            id: address.into(),
            gate: Box::new(ApprovalGate {
                id: address.into(),
                reason: "Send it?".into(),
                gate_type: None,
                summary: None,
                payload: None,
                payload_artifact: None,
                presented: None,
                revisable: Vec::new(),
            }),
        }
    }

    fn retry(address: &str, retry_after_seconds: u64, resend: RetryResend) -> ResolutionRequest {
        ResolutionRequest::Retry {
            id: address.into(),
            reason: "it has not settled".into(),
            retry_after_seconds,
            resend,
        }
    }

    /// Who an entry is from is the channel's to say, never the document's:
    /// an agent's answer from its agent, a decision from its person, and a
    /// decision on a channel that carries no person refused.
    #[test]
    fn each_lane_is_whom_the_channel_says_and_a_decision_needs_a_person() -> Result<(), String> {
        let document = |value: serde_json::Value| -> Result<ResumeDocument, String> {
            serde_json::from_value(value).map_err(|error| error.to_string())
        };
        let turn = document(serde_json::json!({
            "answers": {"draft": {"request_digest": "sha256:a", "value": "done"}}
        }))?;
        let on_mcp = ResolutionAnswers::from_document(turn, &runx_contracts::Answerers::mcp())
            .map_err(|error| error.to_string())?;
        assert_eq!(
            on_mcp.by("draft"),
            Some(&runx_contracts::Actor::mcp_agent())
        );

        let decision = document(serde_json::json!({
            "approvals": {"send.approval": {"request_digest": "sha256:b", "approved": true}}
        }))?;
        let refused = ResolutionAnswers::from_document(decision, &runx_contracts::Answerers::mcp())
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(
            refused.contains("can't carry a person's decision"),
            "{refused}"
        );
        Ok(())
    }

    #[test]
    fn an_entry_answers_only_the_request_it_is_bound_to() -> Result<(), String> {
        let bound = answers(serde_json::json!({
            "answers": {"draft": {"request_digest": "sha256:a", "value": "done"}},
            "approvals": {"send.approval": {"request_digest": "sha256:b", "approved": true}}
        }))?;
        assert!(bound.get("draft", "sha256:a").is_some());
        assert!(bound.get("draft", "sha256:changed").is_none());
        assert!(
            bound
                .by("send.approval")
                .is_some_and(runx_contracts::Actor::is_person)
        );
        assert!(
            !bound
                .by("draft")
                .is_some_and(runx_contracts::Actor::is_person)
        );
        assert!(bound.answers_agents());
        Ok(())
    }

    #[test]
    fn a_resume_refuses_a_changed_or_unasked_request() -> Result<(), String> {
        let bound = answers(serde_json::json!({
            "approvals": {"send": {"request_digest": "sha256:a", "approved": true}}
        }))?;
        assert!(
            bound
                .check_waiting("run", &[waiting("send", "sha256:a", approval("send"))])
                .is_ok()
        );
        let changed = bound
            .check_waiting("run", &[waiting("send", "sha256:b", approval("send"))])
            .err()
            .ok_or("a changed request is refused")?;
        assert!(changed.to_string().contains("changed since it was read"));
        assert!(
            bound
                .check_waiting("run", &[waiting("other", "sha256:a", approval("other"))])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn only_an_approvals_answer_asks_for_changes() -> Result<(), String> {
        // A question's field named `changes` is its own answer, never an
        // approval's ask for changes.
        let question = ResolutionRequest::Input {
            id: "ask".into(),
            questions: serde_json::from_value(serde_json::json!([
                {"id": "changes", "prompt": "What changed?", "required": true, "type": "text",
                 "free_text": true}
            ]))
            .map_err(|error| error.to_string())?,
            reason: None,
        };
        let answered = answers(serde_json::json!({
            "approvals": {"ask": {"request_digest": "sha256:q", "value": {"changes": {"text": "shorter"}}}}
        }))?;
        assert!(
            answered
                .check_waiting("run", &[waiting("ask", "sha256:q", question)])
                .is_ok()
        );
        // An approval's changes, in its value's spelling too, come in words.
        let spaces = answers(serde_json::json!({
            "approvals": {"send": {"request_digest": "sha256:a", "value": {"approved": false, "changes": "  "}}}
        }))?;
        let mut send = waiting("send", "sha256:a", approval("send"));
        send.changes = true;
        let refused = spaces
            .check_waiting("run", std::slice::from_ref(&send))
            .err()
            .ok_or("changes of spaces were taken")?;
        assert!(
            refused.to_string().contains("say what should change"),
            "{refused}"
        );
        Ok(())
    }

    #[test]
    fn the_person_answers_questions_against_them() -> Result<(), String> {
        let questions = ResolutionRequest::Input {
            id: "ask".into(),
            questions: serde_json::from_value(serde_json::json!([
                {"id": "base", "prompt": "Which base?", "required": true, "type": "choice",
                 "options": [{"label": "main"}, {"label": "next"}]},
                {"id": "note", "prompt": "Anything else?", "required": false, "type": "text",
                 "free_text": true}
            ]))
            .map_err(|error| error.to_string())?,
            reason: None,
        };
        let answer = |lane: &str, value: serde_json::Value| {
            answers(
                serde_json::json!({lane: {"ask": {"request_digest": "sha256:q", "value": value}}}),
            )
            .and_then(|bound| {
                bound
                    .check_waiting("run", &[waiting("ask", "sha256:q", questions.clone())])
                    .map_err(|error| error.to_string())
            })
        };
        assert!(answer("approvals", serde_json::json!({"base": {"option": "main"}})).is_ok());
        assert!(
            answer(
                "approvals",
                serde_json::json!({"base": {"option": "next"}, "note": {"text": "ship it"}})
            )
            .is_ok()
        );
        for refused in [
            serde_json::json!({"note": {"text": "no base"}}),
            serde_json::json!({"base": {"option": "dev"}}),
            serde_json::json!({"base": {"text": "my own"}}),
            serde_json::json!({"base": {"option": "main"}, "other": {"text": "x"}}),
        ] {
            assert!(answer("approvals", refused.clone()).is_err(), "{refused}");
        }
        assert!(
            answer("answers", serde_json::json!({"base": {"option": "main"}})).is_err(),
            "questions are the person's"
        );
        Ok(())
    }

    #[test]
    fn each_lane_answers_only_its_own_requests() -> Result<(), String> {
        let refused = |document: serde_json::Value, request: ResolutionRequest| {
            answers(document).and_then(|bound| {
                bound
                    .check_waiting("run", &[waiting("ask", "sha256:a", request)])
                    .map_err(|error| error.to_string())
            })
        };
        let agent = serde_json::json!({"answers": {"ask": {"request_digest": "sha256:a", "value": {"retry": true}}}});
        let person = serde_json::json!({"approvals": {"ask": {"request_digest": "sha256:a", "value": {"retry": true}}}});
        assert!(refused(agent.clone(), approval("ask")).is_err());
        assert!(refused(agent, retry("ask", 0, RetryResend::Safe)).is_err());
        assert!(refused(person.clone(), input("ask")).is_err());
        assert!(refused(person.clone(), approval("ask")).is_err());
        assert!(refused(person.clone(), retry("ask", 0, RetryResend::Safe)).is_ok());
        // A call that can't be sent again unseen still waits on the person,
        // who runs it again or leaves it failed (ruled 11 November).
        let declined = serde_json::json!({"approvals": {"ask": {"request_digest": "sha256:a", "value": {"retry": false}}}});
        for resend in [RetryResend::Safe, RetryResend::Unsafe] {
            assert!(refused(person.clone(), retry("ask", 0, resend)).is_ok());
            assert!(refused(declined.clone(), retry("ask", 0, resend)).is_ok());
        }
        let bounded = refused(person, retry("ask", 300, RetryResend::Safe))
            .err()
            .ok_or("a bounded retry is runx's own")?;
        assert!(bounded.contains("again itself"), "{bounded}");
        let unanswered = refused(
            serde_json::json!({"approvals": {"ask": {"request_digest": "sha256:a", "value": {"retry": "yes"}}}}),
            retry("ask", 0, RetryResend::Unsafe),
        )
        .err()
        .ok_or("a retry takes true or false")?;
        assert!(unanswered.contains("{\"retry\": false}"), "{unanswered}");
        assert!(
            answers(serde_json::json!({"approvals": {"ask": {"request_digest": "sha256:a"}}}))
                .is_err(),
            "an entry decides something"
        );
        Ok(())
    }

    fn purchase(address: &str) -> Result<ResolutionRequest, String> {
        let digest = |character: char| format!("sha256:{}", character.to_string().repeat(64));
        let purchase = serde_json::from_value(serde_json::json!({
            "skill": "acme/documents",
            "method": "main",
            "offer_version": {
                "offer_id": "acme/documents#main",
                "version": "1.0.0",
                "profile_digest": digest('a'),
                "input_schema_digest": digest('b'),
                "output_schema_digest": digest('c'),
            },
            "package_digest": digest('d'),
            "seller_ref": {"type": "principal", "uri": "runx:principal:acme"},
            "amount_minor": 5,
            "currency": "USD",
            "input_digest": digest('e'),
            "quote": {
                "purchase_id": "paid-1",
                "expires_at": "2026-10-16T00:05:00Z",
                "payment_options": [{
                    "option": {"settlement_family": "x402", "payload_digest": digest('a')},
                    "expires_at": "2026-10-16T00:05:00Z",
                    "quote_ref": {"type": "receipt", "uri": "runx:receipt:quote-1"},
                    "payment_method": {"method": "exact", "network": "eip155:8453", "asset": "usdc", "pay_to": "0xacme"}
                }],
            },
            "methods": [
                {"kind": "balance", "available_micro": 80000, "total_minor": 5},
                {"kind": "grant", "choice": "choice.wallet", "instance_id": "hosted.wallet", "connector": "wallet/evm", "total_minor": 5, "option": {"settlement_family": "x402", "payload_digest": digest('a')}},
            ],
        }))
        .map_err(|error| error.to_string())?;
        Ok(ResolutionRequest::Purchase {
            id: address.into(),
            purchase: Box::new(purchase),
        })
    }

    #[test]
    fn a_purchase_is_the_persons_and_pays_only_with_a_method_it_offered() -> Result<(), String> {
        let request = purchase("buy")?;
        let check = |lane: &str, entry: serde_json::Value| {
            let mut entry = entry;
            entry["request_digest"] = serde_json::json!("sha256:p");
            answers(serde_json::json!({lane: {"buy": entry}})).and_then(|bound| {
                bound
                    .check_waiting("run", &[waiting("buy", "sha256:p", request.clone())])
                    .map_err(|error| error.to_string())
            })
        };
        for decided in [
            serde_json::json!({"approved": true, "choice": "runx:balance"}),
            serde_json::json!({"approved": true, "choice": "choice.wallet"}),
            serde_json::json!({"approved": false, "reason": "too dear"}),
        ] {
            assert!(check("approvals", decided.clone()).is_ok(), "{decided}");
        }
        let agent = check(
            "answers",
            serde_json::json!({"value": {"approved": true, "choice": "runx:balance"}}),
        )
        .err()
        .ok_or("an agent never decides a purchase")?;
        assert!(agent.contains("a person's to answer"), "{agent}");
        for refused in [
            serde_json::json!({"approved": true}),
            serde_json::json!({"approved": true, "choice": "other.wallet"}),
            serde_json::json!({"value": {"retry": true}}),
        ] {
            let error = check("approvals", refused.clone())
                .err()
                .ok_or(format!("{refused} is refused"))?;
            assert!(error.contains("runx:balance, choice.wallet"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn a_recorded_answer_is_used_and_a_redelivery_is_not_recorded_twice() -> Result<(), String> {
        let recorded = || Answer {
            request_id: "send.approval".to_owned(),
            request_digest: "sha256:b".to_owned(),
            value: runx_contracts::JsonValue::Object(
                [("approved".to_owned(), runx_contracts::JsonValue::Bool(true))].into(),
            ),
            by: runx_contracts::Actor::person_at_terminal("person".into()),
            input_digest: None,
            gate: None,
        };
        let mut empty = ResolutionAnswers::default();
        empty.join_recorded(vec![recorded()]);
        assert!(!empty.is_empty(), "a resume with no entries continues");
        assert!(empty.get("send.approval", "sha256:b").is_some());
        assert!(empty.brought().is_empty());

        let mut again = answers(serde_json::json!({
            "approvals": {"send.approval": {"request_digest": "sha256:b", "approved": true}}
        }))?;
        again.join_recorded(vec![recorded()]);
        assert!(
            again.brought().is_empty(),
            "the same answer is recorded once"
        );

        let mut corrected = answers(serde_json::json!({
            "approvals": {"send.approval": {"request_digest": "sha256:b", "approved": false}}
        }))?;
        corrected.join_recorded(vec![recorded()]);
        assert_eq!(
            corrected.brought().len(),
            1,
            "a different answer replaces it"
        );
        assert_eq!(
            corrected.get("send.approval", "sha256:b"),
            Some(&runx_contracts::JsonValue::Object(
                [(
                    "approved".to_owned(),
                    runx_contracts::JsonValue::Bool(false)
                )]
                .into(),
            ))
        );
        Ok(())
    }
}
