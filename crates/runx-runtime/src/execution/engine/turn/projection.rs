//! What a model is given of a turn: its tools as it can write them, a call's
//! input as it meant it, and a settled call as it reads it. It is built here
//! once, for runx's own driver and for a turn served to a model outside
//! runx's process, so no two models are given one turn differently
//! (`plans/0.12/contracts/surface.md`).
//!
//! A turn's tools are fixed when it opens. A found skill is never bound as a
//! new tool: `skill_call` loads it and calls what the load bound, each its
//! own recorded call, so what the kernel admits and records is what it was.
//!
//! A driver keeps what exists only once it acts: its provider's request, its
//! window and what it selects to fit, its transcript, its retries and its
//! last round's rules.

// Its callers are runx's own driver and a turn served over MCP, each behind
// its feature.
#![cfg_attr(not(any(feature = "agent", feature = "mcp")), allow(dead_code))]

use std::collections::{BTreeMap, BTreeSet};

use runx_contracts::{
    CallTarget, JsonObject, JsonValue, LoadedPackage, ProviderOperationPacket, ResolutionRequest,
    TURN_READ_PAGE_CHARS, TurnCallOutcome, TurnCallResult, TurnCallView, TurnCallViewOutcome,
    TurnLoad, TurnLocator, TurnReadPage, TurnTool,
};
use serde::Serialize;

use super::{TURN_COMPLETE_TOOL, TURN_FORWARD_TOOL, TURN_READ_TOOL, script_name};
use crate::RuntimeError;

pub(crate) mod brief;
pub(crate) mod digests;
mod memory;
pub(crate) mod texts;
mod tools;

#[cfg(any(feature = "agent", test))]
pub(crate) use tools::caps_in_words;
pub use tools::{AgentToolDefinition, AgentToolNameMap, wire_tool_name, written_schema};

/// The one call a turn runs a found skill's method by.
pub(crate) const SKILL_CALL_TOOL: &str = "skill_call";

const SKILL_CALL_SAYS: &str = "Run a method of a skill skill_search found: skill, method (none for a skill of one method), and inputs by name, as the hit or skill_inspect lists them. Its result comes back in this call. A call that waits on the person, for trust or approval, says so: tell them, and don't call it again.";

const TURN_READ_SAYS: &str = "Read a context entry or an earlier call's whole result by its locator: current:<n> or historical:<n> for context, call:<n> for a call. A page is at most 32,000 characters from offset; next_offset reads on.";

const TURN_COMPLETE_SAYS: &str = "Return the result using exactly the fields declared here.";

const TURN_FORWARD_SAYS: &str =
    "Use a completed call's exact result as this turn's answer, by its locator, call:<n>.";

/// A turn's tools as its model is offered them, the same from its first
/// request to its last.
#[derive(Clone, Debug, Default)]
pub(crate) struct Offered {
    /// The definitions a model is sent, and every spelling each is called by.
    map: AgentToolNameMap,
    /// Each tool of the turn's own that a model is offered, by name: its
    /// target, and the schema that admits its call.
    tools: BTreeMap<String, TurnTool>,
    /// The load `skill_call` binds through, where the turn may load.
    load: Option<TurnTool>,
}

impl Offered {
    /// What a model is offered of `admitted`, the calls its turn admits as it
    /// opens, with the turn's own controls. `complete` is the output its
    /// answer takes, and `unread` says the turn holds context its model
    /// hasn't been shown whole. A session's turn, which its host never
    /// answers, has no `complete`, and so no control to end it. `holds` is
    /// what the turn's workspace holds, which `skill_call`'s words end with,
    /// the call that runs them: a host may show its model no other words of
    /// runx's, and a model may look for what it needs by its tools' words.
    ///
    /// # Errors
    ///
    /// Returns why two of its tools would be called by one name.
    pub(crate) fn new(
        admitted: &[TurnTool],
        complete: Option<&JsonValue>,
        unread: bool,
        holds: Option<&str>,
    ) -> Result<Self, RuntimeError> {
        let load = admitted
            .iter()
            .find(|tool| matches!(tool.target, CallTarget::Load))
            .cloned();
        let tools = admitted
            .iter()
            .filter(|tool| !matches!(tool.target, CallTarget::Load))
            .map(|tool| (tool.name.as_str().to_owned(), tool.clone()))
            .collect::<BTreeMap<_, _>>();
        let works = load.is_some() || !tools.is_empty();
        let definition = |name: &str, says: &str, input_schema: JsonValue| AgentToolDefinition {
            name: name.to_owned(),
            description: says.to_owned(),
            input_schema,
        };
        // Each tool is also called by the name runx calls it by, which its
        // manual writes.
        let called = admitted
            .iter()
            .filter(|tool| !matches!(tool.target, CallTarget::Load))
            .filter_map(|tool| {
                script_name(&tool.target).map(|also| (tool.name.as_str().to_owned(), also))
            })
            .collect::<Vec<_>>();
        let map = AgentToolNameMap::new(
            admitted
                .iter()
                .filter(|tool| !matches!(tool.target, CallTarget::Load))
                .map(|tool| {
                    definition(
                        tool.name.as_str(),
                        tool.description.as_str(),
                        JsonValue::Object(written_schema(&tool.input_schema)),
                    )
                })
                .chain(
                    [
                        load.is_some().then(|| {
                            let says = holds.map_or_else(
                                || SKILL_CALL_SAYS.to_owned(),
                                |holds| format!("{SKILL_CALL_SAYS} {holds}"),
                            );
                            definition(SKILL_CALL_TOOL, &says, skill_call_schema())
                        }),
                        (works || unread)
                            .then(|| definition(TURN_READ_TOOL, TURN_READ_SAYS, read_schema())),
                        complete.map(|complete| {
                            definition(TURN_COMPLETE_TOOL, TURN_COMPLETE_SAYS, complete.clone())
                        }),
                        (works && complete.is_some()).then(|| {
                            definition(TURN_FORWARD_TOOL, TURN_FORWARD_SAYS, forward_schema())
                        }),
                    ]
                    .into_iter()
                    .flatten(),
                )
                .collect(),
        )
        .map_err(|error| RuntimeError::effect_state("offering a turn's tools", error.to_owned()))?
        .called(called);
        Ok(Self { map, tools, load })
    }

