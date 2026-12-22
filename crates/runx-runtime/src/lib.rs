//! Native Rust runtime skeleton for runx execution.
//!
//! The runtime owns impure boundaries: filesystem reads, subprocess execution,
//! process preparation, host reporting, and receipt emission. Pure
//! parser/core/receipt crates stay upstream of this crate.
//!
//! The root exports are a facade for CLI, SDK, and test consumers. Helper
//! surfaces stay under their owning modules: test replay under `test`,
//! receipt stores under `receipts`, adapter protocol under `adapter`, and
//! runtime orchestration under `engine` or `orchestrator`.

pub mod adapter;
mod adapter_pipeline;
mod agent_config;
mod agent_contract;
mod agent_invocation;
mod answer_schema;
pub mod approval;
mod bytes;
mod capability;
pub mod config;
pub mod control;
#[cfg(feature = "crash-points")]
mod crash;
pub mod credentials;
pub mod doctor;
mod drivers;
pub mod durable;
pub mod effects;
pub mod error;
pub mod execution;
mod execution_environment;
pub mod failure;
mod filesystem;
mod holds;
pub mod host;
mod hosted_api;
mod http;
mod identity;
pub(crate) mod implementation;
mod input_contract;
mod install;
pub mod interrupt;
pub mod kernel;
pub use kernel::session::browser::workflow_scope as browser_workflow_scope;
mod lifecycle;
#[cfg(feature = "link")]
pub mod link;
pub mod list;
pub mod loop_file;
mod observations;
mod output_contract;
mod packet_schemas;
mod packet_validation;
mod path_util;
pub mod paths;
mod private_file;
pub use private_file::{DirectoryProblem, PrivateFileFault};
pub mod connections;
mod memory_rules;
mod memory_view;
mod process;
pub mod process_invocation;
mod provider_operations;
pub mod receipts;
pub mod registry;
mod run_goal;
pub mod secrets;
mod services;
pub mod settings;
pub mod simulation;
mod skill_package;
mod stack;
mod time;
mod workspace_lock;
pub use process::detached::{
    ProcessError, SUPERVISOR_FLAG, list_processes, read_process, stop_process, supervise_from_args,
};
pub use time::now_iso8601;
/// runx's clock, which sim mode stands at each due time.
pub use time::{now as clock_now, stand_at as stand_clock_at, standing as clock_standing};
pub mod saved_authorities;
/// A scripted model for the drive's tests and probes. Only tests and
/// benches enable `scripted-model`, so no build that ships has it.
#[cfg(feature = "scripted-model")]
#[doc(hidden)]
pub mod scripted_model;
pub mod tools;
pub mod work_counts;

/// What a performance probe lays down before it counts, and what only a probe
/// counts. Only the benches enable `probe-fixtures`, so no build that ships
/// has it.
#[cfg(feature = "probe-fixtures")]
#[doc(hidden)]
pub mod probe_fixtures {
    pub use crate::drivers::store::HistoryEvent;

    /// Lay down `history` in the `private` store `env` names, in one
    /// transaction, each event at the next version of its key.
    ///
    /// # Errors
    ///
    /// Returns why the store refused the history.
    pub fn lay_down_private_history(
        env: &std::collections::BTreeMap<String, String>,
        history: &[HistoryEvent],
    ) -> Result<(), String> {
        crate::drivers::store::lay_down_private_history(env, history)
            .map_err(|error| error.to_string())
    }

    /// What `measure` returned, and how many times it read each event of
    /// each kernel stream, by `<kind> <key>` and version: what "recovery
    /// reads each stream once" is counted in.
    pub fn stream_reads<T>(
        measure: impl FnOnce() -> T,
    ) -> (
        T,
        std::collections::BTreeMap<String, std::collections::BTreeMap<u64, u64>>,
    ) {
        crate::work_counts::stream_reads(measure)
    }
}
pub mod people;
pub mod workspace_ids;

pub use execution::engine;
pub use execution::engine::CallCancel;
pub use execution::engine::turn::Turn;
pub use execution::engine::{StatedTrust, state_trust};
pub use execution::orchestrator;
pub use execution::run_record;
pub use execution::skill_front;
pub use execution::skill_front::TurnSession;
pub use execution::test;
pub use execution_environment::environment_requirement_statuses;
pub use tools::native::{NativeCapabilitySnapshot, native_capability_snapshot};

pub mod adapters;
pub use identity::stream_owner;
pub use input_contract::{
    check_method_inputs, check_method_launch, materialize_method_inputs, method_is_read_only,
    setup_declared_inputs, setup_method_inputs,
};
pub use kernel::host_streams::{
    HostAppend, HostEvents, HostName, HostRecord, HostStreamError, HostStreams,
};
pub use kernel::spend::committed_spend;

