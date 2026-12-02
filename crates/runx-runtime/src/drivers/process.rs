//! The `process` driver: an operation performed by the tool package its
//! connector ships, a trusted host process that receives the operation's
//! credential. The kernel installs the copy that runs.
//!
//! A read runs the tool with the call's input. A write runs it with the input,
//! `phase: "perform"` and runx's provider key as `idempotency_key`; its output
//! is the acknowledgement. The write is
//! confirmed by running the tool again with `phase: "readback"` and the
//! `acknowledgement`, and the kernel matches what it observes. A tool whose
//! readback declares `by_key` also answers `phase: "lookup"` with the key
//! alone: the acknowledgement the write under it was given, or null when it
//! holds none. A tool that prints `{"refused": "<reason>"}` refused to act;
//! any other failure may have acted.

use std::path::Path;

use runx_contracts::connector::stable_digest;
use runx_contracts::{JsonObject, JsonValue};

use crate::credentials::CredentialDelivery;
use crate::kernel::operation::confirm::{Check, Driver, Observed, Unconfirmed, Unperformed};
use crate::kernel::operation::{AdmittedCall, Tools};

/// The native test's injected tool method. A result matches the exact
/// admitted tool and arguments; a missing fixture never starts a host process.
pub(crate) struct StandIn<'a> {
    pub calls: &'a [runx_parser::test_fixture::TestProcessCallFixture],
}

impl Tools for StandIn<'_> {
    fn run(
        &self,
        tool: &str,
        manifest: &Path,
        inputs: JsonObject,
        _delivery: &CredentialDelivery,
    ) -> Result<JsonValue, Unperformed> {
        let declared =
            crate::tools::manifest::read(manifest).map_err(|error| Unperformed::NotSent {
                code: "test_input",
                reason: error.to_string(),
            })?;
        let inputs = crate::input_contract::materialize_tool_inputs(
            &declared.inputs,
            &inputs,
            &JsonObject::new(),
        )
        .map_err(|error| Unperformed::NotSent {
            code: "test_input",
            reason: error.to_string(),
        })?;
        self.calls
            .iter()
            .find(|call| call.tool == tool && call.arguments == inputs)
            .map(|call| call.result.clone())
            .ok_or_else(|| Unperformed::NotSent {
                code: "test_result_missing",
                reason: format!(
                    "the test declares no process result for {tool} with these arguments: {}",
                    serde_json::to_string(&inputs).unwrap_or_default()
                ),
            })
    }
}

pub(crate) struct Process<'a> {
    pub result_from: runx_contracts::connector::ProcessResultSource,
    pub session_account: Option<&'a str>,
    pub session_workflow: Option<&'a crate::kernel::session::browser::Workflow<'a>>,
    pub tools: &'a dyn Tools,
    pub tool: &'a str,
    /// The installed manifest of the connector's tool.
    pub manifest: &'a Path,
    pub call: &'a AdmittedCall<'a>,
    pub delivery: &'a CredentialDelivery,
}

impl Driver for Process<'_> {
    fn perform(&self, _item: Option<usize>) -> Result<Observed, Unperformed> {
        let answer = self.run("perform", None)?;
        // The provider didn't take the credential, before anything was
        // performed: a connection's token is then renewed once.
        if let Some(reason) = said(&answer, "unauthorized") {
            return Err(Unperformed::Halted {
                code: "unauthorized",
                reason,
                retry_at: None,
                partial: false,
            });
        }
        if let Some(reason) = refusal(&answer) {
            return Err(Unperformed::Refused {
                code: "tool_refused",
                reason,
                answer: None,
            });
        }
        observed(answer).map_err(|reason| Unperformed::MaybeSent {
            code: "invalid_response",
            reason,
        })
    }

    fn check(&self, check: Check, write: &JsonValue) -> Result<Observed, Unconfirmed> {
        let Check::Readback {
            readback: 0,
            item: None,
        } = check
        else {
            return Err(format!("the implementation declares no {check:?}").into());
        };
        observed(self.run("readback", Some(write))?).map_err(Unconfirmed::from)
    }

    fn lookup(&self) -> Result<Option<Observed>, Unconfirmed> {
        match self.run("lookup", None)? {
            JsonValue::Null => Ok(None),
            answer => match refusal(&answer) {
                Some(reason) => {
                    Err(format!("the tool refused to look the write up: {reason}").into())
                }
                None => observed(answer).map(Some).map_err(Unconfirmed::from),
            },
        }
    }

    fn result(
        &self,
        write: &JsonValue,
        confirmed: &[JsonValue],
    ) -> Result<(JsonValue, Option<String>), String> {
        // A write is identified by the key it was sent with, which is stable
        // for its intent. Its answer cannot identify it: two different writes
        // may be answered alike.
        let operation_id = match self.call.mutation() {
            true => Some(format!(
                "process:{}",
                self.call
                    .idempotency_key
                    .ok_or("a write is sent with an idempotency key")?
            )),
            false => None,
        };
        let result = match self.result_from {
            runx_contracts::connector::ProcessResultSource::Acknowledgement => write,
            runx_contracts::connector::ProcessResultSource::Readback => confirmed
                .first()
                .ok_or("the process has no confirmed readback result")?,
        };
        Ok((result.clone(), operation_id))
    }
}

