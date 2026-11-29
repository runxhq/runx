//! The approval floor: where a run's `effects` decides, at any depth, each
//! step that would change something, when the call or step is admitted and
//! before it is claimed, so nothing waiting on the person is ever "may have
//! run". A change is a step that changes the workspace or runs a process, or
//! a connector operation that writes.
//!
//! Under `effects: allow` nothing waits. Under `ask` a change waits on a
//! person unless a standing approval the person granted covers it: a local
//! effect on an approval of gate type `tool` carrying exactly what it would
//! do, and an operation's write on its call's one gate, which admission opens
//! bound to the call's intent, of gate type `write`, carrying every reason the
//! call waits. A write that carries an approval of its own, its operation's
//! or its step's, keeps that one, and a package's own `store` state is
//! exempt. Under `none` every change is refused, a write with its own
//! approval and a `store` write included.
//!
//! Writing the person's own record, an append to a `said:` stream, their
//! exact words, or to an `observed:` one, what an agent found, on the
//! runtime's own `private`, is no change to the workspace or at a provider,
//! so the floor never holds it, and its term decides it (D22). A read turn
//! that learns something keeps it. That isn't an exception to `none`'s
//! wall: every `private` call needs a term the host grants, and no skill's
//! name is in the rule.

use std::path::Path;

use runx_contracts::{
    ApprovalGate, AuthorityVerb, Effects, JsonObject, JsonValue, Reference, ReferenceType,
    ResolutionRequest, StandingApproval,
};
use runx_parser::{StepKind, ToolTarget, WorkflowStep};

use super::Runtime;
use crate::RuntimeError;
use crate::approval::{ApprovalError, ApprovalResolution};
use crate::capability::LocalEffect;
use crate::host::Host;
use crate::kernel::operation::OperationWrite;

/// What admitted a step the floor would hold.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Admitted {
    /// The step changes nothing, or the run's `effects` hold nothing.
    Free,
    /// The person approved the exact effect: who, the gate it answered by
    /// its key, and when.
    Person(crate::kernel::custody::ApprovalRecord),
    /// A standing approval the person granted covers it.
    Standing(StandingApproval),
    /// A write that waits on a person: its call's one gate, which admission
    /// opens bound to the call's intent, carries the floor's reason with any
    /// of admission's own.
    Held,
}

impl Admitted {
    /// The reference the step's receipt carries for whose confirmation let it
    /// run.
    pub(super) fn reference(&self) -> Result<Vec<Reference>, RuntimeError> {
        let mut reference = match self {
            Self::Free | Self::Held => return Ok(Vec::new()),
            // The person's approval of the exact gate it answered, when they
            // gave it, and who they are.
            Self::Person(record) => {
                let mut approval = Reference::with_uri(ReferenceType::Verification, record.uri());
                approval.label = Some("approved by a person".into());
                approval.observed_at = Some(record.recorded_at.clone().into());
                return Ok(std::iter::once(approval)
                    .chain(record.approved_by().map(|mut person| {
                        person.label = Some("who approved".into());
                        person
                    }))
                    .collect());
            }
            Self::Standing(entry) => Reference::runx(
                ReferenceType::ScopeAdmission,
                &format!(
                    "standing:{}",
                    runx_contracts::canonical_digest(entry).map_err(|error| {
                        RuntimeError::EngineInvariant {
                            context: "naming a standing approval",
                            message: error.to_string(),
                        }
                    })?
                ),
            ),
        };
        reference.label = Some("a standing approval".into());
        Ok(vec![reference])
    }

    /// The standing approval that admitted the step, if one did.
    pub(super) fn standing(&self) -> Option<&StandingApproval> {
        match self {
            Self::Standing(entry) => Some(entry),
            Self::Free | Self::Person(_) | Self::Held => None,
        }
    }
}

/// What a step would change that the run's `effects` decides.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Change {
    /// A change to the workspace, or a process runx runs.
    Local(LocalEffect),
    /// A connector operation's write.
    Write(OperationWrite),
}

impl Change {
    /// Why the run refuses it under `effects: none`.
    fn refused(&self) -> String {
        let what = match self {
            Self::Local(effect) => match &effect.argv {
                Some(argv) => format!("running {}", argv.join(" ")),
                None => format!("changing {}", effect.paths.join(", ")),
            },
            Self::Write(write) => format!("the {}/{} write", write.connector, write.operation),
        };
        format!("the run's effects are none, so it changes nothing: {what} is refused")
    }

    fn verb(&self) -> AuthorityVerb {
        match self {
            Self::Local(_) => AuthorityVerb::Execute,
            Self::Write(_) => AuthorityVerb::Write,
        }
    }
}

