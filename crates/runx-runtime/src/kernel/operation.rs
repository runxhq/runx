//! Operation steps: the kernel's one path for every connector call.
//!
//! The workflow engine admits an operation step through [`OperationEffect`]:
//! admission ([`super::admission`]) proves the call, approval evidence is
//! gathered when its floor requires it, custody records the attempt, the
//! instance's placement executes it, and the readback becomes the step's
//! `runx.provider.operation.v1` packet. The admission carries everything the
//! execution needs, so nothing between admission and execution can swap the
//! instance, the implementation or the transport.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runx_contracts::connector::{
    CallCost, ConnectorOperation, CostPayer, IdempotencyKeyFormat, Implementation, OperationAccess,
    Placement, ProviderIdempotency, implementation_digest,
};
use runx_contracts::schema::IsoDateTime;
use runx_contracts::{
    AdmissionCheck, ApprovalGate, AuthorityApproval, AuthorityVerb, ExecutionBoundaryKind,
    InstanceAuthority, JsonObject, JsonValue, ProofKind, Reference, ReferenceType,
    ResolutionRequest,
};
use runx_core::state_machine::AuthorityAdmissionWitness;
use runx_parser::WorkflowStep;

use super::admission::{self, AdmissionDecision, AdmitError, Admitted, Context, Evaluation};
use super::connectors::ConnectorScope;
use super::custody::{
    Acknowledgement, ApprovalRecord, Attempt, CustodyError, EffectCustody, Pinned, Reserved,
};
use super::instances::Instances;
use super::spend;
use super::store::KernelStore;
use crate::approval::ApprovalResolution;
use crate::drivers::http::Egress;
use crate::effects::{
    EffectAdmission, EffectOutputRequest, EffectPreparationOutcome, EffectReceiptRequest,
    EffectStepRequest, RuntimeEffect, RuntimeEffectError,
};
use crate::http::{ReqwestHttpTransport, RuntimeHttpTransport};
use crate::{ProviderOperationRequest, RuntimeError};

pub(crate) mod call;
pub(crate) mod claim;
pub(crate) mod confirm;
pub(crate) mod credentials;
pub(crate) mod feed;
pub(crate) mod hosted;
pub(crate) mod packet;

use call::{OperationCall, ResultShape};
use confirm::Checks;
use hosted::HostedClient;
use packet::{Expected, Readback, Seal};

pub const OPERATION_EFFECT_FAMILY: &str = "operation";

type Transport = Arc<dyn RuntimeHttpTransport + Send + Sync>;

/// How the kernel reaches each placement.
#[derive(Default)]
struct Placements {
    hosted: HostedClient,
    /// Injected beneath local implementations; the runtime's own transports
    /// otherwise.
    http: Option<Transport>,
    /// Exact process-tool answers injected only by native test execution.
    process_calls: Option<Vec<runx_parser::test_fixture::TestProcessCallFixture>>,
    #[cfg(feature = "mcp")]
    mcp: crate::drivers::mcp::Sessions,
    /// The principal each command session token was read as, by token
    /// digest, so a token's account is read once per process.
    principals: std::sync::Mutex<std::collections::HashMap<String, String>>,
    /// The host's control surface a run gives commands to, through the
    /// `runx` connector; none where no host lends it.
    control: Option<Arc<dyn crate::control::ControlHost>>,
}

impl Placements {
    /// The transport for implementations whose hosts the manifest declares:
    /// private networks only where the operator allows them.
    fn declared_hosts(&self, env: &BTreeMap<String, String>) -> Result<Transport, Failure> {
        if let Some(transport) = &self.http {
            return Ok(Arc::clone(transport));
        }
        ReqwestHttpTransport::for_provider_operation(crate::hosted_private_network_allowed(
            false, env,
        ))
        .and_then(|transport| transport.with_operator_response_limit(env))
        .map(|transport| Arc::new(transport) as Transport)
        .map_err(|error| Failure::Rejected {
            status: 0,
            code: "transport_unavailable".to_owned(),
            reason: error.to_string(),
            release: true,
            conflict: None,
        })
    }
}

/// The effect that owns every operation step.
#[derive(Default)]
pub struct OperationEffect {
    placements: Arc<Placements>,
    /// The test's provider fixture stands in for the hosted implementation
    /// of a declared operation that has none, so a skill's fixtures run while
    /// readiness still reports the operation unavailable.
    fixture_stand_in: bool,
}

impl std::fmt::Debug for OperationEffect {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OperationEffect")
            .field(
                "transport",
                &if self.placements.http.is_some() {
                    "injected"
                } else {
                    "runtime-owned"
                },
            )
            .finish()
    }
}

impl OperationEffect {
    /// Inject the transport beneath both placements. Admission, custody,
    /// sealing and the request shapes stay the production path; only the
    /// wire is replaced, for the test and embedders.
    pub fn with_http_transport<T>(transport: T) -> Self
    where
        T: RuntimeHttpTransport + Send + Sync + 'static,
    {
        let transport: Transport = Arc::new(transport);
        Self {
            placements: Arc::new(Placements {
                hosted: HostedClient::with_transport(Arc::clone(&transport)),
                http: Some(transport),
                process_calls: None,
                #[cfg(feature = "mcp")]
                mcp: crate::drivers::mcp::Sessions::default(),
                principals: std::sync::Mutex::default(),
                control: None,
            }),
            fixture_stand_in: false,
        }
    }

    /// The operation effect of a host that lends its runs its control
    /// surface: a call to the `runx` connector gives `host` a command, or
    /// reads one of its views, as the run.
    #[must_use]
    pub fn with_control(host: Arc<dyn crate::control::ControlHost>) -> Self {
        Self {
            placements: Arc::new(Placements {
                control: Some(host),
                ..Placements::default()
            }),
            fixture_stand_in: false,
        }
    }

    /// The test's effect: its provider fixture answers hosted calls and
    /// stands in for declared operations no placement implements yet, and
    /// its MCP calls answer in place of every MCP server.
    pub(crate) fn test<T>(
        transport: T,
        mcp_calls: &[runx_parser::TestMcpCallFixture],
        process_calls: &[runx_parser::test_fixture::TestProcessCallFixture],
    ) -> Self
    where
        T: RuntimeHttpTransport + Send + Sync + 'static,
    {
        let mut effect = Self::with_http_transport(transport);
        effect.fixture_stand_in = true;
        if !process_calls.is_empty()
            && let Some(placements) = Arc::get_mut(&mut effect.placements)
        {
            placements.process_calls = Some(process_calls.to_vec());
        }
        #[cfg(feature = "mcp")]
        if !mcp_calls.is_empty()
            && let Some(placements) = Arc::get_mut(&mut effect.placements)
        {
            placements.mcp = crate::drivers::mcp::Sessions::standing_in(
                mcp_calls
                    .iter()
                    .map(|call| crate::drivers::mcp::StandInCall {
                        tool: call.tool.clone(),
                        arguments: JsonValue::Object(call.arguments.clone()),
                        headers: call.headers.clone(),
                        result: call.result.clone(),
                    })
                    .collect(),
            );
        }
        #[cfg(not(feature = "mcp"))]
        let _ = mcp_calls;
        effect
    }
}

/// What a driver may know of an admitted call. Only the kernel builds one,
/// from an admission, so a driver performs nothing admission did not prove.
pub(crate) struct AdmittedCall<'a> {
    /// The run's clock, for reads whose answer depends on today's date.
    pub clock: &'a crate::RunClock,
    pub connector: &'a str,
    pub operation: &'a str,
    /// The implementation kind, which names the readback reference.
    pub implementation: &'static str,
    pub target: &'a str,
    pub arguments: &'a JsonValue,
    pub parameters: &'a JsonObject,
    pub idempotency_key: Option<&'a str>,
    pub credential: Option<&'a credentials::CredentialSecret>,
    /// Kernel-pinned identity for a CLI that keeps its own authentication.
    pub session_principal: Option<&'a str>,
    /// When the person made the connection the call acts under, for a tool
    /// that reads nothing from before it.
    pub connected_at: Option<&'a str>,
    pub env: &'a BTreeMap<String, String>,
    /// Where the write's answer holds what a purchase bought: runx Connect
    /// answers with the hold's evidence there, never the value.
    pub held: Vec<String>,
    /// The package the call is made from, which a store records as an
    /// event's writer; none for a call no package makes.
    pub writer: Option<&'a crate::identity::ChainLink>,
    /// The result paths the call marks never to persist: a value from one
    /// that a contradiction names is recorded by its digest.
    pub withheld: &'a [Vec<String>],
    access: OperationAccess,
    _sealed: Sealed,
}

/// Only this module makes one, so only the kernel builds an [`AdmittedCall`].
struct Sealed;

#[cfg(test)]
impl<'a> AdmittedCall<'a> {
    /// A call as if admitted, for driver tests.
    pub(crate) fn for_tests(
        arguments: &'a JsonValue,
        parameters: &'a JsonObject,
        env: &'a BTreeMap<String, String>,
        access: OperationAccess,
    ) -> Self {
        Self {
            clock: &crate::RunClock::System,
            connector: "example",
            operation: "items.update",
            implementation: "http",
            target: "example://items",
            arguments,
            parameters,
            idempotency_key: Some("key-1"),
            credential: None,
            session_principal: None,
            connected_at: None,
            env,
            held: Vec::new(),
            writer: None,
            withheld: &[],
            access,
            _sealed: Sealed,
        }
    }
}

impl AdmittedCall<'_> {
    pub(crate) fn mutation(&self) -> bool {
        self.access == OperationAccess::Mutate
    }
}

/// Runs the tool package a `process` implementation names, from the
/// installed copy of the manifest its connector ships, through the runtime's
/// adapters. The step handler provides it; the kernel decides which tool and
/// everything around the run.
pub(crate) trait Tools {
    fn run(
        &self,
        tool: &str,
        manifest: &Path,
        inputs: JsonObject,
        delivery: &crate::credentials::CredentialDelivery,
    ) -> Result<JsonValue, confirm::Unperformed>;
}

/// Runs no tool: for a call nothing a process carries out may serve, as a
/// feed's read is, and for a runtime built without tool packages.
pub(crate) struct NoTools;

impl Tools for NoTools {
    fn run(
        &self,
        tool: &str,
        _manifest: &Path,
        _inputs: JsonObject,
        _delivery: &crate::credentials::CredentialDelivery,
    ) -> Result<JsonValue, confirm::Unperformed> {
        Err(confirm::Unperformed::NotSent {
            code: "tool_unavailable",
            reason: format!("tool {tool} isn't run for this call"),
        })
    }
}

/// Whether a mutation that may have reached its provider can be sent again:
/// the provider enforces the call's key, the operation sets a state, or the
/// step lets recovery retry an unknown outcome. Custody refuses resending any other whose
/// outcome is unknown.
fn mutation_resends_safely(
    operation: &runx_contracts::connector::ConnectorOperation,
    retry_unknown_outcomes: bool,
) -> bool {
    matches!(
        operation.guarantees.provider_idempotency,
        ProviderIdempotency::Enforced | ProviderIdempotency::Inherent
    ) || retry_unknown_outcomes
}

/// A connector operation's write, as a run's `effects` decides it: the
/// connector and operation a standing approval names it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OperationWrite {
    pub(crate) connector: String,
    pub(crate) operation: String,
    /// It carries an approval of its own: its operation's declared one, or
    /// its step's.
    pub(crate) approved: bool,
    /// It writes `store`'s streams.
    pub(crate) store: bool,
    /// It gives its host's command as the run (control.md §7): one its
    /// loop's file grants, whose loop edit or new loop waits for the person
    /// to accept it unless a line they wrote lets it write.
    pub(crate) command: bool,
    /// It writes the person's own record: an append to a `said:` stream,
    /// their exact words, or an `observed:` one, what an agent found, on the
    /// runtime's own `private`, which changes nothing in the workspace or at
    /// a provider (D22).
    pub(crate) persons_record: bool,
}

/// The stream kinds that hold the person's own record on `private`: their
/// exact words, and what an agent found, labelled as that.
const PERSONS_RECORD: [&str; 2] = ["said:", "observed:"];

/// The write the operation step `target` would make with `inputs`, when its
/// operation writes. A call that names no operation its requirement resolves
/// to names no write here: admission refuses it, with its own reason.
pub(crate) fn operation_write(
    target: &runx_parser::OperationStepTarget,
    inputs: &JsonObject,
    env: &BTreeMap<String, String>,
    workflow_dir: &Path,
) -> Result<Option<OperationWrite>, String> {
    Ok(declared_call(target, inputs, env, workflow_dir)?.and_then(|call| call.write))
}

/// A call of an operation step, as its declared operation reads it.
pub(crate) struct DeclaredCall {
    /// What it writes, when its operation writes.
    pub(crate) write: Option<OperationWrite>,
    /// Why it can't go, when its operation needs a key, a write's or a read
    /// its provider deduplicates, and the call names none. Its caller says
    /// so after its own refusals, which no key would answer, and before
    /// anything is claimed.
    pub(crate) unkeyed: Option<String>,
}

/// The call the operation step `target` makes with `inputs`, as its
/// declared operation reads it, or none when it names no operation its
/// requirement resolves to: admission refuses that, with its own reason. A
/// call whose shape can't be read is refused here.
pub(crate) fn declared_call(
    target: &runx_parser::OperationStepTarget,
    inputs: &JsonObject,
    env: &BTreeMap<String, String>,
    workflow_dir: &Path,
) -> Result<Option<DeclaredCall>, String> {
    let call = OperationCall::decode(inputs)?;
    let Some(declared) = Declared::resolve(target, call, env, workflow_dir) else {
        return Ok(None);
    };
    let Some(operation) = declared.operation() else {
        return Ok(None);
    };
    Ok(Some(DeclaredCall {
        unkeyed: declared.call.request_key(operation).err(),
        write: (operation.access() == OperationAccess::Mutate).then(|| OperationWrite {
            connector: declared.connector.name.as_str().to_owned(),
            operation: declared.name.as_str().to_owned(),
            approved: declared.call.approval.is_some()
                || operation.approval == runx_contracts::connector::ApprovalFloor::Required,
            store: matches!(operation.implementation, Some(Implementation::Store(_))),
            command: matches!(operation.implementation, Some(Implementation::Control(_))),
            persons_record: admission::is_private(&declared.connector)
                && declared.name.as_str() == "events.append"
                && declared
                    .call
                    .inputs
                    .get("stream")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|stream| {
                        PERSONS_RECORD.iter().any(|kind| stream.starts_with(kind))
                    }),
        }),
    }))
}

/// Whether the operation step `target` with `inputs` only reads: its
/// connector declares a read, and it costs nothing, since a paid read spends.
pub(crate) fn operation_reads(
    target: &runx_parser::OperationStepTarget,
    inputs: &JsonObject,
    env: &BTreeMap<String, String>,
    workflow_dir: &Path,
) -> bool {
    Declared::of(target, inputs, env, workflow_dir)
        .as_ref()
        .and_then(Declared::operation)
        .is_some_and(|operation| {
            operation.access() == OperationAccess::Read && !operation.is_metered()
        })
}