impl Process<'_> {
    /// Run the tool for `phase`; a read's tool sees only the call's input.
    fn run(
        &self,
        phase: &str,
        acknowledgement: Option<&JsonValue>,
    ) -> Result<JsonValue, Unperformed> {
        let mut inputs = match self.call.arguments {
            JsonValue::Object(arguments) => arguments.clone(),
            _ => JsonObject::new(),
        };
        if let Some(principal) = self.call.session_principal {
            if inputs.contains_key("principal_uri") {
                return Err(Unperformed::NotSent {
                    code: "invalid_context",
                    reason: "principal_uri is kernel-supplied process context".to_owned(),
                });
            }
            inputs.insert(
                "principal_uri".to_owned(),
                JsonValue::String(principal.to_owned()),
            );
        }
        if let Some(account) = self.session_account {
            inputs.insert(
                "session_account".to_owned(),
                JsonValue::String(account.to_owned()),
            );
            inputs.insert(
                "parameters".to_owned(),
                JsonValue::Object(self.call.parameters.clone()),
            );
        }
        if let Some(workflow) = self.session_workflow {
            workflow
                .insert(self.manifest, &mut inputs)
                .map_err(|reason| Unperformed::NotSent {
                    code: "invalid_context",
                    reason,
                })?;
        }
        if inputs.contains_key(CONNECTED_AT) {
            return Err(Unperformed::NotSent {
                code: "invalid_context",
                reason: format!("{CONNECTED_AT} is kernel-supplied process context"),
            });
        }
        // A tool that reads nothing from before the connection was made
        // declares the input, and is told when it was.
        if let Some(at) = self.call.connected_at
            && declares_input(self.manifest, CONNECTED_AT)
        {
            inputs.insert(CONNECTED_AT.to_owned(), JsonValue::String(at.to_owned()));
        }
        if inputs.contains_key(CONNECTOR_OPERATION) {
            return Err(Unperformed::NotSent {
                code: "invalid_context",
                reason: format!("{CONNECTOR_OPERATION} is kernel-supplied process context"),
            });
        }
        // A tool that serves several of its connector's operations declares
        // the input, and is told which one it performs.
        if declares_input(self.manifest, CONNECTOR_OPERATION) {
            inputs.insert(
                CONNECTOR_OPERATION.to_owned(),
                JsonValue::String(self.call.operation.to_owned()),
            );
        }
        if self.call.mutation() {
            inputs.insert("phase".to_owned(), JsonValue::String(phase.to_owned()));
            if let Some(key) = self.call.idempotency_key {
                inputs.insert(
                    "idempotency_key".to_owned(),
                    JsonValue::String(key.to_owned()),
                );
            }
            if let Some(acknowledgement) = acknowledgement {
                inputs.insert("acknowledgement".to_owned(), acknowledgement.clone());
            }
        }
        self.tools
            .run(self.tool, self.manifest, inputs, self.delivery)
    }
}

/// The input a tool declares to be told which of its connector's operations
/// it performs.
const CONNECTOR_OPERATION: &str = "connector_operation";
/// When the connection a call acts under was made.
const CONNECTED_AT: &str = "connected_at";

/// Whether the tool whose manifest is at `manifest` declares `input`.
pub(crate) fn declares_input(manifest: &Path, input: &str) -> bool {
    std::fs::read(manifest)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|manifest| {
            manifest
                .get("inputs")
                .and_then(|inputs| inputs.get(input))
                .is_some()
        })
}

fn refusal(answer: &JsonValue) -> Option<String> {
    said(answer, "refused")
}

