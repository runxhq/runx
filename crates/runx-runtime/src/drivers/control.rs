//! The `control` implementation: an operation of runx's own `runx`
//! connector, given to its host's control surface by the run that makes it
//! (control.md §7). The operation's manifest says what it is: a command, by
//! its tool's name, which goes through the same execute the person's
//! channels use, as actor `run`, the run whose loop woke it, which a child
//! run acts within; or a view read, the same documents its person's app
//! draws. The host's answer is a command's confirmation: it commits what it
//! did and says the position after it.

use runx_contracts::connector::{ControlImplementation, ControlViewName};
use runx_contracts::{Answerers, JsonValue, sha256_prefixed};

use crate::control::{ControlHost, ControlRefusal};
use crate::kernel::operation::AdmittedCall;
use crate::kernel::operation::confirm::{Check, Driver, Observed, Unconfirmed, Unperformed};

pub(crate) struct Control<'a> {
    pub host: &'a dyn ControlHost,
    pub call: &'a AdmittedCall<'a>,
    /// What the operation is, as its manifest says.
    pub spec: &'a ControlImplementation,
    /// The run that makes the call, as its record names it.
    pub run: &'a str,
}

impl Control<'_> {
    /// Who gives it: the run its loop woke, never a child within it.
    fn by(&self) -> Answerers {
        Answerers::run(crate::execution::run_record::root_run_id(self.run))
    }

    /// The address of the view `name` names, from the call's typed
    /// arguments and the workspace its host serves, the key its document
    /// answers under, and what the read says it read.
    fn address(
        &self,
        name: Option<ControlViewName>,
        by: &Answerers,
        arguments: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<(&'static str, String, String), Unperformed> {
        let unsent = |reason: String| Unperformed::NotSent {
            code: "invalid_input",
            reason,
        };
        let text = |field: &str| arguments.get(field).and_then(serde_json::Value::as_str);
        match name {
            None | Some(ControlViewName::Loops) => Ok((
                "loops",
                "runx://loops".to_owned(),
                "read the loops".to_owned(),
            )),
            Some(ControlViewName::Loop) => {
                let name = text("loop")
                    .ok_or_else(|| unsent("loop.read takes the loop's name".to_owned()))?;
                // Its address holds the workspace's id, which the loops
                // view states.
                let loops = self
                    .host
                    .read(by, "runx://loops")
                    .map_err(|why| refused(why.into()))?;
                let workspace = loops
                    .first()
                    .and_then(|view| view.get("workspace"))
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        unsent("this run's workspace has no loops to read".to_owned())
                    })?;
                // The views split an address at `/` and read it undecoded, so
                // a name holding what an address separates names no loop.
                if name.contains(['/', '?', '#']) {
                    return Err(unsent(format!("{name} isn't a loop's name")));
                }
                Ok((
                    "loop",
                    format!("runx://loops/{workspace}/{name}"),
                    format!("read {name}"),
                ))
            }
            Some(ControlViewName::Today) => {
                let query = ["from", "until"]
                    .into_iter()
                    .filter_map(|field| text(field).map(|value| (field, value)))
                    .fold(
                        url::form_urlencoded::Serializer::new(String::new()),
                        |mut query, (field, value)| {
                            query.append_pair(field, value);
                            query
                        },
                    )
                    .finish();
                Ok((
                    "today",
                    if query.is_empty() {
                        "runx://today".to_owned()
                    } else {
                        format!("runx://today?{query}")
                    },
                    "read today".to_owned(),
                ))
            }
        }
    }

    fn arguments(&self) -> Result<serde_json::Map<String, serde_json::Value>, Unperformed> {
        match serde_json::to_value(self.call.arguments) {
            Ok(serde_json::Value::Object(arguments)) => Ok(arguments),
            _ => Err(Unperformed::NotSent {
                code: "invalid_input",
                reason: "a command's arguments are an object".to_owned(),
            }),
        }
    }
}

fn refused(refusal: ControlRefusal) -> Unperformed {
    let reason = match refusal.field {
        Some(field) => format!("{} (at {field})", refusal.why),
        None => refusal.why,
    };
    Unperformed::Refused {
        code: "refused",
        reason,
        answer: None,
    }
}

fn observed(value: serde_json::Value) -> Result<Observed, Unperformed> {
    let value = JsonValue::from_serialize(&value).map_err(|error| Unperformed::Refused {
        code: "malformed_answer",
        reason: format!("the host's answer isn't JSON runx records: {error}"),
        answer: None,
    })?;
    let evidence = serde_json::to_vec(&value)
        .map(|bytes| sha256_prefixed(&bytes))
        .unwrap_or_default();
    Ok(Observed {
        value,
        evidence: vec![evidence],
    })
}

impl Driver for Control<'_> {
    fn perform(&self, _item: Option<usize>) -> Result<Observed, Unperformed> {
        let mut arguments = self.arguments()?;
        let by = self.by();
        match self.spec {
            ControlImplementation::View(view) if view.name.is_some() => {
                let (key, uri, said) = self.address(view.name, &by, &arguments)?;
                let mut views = self
                    .host
                    .read(&by, &uri)
                    .map_err(|why| refused(why.into()))?;
                // A run's host serves its own workspace alone, so each of
                // these is one document.
                let document = if views.is_empty() {
                    serde_json::Value::Null
                } else {
                    views.swap_remove(0)
                };
                observed(serde_json::json!({ key: document, "said": said }))
            }
            ControlImplementation::View(_) => {
                let Some(serde_json::Value::String(uri)) = arguments.remove("uri") else {
                    return Err(Unperformed::NotSent {
                        code: "invalid_input",
                        reason: "a view is read by its uri".to_owned(),
                    });
                };
                let views = self
                    .host
                    .read(&by, &uri)
                    .map_err(|why| refused(why.into()))?;
                let said = format!("read {uri}");
                observed(serde_json::json!({ "uri": uri, "views": views, "said": said }))
            }
            ControlImplementation::Command(tool) => observed(
                self.host
                    .call(&by, tool.as_str(), arguments)
                    .map_err(refused)?,
            ),
        }
    }

    fn check(&self, _check: Check, _write: &JsonValue) -> Result<Observed, Unconfirmed> {
        Err("a command is confirmed by its host's answer, never read back".into())
    }

    fn result(
        &self,
        write: &JsonValue,
        _confirmed: &[JsonValue],
    ) -> Result<(JsonValue, Option<String>), String> {
        // A view read is no act. A command's id: the run it started, when it
        // started one; else where the workspace's store stood after it,
        // which no other act leaves it at.
        if !self.call.mutation() {
            return Ok((write.clone(), None));
        }
        let answer = write.as_object();
        let run = answer
            .and_then(|answer| answer.get("run"))
            .and_then(JsonValue::as_str)
            .map(str::to_owned);
        let at = answer
            .and_then(|answer| answer.get("at"))
            .and_then(JsonValue::as_object)
            .map(|at| {
                at.iter()
                    .map(|(store, version)| {
                        format!(
                            "{store}@{}",
                            serde_json::to_string(version).unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .filter(|at| !at.is_empty());
        let id = run.or(at).ok_or_else(|| {
            format!(
                "{} answered with no run and no position: runx can't say where it acted",
                self.call.operation
            )
        })?;
        Ok((write.clone(), Some(id)))
    }
}