pub use adapter::{
    EphemeralValue, Executable, InvocationDiagnostics, InvocationOutput, InvocationStatus,
    SkillAdapter, SkillInvocation,
};
pub use agent_config::{
    ConversationRoom, EffectiveModel, EffectiveModelField, ModelReadiness, chosen_model,
    effective_models, is_zero_price, load_drive_config, turn_model,
};
pub use approval::{ApprovalError, LocalApprovalGateResolver, request_approval};
pub use capability::{
    CapabilityApproval, CapabilityArtifacts, CapabilityContract, CapabilityDefinition,
    CapabilityEffect, CapabilityField, CapabilityInput, CapabilityOutput, TypedCapability,
};
pub use config::{
    ConfigError, ConfigKey, DriveAuthMode, DriveConfig, DriveLimits, DriveThinking, DriverChoices,
    MODEL_PROVIDERS, ModelConfig, ModelDialect, ModelField, ModelName, ModelPrices, ModelProvider,
    Pricing, RunxConfigFile, RunxDriverConfig, RunxPublicConfig, RunxSecretRecord,
    clear_runx_config_value, dollars, driver_skill_package, load_runx_config_file,
    lookup_runx_config_value, mask_runx_config_file, model_provider, parse_config_key, parse_price,
    update_runx_config_value, write_runx_config_file,
};
pub use credentials::{CredentialDelivery, CredentialDeliveryError, SecretEnv, SecretString};
pub use doctor::{DoctorOptions, default_doctor_options, run_doctor};
pub use effects::{
    EffectAdmission, EffectOutputRequest, EffectPreparationOutcome, EffectReceiptRequest,
    EffectStepRequest, EffectToolRequest, RuntimeEffect, RuntimeEffectError, RuntimeEffectRegistry,
};
pub use engine::{
    RUNX_RUN_ID_ENV, RunClock, Runtime, RuntimeOptions, StepOutcome, StepRun, WorkflowRun,
};
pub use error::RuntimeError;
pub use failure::Failure;
pub use host::{Host, NoopHost};
pub use hosted_api::{
    AuthenticatedHostedApiEnvironment, DEFAULT_HOSTED_API_BASE_URL, HOSTED_API_BASE_URL_ENV,
    HOSTED_API_TOKEN_ENV, HostedApiCredentialPurpose, HostedApiEnvironment, HostedApiError,
    HostedApiErrorPayload, HostedApiOperationError, HostedConnectAction, HostedConnectStart,
    HostedDevicePoll, HostedDeviceSignIn, HostedSignInKey, ReceiptNotarization,
    execute_hosted_connect, hosted_api_transport, hosted_private_network_allowed,
    hosted_provider_api_transport, load_local_public_api_token, notarize_hosted_receipt,
    parse_hosted_api_error, poll_hosted_device_sign_in, start_hosted_device_sign_in,
    store_authenticated_hosted_environment,
};
pub use http::RuntimeHttpError;
pub use http::{
    ExactLoopbackHttpTransport, HttpMethod, ReqwestHttpTransport, RuntimeHttpBody,
    RuntimeHttpHeader, RuntimeHttpRequest, RuntimeHttpResponse, RuntimeHttpTransport,
};
pub use install::{InstallStateError, installation_id};
pub use kernel::authority::{
    Delegation, DelegationTerm, MaxConcurrency, RunAuthority, run_concurrency, step_concurrency,
};
pub use kernel::connectors::view::{
    carried_connectors, workspace_connectors, workspace_connectors_dir,
};
pub use kernel::connectors::{
    ConnectorOrigin, ConnectorRegistryError, ConnectorScope, LoadedConnector, OperationDigests,
};
pub use kernel::instances::{InstanceError, InstanceRecord, Instances};
pub use kernel::operation::feed::{
    FeedEvent, FeedPage, FeedRead, feed_connector_setup, feed_offered,
};
pub use kernel::operation::{OPERATION_EFFECT_FAMILY, OperationEffect};
pub use kernel::store::{At, KernelStore, KernelStoreError, Noted, Read, Reads, Wrote, noting};
pub use list::{
    RunxListItem, RunxListItemKind, RunxListOptions, RunxListRequestedKind, RunxListStatus,
    list_authoring_primitives, list_authoring_primitives_with_effects,
};
pub use memory_view::{MemoryFile, memory_store, workspace_memory};
pub use observations::Observations;
pub use orchestrator::{
    Answers, DrivePolicy, LocalOrchestrator, OrchestratorError, PackageTestRequest, ResumeRequest,
    RunResult, RunStatus, SkillRunRequest, TestRunRequest, TurnRequest,
};
pub use paths::{
    RUNX_CWD_ENV, RUNX_HOME_ENV, RUNX_PROJECT_DIR_ENV, RUNX_RECEIPT_DIR_ENV, RunxPaths,
    rooted_user_home,
};
pub use provider_operations::{
    HostedProviderGrant, ProviderOperationError, ProviderOperationRequest, list_provider_grants,
    validate_provider_grant_id, validate_provider_operation,
};
pub use receipts::paths::{
    RUNTIME_RECEIPTS_DIR_CONFIG_KEY, ReceiptPathInputs, ReceiptPathSource, ReceiptStoreLabel,
    ResolvedReceiptPath, RuntimeReceiptConfig, resolve_receipt_path, safe_receipt_store_label,
};
pub use receipts::store::{
    LocalReceiptStore, ReceiptStoreError, ReceiptStoreIndex, ReceiptStoreIndexEntry,
    StoreTreeVerification, StoredReceiptTree, UnreadableReceiptFile,
};
pub use receipts::tree::{
    RuntimeReceiptResolver, validate_runtime_receipt_tree, verify_runtime_receipt_tree,
};
pub use receipts::{
    Ed25519CounterSealVerifier, Ed25519ReceiptSigner, Ed25519ReceiptVerifier, FIXTURE_RECEIPT_SEED,
    LOCAL_RECEIPT_KEY_SCHEMA, LocalReceiptKeyFault, RUNX_RECEIPT_SIGN_ED25519_SEED_BASE64_ENV,
    RUNX_RECEIPT_SIGN_ISSUER_TYPE_ENV, RUNX_RECEIPT_SIGN_KID_ENV,
    RUNX_RECEIPT_VERIFY_ED25519_PUBLIC_KEY_BASE64_ENV, RUNX_RECEIPT_VERIFY_ISSUER_TYPE_ENV,
    RUNX_RECEIPT_VERIFY_KID_ENV, ReceiptTrust, ReceiptTrustOrigin, ReceiptTrustSource,
    RuntimeReceiptSignatureConfig, RuntimeReceiptSignaturePolicy, RuntimeReceiptSigner,
    RuntimeReceiptSigningError, TrustedReceiptKey, local_receipt_kid, receipt_signer,
    receipt_trust, receipt_verifier,
};
pub use run_record::{RunLog, RunRecordError, RunState};
pub use runx_core::kernel_eval;
pub use runx_core::policy::{ScopeGrantPolicy, scope_grant_allows};
pub use runx_parser::{
    OutputArtifacts, PROFILE_FILE, SkillMethodDefinition, SkillMethodManifest, SkillPackageSource,
    ValidatedSkillPackage,
};
pub use runx_receipts::ReceiptTreeConfig;
pub use services::{
    VerifiedReceiptStore, WorkspaceEnv, WorkspaceEnvError, WorkspaceFileError, WorkspaceLocation,
    read_workspace_text,
};
pub use skill_package::{
    Fixtures, LaunchSetup, LoadedSkillPackage, SkillInspectionError, WeighedSkill, bundled_skills,
    hit_methods, inspect_connector_readiness, inspect_skill_package, inspect_skill_readiness,
    launch_setup, load_validated_skill_package, method_opens_turns, package_named, packages_named,
    resolve_local_skill_reference, shipped_loop, skill_connectors, skill_page,
    unheld_registry_refs_at, workspace_skills,
};
pub use skill_package::{OWN_PACKAGE, ShippedLoop, method_commands};
pub use test::{
    PackageTestCase, PackageTestReport, TestExpectedStatus, TestFixtureError, TestOptions,
    TestProcesses, TestReplayError, TestReplayOutput, load_test_fixture, replay_test_fixture,
    run_test_fixture, run_test_fixture_with_adapter,
};
pub use tools::{
    ToolError, ToolInspectOptions, ToolSearchOptions, inspect_tool_with_effects,
    search_tools_with_effects,
};