/// What the person is asked of a local effect: the command it runs, or the
/// files it changes.
fn reason(effect: &LocalEffect) -> String {
    match &effect.argv {
        Some(argv) => format!("Run {}", argv.join(" ")),
        None => format!("Change {}", effect.paths.join(", ")),
    }
}

/// Why a local effect the person was asked about no longer runs.
fn changed(effect: &LocalEffect) -> String {
    match &effect.argv {
        Some(argv) => format!(
            "{} changed after the person was asked to approve it",
            argv.join(" ")
        ),
        None => format!(
            "{} changed after the person was asked to approve the change; read it again",
            effect.paths.join(", ")
        ),
    }
}

/// Decide the floor for `step` with `inputs` under the run's `effects`: free,
/// covered by a standing approval, approved by the person through `host`, or
/// refused. A step still waiting on the person is pending on its gate; one
/// the person declined, or one `effects: none` refuses, is refused.
pub(super) fn hold<A>(
    runtime: &Runtime<A>,
    workflow_dir: &Path,
    step: &WorkflowStep,
    inputs: &JsonObject,
    host: &mut dyn Host,
) -> Result<Admitted, RuntimeError> {
    let options = &runtime.options;
    let authority = options.run_authority.as_ref();
    let effects = crate::kernel::authority::step_effects(authority, step);
    if effects == Effects::Allow {
        return Ok(Admitted::Free);
    }
    if effects == Effects::None
        && let Some(refusal) =
            super::wall::process_read_refusal(runtime, workflow_dir, step, inputs)?
    {
        return Err(refusal);
    }
    let Some(change) = change(runtime, workflow_dir, step, inputs, effects)? else {
        return Ok(Admitted::Free);
    };
    if effects == Effects::None {
        return Err(RuntimeError::AuthorityDenied {
            verb: change.verb(),
            step_id: step.id.clone(),
            reason: change.refused(),
        });
    }
    let standing = authority.map_or(&[][..], |authority| &authority.standing_approvals);
    if let Some(entry) = covering(&change, standing) {
        return Ok(Admitted::Standing(entry.clone()));
    }
    let effect = match change {
        Change::Local(effect) => effect,
        Change::Write(_) => return Ok(Admitted::Held),
    };
    let gate_id = format!("{}/tool", step.id);
    let request_id = options.run.address(&gate_id);
    let mut gate = ApprovalGate {
        id: gate_id.into(),
        reason: reason(&effect).into(),
        gate_type: Some("tool".to_owned()),
        summary: Some(JsonObject::from([(
            "step".to_owned(),
            JsonValue::String(step.id.clone()),
        )])),
        payload: None,
        payload_artifact: None,
        presented: None,
        revisable: Vec::new(),
    };
    let stale = changed(&effect);
    let presented = local_presented(&effect.payload);
    crate::approval::carry_payload(
        &mut gate,
        effect.payload,
        None,
        &crate::paths::RunxPaths::resolve(&options.env, workflow_dir).artifacts(),
        options.run.run_id(),
    )
    .map_err(|message| RuntimeError::effect_state("carrying a local effect", message))?;
    gate.presented = presented;
    let resolution = match crate::approval::request_approval(host, request_id.clone(), gate.clone())
    {
        Ok(resolution) => resolution,
        // The effect is not the one the person was asked about: a file it
        // changes changed since. What they approved never runs; the call is
        // refused, naming what changed, and its agent reads it again.
        Err(ApprovalError::Runtime(RuntimeError::ContinuationRejected { .. })) => {
            return Err(RuntimeError::AuthorityDenied {
                verb: AuthorityVerb::Execute,
                step_id: step.id.clone(),
                reason: stale,
            });
        }
        Err(error) => {
            return Err(RuntimeError::effect_state(
                "asking for a local effect",
                error.to_string(),
            ));
        }
    };
    match resolution {
        ApprovalResolution::Approved {
            by,
            idempotency_key,
            ..
        } => Ok(Admitted::Person(
            crate::kernel::custody::ApprovalRecord::new(by, idempotency_key, options.clock.now()),
        )),
        ApprovalResolution::Declined {
            reason, changes, ..
        } => Err(RuntimeError::Declined {
            step_id: step.id.clone(),
            no: crate::approval::No {
                said: reason,
                changes,
            },
            what: gate.reason.as_str().to_owned(),
        }),
        ApprovalResolution::Pending { .. } => Err(RuntimeError::ResolutionPending {
            step_id: step.id.clone(),
            reason: format!("{} waits on the person", step.id),
            request: Box::new(ResolutionRequest::Approval {
                id: request_id.into(),
                gate: Box::new(gate),
            }),
            child: None,
        }),
    }
}