/// The selected read a process carries out, if any. Resolve the call through
/// the same requirement as admission, rather than every operation it allows.
pub(crate) fn operation_process_read(
    target: &runx_parser::OperationStepTarget,
    inputs: &JsonObject,
    env: &BTreeMap<String, String>,
    workflow_dir: &Path,
) -> Option<(
    Arc<crate::kernel::connectors::LoadedConnector>,
    runx_contracts::connector::OperationName,
)> {
    let declared = Declared::of(target, inputs, env, workflow_dir)?;
    let operation = declared.operation()?;
    (operation.access() == OperationAccess::Read
        && declared.connector.manifest.run_by_a_process(operation))
    .then_some((declared.connector, declared.name))
}

/// Whether `operation` is always kept in custody: a mutation, or a call with
/// a price. Its attempt is recorded durably before it reaches the provider,
/// with what it reserves of the run's limit.
pub(crate) fn kept_in_custody(operation: &runx_contracts::connector::ConnectorOperation) -> bool {
    operation.access() == OperationAccess::Mutate || operation.is_metered()
}

/// Whether the operation step `target` with `inputs` is always kept in
/// custody ([`kept_in_custody`]).
pub(crate) fn operation_kept_in_custody(
    target: &runx_parser::OperationStepTarget,
    inputs: &JsonObject,
    env: &BTreeMap<String, String>,
    workflow_dir: &Path,
) -> bool {
    Declared::of(target, inputs, env, workflow_dir)
        .as_ref()
        .and_then(Declared::operation)
        .is_some_and(kept_in_custody)
}

/// Whether the operation step `target` with `inputs` is a safe read, which
/// reruns by itself if a crash leaves it unsettled (D33).
pub(crate) fn operation_safe_read(
    target: &runx_parser::OperationStepTarget,
    inputs: &JsonObject,
    env: &BTreeMap<String, String>,
    workflow_dir: &Path,
) -> bool {
    Declared::of(target, inputs, env, workflow_dir).is_some_and(|declared| {
        declared
            .operation()
            .is_some_and(|operation| declared.connector.manifest.safe_read(operation))
    })
}

/// The operation an operation step calls, as its connector declares it.
struct Declared {
    call: OperationCall,
    connector: Arc<crate::kernel::connectors::LoadedConnector>,
    name: runx_contracts::connector::OperationName,
}

impl Declared {
    /// What the step `target` with `inputs` calls; none for a call that
    /// resolves to no operation, which admission refuses with its reason.
    fn of(
        target: &runx_parser::OperationStepTarget,
        inputs: &JsonObject,
        env: &BTreeMap<String, String>,
        workflow_dir: &Path,
    ) -> Option<Self> {
        Self::resolve(
            target,
            OperationCall::decode(inputs).ok()?,
            env,
            workflow_dir,
        )
    }

    fn resolve(
        target: &runx_parser::OperationStepTarget,
        call: OperationCall,
        env: &BTreeMap<String, String>,
        workflow_dir: &Path,
    ) -> Option<Self> {
        let scope = ConnectorScope::of_operation(
            target,
            workflow_dir,
            &crate::paths::RunxPaths::resolve(env, workflow_dir),
        )
        .ok()?;
        let (connector, name) = admission::requirement(target, &call, &scope).ok()?;
        Some(Self {
            call,
            connector,
            name,
        })
    }

    fn operation(&self) -> Option<&runx_contracts::connector::ConnectorOperation> {
        self.connector
            .operation(self.name.as_str())
            .map(|(_, operation, _)| operation)
    }
}

/// Whether a call of `operation` of `manifest` that may have reached its
/// provider can be sent again unseen. Read access and state idempotency do
/// not establish charge idempotency, and a read a process carries out rests
/// on its author's promise that it only read, which runx can't see, so it
/// isn't sent again unseen either.
pub(crate) fn resends_safely(
    manifest: &runx_contracts::connector::ConnectorManifest,
    operation: &runx_contracts::connector::ConnectorOperation,
    retry_unknown_outcomes: bool,
) -> bool {
    if operation.is_metered() {
        // A recovery joins the same reservation. Tolerating duplicate effects
        // cannot cover an additional provider charge from that reservation.
        return operation.guarantees.provider_idempotency == ProviderIdempotency::Enforced;
    }
    match operation.access() {
        OperationAccess::Read => !manifest.run_by_a_process(operation),
        OperationAccess::Mutate => mutation_resends_safely(operation, retry_unknown_outcomes),
    }
}

/// An admitted operation step, carried from admission to sealing.
#[derive(Clone)]
pub(crate) struct OperationAdmission {
    placements: Arc<Placements>,
    admitted: Admitted,
    call: OperationCall,
    shape: ResultShape,
    retry_unknown_outcomes: bool,
    /// The resource the caller's act targets, classified at admission by the
    /// connectors the run can reach.
    target_ref: Option<Reference>,
    /// What the host supplied for approval lanes, bound at admission.
    lanes: LaneInputs,
    /// Set when the step is prepared for dispatch.
    attempt: Option<AttemptPlan>,
    /// The package the call is made from.
    caller: Option<crate::identity::ChainLink>,
    /// How a claimed call whose run stopped is taken further, when it is.
    reconciliation: Option<crate::effects::Reconciliation>,
    /// The run's claim the call is made under, and its role there: its
    /// attempt is linked to it.
    run_claim: Option<(
        crate::kernel::claim_link::ClaimId,
        crate::kernel::claim_link::Role,
    )>,
    /// The record the write claims before it acts, when it claims one: an
    /// admitted store append of its own, which settles with the write.
    claim: Option<Box<OperationAdmission>>,
    /// The step's inputs as given, which a person's revision changes.
    step_inputs: JsonObject,
    /// The person's approval of this call as they revised it, when it's the
    /// revised call admitted again (control.md §5).
    revision: Option<crate::effects::Revision>,
}

#[derive(Clone, Debug, Default)]
struct LaneInputs {
    run_id: String,
    /// Where a gate's payload goes when it is too large to carry inline.
    artifacts: PathBuf,
    store: PathBuf,
    /// The `browser.network` setting, for a host browser's operations.
    browser_network: &'static str,
}

#[derive(Clone, Debug)]
struct AttemptPlan {
    number: u32,
    approval: Option<ApprovalRecord>,
    evidence_refs: Vec<Reference>,
}

impl std::fmt::Debug for OperationAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OperationAdmission")
            .field("intent_digest", self.admitted.intent_digest())
            .field("instance", &self.admitted.instance.instance_id)
            .finish_non_exhaustive()
    }
}

impl OperationAdmission {
    fn browser_workflow(&self) -> super::session::browser::Workflow<'_> {
        super::session::browser::Workflow {
            scope: super::session::browser::workflow_scope(
                &self.lanes.artifacts,
                &self.lanes.run_id,
            ),
            root: crate::execution::run_record::root_run_id(&self.lanes.run_id),
            store: &self.lanes.store,
            network: self.lanes.browser_network,
        }
    }

    /// The step's skill label in its run record.
    pub(crate) fn skill_label(&self) -> String {
        format!(
            "operation:{}/{}",
            self.admitted.connector.manifest.name, self.admitted.operation
        )
    }

    pub(crate) fn mutation(&self) -> bool {
        self.admitted.operation().access() == OperationAccess::Mutate
    }

    /// Whether a process runx starts and waits on carries the call out: the
    /// connector's own, or the stdio server it starts.
    pub(crate) fn runs_a_process(&self) -> bool {
        placement(self).1 == ExecutionBoundaryKind::TrustedHostProcess
    }

    /// What the call's receipt records: the act its caller stated, the
    /// operation's declared description, the execution term it was admitted
    /// under, what it produced, and the context the run was prepared with.
    pub(crate) fn sealed_call(
        &self,
        effects: Vec<Reference>,
        context_ref: Option<Reference>,
    ) -> Result<crate::receipts::SealedCall, RuntimeError> {
        let term = self
            .admitted
            .admission
            .execution_term
            .as_ref()
            .ok_or_else(|| engine("the operation has no execution term"))?;
        Ok(crate::receipts::SealedCall {
            operation_intent: Some(self.admitted.intent().clone()),
            act: self.call.act.clone(),
            description: self.admitted.operation().description.clone(),
            legitimacy: runx_contracts::TermLegitimacy::for_term(term.term_id.as_str())
                .ok_or_else(|| engine("the execution term id cannot name a legitimacy"))?,
            target_ref: self.target_ref.clone(),
            effects,
            context_ref,
        })
    }

    /// The provider's key, shared by every revision of this requested act.
    fn provider_key(&self) -> Option<String> {
        provider_key(
            self.admitted.operation(),
            self.admitted.intent(),
            self.admitted.intent_digest().as_str(),
        )
    }

    /// Whether a request that may have reached the provider can be sent
    /// again: the provider enforces the key, the operation sets a state, or
    /// the step lets recovery retry an unknown outcome.
    fn resend_safe(&self) -> bool {
        resends_safely(
            &self.admitted.connector.manifest,
            self.admitted.operation(),
            self.retry_unknown_outcomes,
        )
    }

    /// Whether sending the write again under its key is itself the read of
    /// what landed. runx's own store decides an append by its idempotency
    /// key in the step that would commit it, one transaction or one script:
    /// it replays the event held under the key, and commits only when none
    /// is (`drivers/store.rs`, `append_in`). So an append in flight is taken
    /// further with nobody asked, sent again under its recorded key. Only the
    /// store's own driver is trusted so, never a guarantee a connector
    /// declares.
    fn replays_by_key(&self) -> bool {
        self.mutation()
            && matches!(
                self.admitted.operation().implementation,
                Some(Implementation::Store(_))
            )
    }

    /// The implementation that runs: any kind locally; only declared
    /// requests on the hosted placement, whose private drivers are opaque.
    fn implementation_digest(&self) -> Option<String> {
        operation_implementation_digest(
            &self.admitted.connector,
            self.admitted.operation(),
            self.admitted.instance.placement,
        )
    }

    /// The installed copy of the tool a local process operation runs: the
    /// one its connector ships, at the digest it was loaded with.
    fn process_tool(
        &self,
        env: &BTreeMap<String, String>,
        cwd: &Path,
    ) -> Result<Option<PathBuf>, String> {
        let operation = self.admitted.operation();
        let (Placement::Local, Some(Implementation::Process(process))) = (
            self.admitted.instance.placement,
            operation.implementation.as_ref(),
        ) else {
            return Ok(None);
        };
        let connector = &self.admitted.connector;
        connector
            .tools
            .get(process.tool.as_str())
            .ok_or_else(|| {
                format!(
                    "connector {} ships no tool {}",
                    connector.manifest.name, process.tool
                )
            })?
            .installed(
                &crate::paths::RunxPaths::resolve(env, cwd),
                process.tool.as_str(),
            )
            .map(Some)
    }
}

/// What admitting or authorizing an operation step reads: the kernel
/// store, the run's lanes, the connectors in its scope and their instances.
struct Grounds {
    store: Arc<KernelStore>,
    lanes: LaneInputs,
    scope: ConnectorScope,
    instances: Instances,
}

impl Grounds {
    fn of(
        request: EffectStepRequest<'_>,
        target: &runx_parser::OperationStepTarget,
    ) -> Result<Self, RuntimeEffectError> {
        let paths = crate::paths::RunxPaths::resolve(request.env, request.workflow_dir);
        let store = KernelStore::for_project(&paths).map_err(state)?;
        let lanes = LaneInputs {
            run_id: request.run_id.to_owned(),
            artifacts: paths.artifacts(),
            store: store.path().to_path_buf(),
            browser_network: crate::settings::Choice::BrowserNetwork
                .read(request.env)
                .map_err(|error| invalid(error.to_string()))?,
        };
        let scope = ConnectorScope::of_operation(target, request.workflow_dir, &paths)
            .map_err(|error| invalid(error.to_string()))?;
        let instances = Instances::new(Arc::clone(&store));
        Ok(Self {
            store,
            lanes,
            scope,
            instances,
        })
    }
}

impl OperationEffect {
    /// The evaluation of `call` from `target` in `request`'s step, under its
    /// chain and authority, on `grounds`.
    fn evaluation<'a>(
        &'a self,
        request: EffectStepRequest<'a>,
        target: &'a runx_parser::OperationStepTarget,
        call: &'a OperationCall,
        grounds: &'a Grounds,
    ) -> Evaluation<'a> {
        Evaluation {
            step: target,
            call,
            retry_unknown_outcomes: request.step.retry_unknown_outcomes,
            fixture_stand_in: self.fixture_stand_in,
            run_authority: request.run_authority,
            held_by_effects: request.held_by_effects,
            store: &grounds.store,
            run_id: &grounds.lanes.run_id,
            chain: request.chain,
            context: Context {
                scope: &grounds.scope,
                instances: &grounds.instances,
                hosted: &self.placements.hosted,
                env: request.env,
                cwd: request.workflow_dir,
            },
            clock: request.clock,
            reconciliation: request.reconciliation,
            claim: request.claim,
            lost_by_store: Vec::new(),
        }
    }
}

/// The most finalizations of one act a call sets aside as lost by its store
/// before refusing: each is another run's, made between two admissions.
const LOST_FINALIZATIONS: usize = 4;

/// The finalized act this call repeats under its key (D34) whose write
/// runx's own store has lost, by its receipt: the store's file was put back
/// to an older copy, or replaced, since. The act's record then answers for
/// a file that is no longer the one the call writes to, so the act is done
/// again, under the same key, where the store decides it as any append.
/// Only the same act counts, the intent, instance binding and
/// implementation it finalized under, so a changed write under the key, or
/// a store bound elsewhere, keeps the record's answer and its refusals.
fn lost_by_store(
    admitted: &Admitted,
    call: &OperationCall,
    shape: &ResultShape,
    env: &BTreeMap<String, String>,
    chain: &[crate::identity::ChainLink],
) -> Result<Option<String>, RuntimeEffectError> {
    let Some(done) = &admitted.done else {
        return Ok(None);
    };
    let Some(readback) = &done.readback else {
        return Ok(None);
    };
    let operation = admitted.operation();
    let binding = admitted
        .instance
        .binding_digest()
        .map_err(|error| state(format!("digesting the instance binding: {error}")))?;
    let same_act = matches!(operation.implementation, Some(Implementation::Store(_)))
        && operation.access() == OperationAccess::Mutate
        && done.intent_digest == admitted.intent_digest().as_str()
        && done.instance_binding == binding.as_str()
        && done.implementation_digest
            == operation_implementation_digest(
                &admitted.connector,
                operation,
                admitted.instance.placement,
            );
    if !same_act {
        return Ok(None);
    }
    let holds = file_store_holds(admitted, call, shape, env, chain.last(), &readback.result)
        .map_err(|error| {
            state(format!(
                "reading runx's own store for what the act's key holds: {error}"
            ))
        })?;
    Ok((holds == Some(false)).then(|| done.receipt_id.clone()))
}

/// Whether runx's own store, kept in a SQLite file, holds under the call's
/// key what the recorded answer `recorded` left there; nothing to say for a
/// store on a server (`drivers/store.rs`, `file_holds`).
fn file_store_holds(
    admitted: &Admitted,
    call: &OperationCall,
    shape: &ResultShape,
    env: &BTreeMap<String, String>,
    writer: Option<&crate::identity::ChainLink>,
    recorded: &JsonValue,
) -> Result<Option<bool>, crate::drivers::store::StoreError> {
    let operation = admitted.operation();
    let arguments = JsonValue::Object(call.inputs.clone());
    let provider_key = provider_key(
        operation,
        admitted.intent(),
        admitted.intent_digest().as_str(),
    );
    let made = AdmittedCall {
        clock: admitted.clock(),
        connector: admitted.connector.manifest.name.as_str(),
        operation: admitted.operation.as_str(),
        implementation: "store",
        target: &admitted.target,
        arguments: &arguments,
        parameters: &admitted.instance.parameters,
        idempotency_key: provider_key.as_deref(),
        credential: None,
        session_principal: None,
        connected_at: None,
        env,
        held: Vec::new(),
        writer,
        withheld: &shape.ephemeral,
        access: OperationAccess::Mutate,
        _sealed: Sealed,
    };
    crate::drivers::store::file_holds(&made, recorded)
}