    /// Where the fields a call of `called` was given that it doesn't take
    /// belong among what the model is offered: another call that takes them
    /// all, or an object inside one, said so a refusal names the call that
    /// does what they meant. None when it took every field, or when no call
    /// takes them.
    pub(crate) fn whose(&self, called: &str, input: &JsonObject) -> Option<String> {
        let definitions = self.map.definitions();
        let takes = definitions
            .iter()
            .find(|definition| definition.name == called)?
            .input_schema
            .as_object()
            .and_then(|schema| schema.get("properties"))
            .and_then(JsonValue::as_object);
        let foreign = input
            .keys()
            .filter(|field| takes.is_none_or(|takes| !takes.contains_key(*field)))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if foreign.is_empty() {
            return None;
        }
        let fields = match foreign.as_slice() {
            [one] => format!("{one} is"),
            [rest @ .., last] => format!("{} and {last} are", rest.join(", ")),
            [] => return None,
        };
        definitions
            .iter()
            .filter(|definition| definition.name != called)
            .find_map(|definition| {
                let at = within(definition.input_schema.as_object()?, &foreign)?;
                let name = &definition.name;
                Some(if at.is_empty() {
                    format!("{fields} {name}'s: call {name} with them")
                } else {
                    format!("{fields} {name}'s, inside {at}: give them there")
                })
            })
    }

    /// The definitions a model is sent, and every spelling each is called by.
    pub(crate) fn map(&self) -> &AgentToolNameMap {
        &self.map
    }

    /// The turn's own tool a model is offered as `name`.
    pub(crate) fn tool(&self, name: &str) -> Option<&TurnTool> {
        self.tools.get(name)
    }

    /// Whether a model is offered `name`, a tool of the turn's or a control.
    pub(crate) fn offers(&self, name: &str) -> bool {
        self.map
            .definitions()
            .iter()
            .any(|definition| definition.name == name)
    }
}

/// How the projection makes a turn's calls and reads what it holds: through
/// the turn itself in runx's own driver, by the turn's address in a session.
pub(crate) trait TurnCaller {
    /// Make the call `tool` names under `id`. Made again under it, the
    /// recorded call returns.
    ///
    /// # Errors
    ///
    /// Returns why the run couldn't admit, execute or record it.
    fn call(
        &mut self,
        id: String,
        tool: &TurnTool,
        input: JsonObject,
    ) -> Result<TurnCallResult, RuntimeError>;

    /// A page of what the turn holds at `locator`.
    ///
    /// # Errors
    ///
    /// Returns `ContinuationRejected` for a locator the turn doesn't hold.
    fn read(
        &mut self,
        locator: &str,
        offset: u64,
        limit: Option<u64>,
    ) -> Result<TurnReadPage, RuntimeError>;
}

/// What a model reads back from a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Read {
    pub content: String,
    pub is_error: bool,
    /// A manual its model follows from here on, given once.
    pub guidance: Option<String>,
}

impl Read {
    fn refused(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            guidance: None,
        }
    }

    /// A call `name` made that came back with nothing its model can read.
    pub(crate) fn unread(name: &str) -> Self {
        Self::refused(format!("{name} came back with nothing to read"))
    }
}