/// What `step` with `inputs` would change that `effects` decides: a local
/// effect, or an operation's write. Under `ask`, a write that carries an
/// approval of its own is decided by that approval, and a package's own
/// `store` state is exempt; a turn's own call never writes to `store`, so a
/// `store` write here is a package's deterministic step. So is a command a
/// run gives its host: its loop's file is the person's grant of it, and a
/// loop edit or new loop waits for them anyway.
fn change<A>(
    runtime: &Runtime<A>,
    workflow_dir: &Path,
    step: &WorkflowStep,
    inputs: &JsonObject,
    effects: Effects,
) -> Result<Option<Change>, RuntimeError> {
    let StepKind::Operation(target) = &step.kind else {
        return Ok(local_effect(runtime, workflow_dir, step, inputs)?.map(Change::Local));
    };
    let refused = |reason| RuntimeError::step_failed(&step.id, reason);
    let Some(call) =
        crate::kernel::operation::declared_call(target, inputs, &runtime.options.env, workflow_dir)
            .map_err(refused)?
    else {
        return Ok(None);
    };
    // A call that can't go is refused before anyone is asked about it.
    if let Some(reason) = call.unkeyed {
        return Err(refused(reason));
    }
    let Some(write) = call.write else {
        return Ok(None);
    };
    if write.persons_record
        || (effects == Effects::Ask && (write.approved || write.store || write.command))
    {
        return Ok(None);
    }
    Ok(Some(Change::Write(write)))
}

/// What `step` with `inputs` would change or run, when it is a local effect:
/// a core tool that changes something, describing itself; a named tool runx
/// runs as a process; a workflow's process step.
fn local_effect<A>(
    runtime: &Runtime<A>,
    workflow_dir: &Path,
    step: &WorkflowStep,
    inputs: &JsonObject,
) -> Result<Option<LocalEffect>, RuntimeError> {
    let options = &runtime.options;
    let reach = crate::kernel::authority::step_reach(options.run_authority.as_ref(), step);
    match &step.kind {
        StepKind::Tool(ToolTarget::Named(tool)) if crate::tools::native::is_core_tool(tool) => {
            crate::tools::native::local_effect(
                tool,
                inputs.clone(),
                &options.env,
                workflow_dir,
                &options.effects,
                reach,
                &options.input_paths,
            )
        }
        StepKind::Tool(ToolTarget::Named(tool)) => {
            let inspected = crate::tools::dispatch::inspect_tool(
                tool,
                &options.env,
                workflow_dir,
                &options.effects,
            )?;
            Ok(inspected
                .runtime
                .filter(|_| inspected.execution == "process")
                .map(|runtime| {
                    process_effect(
                        Some(tool),
                        &runtime.command,
                        &runtime.args,
                        runtime.cwd.as_deref(),
                        inputs,
                    )
                }))
        }
        StepKind::Tool(ToolTarget::Process(process)) => Ok(Some(process_effect(
            None,
            &process.command,
            &process.args,
            process.cwd.as_deref(),
            inputs,
        ))),
        _ => Ok(None),
    }
}

/// runx's own local effect as the person asked about it reads it. Its tag
/// chose how it reads, and the change or the command it's drawn as says it,
/// so it isn't shown again beside them as a value nothing drew.
fn local_presented(payload: &JsonValue) -> Option<runx_contracts::Presented> {
    let mut presented = local_presents(payload)?.present(payload);
    presented.unmapped.shift_remove("/kind");
    Some(presented)
}

/// How runx's own local effect reads to the person asked about it: a file
/// edit as the change it makes, and a process as the command it runs.
fn local_presents(payload: &JsonValue) -> Option<runx_contracts::Presents> {
    let kind = payload.as_object()?.get("kind")?.as_str()?;
    let (content, fields): (_, &[(&str, &str)]) = match kind {
        "edit" => (runx_contracts::ContentKind::Change, &[("files", "/files")]),
        "process" => (
            runx_contracts::ContentKind::Command,
            &[("argv", "/argv"), ("cwd", "/cwd")],
        ),
        _ => return None,
    };
    Some(runx_contracts::Presents {
        kind: content,
        fields: fields
            .iter()
            .map(|(field, pointer)| ((*field).to_owned(), (*pointer).into()))
            .collect(),
    })
}