/// A run's `runx/connector.connect` of a connector with no connection waits
/// on the person connecting it, in runx's own form, before anything is
/// given: what it needs is its setup, and connecting it is their consent.
/// One connected already goes on, to say so.
fn connects(evaluation: &admission::Evaluation<'_>) -> Result<(), RuntimeEffectError> {
    if evaluation.step.requirement != runx_parser::CONTROL_CONNECTOR
        || evaluation.step.operation.as_ref().map(|name| name.as_str()) != Some("connector.connect")
    {
        return Ok(());
    }
    let inputs = &evaluation.call.inputs;
    let Some(connector) = inputs.get("connector").and_then(JsonValue::as_str) else {
        return Ok(());
    };
    let operation = inputs
        .get("operation")
        .and_then(JsonValue::as_str)
        .and_then(runx_contracts::connector::OperationName::new);
    let readiness = admission::connection_readiness(connector, operation.as_ref(), evaluation)
        .map_err(invalid)?;
    if readiness.setup.is_some() {
        return Err(RuntimeEffectError::Setup {
            readiness: Box::new(readiness),
        });
    }
    Ok(())
}

impl RuntimeEffect for OperationEffect {
    fn family(&self) -> &'static str {
        OPERATION_EFFECT_FAMILY
    }

    fn matches_target(&self, request: EffectStepRequest<'_>) -> bool {
        request.step.operation().is_some()
    }

    /// A script's declared operations, admitted before it runs from the
    /// checks each call of them meets, so a script whose operations can't
    /// be admitted never starts.
    fn admit_declared(&self, request: EffectStepRequest<'_>) -> Result<(), RuntimeEffectError> {
        let runx_parser::StepKind::Script(script) = &request.step.kind else {
            return Ok(());
        };
        if script.allowance.operations.is_empty() {
            return Ok(());
        }
        let paths = crate::paths::RunxPaths::resolve(request.env, request.workflow_dir);
        let store = KernelStore::for_project(&paths).map_err(state)?;
        let scope = ConnectorScope::in_project(request.workflow_dir, &paths)
            .map_err(|error| invalid(error.to_string()))?;
        let instances = Instances::new(Arc::clone(&store));
        admission::admit_declared(
            &script.connectors,
            &script.allowance.operations,
            request.run_authority,
            request.chain,
            request.run_id,
            request.clock,
            Context {
                scope: &scope,
                instances: &instances,
                hosted: &self.placements.hosted,
                env: request.env,
                cwd: request.workflow_dir,
            },
        )
        .map_err(refused)
    }

    fn principal(
        &self,
        request: EffectStepRequest<'_>,
        connector: &str,
        requirement: &runx_parser::ConnectorRequirement,
    ) -> Option<Result<JsonValue, RuntimeEffectError>> {
        let read = || {
            let paths = crate::paths::RunxPaths::resolve(request.env, request.workflow_dir);
            let store = KernelStore::for_project(&paths).map_err(state)?;
            let scope = ConnectorScope::in_project(request.workflow_dir, &paths)
                .map_err(|error| invalid(error.to_string()))?;
            let instances = Instances::new(Arc::clone(&store));
            let transport = self
                .placements
                .declared_hosts(request.env)
                .map_err(|failure| denied(failure.reason()))?;
            let principal = admission::principal(
                request.run_id,
                connector,
                requirement,
                request.run_authority,
                Context {
                    scope: &scope,
                    instances: &instances,
                    hosted: &self.placements.hosted,
                    env: request.env,
                    cwd: request.workflow_dir,
                },
                transport.as_ref(),
            )
            .map_err(denied)?;
            JsonValue::from_serialize(&BTreeMap::from([
                ("id", principal.id),
                ("login", principal.login),
            ]))
            .map_err(state)
        };
        Some(read())
    }

    fn slot(
        &self,
        request: EffectStepRequest<'_>,
        key: &str,
        requirement: &runx_parser::ConnectorRequirement,
        operation: &runx_contracts::connector::OperationName,
    ) -> Option<Result<crate::effects::SlotChoice, RuntimeEffectError>> {
        let choose = || {
            let paths = crate::paths::RunxPaths::resolve(request.env, request.workflow_dir);
            let store = KernelStore::for_project(&paths).map_err(state)?;
            let scope = ConnectorScope::in_project(request.workflow_dir, &paths)
                .map_err(|error| invalid(error.to_string()))?;
            let instances = Instances::new(Arc::clone(&store));
            admission::slot_choice(
                key,
                requirement,
                operation,
                request.run_authority,
                (request.chain, request.run_id, request.clock),
                Context {
                    scope: &scope,
                    instances: &instances,
                    hosted: &self.placements.hosted,
                    env: request.env,
                    cwd: request.workflow_dir,
                },
            )
            .map_err(|refusal| match refusal {
                admission::SlotRefused::Setup(requirement) => {
                    RuntimeEffectError::SlotSetup { requirement }
                }
                admission::SlotRefused::Refused(error) => refused(error),
            })
        };
        Some(choose())
    }

    fn authorize(&self, request: EffectStepRequest<'_>) -> Result<(), RuntimeEffectError> {
        let Some(target) = request.step.operation() else {
            return Ok(());
        };
        let call = OperationCall::decode(request.inputs).map_err(invalid)?;
        let grounds = Grounds::of(request, target)?;
        let authorized = admission::authorize(&self.evaluation(request, target, &call, &grounds))
            .map_err(refused)?;
        if let Some(step) = claim::claim_step(request, target, &call, authorized.intent())? {
            self.authorize(EffectStepRequest {
                step: &step,
                inputs: &step.inputs,
                held_by_effects: false,
                ..request
            })?;
        }
        Ok(())
    }

    /// Compare a recorded read under today's authorized binding. Provider
    /// reads keep their age bound only when binding, implementation and
    /// credential match. Store reads also run again through their driver.
    /// Nothing is admitted, counted, dispatched to a provider or recorded.
    fn read_unchanged(
        &self,
        request: EffectStepRequest<'_>,
        recorded_identity: &str,
        recorded_result: &str,
    ) -> Result<bool, RuntimeEffectError> {
        let target = request
            .step
            .operation()
            .ok_or_else(|| invalid("only an operation step reads through an operation"))?;
        let call = OperationCall::decode(request.inputs).map_err(invalid)?;
        let shape = call.shape().map_err(invalid)?;
        let grounds = Grounds::of(request, target)?;
        let authorized = admission::authorize(&self.evaluation(request, target, &call, &grounds))
            .map_err(refused)?;
        let operation = authorized.operation();
        if operation.access() != OperationAccess::Read {
            return Err(denied("a write is never made again to compare it"));
        }
        let connector = authorized.connector();
        let instance = authorized.instance();
        // Resolving a credential for comparison never dispatches a provider
        // request. A session whose credential is opaque cannot prove identity.
        let secret =
            credentials::held_locally(request.env, request.workflow_dir, connector, instance)
                .map_err(denied)?;
        let credential = presented_locally(
            &instance.authority,
            secret.as_ref(),
            request.env,
            request.workflow_dir,
        );
        let implementation_digest =
            operation_implementation_digest(connector, operation, instance.placement);
        let identity = read_identity(
            instance,
            implementation_digest.as_deref(),
            credential.as_deref(),
        );
        if identity.as_deref() != Some(recorded_identity) {
            return Ok(false);
        }
        let implementation = operation
            .implementation
            .as_ref()
            .ok_or_else(|| denied("the operation has no implementation here"))?;
        // Provider reads use the caller's age bound only after their exact
        // binding, implementation and presented credential match. Every
        // implementation added later must choose its freshness explicitly.
        match implementation {
            Implementation::Http(_) | Implementation::Web(_) => return Ok(true),
            Implementation::Store(_) => {}
            // A view reads what its host holds now, which a command moves.
            Implementation::Artifact(_)
            | Implementation::Process(_)
            | Implementation::Mcp(_)
            | Implementation::Control(_) => {
                return Ok(false);
            }
        }
        let arguments = JsonValue::Object(call.inputs.clone());
        let provider_key = provider_key(
            operation,
            authorized.intent(),
            authorized.intent_digest().as_str(),
        );
        let made = AdmittedCall {
            clock: request.clock,
            connector: authorized.connector().manifest.name.as_str(),
            operation: authorized.operation_name().as_str(),
            implementation: implementation.kind(),
            target: authorized.target(),
            arguments: &arguments,
            parameters: &authorized.instance().parameters,
            idempotency_key: provider_key.as_deref(),
            credential: None,
            session_principal: None,
            connected_at: None,
            env: request.env,
            held: Vec::new(),
            writer: request.chain.last(),
            withheld: &shape.ephemeral,
            access: operation.access(),
            _sealed: Sealed,
        };
        let recovery = confirm::Recovery {
            acknowledged: None,
            unacknowledged: false,
            resend_safe: true,
            finds_by_key: false,
            untaken: false,
            may_charge: false,
        };
        let Implementation::Store(_) = implementation else {
            return Err(denied("only a read of the project's store is made again"));
        };
        let driver = crate::drivers::store::Store { call: &made };
        let readback = confirm::run(
            &driver,
            &made,
            &Checks::default(),
            recovery,
            &mut |_| Ok(()),
        )
        .map_err(|failure| state(failure.reason()))?;
        runx_contracts::connector::stable_digest(&readback.result)
            .map(|digest| digest.as_str() == recorded_result)
            .map_err(state)
    }

    fn admit(
        &self,
        request: EffectStepRequest<'_>,
    ) -> Result<Option<EffectAdmission>, RuntimeEffectError> {
        let Some(target) = request.step.operation() else {
            return Ok(None);
        };
        let call = OperationCall::decode(request.inputs).map_err(invalid)?;
        let shape = call.shape().map_err(invalid)?;
        let grounds = Grounds::of(request, target)?;
        let mut evaluation = self.evaluation(request, target, &call, &grounds);
        connects(&evaluation)?;
        let mut admitted = admission::admit(&evaluation).map_err(|error| match error {
            AdmitError::Refused(mut refusal) if refusal.setup.is_some() => {
                match refusal.setup.take() {
                    Some(readiness) => RuntimeEffectError::Setup { readiness },
                    None => refused(AdmitError::Refused(refusal)),
                }
            }
            other => refused(other),
        })?;
        // A finalization the store has lost is set aside and the call
        // admitted again; one another run made meanwhile is checked in turn.
        while let Some(receipt) =
            lost_by_store(&admitted, &call, &shape, request.env, request.chain)?
        {
            if evaluation.lost_by_store.len() == LOST_FINALIZATIONS {
                return Err(state(
                    "runx's own store keeps losing what this act writes under its key, so it isn't written again",
                ));
            }
            evaluation.lost_by_store.push(receipt);
            admitted = admission::admit(&evaluation).map_err(refused)?;
        }
        if call.claim.is_some() && admitted.operation().access() != OperationAccess::Mutate {
            return Err(invalid("only a write claims a record before it acts"));
        }
        // The claim is the write's act's: admitted under the write's instance
        // and target, its uses counted beside the write's.
        let claim = self.claim(request, target, &call, admitted.intent())?;
        let Grounds { lanes, scope, .. } = grounds;
        let verb = admitted.operation().verb.authority_verb();
        let target_ref = match call.act.as_ref().and_then(|act| act.target.as_ref()) {
            Some(target) => {
                let reachable = scope
                    .reachable()
                    .map_err(|error| invalid(error.to_string()))?;
                Some(Reference::with_uri(
                    super::connectors::references::bound_reference_kind(
                        &admitted.connector.manifest,
                        &reachable,
                        target.as_str(),
                    ),
                    target.as_str().to_owned(),
                ))
            }
            None => None,
        };
        let context = OperationAdmission {
            placements: Arc::clone(&self.placements),
            admitted,
            call,
            shape,
            retry_unknown_outcomes: request.step.retry_unknown_outcomes,
            target_ref,
            lanes,
            attempt: None,
            caller: request.chain.last().cloned(),
            reconciliation: request.reconciliation,
            run_claim: request.claim.map(|(claim, role)| (claim.clone(), role)),
            claim,
            step_inputs: request.inputs.clone(),
            revision: request.revision.cloned(),
        };
        let admitted = &context.admitted;
        let intent = admitted.intent();
        let witness = AuthorityAdmissionWitness {
            verb: verb.clone(),
            parent_term_id: admitted
                .delegations
                .terms
                .last()
                .map_or(&admitted.capability.term, |term| term)
                .term_id
                .as_str()
                .to_owned(),
            child_term_id: format!("intent:{}", admitted.intent_digest()),
            idempotency_key: admitted.request_key.clone(),
            capability_ref: Some(Reference::with_uri(
                ReferenceType::ConnectorOperation,
                format!(
                    "runx:connector_operation:{}/{}@{}",
                    intent.connector, intent.operation, intent.operation_digest
                ),
            )),
        };
        Ok(Some(EffectAdmission::new(
            OPERATION_EFFECT_FAMILY,
            verb,
            witness,
            context,
        )))
    }

    fn prepare_execution(
        &self,
        step: &WorkflowStep,
        admission: EffectAdmission,
        host: &mut dyn crate::Host,
    ) -> Result<EffectPreparationOutcome, RuntimeEffectError> {
        let mut context = admission
            .context::<OperationAdmission>()
            .cloned()
            .ok_or_else(|| state("the operation admission is missing"))?;
        let mut plan = AttemptPlan {
            number: context
                .admitted
                .pending
                .as_ref()
                .map_or(1, |pending| pending.attempt + 1),
            approval: None,
            evidence_refs: Vec::new(),
        };
        if context.admitted.admission.decision == AdmissionDecision::NeedsResolution {
            match approve(&context, step, host)? {
                Lane::Approved(approved) => {
                    context
                        .admitted
                        .admit_with(vec![approved.evidence])
                        .map_err(denied)?;
                    plan.approval = Some(approved.record);
                    plan.evidence_refs = approved.refs;
                }
                Lane::Pending { reason, request } => {
                    return Ok(EffectPreparationOutcome::Pending { reason, request });
                }
                Lane::Revised { inputs, revision } => {
                    return Ok(EffectPreparationOutcome::Revised { inputs, revision });
                }
            }
        }
        context.attempt = Some(plan);
        Ok(EffectPreparationOutcome::Ready(Box::new(
            admission.with_context(context),
        )))
    }

    fn prepare_output(&self, request: EffectOutputRequest<'_>) -> Result<(), RuntimeEffectError> {
        if !request.output.succeeded() {
            return Ok(());
        }
        let context = request
            .admission
            .context::<OperationAdmission>()
            .ok_or_else(|| state("the operation admission is missing"))?;
        let packet = request
            .claim
            .get("provider_operation")
            .and_then(crate::output_contract::artifact_data)
            .and_then(JsonValue::as_object)
            .ok_or_else(|| state("the provider_operation packet is missing"))?;
        let field = |name: &str| packet.get(name).and_then(JsonValue::as_str);
        let intent_digest = context.admitted.intent_digest().as_str();
        if field("finality") != Some(context.admitted.operation().finality())
            || field("plan_digest") != Some(intent_digest)
            || field("idempotency_key").map(str::to_owned) != context.provider_key()
        {
            return Err(state("the packet does not match the admitted intent"));
        }
        let provider = context.admitted.connector.manifest.name.as_str();
        let mut refs = vec![verification(
            format!("runx:operation_intent:{intent_digest}"),
            provider,
            ProofKind::EffectEvidence,
        )];
        if let Some(plan) = &context.attempt {
            if let Some(record) = &plan.approval {
                refs.push(verification(
                    record.uri(),
                    provider,
                    ProofKind::EffectEvidence,
                ));
            }
            refs.extend(plan.evidence_refs.iter().cloned());
        }
        for cover in &context.admitted.usage_covers {
            refs.push(verification(
                cover.receipt_ref(),
                provider,
                ProofKind::EffectEvidence,
            ));
        }
        if context.mutation() {
            let operation_id =
                field("operation_id").ok_or_else(|| state("the packet has no operation id"))?;
            refs.push(verification(
                format!("runx:provider_ack:{operation_id}"),
                provider,
                ProofKind::EffectEvidence,
            ));
        }
        // A write the provider cannot read back is acknowledged: its
        // evidence never stands as the effect's finality.
        let readback_uri =
            field("readback_uri").ok_or_else(|| state("the packet has no readback"))?;
        refs.push(verification(
            readback_uri.to_owned(),
            provider,
            if context.admitted.operation().finality() == "acknowledged" {
                ProofKind::EffectEvidence
            } else {
                ProofKind::EffectFinality
            },
        ));
        request
            .output
            .observations
            .effect_verification_refs
            .extend(refs);
        Ok(())
    }

    fn persist(
        &self,
        request: EffectReceiptRequest<'_>,
    ) -> Result<Option<super::custody::Settlement>, RuntimeEffectError> {
        if !request.output.succeeded() {
            return Ok(None);
        }
        let context = request
            .admission
            .context::<OperationAdmission>()
            .ok_or_else(|| state("the operation admission is missing"))?;
        let Some(custody) = &context.admitted.custody else {
            return Ok(None);
        };
        // The step's record holds its receipt, which the run's receipt files
        // copy as it seals.
        // An act already done stays settled as it was.
        if context.admitted.done.is_some() {
            return Ok(None);
        }
        let receipt_id = request.receipt.id.as_str().to_owned();
        let is_free = !context.mutation()
            && context.call.amount.is_none()
            && request
                .output
                .value
                .pointer("/provider_operation/cost/settled_usd_micro")
                .and_then(JsonValue::as_u64)
                == Some(0);
        let settlement = custody
            .settlement(
                receipt_id.clone(),
                &context.admitted.usage_covers,
                context
                    .admitted
                    .spend
                    .as_ref()
                    .map(|spending| (spending.run_id.clone(), spending.spend_key.clone())),
            )
            .with_free_read(is_free);
        // A write's claim settles with it, under the write's receipt, its
        // uses consumed as any store append's are.
        Ok(Some(match context.claim.as_deref() {
            Some(claim) if claim.admitted.done.is_none() => match &claim.admitted.custody {
                Some(held) => {
                    settlement.with(held.settlement(receipt_id, &claim.admitted.usage_covers, None))
                }
                None => settlement,
            },
            _ => settlement,
        }))
    }

    fn authority(
        &self,
        admission: &EffectAdmission,
    ) -> Result<crate::receipts::SealAuthority, RuntimeEffectError> {
        let context = admission
            .context::<OperationAdmission>()
            .ok_or_else(|| state("the operation admission is missing"))?;
        let admitted = &context.admitted;
        Ok(crate::receipts::SealAuthority {
            actor_ref: Some(admitted.actor_ref.clone()),
            mandate_ref: admitted.mandate_ref.clone(),
            grant_refs: vec![admitted.capability.term.issued_by_ref.clone()],
            scope_refs: admitted
                .operation()
                .scopes
                .iter()
                .map(|scope| {
                    Reference::with_uri(
                        ReferenceType::ScopeAdmission,
                        format!("runx:scope_admission:{scope}"),
                    )
                })
                .collect(),
            terms: admitted.admission.execution_term.iter().cloned().collect(),
            derivations: admitted.admission.derivation.iter().cloned().collect(),
        })
    }
}