/// What a tool's one-member answer says under `word`, when that's all it
/// answered.
fn said(answer: &JsonValue, word: &str) -> Option<String> {
    match answer {
        JsonValue::Object(object) if object.len() == 1 => object
            .get(word)
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

fn observed(value: JsonValue) -> Result<Observed, String> {
    let evidence = stable_digest(&value).map_err(|error| error.to_string())?;
    Ok(Observed {
        value,
        evidence: vec![evidence.as_str().to_owned()],
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use runx_contracts::connector::OperationAccess;

    use super::*;

    /// Records what it was run with; refuses `blocked` branches and fails
    /// on `broken` ones.
    struct Tool {
        runs: RefCell<Vec<JsonObject>>,
    }

    impl Tools for Tool {
        fn run(
            &self,
            _tool: &str,
            _manifest: &Path,
            inputs: JsonObject,
            _delivery: &CredentialDelivery,
        ) -> Result<JsonValue, Unperformed> {
            self.runs.borrow_mut().push(inputs.clone());
            match inputs.get("branch").and_then(JsonValue::as_str) {
                Some("blocked") => Ok(serde_json::from_value(
                    serde_json::json!({"refused": "protected"}),
                )
                .map_err(|error| Unperformed::NotSent {
                    code: "test_input",
                    reason: error.to_string(),
                })?),
                Some("broken") => Err(Unperformed::MaybeSent {
                    code: "tool_failed",
                    reason: "the tool exited 1".to_owned(),
                }),
                _ => Ok(
                    serde_json::from_value(serde_json::json!({"sha": "abc123"})).map_err(
                        |error| Unperformed::NotSent {
                            code: "test_input",
                            reason: error.to_string(),
                        },
                    )?,
                ),
            }
        }
    }

    fn arguments(branch: &str) -> JsonValue {
        JsonValue::Object(JsonObject::from([(
            "branch".to_owned(),
            JsonValue::String(branch.to_owned()),
        )]))
    }

    #[test]
    fn a_tool_performs_reads_back_and_refuses_by_the_protocol() -> Result<(), String> {
        let tool = Tool {
            runs: RefCell::new(Vec::new()),
        };
        let manifest = Path::new("tools/git/push/manifest.json");
        let (parameters, env, delivery) = (
            JsonObject::new(),
            BTreeMap::new(),
            CredentialDelivery::none(),
        );
        let write = |branch: &str| {
            let arguments = arguments(branch);
            let call =
                AdmittedCall::for_tests(&arguments, &parameters, &env, OperationAccess::Mutate);
            let driver = Process {
                result_from: Default::default(),
                session_account: None,
                session_workflow: None,
                tools: &tool,
                tool: "git.push",
                manifest,
                call: &call,
                delivery: &delivery,
            };
            let performed = driver.perform(None);
            let read = performed.as_ref().ok().map(|observed| {
                driver.check(
                    Check::Readback {
                        readback: 0,
                        item: None,
                    },
                    &observed.value,
                )
            });
            (performed, read)
        };

        let (performed, read) = write("feature");
        assert!(matches!(read, Some(Ok(_))));
        // The write is identified by the key it was sent with, not by its
        // answer: another write answered alike is another operation.
        let feature = arguments("feature");
        let call = AdmittedCall::for_tests(&feature, &parameters, &env, OperationAccess::Mutate);
        let driver = Process {
            result_from: Default::default(),
            session_account: None,
            session_workflow: None,
            tools: &tool,
            tool: "git.push",
            manifest,
            call: &call,
            delivery: &delivery,
        };
        let answer = performed.map_err(Unperformed::reason)?.value;
        let (_, operation_id) = driver.result(&answer, &[])?;
        assert_eq!(operation_id.as_deref(), Some("process:key-1"));
        let confirmed = JsonValue::String("confirmed-public-result".to_owned());
        let from_readback = Process {
            session_account: None,
            session_workflow: None,
            result_from: runx_contracts::connector::ProcessResultSource::Readback,
            ..driver
        };
        assert_eq!(
            from_readback
                .result(&answer, std::slice::from_ref(&confirmed))?
                .0,
            confirmed
        );
        assert!(from_readback.result(&answer, &[]).is_err());
        let runs = tool.runs.borrow().clone();
        assert_eq!(
            runs[0].get("phase"),
            Some(&JsonValue::String("perform".to_owned()))
        );
        assert_eq!(
            runs[1].get("phase"),
            Some(&JsonValue::String("readback".to_owned()))
        );
        assert!(runs[1].contains_key("acknowledgement"));

        assert!(matches!(
            write("blocked").0,
            Err(Unperformed::Refused {
                code: "tool_refused",
                ..
            })
        ));
        assert!(matches!(
            write("broken").0,
            Err(Unperformed::MaybeSent { .. })
        ));

        let arguments = arguments("feature");
        let call = AdmittedCall::for_tests(&arguments, &parameters, &env, OperationAccess::Read);
        let read = Process {
            result_from: Default::default(),
            session_account: None,
            session_workflow: None,
            tools: &tool,
            tool: "git.push",
            manifest,
            call: &call,
            delivery: &delivery,
        };
        read.perform(None).map_err(Unperformed::reason)?;
        assert!(
            !tool
                .runs
                .borrow()
                .last()
                .is_some_and(|inputs| inputs.contains_key("phase"))
        );
        Ok(())
    }
    #[test]
    fn browser_session_account_is_native_context_not_a_caller_claim() -> Result<(), String> {
        let tool = Tool {
            runs: RefCell::new(Vec::new()),
        };
        let mut arguments = match arguments("feature") {
            JsonValue::Object(value) => value,
            _ => unreachable!(),
        };
        arguments.insert(
            "session_account".to_owned(),
            JsonValue::String("forged".to_owned()),
        );
        let arguments = JsonValue::Object(arguments);
        let parameters = JsonObject::new();
        let env = BTreeMap::new();
        let call = AdmittedCall::for_tests(&arguments, &parameters, &env, OperationAccess::Read);
        Process {
            result_from: Default::default(),
            session_account: Some("pinned"),
            session_workflow: None,
            tools: &tool,
            tool: "browser.probe",
            manifest: Path::new("manifest.json"),
            call: &call,
            delivery: &CredentialDelivery::none(),
        }
        .perform(None)
        .map_err(Unperformed::reason)?;
        assert_eq!(
            tool.runs.borrow()[0]
                .get("session_account")
                .and_then(JsonValue::as_str),
            Some("pinned")
        );
        Ok(())
    }

    #[test]
    fn browser_session_workflow_is_native_context() -> Result<(), String> {
        use crate::kernel::session::browser::{
            SESSION_NETWORK, SESSION_RUN, SESSION_WORKFLOW, Workflow,
        };
        let tool = Tool {
            runs: RefCell::new(Vec::new()),
        };
        let manifest = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
        std::fs::write(
            manifest.path(),
            serde_json::to_vec(&serde_json::json!({
                "inputs": {
                    (SESSION_WORKFLOW): { "type": "string" },
                    (SESSION_RUN): { "type": "object" },
                    (SESSION_NETWORK): { "type": "string" },
                }
            }))
            .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let parameters = JsonObject::new();
        let env = BTreeMap::new();
        let workflow = Workflow {
            scope: "native".to_owned(),
            root: "root",
            store: Path::new("/workspace/.runx/kernel-v2.sqlite"),
            network: "held",
        };
        let drive = |arguments: &JsonValue| {
            let call = AdmittedCall::for_tests(arguments, &parameters, &env, OperationAccess::Read);
            Process {
                result_from: Default::default(),
                session_account: Some("pinned"),
                session_workflow: Some(&workflow),
                tools: &tool,
                tool: "browser.probe",
                manifest: manifest.path(),
                call: &call,
                delivery: &CredentialDelivery::none(),
            }
            .perform(None)
        };
        drive(&arguments("feature")).map_err(Unperformed::reason)?;
        assert_eq!(
            tool.runs.borrow()[0]
                .get(SESSION_WORKFLOW)
                .and_then(JsonValue::as_str),
            Some("native")
        );
        assert_eq!(
            tool.runs.borrow()[0].get(SESSION_RUN),
            Some(
                &serde_json::from_value(serde_json::json!({
                    "id": "root",
                    "store": "/workspace/.runx/kernel-v2.sqlite",
                }))
                .map_err(|error| error.to_string())?
            ),
        );
        assert_eq!(
            tool.runs.borrow()[0]
                .get(SESSION_NETWORK)
                .and_then(JsonValue::as_str),
            Some("held")
        );
        for key in [SESSION_WORKFLOW, SESSION_RUN, SESSION_NETWORK] {
            let forged = JsonValue::Object(JsonObject::from([(key.to_owned(), JsonValue::Null)]));
            assert!(matches!(
                drive(&forged),
                Err(Unperformed::NotSent {
                    code: "invalid_context",
                    ..
                })
            ));
        }
        assert_eq!(tool.runs.borrow().len(), 1);
        Ok(())
    }
}