pub const PACKAGE_NAME: &str = env!("CARGO_PKG_NAME");
/// The runx release this runtime ships in: the CLI version.
///
/// Published runx binaries are immutable for one CLI version. Every native
/// closure binds it, so a queued or resumed run cannot silently
/// cross a runtime upgrade while retaining the same closure digest, and every
/// receipt's issuer states it.
pub const RUNX_VERSION: &str = "0.12.2";

pub use services::{persist_canonical_json_artifact, persist_json_artifact, read_json_artifact};

pub use execution::skill_context::load_context_skills;

/// A new id the runx home mints: `<prefix>_` and 32 hex digits from the
/// system's random source.
///
/// # Errors
///
/// Returns `Err` when the system's random source can't be read.
pub(crate) fn mint_id(prefix: &str) -> Result<String, ()> {
    use ring::rand::SecureRandom;

    let mut bytes = [0_u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ())?;
    Ok(format!(
        "{prefix}_{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

pub use drivers::store::Holding;
#[cfg(unix)]
pub use process::exits::ended_within;

/// Let go of what this process holds and no one asked for since the sweep
/// before: parsed manifests, the copies of runx's own connectors, workspaces'
/// weighed skills, held bindings and, while it's [`Holding`], stores' idle
/// connections. A host that runs for long calls it as it lets go of what
/// else it holds.
pub fn sweep_held() {
    kernel::connectors::sweep();
    skill_package::sweep_held();
    drivers::store::sweep();
}