/// An operation step emits one artifact: its `runx.provider.operation.v1`
/// packet, as `<step>.provider_operation.data`.
pub(crate) fn packet_artifacts() -> runx_parser::OutputArtifacts {
    runx_parser::OutputArtifacts {
        result_as: None,
        packets: BTreeMap::from([(
            "provider_operation".to_owned(),
            runx_contracts::ProviderOperationPacket::packet_id(),
        )]),
    }
}

/// The step's output: the packet, the caller-only overlay, and what the call
/// produced.
#[derive(Debug)]
pub(crate) struct OperationOutcome {
    pub value: JsonValue,
    pub ephemeral: Option<JsonValue>,
    pub effects: Vec<Reference>,
    /// Confirmed binding, implementation and presented credential, captured
    /// together by the operation owner for reuse comparison.
    pub read_identity: Option<String>,
}

/// What a call that presents no credential records as its credential.
pub(crate) const NO_CREDENTIAL: &str = "none";

/// The credential a call presents, as reuse compares it: [`NO_CREDENTIAL`]
/// for a public call, a fingerprint keyed by the runx home for a secret or an
/// environment variable, so a swapped token differs; and nothing for a
/// session, a hosted grant whose credential runx never holds, or a credential
/// the home can't key, none of which is ever taken as the same.
fn presented(
    context: &OperationAdmission,
    session: &Session,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Option<String> {
    match session {
        Session::Local(secret) => presented_locally(
            &context.admitted.instance.authority,
            secret.as_ref(),
            env,
            cwd,
        ),
        _ => None,
    }
}

/// Whether the account an attempt went to is shown by the credential it
/// presented alone: a local secret or environment variable. A hosted grant,
/// a signed-in session and a browser are checked against their principal
/// before anything is sent.
fn pins_its_credential(instance: &runx_contracts::ConnectorInstance) -> bool {
    instance.placement == Placement::Local
        && matches!(
            instance.authority,
            InstanceAuthority::Secret { .. } | InstanceAuthority::Environment { .. }
        )
}

/// Whether two presented credentials are shown to be the same: both keyed,
/// and equal. Two that can't be keyed never are.
fn same_credential(recorded: Option<&str>, presented: Option<&str>) -> bool {
    matches!((recorded, presented), (Some(recorded), Some(presented)) if recorded == presented)
}

/// Credential comparison uses exactly the same local credential material as
/// execution. Opaque sessions and unkeyed homes provide no identity proof.
fn presented_locally(
    authority: &InstanceAuthority,
    secret: Option<&credentials::CredentialSecret>,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Option<String> {
    match (authority, secret) {
        (InstanceAuthority::Public, None) => Some(NO_CREDENTIAL.to_owned()),
        (
            InstanceAuthority::Secret { .. } | InstanceAuthority::Environment { .. },
            Some(secret),
        ) => secret.fingerprint(&crate::paths::RunxPaths::resolve(env, cwd)),
        _ => None,
    }
}

/// The identity of a read, captured with its result and compared by the
/// operation owner: confirmed binding, exact implementation and credential.
fn read_identity(
    instance: &runx_contracts::ConnectorInstance,
    implementation: Option<&str>,
    credential: Option<&str>,
) -> Option<String> {
    runx_contracts::canonical_json::canonical_digest(&(
        instance.binding_digest().ok()?,
        implementation?,
        credential?,
    ))
    .ok()
}

/// The implementation pin shared by execution and read comparison.
fn operation_implementation_digest(
    connector: &super::connectors::LoadedConnector,
    operation: &ConnectorOperation,
    placement: Placement,
) -> Option<String> {
    let implementation = match placement {
        Placement::Local => operation.implementation.as_ref()?,
        Placement::Hosted => connector
            .manifest
            .hosted_http(operation)
            .and(operation.implementation.as_ref())?,
    };
    let server = connector
        .manifest
        .placements
        .local
        .as_ref()
        .and_then(|local| local.mcp_server.as_ref());
    let tool = match implementation {
        Implementation::Process(process) => connector
            .tools
            .get(process.tool.as_str())
            .map(|tool| &tool.digest),
        _ => None,
    };
    implementation_digest(implementation, server, tool)
        .ok()
        .map(|digest| digest.as_str().to_owned())
}

/// What the kernel handed an implementation it runs itself when it invoked
/// it: where the call ran, and the credential an MCP server it started
/// received. Recorded at invocation, so a call that then fails seals it too.
/// A process tool is not here: the process layer observes its own run.
#[derive(Debug)]
pub(crate) struct Dispatched {
    pub boundary: ExecutionBoundaryKind,
    pub credential: Option<crate::credentials::CredentialDeliveryObservation>,
}

impl Dispatched {
    /// The invocation of an implementation that received no credential.
    fn of(context: &OperationAdmission) -> Self {
        Self {
            boundary: placement(context).1,
            credential: None,
        }
    }
}

/// The code custody settles a contradicted attempt with.
const CONTRADICTED: &str = "contradicted";

/// How a placement failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// A definitive response or local refusal. `release` records whether the
    /// implementation proved this attempt did not execute.
    Rejected {
        status: u16,
        code: String,
        reason: String,
        /// The implementation proves this attempt did not execute.
        release: bool,
        /// What the provider states its idempotency key is bound to, against
        /// the call, when it refused the key as another request's and said
        /// so.
        conflict: Option<crate::error::Contradiction>,
    },
    /// The call may have executed.
    Unknown(String),
    /// The write was acknowledged and its readback did not complete.
    ReadbackPending(String),
    /// The provider's answer, a write's own or a checking read's,
    /// contradicts what was expected: definite, and the call may have
    /// executed.
    Contradicted(crate::error::Contradiction),
}

impl Failure {
    fn reason(self) -> String {
        match self {
            Self::Rejected { reason, .. }
            | Self::Unknown(reason)
            | Self::ReadbackPending(reason) => reason,
            Self::Contradicted(contradiction) => contradiction.reason(),
        }
    }
}

/// Execute a prepared operation step. `dispatched` records the invocation
/// once the implementation is reached, whatever the call then returns.
pub(crate) fn execute(
    context: &OperationAdmission,
    step_id: &str,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    tools: &dyn Tools,
    dispatched: &mut Option<Dispatched>,
) -> Result<OperationOutcome, RuntimeError> {
    #[cfg(feature = "crash-points")]
    let _acting = crate::crash::acting(step_id);
    let admitted = &context.admitted;
    let plan = context
        .attempt
        .as_ref()
        .ok_or_else(|| engine("the operation step was not prepared"))?;
    let intent_digest = admitted.intent_digest().as_str().to_owned();
    let provider_key = context.provider_key();
    let unknown = |reason: String| {
        if context.call.confirms.is_some() {
            RuntimeError::ProviderReadbackPending {
                step_id: step_id.to_owned(),
                reason,
                resend: runx_contracts::RetryResend::Unsafe,
            }
        } else {
            RuntimeError::ProviderEffectUnknown {
                step_id: step_id.to_owned(),
                plan_digest: intent_digest.clone(),
                idempotency_key: provider_key.clone().unwrap_or_default(),
                reason,
            }
        }
    };
    let implementation_digest = context.implementation_digest();
    let instance_binding = admitted
        .instance
        .binding_digest()
        .map_err(|error| engine(format!("digesting the instance binding: {error}")))?;
    let authority_term_id = admitted
        .admission
        .execution_term
        .as_ref()
        .ok_or_else(|| engine("the operation has no execution term"))?
        .term_id
        .as_str();

    // A key means one intent (D34): an act its key finalized is done, and
    // this call returns it, acting no further.
    if let Some(done) = &context.admitted.done {
        // Its result is the credential's it went with: one a local secret or
        // environment variable presents now is shown to be that one first.
        if pins_its_credential(&admitted.instance) {
            let session = prepare(context, env, cwd, tools, crate::connections::Need::Fresh).map_err(|reason| {
                failed(
                    context,
                    format!(
                        "the credential the finalized attempt presented can't be read now: {reason}"
                    ),
                )
            })?;
            if !same_credential(
                done.pinned.credential.as_deref(),
                presented(context, &session, env, cwd).as_deref(),
            ) {
                return Err(failed(
                    context,
                    "runx can't show the credential presented now is the one the finalized attempt presented; its recorded result belongs to that one".to_owned(),
                ));
            }
        }
        if done.instance_binding != instance_binding.as_str() {
            return Err(failed(
                context,
                "the instance was confirmed again with another account or credential since the finalized attempt; its recorded result belongs to the original binding".to_owned(),
            ));
        }
        if done.implementation_digest != implementation_digest {
            return Err(failed(
                context,
                "the implementation changed since the finalized attempt; its recorded result belongs to the original implementation".to_owned(),
            ));
        }
        let readback = done
            .readback
            .clone()
            .ok_or_else(|| engine("the act its key finalized holds no answer in custody"))?;
        let produced = effects(context, &readback.result).map_err(unknown)?;
        return finish(
            context,
            readback,
            implementation_digest.as_deref(),
            produced,
            Some(done),
        );
    }
    // Taken further with nobody asked, only what custody holds of the act
    // settles it: an answer it read back, an acknowledgement to read back,
    // or no attempt at all, since custody records each before anything is
    // sent, so the act never reached its provider or its provider refused
    // it. A write its provider can find by key is read back by it, and only
    // what's found settles it. An append to runx's own store is sent again
    // under its key, which replays what landed. Anything else waits on its
    // retry, and nothing is sent.
    let finds_by_key = admitted.operation().finds_by_key();
    let settles = match (&context.admitted.custody, &context.admitted.pending) {
        (_, Some(pending)) => {
            pending.readback.is_some()
                || pending.acknowledgement.is_some()
                || finds_by_key
                || context.replays_by_key()
        }
        (Some(_), None) => true,
        (None, None) => false,
    };
    if context.reconciliation == Some(crate::effects::Reconciliation::Evidence) && !settles {
        return Err(unknown(
            "nothing custody holds of the act settles it, so it waits on its retry".to_owned(),
        ));
    }

    if let Some(pending) = &context.admitted.pending
        && (pending.authority_term_id != authority_term_id
            || pending.mandate_ref != admitted.mandate_ref)
    {
        return Err(unknown(
            "the authority or mandate changed since the unsettled attempt; reconcile it before resuming"
                .to_owned(),
        ));
    }

    if let Some(pending) = &context.admitted.pending {
        if pending.instance_binding != instance_binding.as_str() {
            return Err(unknown(
                "the instance was confirmed again with another account or credential since the unsettled attempt; reconcile it before resuming".to_owned(),
            ));
        }
        if pending.implementation_digest != implementation_digest {
            return Err(unknown(
                "the implementation changed since the unsettled attempt; reconcile it before resuming".to_owned(),
            ));
        }
    }

    // Everything that can fail before the provider is reached runs before
    // the attempt is recorded, so a refusal here uses nothing.
    let preflight = |reason: String| match context.mutation() {
        true => RuntimeError::ProviderEffectRejected {
            plan_digest: intent_digest.clone(),
            idempotency_key: provider_key.clone().unwrap_or_default(),
            provider_code: "preflight_failed".to_owned(),
            http_status: 0,
            reason,
            conflict: None,
        },
        false => failed(context, reason),
    };
    // A fixture's recorded process calls stand in for the step's tools, for
    // a browser session's account check and the call alike.
    let stand_in;
    let tools: &dyn Tools = match context.placements.process_calls.as_deref() {
        Some(calls) => {
            stand_in = crate::drivers::process::StandIn { calls };
            &stand_in
        }
        None => tools,
    };
    let session =
        prepare(context, env, cwd, tools, crate::connections::Need::Fresh).map_err(preflight)?;
    let credential = presented(context, &session, env, cwd);
    // An unsettled attempt is taken further only under the credential it
    // presented, which a local secret or environment variable shows by its
    // keyed fingerprint: two that can't be keyed are never the same.
    if let Some(pending) = &context.admitted.pending
        && pins_its_credential(&admitted.instance)
        && !same_credential(pending.pinned.credential.as_deref(), credential.as_deref())
    {
        return Err(unknown(
            "runx can't show the credential presented now is the one the unsettled attempt presented; reconcile it before resuming".to_owned(),
        ));
    }
    let read_identity = read_identity(
        &admitted.instance,
        implementation_digest.as_deref(),
        credential.as_deref(),
    );
    let tool = context.process_tool(env, cwd).map_err(preflight)?;
    if let Some(pending) = &context.admitted.pending {
        // Readback is provider evidence, not permission to settle under a
        // different implementation or authority than the attempted call.
        // An append to runx's own store settles by being sent again under
        // its key instead, which the store answers from what it holds now: a
        // file put back since the readback holds otherwise (store.md).
        if let Some(readback) = pending.readback.clone()
            && !context.replays_by_key()
        {
            let produced = effects(context, &readback.result).map_err(unknown)?;
            return finish(
                context,
                readback,
                implementation_digest.as_deref(),
                produced,
                None,
            );
        }
        if pending.acknowledgement.is_none() && !context.resend_safe() && !finds_by_key {
            return Err(unknown(
                "an earlier attempt has an unknown outcome and this operation cannot be resent safely; reconcile the provider result before resuming".to_owned(),
            ));
        }
    }
    // A write's claim is made last before its attempt, and only on a first
    // one: an attempt custody holds was claimed before it was recorded, and a
    // claim that landed before a crash replays under its key. A write to
    // runx's own store is sent again on recovery, so its claim is too: the
    // store holds the claim, or the file put back since doesn't and it's
    // written again.
    if (context.admitted.pending.is_none() || context.replays_by_key())
        && let Some(claim) = &context.claim
    {
        claim::make(claim, step_id, env, cwd, tools).map_err(|refusal| match refusal {
            // runx's refusal, not the provider's: the decision the write
            // carries out no longer stands, and nothing was sent.
            claim::Refusal::Moved(reason) => RuntimeError::AuthorityDenied {
                verb: admitted.operation().verb.authority_verb(),
                step_id: step_id.to_owned(),
                reason,
            },
            // The append may have landed: the write holds with its claim
            // standing, as any act in flight does, and nothing of it is sent.
            claim::Refusal::Unsettled(reason) => {
                unknown(format!("its claim's append hasn't settled: {reason}"))
            }
            claim::Refusal::Failed(reason) => preflight(reason),
        })?;
    }
    if let Some(custody) = &context.admitted.custody {
        record_attempt(
            custody,
            &Attempt {
                intent_digest: &intent_digest,
                authority_term_id,
                mandate_ref: admitted.mandate_ref.as_ref(),
                idempotency_key: provider_key.as_deref().unwrap_or_default(),
                instance_binding: instance_binding.as_str(),
                attempt: plan.number,
                approval: plan.approval.as_ref(),
                implementation_digest: implementation_digest.as_deref(),
                admitted_at: admitted.custody_head,
                sequence: admitted.custody_sequence,
                claim: context
                    .run_claim
                    .as_ref()
                    .map(|(claim, role)| (claim, *role)),
                pinned: Pinned {
                    use_key: admitted.use_key.clone(),
                    spend: admitted.spend.as_ref().map(|spending| Reserved {
                        run_id: spending.run_id.clone(),
                        spend_key: spending.spend_key.clone(),
                    }),
                    credential: credential.clone(),
                },
            },
            admitted,
            step_id,
        )?;
        // The attempt is durable and nothing is sent yet.
        #[cfg(feature = "crash-points")]
        crate::crash::at("after_attempt", step_id);
    }

    // An answer the connector cannot describe as it declares, its effect
    // included, is not trusted: the call holds for reconciliation.
    let mut sent = crate::work_counts::provider_call(|| {
        dispatch(
            context,
            session,
            env,
            Local {
                tools,
                tool: tool.as_deref(),
            },
            dispatched,
        )
    });
    // A connection's token the provider refused, under which nothing ran:
    // renewed once, and the call sent once more.
    if matches!(
        admitted.instance.authority,
        InstanceAuthority::Connection { .. }
    ) && matches!(&sent, Err(Failure::Rejected { code, release: true, .. }) if code == "unauthorized")
    {
        let renewed = prepare(context, env, cwd, tools, crate::connections::Need::Renewed)
            .map_err(preflight)?;
        sent = crate::work_counts::provider_call(|| {
            dispatch(
                context,
                renewed,
                env,
                Local {
                    tools,
                    tool: tool.as_deref(),
                },
                dispatched,
            )
        });
    }
    let outcome = sent.and_then(|readback| {
        readback
            .verify(&Expected {
                connector: admitted.connector.manifest.name.as_str(),
                operation: admitted.operation.as_str(),
                target: &admitted.target,
                mutation: context.mutation(),
                idempotency_key: provider_key.as_deref(),
            })
            .map_err(|unconfirmed| unconfirmed.failure(Failure::Unknown))?;
        let produced = effects(context, &readback.result).map_err(Failure::Unknown)?;
        Ok((readback, produced))
    });
    match outcome {
        Ok((readback, produced)) => {
            if let Some(custody) = &context.admitted.custody {
                custody.read_back(readback.clone()).map_err(|error| {
                    RuntimeError::effect_state("recording the readback", error.to_string())
                })?;
            }
            // The readback is durable and the act isn't finalized yet.
            #[cfg(feature = "crash-points")]
            crate::crash::at("after_readback", step_id);
            finish(
                context,
                readback,
                implementation_digest.as_deref(),
                produced,
                None,
            )
            .map(|outcome| OperationOutcome {
                read_identity,
                ..outcome
            })
        }
        Err(Failure::Rejected {
            status,
            code,
            reason,
            release,
            conflict,
        }) => {
            if let Some(custody) = &context.admitted.custody {
                if context.admitted.pending.is_some() {
                    let held =
                        "a prior attempt may have executed; a later refusal cannot settle it";
                    custody.unknown(held.to_owned()).map_err(|error| {
                        RuntimeError::effect_state("holding the earlier attempt", error.to_string())
                    })?;
                    return Err(unknown(held.to_owned()));
                }
                // A definitive rejection proved nothing billable when the
                // provider shows no execution, or when the operation is
                // billed only on success.
                let spend = admitted
                    .spend
                    .as_ref()
                    .map(|spending| {
                        if release || spending.charge.on_success {
                            spend::release(custody.store(), &spending.run_id, &spending.spend_key)
                        } else {
                            spend::settle(custody.store(), &spending.run_id, &spending.spend_key)
                        }
                    })
                    .transpose()
                    .map_err(|error| {
                        RuntimeError::effect_state("recording the rejection", error.to_string())
                    })?
                    .flatten();
                custody
                    .rejected(code.clone(), &admitted.usage_covers, release, spend)
                    .map_err(|error| {
                        RuntimeError::effect_state("recording the rejection", error.to_string())
                    })?;
                // Custody holds the provider's refusal, and the run doesn't yet.
                #[cfg(feature = "crash-points")]
                crate::crash::at("after_rejection", step_id);
                if context.call.confirms.is_some() {
                    return Err(read_failure(context, step_id, reason));
                }
                return Err(RuntimeError::ProviderEffectRejected {
                    plan_digest: intent_digest,
                    idempotency_key: provider_key.unwrap_or_default(),
                    provider_code: code,
                    http_status: status,
                    reason,
                    conflict: conflict.map(Box::new),
                });
            }
            Err(read_failure(context, step_id, reason))
        }
        // The provider has what it states, so the attempt settles, keeping
        // what it may have used or charged, even when it recovers an earlier
        // one, and no retry is offered.
        Err(Failure::Contradicted(contradiction)) => {
            if let Some(custody) = &context.admitted.custody {
                let spend = admitted
                    .spend
                    .as_ref()
                    .map(|spending| {
                        spend::settle(custody.store(), &spending.run_id, &spending.spend_key)
                    })
                    .transpose()
                    .map_err(|error| {
                        RuntimeError::effect_state("recording the contradiction", error.to_string())
                    })?
                    .flatten();
                custody
                    .rejected(
                        CONTRADICTED.to_owned(),
                        &admitted.usage_covers,
                        false,
                        spend,
                    )
                    .map_err(|error| {
                        RuntimeError::effect_state("recording the contradiction", error.to_string())
                    })?;
            }
            Err(RuntimeError::ProviderEffectContradicted {
                plan_digest: intent_digest,
                idempotency_key: provider_key.unwrap_or_default(),
                contradiction,
            })
        }
        Err(Failure::Unknown(reason) | Failure::ReadbackPending(reason))
            if context.admitted.custody.is_some() =>
        {
            if let Some(custody) = &context.admitted.custody {
                custody.unknown(reason.clone()).map_err(|error| {
                    RuntimeError::effect_state("recording the unknown outcome", error.to_string())
                })?;
            }
            Err(if context.call.confirms.is_some() {
                read_failure(context, step_id, reason)
            } else {
                unknown(reason)
            })
        }
        Err(Failure::Unknown(reason) | Failure::ReadbackPending(reason)) => {
            Err(read_failure(context, step_id, reason))
        }
    }
}

/// Session material resolved before anything is sent.
enum Session {
    Hosted(hosted::HostedSession),
    Local(Option<credentials::CredentialSecret>),
    /// The runx account the runtime is signed in as, for an implementation
    /// that writes that account's own storage.
    Account(hosted::HostedSession),
}

fn prepare(
    context: &OperationAdmission,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    tools: &dyn Tools,
    need: crate::connections::Need,
) -> Result<Session, String> {
    let admitted = &context.admitted;
    let instance = &admitted.instance;
    match instance.placement {
        Placement::Hosted => {
            let session = context.placements.hosted.session(env, cwd)?;
            if session.principal_uri != instance.principal_uri.as_str() {
                return Err(
                    "the authenticated principal is not the instance's principal".to_owned(),
                );
            }
            Ok(Session::Hosted(session))
        }
        Placement::Local => match &instance.authority {
            InstanceAuthority::Secret { .. } => {
                credentials::from_secret(env, cwd, &admitted.connector, instance)
                    .map(|secret| Session::Local(Some(secret)))
            }
            InstanceAuthority::Environment {
                credential,
                variable,
                ..
            } => credentials::from_environment(env, &admitted.connector, credential, variable)
                .map(|secret| Session::Local(Some(secret))),
            InstanceAuthority::Session {
                session: runx_contracts::connector::SessionKind::Command,
                ..
            } => signed_in(context, env, cwd).map(|secret| Session::Local(Some(secret))),
            // A connection's token, refreshed first when it has less than a
            // minute left, or renewed when the provider refused the last.
            InstanceAuthority::Connection { .. } => {
                let transport = context
                    .placements
                    .declared_hosts(env)
                    .map_err(Failure::reason)?;
                credentials::from_connection(
                    env,
                    cwd,
                    &admitted.connector,
                    instance,
                    need,
                    transport.as_ref(),
                )
                .map(|secret| Session::Local(Some(secret)))
            }
            InstanceAuthority::Session {
                session: runx_contracts::connector::SessionKind::ManagedCommand,
                ..
            } => {
                let managed =
                    super::session::ManagedCommandSession::of(&admitted.connector.manifest)
                        .ok_or("the connector no longer declares its managed-command session")?;
                let principal = managed.principal(env, cwd)?;
                if principal.principal_uri(admitted.connector.manifest.name.as_str())
                    != instance.principal_uri.as_str()
                {
                    return Err("the CLI is signed in as another account; confirm the connector session again".to_owned());
                }
                Ok(Session::Local(None))
            }
            InstanceAuthority::Session {
                session: runx_contracts::connector::SessionKind::HostBrowser,
                ..
            } => {
                super::session::browser::verify(
                    &admitted.connector,
                    instance,
                    env,
                    cwd,
                    tools,
                    Some(&context.browser_workflow()),
                )?;
                Ok(Session::Local(None))
            }
            _ => match admitted.operation().implementation {
                Some(Implementation::Artifact(_)) => context
                    .placements
                    .hosted
                    .session(env, cwd)
                    .map(Session::Account),
                _ => Ok(Session::Local(None)),
            },
        },
    }
}

/// The command session's token, read now and still held by the principal
/// the instance pinned, as the credential it stands in for.
fn signed_in(
    context: &OperationAdmission,
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<credentials::CredentialSecret, String> {
    let manifest = &context.admitted.connector.manifest;
    let instance = &context.admitted.instance;
    let session = super::session::CommandSession::of(manifest)
        .ok_or("the connector no longer declares a command session")?;
    let token = session.token(env, cwd)?;
    let digest = runx_contracts::sha256_prefixed(token.as_bytes());
    let cached = context
        .placements
        .principals
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&digest)
        .cloned();
    let (principal_uri, login) = match cached {
        Some(principal_uri) => (principal_uri, None),
        None => {
            let transport = context
                .placements
                .declared_hosts(env)
                .map_err(Failure::reason)?;
            let principal = session.principal(&token, transport.as_ref())?;
            let principal_uri = principal.principal_uri(manifest.name.as_str());
            context
                .placements
                .principals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(digest, principal_uri.clone());
            (principal_uri, Some(principal.login))
        }
    };
    if principal_uri != instance.principal_uri.as_str() {
        return Err(format!(
            "{} is signed in as {}, not the account instance {} is pinned to; confirm it again with `runx connector use {} --session`",
            manifest.name,
            login.as_deref().unwrap_or("another account"),
            instance.instance_id,
            context.admitted.connector.name
        ));
    }
    let field = manifest
        .auth
        .credentials
        .get(session.credential)
        .and_then(|declaration| declaration.fields.first())
        .ok_or("the session's credential is no longer declared")?;
    Ok(credentials::CredentialSecret::new(
        session.credential.clone(),
        BTreeMap::from([(field.name.as_str().to_owned(), token)]),
    ))
}

/// What a local process implementation runs with: the step's method and the
/// installed copy of the connector's tool.
struct Local<'a> {
    tools: &'a dyn Tools,
    tool: Option<&'a Path>,
}

