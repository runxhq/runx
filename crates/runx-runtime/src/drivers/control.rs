//! The `control` implementation: an operation of runx's own `runx`
//! connector, given to its host's control surface by the run that makes it
//! (control.md §7). The operation's manifest says what it is: a command, by
//! its tool's name, which goes through the same execute the person's
//! channels use, as actor `run`, the run whose loop woke it, which a child
//! run acts within; or a view read, the same documents its person's app
//! draws. The host's answer is a command's confirmation: it commits what it
//! did and says the position after it.

use runx_contracts::connector::ControlImplementation;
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