/// How a `skill_call` went.
pub(crate) enum SkillCalled {
    /// It made no call: what was wrong with how it was asked, for its model.
    Unasked(String),
    /// The call that decided it: the load, where the load bound nothing to
    /// call yet, else the method's own. `takes` is the method's input schema
    /// where its call didn't complete, so its model can ask again rightly.
    Made {
        result: Box<TurnCallResult>,
        takes: Option<JsonObject>,
    },
}

/// `skill_call`: load the skill, then call the method the load bound, each
/// its own recorded call under an id made from `id`, so a call made again is
/// the call it was. A second call of a skill in a run uses the binding the
/// run already holds.
///
/// # Errors
///
/// Returns why the run couldn't make either call, or that the turn may not
/// load.
pub(crate) fn skill_call(
    offered: &Offered,
    caller: &mut dyn TurnCaller,
    id: &str,
    input: &JsonValue,
) -> Result<SkillCalled, RuntimeError> {
    let unasked = |why: &str| Ok(SkillCalled::Unasked(why.to_owned()));
    let Some(load) = &offered.load else {
        return Err(RuntimeError::effect_state(
            "a turn's skill call",
            "the turn loads nothing, so it calls only the skills its method names",
        ));
    };
    let Some(input) = input.as_object() else {
        return unasked("skill_call takes {skill, method, inputs}.");
    };
    let text = |name: &str| {
        input
            .get(name)
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let Some(skill) = text("skill") else {
        return unasked(
            "skill_call names the skill it calls: skill, as skill_search gave its package.",
        );
    };
    // A model may take a tool it was offered for a skill, since skill_call's
    // own words name one.
    if let Some(tool) = offered.map.real_name(&skill) {
        return Ok(SkillCalled::Unasked(format!(
            "{tool} is a tool here, not a skill: call {tool} itself, with these inputs as its own."
        )));
    }
    // And a skill this turn offers, named by its package without its
    // publisher: it's called by the tool it's offered as.
    let method = text("method");
    let wanted = match (&method, skill.contains('#')) {
        (Some(method), false) => format!("{skill}#{method}"),
        _ => skill.clone(),
    };
    let offering = offered
        .tools
        .values()
        .filter_map(|tool| {
            let named = super::script_name(&tool.target)?;
            let named_so = named == wanted
                || named.ends_with(&format!("/{wanted}"))
                || (!wanted.contains('#')
                    && named
                        .split_once('#')
                        .is_some_and(|(package, _)| package.ends_with(&format!("/{wanted}"))));
            named_so.then(|| format!("{} ({named})", tool.name.as_str()))
        })
        .collect::<Vec<_>>();
    if !offering.is_empty() {
        return Ok(SkillCalled::Unasked(format!(
            "this turn offers it already: call {} itself, with these inputs as its own.",
            offering.join(" or ")
        )));
    }
    // A method that takes nothing is called with no inputs at all.
    let inputs = match input.get("inputs") {
        None | Some(JsonValue::Null) => JsonObject::new(),
        Some(JsonValue::Object(inputs)) => inputs.clone(),
        Some(_) => return unasked("inputs is an object of the method's inputs, each by its name."),
    };
    let mut asked = JsonObject::from([("skill".to_owned(), JsonValue::String(skill.clone()))]);
    if let Some(method) = method {
        asked.insert("method".to_owned(), JsonValue::String(method));
    }
    let loaded = caller.call(format!("{id}.load"), load, asked)?;
    let TurnCallOutcome::Completed { output, .. } = &loaded.outcome else {
        return Ok(SkillCalled::Made {
            result: Box::new(loaded),
            takes: None,
        });
    };
    let load = JsonValue::Object(output.clone())
        .deserialize_into::<TurnLoad>()
        .map_err(|error| RuntimeError::effect_state("reading a load", error.to_string()))?;
    if matches!(load.package, LoadedPackage::Connector { .. }) {
        return unasked(
            "that is a connector, and a turn calls a skill: call a skill that uses it, or an operation this turn already offers.",
        );
    }
    // A plain skill is a manual with no methods: the turn is given it to
    // follow with its own tools, within its own authority.
    if load.methods.is_empty()
        && let (Some(manual), LoadedPackage::Skill { .. }) = (&load.manual, &load.package)
    {
        return Ok(SkillCalled::Unasked(format!(
            "{skill} is a manual with no methods, so there is nothing to call. Follow it with the tools this turn offers, within this turn's authority. Its manual (its SKILL.md):\n\n{}",
            runx_parser::caller_manual(&manual.content)
        )));
    }
    let Some(bound) = load.tools.first() else {
        let methods = load
            .methods
            .iter()
            .map(|method| method.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Ok(SkillCalled::Unasked(format!(
            "{skill} has several methods and a call runs one: give method, one of {methods}."
        )));
    };
    let called = caller.call(
        id.to_owned(),
        bound,
        meant(Some(&bound.input_schema), inputs),
    )?;
    let takes = (!matches!(
        called.outcome,
        TurnCallOutcome::Completed { .. } | TurnCallOutcome::Pending { .. }
    ))
    .then(|| written_schema(&bound.input_schema));
    Ok(SkillCalled::Made {
        result: Box::new(called),
        takes,
    })
}

/// `turn_read`: a page of what the turn holds at a locator, admitted against
/// the schema its model was offered, so a malformed offset is never taken as
/// one left out.
///
/// # Errors
///
/// Returns why the turn couldn't be read, other than a locator it doesn't
/// hold, which is its model's to correct.
pub(crate) fn turn_read(
    offered: &Offered,
    caller: &mut dyn TurnCaller,
    input: &JsonValue,
) -> Result<Read, RuntimeError> {
    let schema = offered
        .map
        .definitions()
        .iter()
        .find(|definition| definition.name == TURN_READ_TOOL)
        .and_then(|definition| definition.input_schema.as_object())
        .ok_or_else(|| {
            RuntimeError::effect_state(
                "admitting a turn control",
                "its offered input schema is missing",
            )
        })?;
    let declaration = runx_contracts::InputDefinition {
        input_type: "object".to_owned(),
        required: true,
        description: None,
        default: None,
        packet: None,
        schema: Some(schema.clone()),
    };
    if let Err(error) =
        crate::input_contract::admit_input_value("tool", TURN_READ_TOOL, &declaration, input)
    {
        return Ok(Read::refused(error.to_string()));
    }
    let field = |name: &str| input.as_object().and_then(|input| input.get(name));
    let read = (|| {
        let locator = field("locator")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| RuntimeError::ContinuationRejected {
                reason: "turn_read takes the locator to read".to_owned(),
            })?;
        let count = |name: &str| {
            field(name)
                .map(|value| {
                    value
                        .as_u64()
                        .ok_or_else(|| RuntimeError::ContinuationRejected {
                            reason: format!(
                                "turn_read input '{name}' must be a whole number of zero or more"
                            ),
                        })
                })
                .transpose()
        };
        caller.read(locator, count("offset")?.unwrap_or(0), count("limit")?)
    })();
    match read {
        Ok(page) => Ok(Read {
            content: texts::shown(&page, texts::Reach::Objects, "text")?,
            is_error: false,
            guidance: None,
        }),
        Err(RuntimeError::ContinuationRejected { reason }) => Ok(Read::refused(reason)),
        Err(error) => Err(error),
    }
}

/// Where in `schema` an object takes every one of `fields`: "" for the
/// schema itself, else its path, a list's items written `[]`.
fn within(schema: &JsonObject, fields: &[&str]) -> Option<String> {
    if let Some(properties) = schema.get("properties").and_then(JsonValue::as_object) {
        if fields.iter().all(|field| properties.contains_key(*field)) {
            return Some(String::new());
        }
        if let Some(at) = properties.iter().find_map(|(name, property)| {
            let at = within(property.as_object()?, fields)?;
            Some(if at.is_empty() || at.starts_with('[') {
                format!("{name}{at}")
            } else {
                format!("{name}.{at}")
            })
        }) {
            return Some(at);
        }
    }
    if let Some(items) = schema.get("items").and_then(JsonValue::as_object)
        && let Some(at) = within(items, fields)
    {
        return Some(if at.is_empty() {
            "[]".to_owned()
        } else {
            format!("[].{at}")
        });
    }
    ["anyOf", "oneOf", "allOf"]
        .iter()
        .filter_map(|key| schema.get(*key).and_then(JsonValue::as_array))
        .flatten()
        .find_map(|choice| within(choice.as_object()?, fields))
}

/// A call as its model reads it: its view, a page at most, with a load's
/// manual as guidance the first time `given` sees it, and each digest by its
/// start where `short` says its reader takes back what it sends
/// ([`digests`]). None while the call waits on a person.
///
/// # Errors
///
/// Returns why the call couldn't be read or written out.
pub(crate) fn presented(
    result: &TurnCallResult,
    given: &mut BTreeSet<String>,
    short: bool,
) -> Result<Option<Read>, RuntimeError> {
    let is_error = match &result.outcome {
        TurnCallOutcome::Pending { .. } => return Ok(None),
        TurnCallOutcome::Completed { .. } => false,
        TurnCallOutcome::Failed { .. }
        | TurnCallOutcome::Refused { .. }
        | TurnCallOutcome::Declined { .. }
        | TurnCallOutcome::ChangesAsked { .. }
        | TurnCallOutcome::Cancelled => true,
    };
    let mut view = model_view(result);
    let guidance = load_guidance(result, given)?;
    if short {
        digests::shorten_view(&mut view);
    }
    let mut content = texts::shown(&view, texts::Reach::Objects, "text")?;
    if content.chars().count() as u64 > TURN_READ_PAGE_CHARS {
        let preview = call_line(&view)?;
        content = format!(
            "{preview}\n{TURN_READ_TOOL} reads the complete result by this call's locator, a page at a time from next_offset."
        );
    }
    Ok(Some(Read {
        content,
        is_error,
        guidance,
    }))
}

/// A call that waits, as its model reads it: what it waits on, that calling
/// it again changes nothing, and what to do meanwhile (surface.md, M8). None
/// for a call that doesn't wait.
pub(crate) fn waited(result: &TurnCallResult) -> Option<Read> {
    let TurnCallOutcome::Pending { waiting, turns } = &result.outcome else {
        return None;
    };
    let mut on = BTreeSet::new();
    let mut theirs = false;
    // A turn another driver works is runx's own to take further.
    if !turns.is_empty() {
        on.insert("runx's model working a turn of its own");
    }
    for request in waiting {
        if let ResolutionRequest::Turn { id, .. } = request
            && turns.iter().any(|turn| turn.id == *id)
        {
            continue;
        }
        on.insert(match request {
            ResolutionRequest::Setup { .. } => {
                theirs = true;
                "the person to complete setup"
            }
            ResolutionRequest::Approval { .. } => {
                theirs = true;
                "the person's approval"
            }
            ResolutionRequest::Input { .. } => {
                theirs = true;
                "the person's answer to its questions"
            }
            ResolutionRequest::Purchase { .. } => {
                theirs = true;
                "the person's decision to pay"
            }
            ResolutionRequest::Retry {
                retry_after_seconds: 0,
                ..
            } => {
                theirs = true;
                "the person's word to send it again"
            }
            ResolutionRequest::Retry { .. } => "a retry runx makes itself",
            ResolutionRequest::Wait { .. } => "a time it waits until",
            // A turn of a call's own child its caller's driver works.
            ResolutionRequest::Turn { .. } => "a turn of its own, which its driver works",
        });
    }
    let on = on.into_iter().collect::<Vec<_>>().join(" and ");
    let then = if theirs {
        "Tell the person it waits on them in runx, and go on with what doesn't need it."
    } else {
        "runx takes it further itself; go on with what doesn't need it."
    };
    Some(Read {
        content: format!(
            "{} waits on {on}. Calling it again changes nothing. {then}",
            TurnLocator::Call(result.index)
        ),
        is_error: false,
        guidance: None,
    })
}

/// A `skill_call` as its model reads it. None while its call waits on a
/// person.
///
/// # Errors
///
/// Returns why its call couldn't be read or written out.
pub(crate) fn skill_called(
    called: SkillCalled,
    given: &mut BTreeSet<String>,
    short: bool,
) -> Result<(Option<Box<TurnCallResult>>, Option<Read>), RuntimeError> {
    match called {
        SkillCalled::Unasked(why) => Ok((None, Some(Read::refused(why)))),
        SkillCalled::Made { result, takes } => {
            let mut read = presented(&result, given, short)?;
            if let (Some(read), Some(takes)) = (&mut read, takes) {
                read.content = format!(
                    "{}\nThe method's inputs, as it takes them: {}",
                    read.content,
                    json_text(&takes)?
                );
            }
            Ok((Some(result), read))
        }
    }
}

/// A call's input as its model meant it. An optional field a model sends as
/// an empty string, where the field's own schema takes none, is one it left
/// out: it is how a model writes a field it has nothing for. A required
/// field, and one that takes an empty string, go as they were sent, and the
/// call's own schema admits or refuses them.
pub(crate) fn meant(schema: Option<&JsonObject>, mut input: JsonObject) -> JsonObject {
    let Some(schema) = schema else {
        return input;
    };
    let Some(JsonValue::Object(properties)) = schema.get("properties") else {
        return input;
    };
    let required = |name: &str| {
        schema
            .get("required")
            .and_then(JsonValue::as_array)
            .is_some_and(|required| required.iter().any(|field| field.as_str() == Some(name)))
    };
    input.retain(|name, value| {
        if value.as_str() != Some("") || required(name) {
            return true;
        }
        let Some(declared) = properties.get(name) else {
            return true;
        };
        serde_json::to_value(declared)
            .ok()
            .and_then(|declared| runx_contracts::schema_options().build(&declared).ok())
            .is_none_or(|validator| validator.is_valid(&serde_json::Value::String(String::new())))
    });
    input
}

/// A call as a model reads it, wherever it does: as its result, as a line of
/// its opening and as a read by its locator. A completed load is given
/// without its manual, which is guidance given once ([`load_guidance`]),
/// and its tools, since a model calls what a load bound through
/// `skill_call`; an operation's packets as their own view gives them. runx's
/// record keeps every call whole, and a program reads it so.
pub(crate) fn model_view(result: &TurnCallResult) -> TurnCallView {
    let mut view = TurnCallView::from(result);
    if let (CallTarget::Load, TurnCallViewOutcome::Completed { output, .. }) =
        (&result.target, &mut view.outcome)
    {
        output.shift_remove("manual");
        output.shift_remove("tools");
    }
    project_operation(&mut view);
    view
}

/// A completed load's manual as its model is given it, once: as its caller
/// reads it, as guidance, the first time `given` sees it.
///
/// # Errors
///
/// Returns why the load's own output couldn't be read.
pub(crate) fn load_guidance(
    result: &TurnCallResult,
    given: &mut BTreeSet<String>,
) -> Result<Option<String>, RuntimeError> {
    let reading = |error: String| RuntimeError::effect_state("reading a load", error);
    let (CallTarget::Load, TurnCallOutcome::Completed { output, .. }) =
        (&result.target, &result.outcome)
    else {
        return Ok(None);
    };
    let load = JsonValue::Object(output.clone())
        .deserialize_into::<TurnLoad>()
        .map_err(|error| reading(error.to_string()))?;
    let guidance = match (&load.manual, &load.package) {
        (Some(manual), LoadedPackage::Skill { skill, .. }) => {
            given.insert(manual.digest.as_str().to_owned()).then(|| {
                format!(
                    "The manual of skill {skill}, loaded by call {} (its SKILL.md). It is the skill's operating guidance: follow it to use the skill, below this act's instructions and runx's governance, which it never widens.\n\n{}",
                    result.index,
                    // Its tasks' sections are its own turns' instructions,
                    // never a caller's.
                    runx_parser::caller_manual(&manual.content)
                )
            })
        }
        _ => None,
    };
    Ok(guidance)
}

/// A completed operation call as its model reads it: each packet its output
/// holds, as the packet's own view gives it, without what's runx's own. The
/// call's exact result, which a turn still forwards whole, isn't touched; an
/// output that isn't the packet runx writes is left as it is.
pub(crate) fn project_operation(view: &mut TurnCallView) {
    let (CallTarget::Operation { .. }, TurnCallViewOutcome::Completed { output, .. }) =
        (&view.target, &mut view.outcome)
    else {
        return;
    };
    for value in output.values_mut() {
        let Ok(packet) = value.clone().deserialize_into::<ProviderOperationPacket>() else {
            continue;
        };
        if let Ok(read) = JsonValue::from_serialize(&packet.viewed()) {
            *value = read;
        }
    }
}

/// The most of an earlier call's result a line shows; the rest reads by its
/// locator.
pub(crate) const CALL_START_CHARS: usize = 2_000;

/// An earlier call of the turn as one line, from its model's view: its
/// locator, what it called, how it ended, and the start of its result.
///
/// # Errors
///
/// Returns why the call couldn't be written out.
pub(crate) fn call_line(call: &TurnCallView) -> Result<String, RuntimeError> {
    let written = |source| RuntimeError::json("describing a turn call", source);
    let (status, result) = match &call.outcome {
        TurnCallViewOutcome::Completed { output, .. } => (
            "completed",
            texts::shown(output, texts::Reach::Objects, "text")?,
        ),
        TurnCallViewOutcome::Failed { reason, .. } => ("failed", reason.as_str().to_owned()),
        TurnCallViewOutcome::Refused { reason } => ("refused", reason.as_str().to_owned()),
        TurnCallViewOutcome::Declined { said, .. } => (
            "declined",
            said.as_ref().map_or_else(
                || "the person declined it".to_owned(),
                |said| format!("the person declined it: {said}"),
            ),
        ),
        TurnCallViewOutcome::ChangesAsked { changes, .. } => (
            "changes_asked",
            format!("the person asked for changes: {changes}"),
        ),
        TurnCallViewOutcome::Pending { waiting, turns } => (
            "pending",
            format!("waits on {} request(s)", waiting.len() + turns.len()),
        ),
        TurnCallViewOutcome::Cancelled => ("cancelled", "its host cancelled it".to_owned()),
    };
    let total = result.chars().count();
    let start = result.chars().take(CALL_START_CHARS).collect::<String>();
    let rest = if total > CALL_START_CHARS {
        format!(" ... ({} more characters)", total - CALL_START_CHARS)
    } else {
        String::new()
    };
    let target = serde_json::to_string(&call.target).map_err(written)?;
    Ok(format!(
        "{} {target} {status}: {start}{rest}",
        TurnLocator::Call(call.index)
    ))
}

fn json_text(value: &impl Serialize) -> Result<String, RuntimeError> {
    serde_json::to_string(value)
        .map_err(|source| RuntimeError::json("encoding a turn call", source))
}

fn text_schema() -> JsonValue {
    JsonValue::Object(JsonObject::from([
        ("type".to_owned(), JsonValue::String("string".to_owned())),
        ("minLength".to_owned(), JsonValue::Number(1_u64.into())),
    ]))
}

fn object_schema(properties: JsonObject, required: &[&str]) -> JsonValue {
    JsonValue::Object(JsonObject::from([
        ("type".to_owned(), JsonValue::String("object".to_owned())),
        ("additionalProperties".to_owned(), JsonValue::Bool(false)),
        ("properties".to_owned(), JsonValue::Object(properties)),
        (
            "required".to_owned(),
            JsonValue::Array(
                required
                    .iter()
                    .map(|name| JsonValue::String((*name).to_owned()))
                    .collect(),
            ),
        ),
    ]))
}

/// `turn_forward`'s input: the completed call whose result answers the turn.
fn forward_schema() -> JsonValue {
    object_schema(
        JsonObject::from([("from".to_owned(), text_schema())]),
        &["from"],
    )
}

/// `turn_read`'s input: the locator, and where and how much to read.
fn read_schema() -> JsonValue {
    let count = || {
        JsonValue::Object(JsonObject::from([
            ("type".to_owned(), JsonValue::String("integer".to_owned())),
            ("minimum".to_owned(), JsonValue::Number(0_u64.into())),
        ]))
    };
    object_schema(
        JsonObject::from([
            ("locator".to_owned(), text_schema()),
            ("offset".to_owned(), count()),
            ("limit".to_owned(), count()),
        ]),
        &["locator"],
    )
}

/// `skill_call`'s input: flat, with the method's own inputs as one object.
fn skill_call_schema() -> JsonValue {
    object_schema(
        JsonObject::from([
            (
                "skill".to_owned(),
                JsonValue::Object(JsonObject::from([
                    ("type".to_owned(), JsonValue::String("string".to_owned())),
                    ("minLength".to_owned(), JsonValue::Number(1_u64.into())),
                    (
                        "description".to_owned(),
                        JsonValue::String("Its package, as the hit names it.".to_owned()),
                    ),
                ])),
            ),
            ("method".to_owned(), text_schema()),
            (
                "inputs".to_owned(),
                JsonValue::Object(JsonObject::from([(
                    "type".to_owned(),
                    JsonValue::String("object".to_owned()),
                )])),
            ),
        ]),
        &["skill"],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(waiting: serde_json::Value) -> Result<TurnCallResult, serde_json::Error> {
        serde_json::from_value(serde_json::json!({
            "index": 4,
            "target": {"kind": "tool", "tool": "fs.write"},
            "input_digest": "sha256:00",
            "outcome": {"status": "pending", "waiting": waiting},
        }))
    }

    /// A call that waits says what it waits on, that calling it again
    /// changes nothing, and whose it is to move: the person's, or runx's
    /// own (surface.md, M8). One that doesn't wait reads as it settled.
    #[test]
    fn a_waiting_call_says_what_it_waits_on_and_that_calling_again_changes_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let theirs = waited(&pending(serde_json::json!([
            {"kind": "retry", "id": "write/4", "reason": "unconfirmed", "retry_after_seconds": 0},
        ]))?)
        .ok_or("a pending call waits")?;
        assert_eq!(
            theirs.content,
            "call:4 waits on the person's word to send it again. Calling it again changes nothing. Tell the person it waits on them in runx, and go on with what doesn't need it."
        );
        assert!(!theirs.is_error);
        let runxs = waited(&pending(serde_json::json!([
            {"kind": "wait", "id": "write/4", "until": 1_800_000_000_000_i64},
        ]))?)
        .ok_or("a pending call waits")?;
        assert!(
            runxs.content.contains("a time it waits until")
                && runxs.content.contains("runx takes it further itself"),
            "{}",
            runxs.content
        );
        let settled: TurnCallResult = serde_json::from_value(serde_json::json!({
            "index": 1,
            "target": {"kind": "tool", "tool": "fs.read"},
            "input_digest": "sha256:00",
            "outcome": {"status": "cancelled"},
        }))?;
        assert_eq!(waited(&settled), None);
        Ok(())
    }

    /// A session's turn, which its host never answers, is offered nothing
    /// that ends it.
    #[test]
    fn a_turn_offered_no_answer_has_no_control_to_end_it() -> Result<(), Box<dyn std::error::Error>>
    {
        let names = |offered: &Offered| {
            offered
                .map()
                .definitions()
                .iter()
                .map(|definition| definition.name.clone())
                .collect::<Vec<_>>()
        };
        let read: TurnTool = serde_json::from_value(serde_json::json!({
            "name": "fs_read",
            "description": "Read a file.",
            "target": {"kind": "tool", "tool": "fs.read"},
            "input_schema": {"type": "object"},
        }))?;
        let complete: JsonValue = serde_json::from_value(serde_json::json!({"type": "object"}))?;
        let answered = Offered::new(std::slice::from_ref(&read), Some(&complete), false, None)?;
        assert_eq!(
            names(&answered),
            ["fs_read", "turn_read", "turn_complete", "turn_forward"]
        );
        let session = Offered::new(&[read], None, false, None)?;
        assert_eq!(names(&session), ["fs_read", "turn_read"]);
        Ok(())
    }

    /// Fields a call doesn't take are said as the fields of the call that
    /// takes them, or of the object inside one that does, as a turn's answer
    /// takes a file it writes (surface.md, M7).
    #[test]
    fn fields_a_call_doesnt_take_are_said_as_whose_they_are()
    -> Result<(), Box<dyn std::error::Error>> {
        let tools: Vec<TurnTool> = serde_json::from_value(serde_json::json!([
            {
                "name": "script",
                "description": "Run a script.",
                "target": {"kind": "script"},
                "input_schema": {"type": "object", "properties": {"source": {"type": "string"}}},
            },
            {
                "name": "fs_write",
                "description": "Write a file.",
                "target": {"kind": "tool", "tool": "fs.write"},
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}, "contents": {"type": "string"}}},
            },
        ]))?;
        let complete: JsonValue = serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {"draft": {"type": "object", "properties": {
                "writes": {"type": "array", "items": {"type": "object", "properties": {"path": {"type": "string"}, "contents": {"type": "string"}}}},
            }}},
        }))?;
        let given: JsonObject =
            serde_json::from_value(serde_json::json!({"path": "a.md", "contents": "# A"}))?;
        let offered = Offered::new(&tools, Some(&complete), false, None)?;
        assert_eq!(
            offered.whose("script", &given).as_deref(),
            Some("path and contents are fs_write's: call fs_write with them")
        );
        let answering = Offered::new(&tools[..1], Some(&complete), false, None)?;
        assert_eq!(
            answering.whose("script", &given).as_deref(),
            Some("path and contents are turn_complete's, inside draft.writes[]: give them there")
        );
        let source: JsonObject = serde_json::from_value(serde_json::json!({"source": "x"}))?;
        assert_eq!(offered.whose("script", &source), None);
        Ok(())
    }

    /// A caller no call reaches.
    struct Uncalled;

    impl TurnCaller for Uncalled {
        fn call(
            &mut self,
            id: String,
            _: &TurnTool,
            _: JsonObject,
        ) -> Result<TurnCallResult, RuntimeError> {
            Err(RuntimeError::effect_state("a test's call", id))
        }

        fn read(
            &mut self,
            locator: &str,
            _: u64,
            _: Option<u64>,
        ) -> Result<TurnReadPage, RuntimeError> {
            Err(RuntimeError::effect_state(
                "a test's read",
                locator.to_owned(),
            ))
        }
    }

    /// A skill_call naming a tool the turn offers, by any of its spellings,
    /// loads nothing and says to call that tool itself (surface.md, M7).
    #[test]
    fn a_skill_call_naming_an_offered_tool_says_to_call_it_and_loads_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let tools: Vec<TurnTool> = serde_json::from_value(serde_json::json!([
            {
                "name": "skill_search",
                "description": "Find a skill.",
                "target": {"kind": "tool", "tool": "skill.search"},
                "input_schema": {"type": "object"},
            },
            {
                "name": "load",
                "description": "Load a skill.",
                "target": {"kind": "load"},
                "input_schema": {"type": "object"},
            },
            {
                "name": "skill__runx_skill-lab__build",
                "description": "Build a skill.",
                "target": {"kind": "skill", "skill": "runx/skill-lab", "method": "build"},
                "input_schema": {"type": "object"},
            },
        ]))?;
        let offered = Offered::new(&tools, None, false, None)?;
        // A skill the turn offers, named without its publisher, is called by
        // the tool it's offered as, never looked for anywhere else.
        for named in [
            serde_json::json!({"skill": "skill-lab#build"}),
            serde_json::json!({"skill": "skill-lab", "method": "build"}),
        ] {
            let called = skill_call(
                &offered,
                &mut Uncalled,
                "session-1",
                &serde_json::from_value(named)?,
            )?;
            let SkillCalled::Unasked(why) = called else {
                return Err("skill-lab#build was loaded".into());
            };
            assert_eq!(
                why,
                "this turn offers it already: call skill__runx_skill-lab__build (runx/skill-lab#build) itself, with these inputs as its own."
            );
        }
        for named in ["skill_search", "skill.search"] {
            let called = skill_call(
                &offered,
                &mut Uncalled,
                "session-1",
                &serde_json::from_value(
                    serde_json::json!({"skill": named, "inputs": {"query": "send an email"}}),
                )?,
            )?;
            let SkillCalled::Unasked(why) = called else {
                return Err(format!("{named} was called as a skill").into());
            };
            assert_eq!(
                why,
                "skill_search is a tool here, not a skill: call skill_search itself, with these inputs as its own."
            );
        }
        Ok(())
    }
}