fn dispatch(
    context: &OperationAdmission,
    session: Session,
    env: &BTreeMap<String, String>,
    local: Local<'_>,
    dispatched: &mut Option<Dispatched>,
) -> Result<Readback, Failure> {
    let admitted = &context.admitted;
    let operation = admitted.operation();
    let provider_key = context.provider_key();
    let (hosted, secret, account) = match session {
        Session::Hosted(session) => (Some(session), None, None),
        Session::Local(secret) => (None, secret, None),
        Session::Account(session) => (None, None, Some(session)),
    };
    let implementation = match (&hosted, admitted.connector.manifest.hosted_http(operation)) {
        (Some(session), None) => {
            *dispatched = Some(Dispatched::of(context));
            return private_driver(context, session, provider_key);
        }
        _ => operation
            .implementation
            .as_ref()
            .ok_or_else(|| Failure::Rejected {
                status: 0,
                code: "operation_unsupported".to_owned(),
                reason: "the local placement does not implement this operation".to_owned(),
                release: true,
                conflict: None,
            })?,
    };
    let arguments = JsonValue::Object(context.call.inputs.clone());
    let call = AdmittedCall {
        clock: admitted.clock(),
        connector: admitted.connector.manifest.name.as_str(),
        operation: admitted.operation.as_str(),
        implementation: implementation.kind(),
        target: &admitted.target,
        arguments: &arguments,
        parameters: &admitted.instance.parameters,
        idempotency_key: provider_key.as_deref(),
        credential: secret.as_ref(),
        session_principal: matches!(
            admitted.instance.authority,
            InstanceAuthority::Session {
                session: runx_contracts::connector::SessionKind::ManagedCommand,
                ..
            }
        )
        .then_some(admitted.instance.principal_uri.as_str()),
        connected_at: match &admitted.instance.authority {
            InstanceAuthority::Connection { connected_at, .. } => Some(connected_at.as_str()),
            _ => None,
        },
        env,
        held: match &operation.lease {
            Some(runx_contracts::connector::OperationLease::Take(take)) => take
                .fields
                .values()
                .filter_map(|binding| binding.response_reference())
                .filter_map(|reference| reference.strip_prefix("write."))
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        },
        writer: context.caller.as_ref(),
        withheld: &context.shape.ephemeral,
        access: operation.access(),
        _sealed: Sealed,
    };
    // runx's own store's answer is read again by sending the append under
    // its key, never taken from what the attempt recorded of it.
    let acknowledged = context
        .admitted
        .pending
        .as_ref()
        .filter(|_| !context.replays_by_key())
        .and_then(|pending| pending.acknowledgement.clone());
    let unacknowledged = context.admitted.pending.is_some() && acknowledged.is_none();
    let recovery = confirm::Recovery {
        acknowledged,
        unacknowledged,
        // With nobody asked, an attempt that may have landed is never sent
        // again: only what's found under its key settles it, which a resend
        // to runx's own store finds.
        resend_safe: context.resend_safe()
            && (context.replays_by_key()
                || !(unacknowledged
                    && context.reconciliation == Some(crate::effects::Reconciliation::Evidence))),
        finds_by_key: operation.finds_by_key(),
        untaken: context.admitted.untaken,
        may_charge: operation.is_metered(),
    };
    let mut record = |acknowledgement: &Acknowledgement| {
        // The provider answered and nothing of its answer is recorded yet.
        #[cfg(feature = "crash-points")]
        crate::crash::at_act("before_acknowledgement");
        let recorded = match &context.admitted.custody {
            Some(custody) => custody
                .acknowledged(acknowledgement.clone())
                .map_err(|error| error.to_string()),
            None => Ok(()),
        };
        // The answer is recorded, and it isn't read back yet.
        #[cfg(feature = "crash-points")]
        if recorded.is_ok() {
            crate::crash::at_act("after_acknowledgement");
        }
        recorded
    };
    let outcome = match implementation {
        Implementation::Http(spec) => {
            let (direct, gateway, implementation_digest, connector_binding);
            let egress = match &hosted {
                Some(session) => {
                    implementation_digest = context.implementation_digest().ok_or_else(|| {
                        rejected(
                            "operation_unsupported",
                            "the declared requests have no digest".to_owned(),
                        )
                    })?;
                    connector_binding = admitted.connector.binding();
                    gateway = hosted::Gateway {
                        connector_binding: &connector_binding,
                        session,
                        authority: provider_authority(admitted)?,
                        operation: admitted.operation.as_str(),
                        operation_digest: admitted.intent().operation_digest.as_str(),
                        implementation_digest: &implementation_digest,
                        input: &context.call.inputs,
                        idempotency_key: provider_key.as_deref(),
                    };
                    Egress::Connect(&gateway)
                }
                None => {
                    direct = context.placements.declared_hosts(env)?;
                    Egress::Direct(direct.as_ref())
                }
            };
            let matches = |readback: &runx_contracts::connector::HttpReadback| {
                let mut matches = readback.matches.clone();
                matches.extend(crate::drivers::http::status_match(readback));
                matches
            };
            let checks = Checks {
                preconditions: spec.preconditions.iter().map(matches).collect(),
                readbacks: match call.mutation() {
                    true => spec.readbacks.iter().map(matches).collect(),
                    false => Vec::new(),
                },
            };
            let driver = crate::drivers::http::Http::new(egress, &call, spec);
            *dispatched = Some(Dispatched::of(context));
            confirm::run(&driver, &call, &checks, recovery, &mut record)
        }
        Implementation::Web(_) => {
            // The URL comes from the call, so the transport never
            // reaches a private network, whatever the operator allows
            // for declared hosts.
            let live;
            let transport: &dyn RuntimeHttpTransport = match context.placements.http.as_ref() {
                Some(transport) => transport.as_ref(),
                None => {
                    live = ReqwestHttpTransport::new().map_err(|error| Failure::Rejected {
                        status: 0,
                        code: "transport_unavailable".to_owned(),
                        reason: error.to_string(),
                        release: true,
                        conflict: None,
                    })?;
                    &live
                }
            };
            let driver = crate::drivers::web::Web {
                transport,
                call: &call,
            };
            *dispatched = Some(Dispatched::of(context));
            confirm::run(&driver, &call, &Checks::default(), recovery, &mut record)
        }
        Implementation::Mcp(spec) => mcp(context, &call, spec, recovery, &mut record, dispatched),
        Implementation::Control(spec) => {
            let host = context.placements.control.as_ref().ok_or_else(|| {
                rejected(
                    "control_unavailable",
                    "no host lends this run its commands: runx gives them where it runs a workspace's runs"
                        .to_owned(),
                )
            })?;
            let driver = crate::drivers::control::Control {
                host: host.as_ref(),
                call: &call,
                spec,
                run: &context.lanes.run_id,
            };
            *dispatched = Some(Dispatched::of(context));
            confirm::run(&driver, &call, &Checks::default(), recovery, &mut record)
        }
        Implementation::Store(_) => {
            let checks = Checks {
                preconditions: Vec::new(),
                readbacks: match call.mutation() {
                    true => vec![crate::drivers::store::readback_matches()],
                    false => Vec::new(),
                },
            };
            let driver = crate::drivers::store::Store { call: &call };
            *dispatched = Some(Dispatched::of(context));
            confirm::run(&driver, &call, &checks, recovery, &mut record)
        }
        Implementation::Artifact(_) => {
            let session = account.as_ref().ok_or_else(|| {
                rejected(
                    "account_unavailable",
                    "an artifact is stored for the runx account the runtime is signed in as"
                        .to_owned(),
                )
            })?;
            let checks = Checks {
                preconditions: Vec::new(),
                readbacks: match call.mutation() {
                    true => vec![crate::drivers::artifact::readback_matches()],
                    false => Vec::new(),
                },
            };
            let driver = crate::drivers::artifact::Artifact {
                session,
                call: &call,
            };
            *dispatched = Some(Dispatched::of(context));
            confirm::run(&driver, &call, &checks, recovery, &mut record)
        }
        Implementation::Process(spec) => {
            let delivery = process_delivery(context, call.credential)?;
            let checks = Checks {
                preconditions: Vec::new(),
                readbacks: match (call.mutation(), &spec.readback) {
                    (true, Some(readback)) => vec![readback.matches.as_slice().to_vec()],
                    _ => Vec::new(),
                },
            };
            let tool = local.tool.ok_or_else(|| {
                rejected(
                    "tool_unavailable",
                    "the connector's tool was not installed".to_owned(),
                )
            })?;
            let host_browser = matches!(
                &admitted.instance.authority,
                InstanceAuthority::Session {
                    session: runx_contracts::connector::SessionKind::HostBrowser,
                    ..
                }
            );
            let workflow = host_browser.then(|| context.browser_workflow());
            let driver = crate::drivers::process::Process {
                result_from: spec.result_from,
                session_account: admitted
                    .instance
                    .account_id
                    .as_ref()
                    .filter(|_| host_browser)
                    .map(|value| value.as_str()),
                session_workflow: workflow.as_ref(),
                tools: local.tools,
                tool: spec.tool.as_str(),
                manifest: tool,
                call: &call,
                delivery: &delivery,
            };
            confirm::run(&driver, &call, &checks, recovery, &mut record)
        }
    };
    outcome.map_err(|failure| match &secret {
        Some(secret) => match failure {
            Failure::Rejected {
                status,
                code,
                reason,
                release,
                conflict,
            } => Failure::Rejected {
                status,
                code,
                reason: secret.scrub_text(reason),
                release,
                conflict: conflict.map(|conflict| conflict.scrub(secret)),
            },
            Failure::Unknown(reason) => Failure::Unknown(secret.scrub_text(reason)),
            Failure::ReadbackPending(reason) => Failure::ReadbackPending(secret.scrub_text(reason)),
            Failure::Contradicted(contradiction) => {
                Failure::Contradicted(contradiction.scrub(secret))
            }
        },
        None => failure,
    })
}