/// A process runx runs for a skill: its argv, where, and the input it reads.
fn process_effect(
    tool: Option<&str>,
    command: &str,
    args: &[String],
    cwd: Option<&str>,
    inputs: &JsonObject,
) -> LocalEffect {
    let argv = std::iter::once(command.to_owned())
        .chain(args.iter().cloned())
        .collect::<Vec<_>>();
    let mut payload = JsonObject::from([
        ("kind".to_owned(), JsonValue::String("process".to_owned())),
        (
            "argv".to_owned(),
            JsonValue::Array(argv.iter().cloned().map(JsonValue::String).collect()),
        ),
        ("input".to_owned(), JsonValue::Object(inputs.clone())),
    ]);
    if let Some(tool) = tool {
        payload.insert("tool".to_owned(), JsonValue::String(tool.to_owned()));
    }
    if let Some(cwd) = cwd {
        payload.insert("cwd".to_owned(), JsonValue::String(cwd.to_owned()));
    }
    LocalEffect {
        payload: JsonValue::Object(payload),
        paths: Vec::new(),
        argv: Some(argv),
    }
}

/// The standing approval in `approvals` that covers `change`: `local` covers
/// any local effect; `edits` covers changes to files all under its paths;
/// `commands` covers a process whose argv begins with its tokens;
/// `operations` covers a write by the operation's name. None covers a write's
/// own approval, which never reaches the floor.
pub(super) fn covering<'a>(
    change: &Change,
    approvals: &'a [StandingApproval],
) -> Option<&'a StandingApproval> {
    approvals.iter().find(|entry| match change {
        Change::Write(write) => entry
            .operations
            .as_ref()
            .is_some_and(|operations| operations.cover(&write.connector, &write.operation)),
        Change::Local(effect) => {
            if entry.local {
                return true;
            }
            if let Some(edits) = &entry.edits {
                return effect.argv.is_none()
                    && !effect.paths.is_empty()
                    && effect.paths.iter().all(|path| {
                        edits
                            .paths
                            .iter()
                            .any(|prefix| Path::new(path).starts_with(prefix))
                    });
            }
            if let Some(commands) = &entry.commands {
                return effect.argv.as_ref().is_some_and(|argv| {
                    argv.len() >= commands.argv_prefix.len()
                        && argv
                            .iter()
                            .zip(&commands.argv_prefix)
                            .all(|(token, prefix)| token == prefix.as_str())
                });
            }
            false
        }
    })
}

/// Whether `approvals` cover `request`, an open approval of the floor's: a
/// local effect's (gate type `tool`), judged by what its payload says the
/// step changes or runs, or a write's call gate (gate type `write`), judged by
/// the connector and operation it names, when the floor's is the only reason
/// it carries. A reason of admission's own is never a standing approval's.
pub(crate) fn covers(
    request: &ResolutionRequest,
    approvals: &[StandingApproval],
    artifacts: &Path,
) -> Result<bool, RuntimeError> {
    let ResolutionRequest::Approval { gate, .. } = request else {
        return Ok(false);
    };
    let text = |object: Option<&JsonObject>, key: &str| {
        object
            .and_then(|object| object.get(key))
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
    };
    match gate.gate_type.as_deref() {
        Some(crate::kernel::admission::WRITE_GATE) => {
            let summary = gate.summary.as_ref();
            let (Some(connector), Some(operation)) =
                (text(summary, "provider"), text(summary, "operation"))
            else {
                return Ok(false);
            };
            if summary.is_some_and(|summary| summary.contains_key("reasons")) {
                return Ok(false);
            }
            let write = OperationWrite {
                connector,
                operation,
                approved: false,
                store: false,
                command: false,
                persons_record: false,
            };
            Ok(covering(&Change::Write(write), approvals).is_some())
        }
        Some("tool") => {
            let payload = match (&gate.payload, &gate.payload_artifact) {
                (Some(payload), _) => payload.clone(),
                (None, Some(reference)) => crate::services::read_json_artifact(
                    artifacts, reference,
                )
                .map_err(|message| RuntimeError::effect_state("reading a local effect", message))?,
                (None, None) => return Ok(false),
            };
            let payload = payload.as_object().cloned().unwrap_or_default();
            let strings = |value: Option<&JsonValue>| -> Vec<String> {
                value
                    .and_then(JsonValue::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(JsonValue::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let effect = match payload.get("kind").and_then(JsonValue::as_str) {
                Some("edit") => LocalEffect {
                    payload: JsonValue::Null,
                    paths: payload
                        .get("files")
                        .and_then(JsonValue::as_array)
                        .map(|files| {
                            files
                                .iter()
                                .filter_map(|file| file.as_object()?.get("path")?.as_str())
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                    argv: None,
                },
                Some("command" | "process") => LocalEffect {
                    payload: JsonValue::Null,
                    paths: Vec::new(),
                    argv: Some(strings(payload.get("argv"))),
                },
                _ => return Ok(false),
            };
            Ok(covering(&Change::Local(effect), approvals).is_some())
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests;