/// Whose credential runx Connect presents to the call's declared requests:
/// the instance's grant, or what a purchase holds on the call's resource.
fn provider_authority(
    admitted: &Admitted,
) -> Result<crate::provider_operations::ProviderAuthority<'_>, Failure> {
    use crate::provider_operations::ProviderAuthority;
    match &admitted.instance.authority {
        InstanceAuthority::Held { credential, target } => Ok(ProviderAuthority::Held {
            credential: credential.as_str(),
            target: target.as_str(),
        }),
        _ => hosted_grant(admitted).map(ProviderAuthority::Grant),
    }
}

/// The grant a hosted instance holds.
fn hosted_grant(admitted: &Admitted) -> Result<&str, Failure> {
    match &admitted.instance.authority {
        InstanceAuthority::HostedGrant { grant_id } => Ok(grant_id.as_str()),
        _ => Err(rejected(
            "binding_unavailable",
            "a hosted instance must hold a grant".to_owned(),
        )),
    }
}

/// A hosted operation without declared requests, run by Connect's private
/// driver: the kernel sends the admitted call and records what it answers.
fn private_driver(
    context: &OperationAdmission,
    session: &hosted::HostedSession,
    provider_key: Option<String>,
) -> Result<Readback, Failure> {
    let admitted = &context.admitted;
    let operation = admitted.operation();
    let mut input = context.call.inputs.clone();
    if let Some(key) = provider_key {
        input.insert("idempotency_key".to_owned(), JsonValue::String(key));
    }
    HostedClient::call(
        session,
        &ProviderOperationRequest {
            connector_binding: admitted.connector.binding(),
            grant_id: hosted_grant(admitted)?.to_owned(),
            operation: admitted.operation.as_str().to_owned(),
            operation_digest: admitted.intent().operation_digest.as_str().to_owned(),
            target: admitted.target.clone(),
            scopes: operation
                .scopes
                .iter()
                .map(|scope| scope.as_str().to_owned())
                .collect(),
            input,
            access: operation.access(),
        },
    )
}

/// The credential an MCP server the runtime starts receives, as its receipt
/// records the delivery: the instance's declared credential, never the
/// secret. None for any other implementation, an instance that delivers no
/// credential, or a hosted operation.
#[cfg(feature = "mcp")]
fn stdio_server_delivery(
    context: &OperationAdmission,
) -> Option<crate::credentials::CredentialDeliveryObservation> {
    let admitted = &context.admitted;
    let instance = &admitted.instance;
    let manifest = &admitted.connector.manifest;
    let stdio = matches!(
        admitted.operation().implementation.as_ref()?,
        Implementation::Mcp(_)
    ) && matches!(
        manifest
            .placements
            .local
            .as_ref()
            .and_then(|local| local.mcp_server.as_ref()),
        Some(runx_contracts::connector::McpServer::Stdio { .. })
    );
    if !stdio || instance.placement != Placement::Local {
        return None;
    }
    let declaration = super::instances::delivered_credential(manifest, &instance.authority)
        .and_then(|credential| manifest.auth.credentials.get(credential))?;
    Some(crate::credentials::build_local_provision_observation(
        manifest.name.as_str(),
        declaration.kind.as_str(),
        instance.instance_id.as_str(),
    ))
}

/// The credential a process tool receives: the instance's, in the variable
/// its declaration names, redacted from everything the tool prints.
fn process_delivery(
    context: &OperationAdmission,
    secret: Option<&credentials::CredentialSecret>,
) -> Result<crate::credentials::CredentialDelivery, Failure> {
    let Some(secret) = secret else {
        return Ok(crate::credentials::CredentialDelivery::none());
    };
    let manifest = &context.admitted.connector.manifest;
    let instance = &context.admitted.instance;
    let declaration = super::instances::delivered_credential(manifest, &instance.authority)
        .and_then(|credential| manifest.auth.credentials.get(credential))
        .ok_or_else(|| {
            rejected(
                "binding_unavailable",
                "the instance delivers no declared credential".to_owned(),
            )
        })?;
    let value = match (declaration.fields.as_slice(), secret.fields.len()) {
        ([field], 1) => secret.field(field.name.as_str()).ok().map(str::to_owned),
        _ => serde_json::to_string(
            &secret
                .fields
                .iter()
                .map(|(name, value)| (name.as_str(), value.expose()))
                .collect::<BTreeMap<_, _>>(),
        )
        .ok(),
    }
    .ok_or_else(|| {
        rejected(
            "binding_unavailable",
            "the credential is incomplete".to_owned(),
        )
    })?;
    let variable = declaration.env().ok_or_else(|| {
        rejected(
            "binding_unavailable",
            "a purchase credential is presented only by runx Connect".to_owned(),
        )
    })?;
    crate::credentials::CredentialDelivery::process_env(
        manifest.name.as_str(),
        declaration.kind.as_str(),
        variable.as_str(),
        instance.instance_id.as_str(),
        value,
    )
    .map_err(|error| rejected("binding_unavailable", error.to_string()))
}

/// A tool call on the connector's MCP server, with every tool it touches
/// served exactly as the manifest pins it before anything is sent.
#[cfg(feature = "mcp")]
fn mcp(
    context: &OperationAdmission,
    call: &AdmittedCall<'_>,
    spec: &runx_contracts::connector::McpImplementation,
    recovery: confirm::Recovery,
    record: &mut dyn FnMut(&Acknowledgement) -> Result<(), String>,
    dispatched: &mut Option<Dispatched>,
) -> Result<Readback, Failure> {
    let unsupported = |reason: &str| Failure::Rejected {
        status: 0,
        code: "operation_unsupported".to_owned(),
        reason: reason.to_owned(),
        release: true,
        conflict: None,
    };
    let Some(server) = context
        .admitted
        .connector
        .manifest
        .placements
        .local
        .as_ref()
        .and_then(|local| local.mcp_server.as_ref())
    else {
        return Err(unsupported("the connector declares no MCP server"));
    };
    let acknowledged = context.admitted.operation().finality() == "acknowledged";
    if call.mutation() && spec.readback.is_none() && !acknowledged {
        return Err(unsupported("the write declares no readback"));
    }
    let session = match server {
        runx_contracts::connector::McpServer::StreamableHttp { url, auth, headers } => {
            if context.placements.http.is_some() && !context.placements.mcp.stands_in() {
                return Err(unsupported("an injected transport reaches no MCP server"));
            }
            let headers = mcp_headers(call, headers)?;
            let credential = if !auth.is_empty() {
                let secret = call.credential.ok_or_else(|| {
                    rejected(
                        "binding_unavailable",
                        "the MCP server authenticates but the instance delivered no credential"
                            .to_owned(),
                    )
                })?;
                let presentation = auth.get(&secret.name).ok_or_else(|| {
                    unsupported("the MCP server does not present the instance's credential")
                })?;
                if matches!(
                    presentation,
                    runx_contracts::connector::HttpAuth::Oauth1
                        | runx_contracts::connector::HttpAuth::Oauth2ClientCredentials { .. }
                        | runx_contracts::connector::HttpAuth::Url { .. }
                        | runx_contracts::connector::HttpAuth::Body { .. }
                ) {
                    return Err(unsupported(
                        "an MCP session presents its credential as a header",
                    ));
                }
                let url = url::Url::parse(url.as_str())
                    .map_err(|_| unsupported("the MCP server URL is invalid"))?;
                let header = crate::drivers::http::auth::credential_header(
                    presentation,
                    secret,
                    crate::http::HttpMethod::Post,
                    &url,
                )
                .map_err(|reason| rejected("binding_unavailable", reason))?;
                let Some(header) = header else {
                    return Err(unsupported(
                        "an MCP session presents its credential as a header",
                    ));
                };
                if headers
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case(&header.name))
                {
                    return Err(unsupported(
                        "an MCP header overrides credential presentation",
                    ));
                }
                Some(header)
            } else {
                None
            };
            let transport = ReqwestHttpTransport::for_provider_operation(
                crate::hosted_private_network_allowed(false, call.env),
            )
            .and_then(|transport| transport.with_operator_response_limit(call.env))
            .map_err(|error| rejected("transport_unavailable", error.to_string()))?;
            *dispatched = Some(Dispatched::of(context));
            context
                .placements
                .mcp
                .open(&transport, url.as_str(), credential.as_ref(), &headers)
        }
        runx_contracts::connector::McpServer::Stdio { command, args } => {
            let server = stdio_server(context, call, command.as_str(), args)?;
            let opened = context.placements.mcp.open_stdio(&server, None);
            // A server the runtime started received the instance's credential,
            // whether or not its session then opened; a stand-in received none.
            let started = match &opened {
                Ok(session) => session.runs_process(),
                Err(failure) => failure.started,
            };
            *dispatched = Some(Dispatched {
                credential: started.then(|| stdio_server_delivery(context)).flatten(),
                ..Dispatched::of(context)
            });
            opened.map_err(|failure| failure.reason)
        }
    }
    .map_err(|reason| rejected("mcp_unavailable", reason))?;
    let served = session
        .served()
        .map_err(|reason| rejected("mcp_unavailable", reason))?;
    if let Some(served) = &served {
        pinned(served, spec.tool.as_str(), &spec.tool_digest)?;
        if let Some(readback) = &spec.readback {
            pinned(served, readback.tool.as_str(), &readback.tool_digest)?;
        }
    }
    let checks = Checks {
        preconditions: Vec::new(),
        readbacks: match (call.mutation(), &spec.readback) {
            (true, Some(readback)) => vec![readback.matches.clone()],
            _ => Vec::new(),
        },
    };
    let driver = crate::drivers::mcp::Mcp {
        session: &session,
        call,
        spec,
    };
    confirm::run(&driver, call, &checks, recovery, record)
}

/// The session headers the call renders: each from its template, omitted
/// when its argument is absent, and only as a single-line string.
#[cfg(feature = "mcp")]
fn mcp_headers(
    call: &AdmittedCall<'_>,
    headers: &BTreeMap<String, runx_contracts::connector::Template>,
) -> Result<BTreeMap<String, String>, Failure> {
    let inputs = runx_contracts::connector::TemplateInputs {
        arguments: Some(call.arguments),
        parameters: Some(call.parameters),
        ..runx_contracts::connector::TemplateInputs::default()
    };
    let mut rendered = BTreeMap::new();
    for (name, template) in headers {
        let value = match template.render(&inputs) {
            Ok(value) => value,
            Err(runx_contracts::connector::TemplateError::Unavailable {
                binding: "$argument",
                ..
            }) => continue,
            Err(error) => return Err(rejected("invalid_request", error.to_string())),
        };
        match value {
            JsonValue::String(value) if !value.chars().any(char::is_control) => {
                rendered.insert(name.clone(), value);
            }
            _ => {
                return Err(rejected(
                    "invalid_request",
                    format!("MCP header {name} must render a single-line string"),
                ));
            }
        }
    }
    Ok(rendered)
}

/// The stdio server as the runtime starts it: the base child environment
/// and the instance's credential in the variable its declaration names, in
/// the run's workspace.
#[cfg(feature = "mcp")]
fn stdio_server(
    context: &OperationAdmission,
    call: &AdmittedCall<'_>,
    command: &str,
    args: &[runx_contracts::schema::NonEmptyString],
) -> Result<crate::drivers::mcp::StdioServer, Failure> {
    let unavailable = |reason: String| rejected("mcp_unavailable", reason);
    crate::execution_environment::admit_host_process(
        call.env,
        &format!("stdio MCP server {command}"),
    )
    .map_err(|error| unavailable(error.to_string()))?;
    let delivery = process_delivery(context, call.credential)?;
    let mut env = crate::process_invocation::process_base_environment(call.env)
        .map_err(|error| unavailable(error.to_string()))?;
    delivery
        .ensure_environment_disjoint(&env)
        .map_err(|error| unavailable(error.to_string()))?;
    env.extend(
        delivery
            .secret_env()
            .iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    Ok(crate::drivers::mcp::StdioServer {
        command: command.to_owned(),
        args: args.iter().map(|arg| arg.as_str().to_owned()).collect(),
        cwd: crate::process_invocation::process_workspace(call.env)
            .map_err(|error| unavailable(error.to_string()))?,
        env,
        response_limit: crate::settings::Size::HttpResponse
            .bytes(call.env)
            .map_err(|error| unavailable(error.to_string()))?,
    })
}

#[cfg(not(feature = "mcp"))]
fn mcp(
    _context: &OperationAdmission,
    _call: &AdmittedCall<'_>,
    _spec: &runx_contracts::connector::McpImplementation,
    _recovery: confirm::Recovery,
    _record: &mut dyn FnMut(&Acknowledgement) -> Result<(), String>,
    _dispatched: &mut Option<Dispatched>,
) -> Result<Readback, Failure> {
    Err(rejected(
        "operation_unsupported",
        "this build has no MCP client".to_owned(),
    ))
}

/// The tool is served exactly as the manifest pins it.
#[cfg(feature = "mcp")]
fn pinned(
    served: &BTreeMap<String, runx_contracts::connector::Digest>,
    tool: &str,
    pin: &runx_contracts::connector::Digest,
) -> Result<(), Failure> {
    match served.get(tool) {
        Some(digest) if digest == pin => Ok(()),
        Some(_) => Err(rejected(
            "tool_changed",
            format!(
                "the server serves tool {tool} with another definition than the connector pins; confirm it with `runx connector import-mcp`"
            ),
        )),
        None => Err(rejected(
            "tool_unavailable",
            format!("the server does not serve tool {tool}"),
        )),
    }
}

fn rejected(code: &str, reason: String) -> Failure {
    Failure::Rejected {
        status: 0,
        code: code.to_owned(),
        reason,
        release: true,
        conflict: None,
    }
}

/// What a write produced, as its operation declares.
fn effects(context: &OperationAdmission, result: &JsonValue) -> Result<Vec<Reference>, String> {
    let manifest = &context.admitted.connector.manifest;
    let Some(effect) = &context.admitted.operation().effect else {
        return Ok(Vec::new());
    };
    render_effects(
        manifest,
        effect,
        context.admitted.operation().repeated_write(),
        &runx_contracts::connector::TemplateInputs {
            arguments: Some(&JsonValue::Object(context.call.inputs.clone())),
            parameters: Some(&context.admitted.instance.parameters),
            result: Some(result),
            ..runx_contracts::connector::TemplateInputs::default()
        },
    )
}

/// One reference per rendered locator, of the effect's kind, each matching
/// the connector's own pattern for that kind when it declares references.
fn render_effects(
    manifest: &runx_contracts::connector::ConnectorManifest,
    effect: &runx_contracts::connector::OperationEffect,
    repeated_write: bool,
    inputs: &runx_contracts::connector::TemplateInputs<'_>,
) -> Result<Vec<Reference>, String> {
    let elements = match &effect.each {
        None => vec![None],
        Some(each) => match each
            .render(inputs)
            .map_err(|error| format!("the effect's result array cannot be read: {error}"))?
        {
            JsonValue::Array(items) if repeated_write => {
                applied(items)?.into_iter().map(Some).collect()
            }
            JsonValue::Array(items) => items.into_iter().map(Some).collect(),
            _ => return Err("the effect repeats over a result that is not an array".to_owned()),
        },
    };
    let patterns = manifest
        .references
        .iter()
        .filter(|reference| reference.kind == effect.kind)
        .map(|reference| runx_parser::whole_match(reference.locator.as_str()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("the connector's reference pattern is invalid: {error}"))?;
    elements
        .iter()
        .map(|item| {
            let locator = effect
                .locator
                .render_string(&runx_contracts::connector::TemplateInputs {
                    item: item.as_ref(),
                    ..*inputs
                })
                .map_err(|error| format!("the effect locator cannot be rendered: {error}"))?;
            // A locator names something; an empty one names nothing.
            if locator.trim().is_empty() {
                return Err("the effect locator rendered empty".to_owned());
            }
            if !patterns.is_empty() && !patterns.iter().any(|pattern| pattern.is_match(&locator)) {
                return Err(format!(
                    "the effect locator {locator:?} is not a {} {} declares",
                    ReferenceType::from(effect.kind).as_str(),
                    manifest.name
                ));
            }
            Ok(Reference {
                provider: Some(manifest.name.as_str().to_owned().into()),
                ..Reference::with_uri(effect.kind.into(), locator)
            })
        })
        .collect()
}

/// The provider's answer for each item a repeated write applied: an item
/// refused or never sent produced nothing.
fn applied(outcomes: Vec<JsonValue>) -> Result<Vec<JsonValue>, String> {
    outcomes
        .into_iter()
        .filter_map(|outcome| {
            let JsonValue::Object(mut outcome) = outcome else {
                return Some(Err("a repeated write's outcome is not a record".to_owned()));
            };
            match outcome.get("status").and_then(JsonValue::as_str) {
                Some("applied") => Some(
                    outcome
                        .shift_remove("acknowledgement")
                        .ok_or_else(|| "an applied item carries no answer".to_owned()),
                ),
                Some(_) => None,
                None => Some(Err("a repeated write's outcome has no status".to_owned())),
            }
        })
        .collect()
}

/// Record the call's attempt, reserving what it spends against the run's
/// limit in the same commit. When another call of the run spent first, the
/// limit is checked again against the ledger as it now stands.
fn record_attempt(
    custody: &EffectCustody,
    attempt: &Attempt<'_>,
    admitted: &Admitted,
    step_id: &str,
) -> Result<(), RuntimeError> {
    let recording = |error: CustodyError| {
        RuntimeError::effect_state("recording the attempt", error.to_string())
    };
    let Some(spending) = &admitted.spend else {
        return custody
            .attempt(attempt, &admitted.usage_covers, None)
            .map_err(recording);
    };
    // A try that loses saw another call of the run spend first: try until
    // this one lands.
    loop {
        let cover = match spend::cover(
            custody.store(),
            &spending.run_id,
            spending.limit,
            &spending.spend_key,
            attempt.intent_digest,
            spending.charge.usd_micro,
        ) {
            Ok(cover) => cover,
            Err(error @ spend::SpendError::Exceeded { .. }) => {
                return Err(RuntimeError::CostLimitExceeded {
                    step_id: step_id.to_owned(),
                    reason: error.to_string(),
                });
            }
            Err(error) => return Err(recording(error.into())),
        };
        match custody.attempt(attempt, &admitted.usage_covers, Some(&cover)) {
            Err(CustodyError::Store(error)) if spend::moved(&error) => {}
            recorded => return recorded.map_err(recording),
        }
    }
}

/// The call's outcome from what its provider answered. An act its key had
/// already `done` says so, with the receipt that sealed it and the plan it
/// was done with.
fn finish(
    context: &OperationAdmission,
    readback: Readback,
    implementation_digest: Option<&str>,
    effects: Vec<Reference>,
    done: Option<&super::custody::Done>,
) -> Result<OperationOutcome, RuntimeError> {
    let admitted = &context.admitted;
    let instance = &admitted.instance;
    let operation = admitted.operation();
    let (transport, _) = placement(context);
    let cost = operation.cost.as_ref().map(|cost| {
        let free = done.is_some()
            || (!context.mutation()
                && context.call.amount.is_none()
                && cost.free_when.iter().any(|condition| {
                    !condition.is_empty()
                        && condition
                            .iter()
                            .all(|(path, value)| readback.result.pointer(path) == Some(value))
                }));
        CallCost {
            quoted_usd_micro: cost.usd_micro,
            settled_usd_micro: if free { Some(0) } else { cost.usd_micro },
            payer: CostPayer::ProviderAccount,
        }
    });
    let mut packet = readback
        .into_packet(
            &context.shape,
            context.call.result.equals.as_ref(),
            &Seal {
                access: operation.access().as_str(),
                finality: operation.finality(),
                transport,
                principal_uri: instance.principal_uri.as_str(),
                grant_id: admitted.capability.grant_id.as_deref(),
                account_id: instance.account_id.as_deref(),
                intent_digest: admitted.intent_digest().as_str(),
                operation_digest: admitted.intent().operation_digest.as_str(),
                implementation_digest,
                cost,
            },
        )
        .map_err(|reason| failed(context, reason))?;
    packet.already_done = done.map(|done| runx_contracts::AlreadyDone {
        receipt_id: done.receipt_id.clone(),
        plan_digest: done.intent_digest.clone(),
    });
    let ephemeral = packet::split_ephemeral(&mut packet, &context.shape.ephemeral)
        .map_err(|reason| failed(context, reason))?;
    let packet = runx_contracts::JsonValue::from_serialize(&packet)
        .map_err(|error| engine(format!("the packet cannot be encoded: {error}")))?;
    Ok(OperationOutcome {
        value: JsonValue::Object(JsonObject::from([(
            "provider_operation".to_owned(),
            packet,
        )])),
        ephemeral: ephemeral.map(|result| {
            JsonValue::Object(JsonObject::from([(
                "provider_operation".to_owned(),
                JsonValue::Object(JsonObject::from([(
                    "result".to_owned(),
                    JsonValue::Object(result),
                )])),
            )]))
        }),
        effects,
        read_identity: None,
    })
}

/// The transport the operation's packet names and the boundary it runs in.
fn placement(context: &OperationAdmission) -> (&'static str, ExecutionBoundaryKind) {
    let implementation = context.admitted.operation().implementation.as_ref();
    match (context.admitted.instance.placement, implementation) {
        (Placement::Hosted, _) => ("runx_connect", ExecutionBoundaryKind::RemoteProvider),
        (Placement::Local, Some(Implementation::Process(_))) => {
            ("local_process", ExecutionBoundaryKind::TrustedHostProcess)
        }
        // A stdio server is a process the runtime starts with the instance's
        // credential, so it is trusted, not contained.
        (Placement::Local, Some(Implementation::Mcp(_))) => {
            let server = context
                .admitted
                .connector
                .manifest
                .placements
                .local
                .as_ref()
                .and_then(|local| local.mcp_server.as_ref());
            match server {
                Some(runx_contracts::connector::McpServer::Stdio { .. }) => {
                    ("local_mcp", ExecutionBoundaryKind::TrustedHostProcess)
                }
                _ => ("local_mcp", ExecutionBoundaryKind::NativeCapability),
            }
        }
        (Placement::Local, Some(Implementation::Web(_))) => {
            ("local_web", ExecutionBoundaryKind::NativeCapability)
        }
        (Placement::Local, Some(Implementation::Store(_))) => {
            ("local_store", ExecutionBoundaryKind::NativeCapability)
        }
        // The runtime sends what admission proved; runx's storage is attested,
        // not enforced, by the runtime.
        (Placement::Local, Some(Implementation::Artifact(_))) => {
            ("local_artifact", ExecutionBoundaryKind::RemoteProvider)
        }
        (Placement::Local, _) => ("local_http", ExecutionBoundaryKind::NativeCapability),
    }
}

enum Lane {
    Approved(Box<Approved>),
    Pending {
        reason: String,
        request: Box<ResolutionRequest>,
    },
    /// The person approved the call as they revised it: `inputs` is what
    /// executes, admitted again.
    Revised {
        inputs: JsonObject,
        revision: crate::effects::Revision,
    },
}

struct Approved {
    record: ApprovalRecord,
    evidence: AuthorityApproval,
    refs: Vec<Reference>,
}

impl Approved {
    fn new(record: ApprovalRecord, refs: Vec<Reference>) -> Self {
        let evidence = AuthorityApproval {
            approval_ref: Reference::with_uri(ReferenceType::Verification, record.uri()),
            approved_by_ref: record.approved_by(),
            approved_at: record
                .by
                .is_person()
                .then(|| IsoDateTime::from(record.recorded_at.clone())),
        };
        Self {
            record,
            evidence,
            refs,
        }
    }
}

/// Gather approval evidence. A recovered attempt keeps the approval it was
/// given; otherwise a person approves.
fn approve(
    context: &OperationAdmission,
    step: &WorkflowStep,
    host: &mut dyn crate::Host,
) -> Result<Lane, RuntimeEffectError> {
    // The revised call is approved by the revision the person made: they
    // approved exactly this, and its receipt names what they revised.
    if let Some(revision) = &context.revision {
        return Ok(Lane::Approved(Box::new(Approved::new(
            ApprovalRecord::new(
                revision.by.clone(),
                revision.key.clone(),
                context.admitted.clock().now(),
            ),
            vec![Reference::with_uri(
                ReferenceType::Verification,
                format!("runx:revised_from:{}", revision.revised_from),
            )],
        ))));
    }
    if let Some(record) = context
        .admitted
        .pending
        .as_ref()
        .and_then(|pending| pending.approval.clone())
    {
        return Ok(Lane::Approved(Box::new(Approved::new(record, Vec::new()))));
    }
    human(context, step, host)
}

fn human(
    context: &OperationAdmission,
    step: &WorkflowStep,
    host: &mut dyn crate::Host,
) -> Result<Lane, RuntimeEffectError> {
    let admitted = &context.admitted;
    let intent = admitted.intent();
    let text = admitted
        .approval
        .as_ref()
        .ok_or_else(|| state("an approval is owed but has no text"))?;
    let gate_id = format!("operation:{}", admitted.intent_digest());
    let mut summary = JsonObject::from([
        (
            "provider".to_owned(),
            JsonValue::String(intent.connector.as_str().to_owned()),
        ),
        (
            "operation".to_owned(),
            JsonValue::String(intent.operation.as_str().to_owned()),
        ),
        (
            "description".to_owned(),
            JsonValue::String(admitted.operation().description.as_str().to_owned()),
        ),
        (
            "instance".to_owned(),
            JsonValue::String(intent.instance_id.as_str().to_owned()),
        ),
        (
            "principal_uri".to_owned(),
            JsonValue::String(admitted.instance.principal_uri.as_str().to_owned()),
        ),
        (
            "target".to_owned(),
            JsonValue::String(intent.target.as_str().to_owned()),
        ),
        (
            "payload_digest".to_owned(),
            JsonValue::String(intent.payload_digest.as_str().to_owned()),
        ),
        (
            "required_scopes".to_owned(),
            JsonValue::Array(
                admitted
                    .operation()
                    .scopes
                    .iter()
                    .map(|scope| JsonValue::String(scope.as_str().to_owned()))
                    .collect(),
            ),
        ),
        (
            "plan_digest".to_owned(),
            JsonValue::String(admitted.intent_digest().as_str().to_owned()),
        ),
    ]);
    if let Some(grant_id) = &admitted.capability.grant_id {
        summary.insert(
            "grant_uri".to_owned(),
            JsonValue::String(format!("runx:grant:{grant_id}")),
        );
    }
    if let Some(account) = &admitted.instance.account_id {
        summary.insert(
            "account_id".to_owned(),
            JsonValue::String(account.as_str().to_owned()),
        );
    }
    if let Some(amount) = &intent.amount {
        summary.insert(
            "amount".to_owned(),
            JsonValue::from_serialize(amount).map_err(|error| state(error.to_string()))?,
        );
    }
    // A gate that carries more than one reason names each, so the person's
    // one approval is informed of all of them.
    if !admitted.waits_for.is_empty() {
        summary.insert(
            "reasons".to_owned(),
            JsonValue::Array(
                admitted
                    .waits_for
                    .iter()
                    .map(|reason| {
                        JsonValue::from_serialize(reason).map_err(|error| state(error.to_string()))
                    })
                    .collect::<Result<_, _>>()?,
            ),
        );
    }
    // A person approves the act with the call: the intent binds its digest.
    if let Some(act) = &context.call.act {
        summary.insert(
            "act".to_owned(),
            JsonValue::from_serialize(act).map_err(|error| state(error.to_string()))?,
        );
    }
    let mut gate = ApprovalGate {
        id: gate_id.clone().into(),
        reason: text.reason.clone().into(),
        gate_type: text
            .gate_type
            .clone()
            .or_else(|| Some("operation".to_owned())),
        summary: Some(summary),
        payload: None,
        payload_artifact: None,
        presented: None,
        revisable: admitted.operation().revisable.clone(),
    };
    // What executes is the operation's input, the value `payload_digest`
    // already names.
    crate::approval::carry_payload(
        &mut gate,
        JsonValue::Object(context.call.inputs.clone()),
        admitted.operation().presents.as_ref(),
        &context.lanes.artifacts,
        &context.lanes.run_id,
    )
    .map_err(state)?;
    // The request is addressed by the call that asks; the gate keeps the
    // intent, and a resumed run answers only the request it waited on.
    let request_id = crate::execution::run_record::request_address(&context.lanes.run_id, &step.id);
    let request = ResolutionRequest::Approval {
        id: request_id.clone().into(),
        gate: Box::new(gate.clone()),
    };
    match crate::request_approval(host, request_id, gate)
        .map_err(|error| denied(error.to_string()))?
    {
        // The resolver admits only host-attested human answers.
        ApprovalResolution::Approved {
            by,
            idempotency_key,
            revise: Some(revise),
            ..
        } => Ok(Lane::Revised {
            inputs: revised(context, &revise)?,
            revision: crate::effects::Revision {
                by,
                key: idempotency_key,
                revised_from: admitted.intent_digest().as_str().to_owned(),
            },
        }),
        ApprovalResolution::Approved {
            by,
            idempotency_key,
            ..
        } => Ok(Lane::Approved(Box::new(Approved::new(
            ApprovalRecord::new(by, idempotency_key, admitted.clock().now()),
            Vec::new(),
        )))),
        ApprovalResolution::Declined {
            reason, changes, ..
        } => Err(RuntimeEffectError::Declined {
            family: OPERATION_EFFECT_FAMILY.to_owned(),
            no: crate::approval::No {
                said: reason,
                changes,
            },
        }),
        ApprovalResolution::Pending { .. } => Ok(Lane::Pending {
            reason: format!("approval {gate_id:?} for step '{}' is pending", step.id),
            request: Box::new(request),
        }),
    }
}

/// The step's inputs with `revise` applied: each field the operation lets a
/// person revise, written where its `presents` reads it from.
fn revised(
    context: &OperationAdmission,
    revise: &JsonObject,
) -> Result<JsonObject, RuntimeEffectError> {
    let operation = context.admitted.operation();
    let offered = || {
        if operation.revisable.is_empty() {
            "it offers nothing to revise".to_owned()
        } else {
            format!("it offers {}", operation.revisable.join(", "))
        }
    };
    let presents = operation
        .presents
        .as_ref()
        .ok_or_else(|| denied(format!("this call can't be revised: {}", offered())))?;
    let mut inputs = serde_json::to_value(&context.call.inputs)
        .map_err(|error| state(format!("reading the call's input: {error}")))?;
    for (field, value) in revise {
        let pointer = presents
            .fields
            .get(field)
            .filter(|_| operation.revisable.contains(field))
            .ok_or_else(|| denied(format!("{field} can't be revised: {}", offered())))?;
        let value = serde_json::to_value(value)
            .map_err(|error| state(format!("reading the revised {field}: {error}")))?;
        let (parent, key) = pointer
            .as_str()
            .rsplit_once('/')
            .ok_or_else(|| state(format!("{pointer} isn't a JSON pointer")))?;
        let key = key.replace("~1", "/").replace("~0", "~");
        let into = if parent.is_empty() {
            Some(&mut inputs)
        } else {
            inputs.pointer_mut(parent)
        };
        match into {
            Some(serde_json::Value::Object(object)) => {
                object.insert(key, value);
            }
            _ => {
                return Err(denied(format!(
                    "{field} can't be revised: the call's input has nothing at {pointer}"
                )));
            }
        }
    }
    let inputs = serde_json::from_value(inputs)
        .map_err(|error| state(format!("writing the revised input: {error}")))?;
    let mut step_inputs = context.step_inputs.clone();
    step_inputs.insert("inputs".to_owned(), JsonValue::Object(inputs));
    Ok(step_inputs)
}

/// A caller's key names one act, scoped to its connector, operation and
/// target, from every run and workspace, independent of a revised payload.
/// An unkeyed read whose provider deduplicates uses its exact intent instead.
fn provider_key(
    operation: &ConnectorOperation,
    intent: &runx_contracts::OperationIntent,
    intent_digest: &str,
) -> Option<String> {
    (operation.access() == OperationAccess::Mutate
        || operation.guarantees.provider_idempotency == ProviderIdempotency::Enforced)
        .then(|| {
            let basis = match &intent.request_key_digest {
                Some(request_key) => runx_contracts::sha256_prefixed(
                    format!(
                        "provider-key\0{}\0{}\0{}\0{request_key}",
                        intent.connector, intent.operation, intent.target
                    )
                    .as_bytes(),
                ),
                None => intent_digest.to_owned(),
            };
            idempotency_key(&basis, operation.idempotency_key_format)
        })
}

/// `runx:<basis>`, or a UUID derived from that digest when required.
fn idempotency_key(basis: &str, format: IdempotencyKeyFormat) -> String {
    match (format, basis.strip_prefix("sha256:")) {
        (IdempotencyKeyFormat::Uuid, Some(hex)) if hex.len() == 64 => format!(
            "{}-{}-4{}-8{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[13..16],
            &hex[17..20],
            &hex[20..32]
        ),
        _ => format!("runx:{basis}"),
    }
}

fn read_failure(context: &OperationAdmission, step_id: &str, reason: String) -> RuntimeError {
    if context.call.confirms.is_some() {
        return RuntimeError::ProviderReadbackPending {
            step_id: step_id.to_owned(),
            reason,
            resend: if context.resend_safe() {
                runx_contracts::RetryResend::Safe
            } else {
                runx_contracts::RetryResend::Unsafe
            },
        };
    }
    failed(context, reason)
}

fn failed(context: &OperationAdmission, reason: String) -> RuntimeError {
    RuntimeError::failed(
        format!(
            "{}/{}",
            context.admitted.connector.manifest.name, context.admitted.operation
        ),
        reason,
    )
}

fn verification(uri: String, provider: &str, proof_kind: ProofKind) -> Reference {
    Reference {
        provider: Some(provider.to_owned().into()),
        proof_kind: Some(proof_kind),
        ..Reference::with_uri(ReferenceType::Verification, uri)
    }
}

/// An admission refusal as the effect error a step meets: over the run's
/// money limit, or denied with the verb of the operation refused.
fn refused(error: AdmitError) -> RuntimeEffectError {
    match error {
        AdmitError::Refused(refusal) if refusal.check == AdmissionCheck::Cost => {
            RuntimeEffectError::CostLimitExceeded {
                family: OPERATION_EFFECT_FAMILY.to_owned(),
                message: refusal.message(),
            }
        }
        AdmitError::Refused(refusal) => RuntimeEffectError::Denied {
            family: OPERATION_EFFECT_FAMILY.to_owned(),
            message: refusal.message(),
            // A requirement that names no operation has no verb of its
            // own; it is refused as the write it might have been.
            verb: refusal.verb.unwrap_or(AuthorityVerb::Write),
        },
        AdmitError::State(message) => state(message),
        AdmitError::Held {
            plan_digest,
            idempotency_key,
            reason,
        } => RuntimeEffectError::Held {
            family: OPERATION_EFFECT_FAMILY.to_owned(),
            plan_digest,
            idempotency_key,
            message: reason,
        },
        AdmitError::Rejected {
            plan_digest,
            idempotency_key,
            code,
        } => RuntimeEffectError::Rejected {
            family: OPERATION_EFFECT_FAMILY.to_owned(),
            plan_digest,
            idempotency_key,
            message: format!(
                "the provider refused the attempt this call's claim made ({code}); nothing is sent again"
            ),
            code,
        },
    }
}

fn invalid(message: impl Into<String>) -> RuntimeEffectError {
    RuntimeEffectError::InvalidMetadata {
        family: OPERATION_EFFECT_FAMILY.to_owned(),
        message: message.into(),
    }
}

fn denied(message: impl Into<String>) -> RuntimeEffectError {
    RuntimeEffectError::Denied {
        family: OPERATION_EFFECT_FAMILY.to_owned(),
        verb: AuthorityVerb::Write,
        message: message.into(),
    }
}

fn state(message: impl ToString) -> RuntimeEffectError {
    RuntimeEffectError::Failed {
        family: OPERATION_EFFECT_FAMILY.to_owned(),
        operation: "operation effect state",
        message: message.to_string(),
    }
}

fn engine(message: impl Into<String>) -> RuntimeError {
    RuntimeError::engine(
        "executing an operation step",
        RuntimeError::ReceiptInvalid {
            message: message.into(),
        },
    )
}

#[cfg(test)]
mod tests;
