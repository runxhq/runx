use std::collections::BTreeMap;
use std::io::{Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

/// What a runtime and its worker agree on when the worker starts: the wire,
/// and the helpers a module may call. A script step names no `requires`, so
/// a worker without a helper the runtime's modules call is refused here, at
/// its handshake, before any step runs. 5 added `Runx.sha256`, 6 gives a
/// replay its recorded clock reads as ranges, 7 sets a CPU limit only where
/// a tool or step asked for one, 8 gives each invocation the heap its tool
/// or step asked for, 9 gives the worker its frames' size at its handshake
/// and each invocation the stack it asked for, and 10 says which call's
/// rejection a script threw.
pub const PROTOCOL_VERSION: u16 = 10;

/// The host's absolute path to the matching worker executable.
pub const WORKER_PATH_ENV: &str = "RUNX_JS_WORKER_PATH";

/// Authority-free helpers exposed by every matching supervised worker.
/// Profiles declare the helpers they need so unsupported runtimes reject them
/// during workflow admission, before any step executes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkerApi {
    ParseUrl,
    ParseData,
    Sha256,
}

impl WorkerApi {
    pub const fn name(self) -> &'static str {
        match self {
            Self::ParseUrl => "parseUrl",
            Self::ParseData => "parseData",
            Self::Sha256 => "sha256",
        }
    }
}

/// The source, input and output an invocation holds unless the operator sets
/// another (`max.js_input_mb`): its modules' source, its inputs' JSON, and
/// the most of its output its answer carries. A tool's output past it is
/// refused; a script's comes in parts.
pub const DEFAULT_IO_BYTES: usize = 4 * 1024 * 1024;
/// The most of a script's output one part carries, in bytes of its JSON: a
/// part ends on a character, so it may carry a few bytes less.
pub const MAX_OUTPUT_PART_BYTES: usize = 2 * 1024 * 1024;
/// The most the handshake's frames hold: a version, a frame size and a
/// digest.
pub const HANDSHAKE_FRAME_BYTES: usize = 64 * 1024;

/// The most one frame holds between a runtime and its worker, for
/// invocations of `io_bytes` source, input and output: a request holds its
/// source and its inputs, an answer its output and its calls, and either
/// its framing beside them.
#[must_use]
pub const fn frame_bytes(io_bytes: usize) -> usize {
    io_bytes
        .saturating_mul(2)
        .saturating_add(MAX_OUTPUT_PART_BYTES)
}
pub const MAX_STDERR_BYTES: usize = 64 * 1024;
pub const MAX_QUEUED_JOBS: u32 = 4_096;
/// Maximum number of isolated JavaScript worker processes retained by one
/// runtime. Each process executes exactly one invocation at a time.
pub const MAX_WORKER_POOL_SIZE: usize = 4;
/// The heap a worker invocation may hold unless its tool or step declares
/// another, of any size from [`MIN_HEAP_BYTES`].
pub const DEFAULT_HEAP_BYTES: u64 = 64 * 1024 * 1024;
/// The least heap an invocation may ask for: what a worker holds to start.
pub const MIN_HEAP_BYTES: u64 = 8 * 1024 * 1024;
/// The stack an invocation runs on unless its tool or step, or the operator
/// (`max.js_stack_mb`), says another: the worker's own thread's, so only an
/// invocation that asks for more is given a thread of its own.
pub const DEFAULT_STACK_BYTES: usize = 4 * 1024 * 1024;
/// The least stack an invocation may ask for.
pub const MIN_STACK_BYTES: usize = 1024 * 1024;
/// How much of its stack one call of a script takes, which sets how deep its
/// calls may go: 1,024 on the default stack.
pub const STACK_BYTES_PER_CALL: usize = 4 * 1024;
// glibc can reserve 64-128 MiB of non-committed address space for allocator
// arenas and loader mappings. The AS guard leaves conservative cross-libc
// headroom beyond the invocation's heap: 1 GiB in all for the default heap,
// and as much more as a larger heap asks for.
pub const WORKER_ADDRESS_SPACE_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024 - DEFAULT_HEAP_BYTES;
/// The most a worker kept for the next invocation may hold: one past it is
/// reaped once its invocation ends, and the next one starts a fresh worker.
pub const WORKER_WORKING_SET_BYTES: u64 = 160 * 1024 * 1024;
/// Explicit host working-set budget implied by the bounded worker pool.
pub const AGGREGATE_WORKER_WORKING_SET_BYTES: u64 =
    WORKER_WORKING_SET_BYTES * MAX_WORKER_POOL_SIZE as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvocationLimits {
    pub source_bytes: usize,
    pub input_bytes: usize,
    pub output_bytes: usize,
    /// The heap the invocation may hold: its tool's or step's `memory_mb`,
    /// else [`DEFAULT_HEAP_BYTES`].
    pub heap_bytes: u64,
    pub stack_bytes: usize,
    /// The CPU time the invocation may spend, read from the worker process's
    /// CPU clock, when its tool or step set one. By default there is none:
    /// the work runs until it ends, fails or is stopped, and a worker that
    /// dies or stops answering is discarded whatever it was allowed.
    pub cpu_milliseconds: Option<u64>,
    pub queued_jobs: u32,
}

impl Default for InvocationLimits {
    fn default() -> Self {
        Self {
            source_bytes: DEFAULT_IO_BYTES,
            input_bytes: DEFAULT_IO_BYTES,
            output_bytes: DEFAULT_IO_BYTES,
            heap_bytes: DEFAULT_HEAP_BYTES,
            stack_bytes: DEFAULT_STACK_BYTES,
            cpu_milliseconds: None,
            queued_jobs: MAX_QUEUED_JOBS,
        }
    }
}

impl InvocationLimits {
    /// Limits of any size, each at least what an invocation needs: a byte of
    /// source, input and output, the heap and stack a worker starts with, and
    /// a millisecond of CPU when it has a limit.
    pub fn validate(self) -> Result<Self, ProtocolError> {
        if self.source_bytes == 0
            || self.input_bytes == 0
            || self.output_bytes == 0
            || self.heap_bytes < MIN_HEAP_BYTES
            || self.stack_bytes < MIN_STACK_BYTES
            || self.cpu_milliseconds == Some(0)
            || self.queued_jobs == 0
            || self.queued_jobs > MAX_QUEUED_JOBS
        {
            return Err(ProtocolError::InvalidLimits);
        }
        Ok(self)
    }

    /// The most one frame of an invocation under these limits holds.
    #[must_use]
    pub const fn frame_bytes(self) -> usize {
        let io = if self.source_bytes > self.input_bytes {
            self.source_bytes
        } else {
            self.input_bytes
        };
        let io = if self.output_bytes > io {
            self.output_bytes
        } else {
            io
        };
        frame_bytes(io)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerInvocationRequest {
    pub protocol_version: u16,
    pub invocation_id: String,
    pub entry_module: String,
    pub export_name: String,
    pub modules: BTreeMap<String, String>,
    pub inputs: serde_json::Value,
    /// Exact values selected by the manifest environment declaration. The
    /// worker OS environment remains empty.
    pub environment: BTreeMap<String, String>,
    pub limits: InvocationLimits,
}

/// One pass of a script step: its module run from the beginning against
/// what its calls settled, delivered one at a time in the order they settled.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptPassRequest {
    pub protocol_version: u16,
    pub invocation_id: String,
    pub entry_module: String,
    pub export_name: String,
    pub modules: BTreeMap<String, String>,
    pub inputs: serde_json::Value,
    /// Each input the script is given by reference, in place of its value:
    /// a field past the kernel's inline bound, or each item of an array
    /// field past it. `ctx.read` reads it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ScriptInputReference>,
    pub limits: InvocationLimits,
    /// The step's `max_calls`, which the script reads as `ctx.max_calls`: a
    /// script that pages stops short of it and says what it left, since
    /// reaching it ends the step.
    pub max_calls: u32,
    /// What the record's `ctx.now()` reads read, as ranges. The runtime
    /// gives a replay its calls' settlements after this, in `Settle`
    /// requests, one at a time in the order they settled, so each has its
    /// own CPU budget and no frame holds more than a bounded share of the
    /// record.
    pub settled: Vec<ScriptSettlement>,
    /// What a `ctx.now()` the record doesn't hold yet reads: milliseconds
    /// since the epoch.
    pub now: i64,
    /// The run's context as its host gave it, `{current, historical}`, each a
    /// list of context entries, which the script reads as `ctx.context`. It's
    /// fixed for the run and given again on every pass, so a replay reads the
    /// same.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub context: serde_json::Value,
}

/// Further settlements for the live script a pass left waiting on this
/// worker, delivered one at a time in the order they settled. The answer
/// reports only the calls made since the last.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptSettleRequest {
    pub protocol_version: u16,
    /// The pass that started the live script.
    pub invocation_id: String,
    pub settled: Vec<ScriptSettlement>,
    /// What a `ctx.now()` read from here reads.
    pub now: i64,
}

/// A part of the output a pass's script returned past what its answer
/// carries: the JSON from `offset` bytes in, at most
/// [`MAX_OUTPUT_PART_BYTES`] of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptOutputPartRequest {
    pub protocol_version: u16,
    /// The pass whose script returned it.
    pub invocation_id: String,
    pub offset: u64,
}

/// How the call at `position` settled.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptSettlement {
    pub position: u32,
    pub outcome: ScriptCallOutcome,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScriptCallOutcome {
    /// The call returned `value`. Each field `references` names reaches the
    /// script as a reference to its artifact in place of the value, which
    /// `ctx.read` reads.
    Resolved {
        value: serde_json::Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        references: Vec<ScriptReference>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<ScriptCallReceipt>,
    },
    /// The call didn't succeed: the script's promise rejects with
    /// `{ reason, code, message }`.
    Rejected {
        reason: ScriptRejection,
        code: String,
        message: String,
    },
    /// What `count` consecutive `ctx.now()` reads from this position read.
    Now {
        millis: i64,
        count: std::num::NonZeroU32,
    },
}

/// A pin to the exact completed call in the workspace's run record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptCallReceipt {
    pub run_id: String,
    pub call: String,
    pub receipt_id: String,
}

/// A field of a call's result past the kernel's inline bound, which reaches
/// the script as a reference to the artifact that holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptReference {
    pub field: String,
    pub artifact: crate::Artifact,
}

/// An input the script is given by reference: the field `field`, or its
/// item `item` when the field is an array, as the artifact that holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptInputReference {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<u32>,
    pub artifact: crate::Artifact,
}

/// Why a call rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptRejection {
    /// Admission refused it: authority, `calls`, the money limit, depth.
    Refused,
    /// It ran and failed.
    Failed,
    /// A person declined its approval.
    Declined,
    /// Its host cancelled it before it settled.
    Cancelled,
    /// A read of a reference whose value is past the worker's input bound.
    TooLarge,
}

/// A call a script made, at its position in the step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptCall {
    pub position: u32,
    pub target: ScriptCallTarget,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScriptCallTarget {
    /// `ctx.skill(reference, inputs, { reuse, context })`: a method,
    /// `skill#method`, as a child run, or a result it may reuse, and the
    /// context its child's turns are given.
    Skill {
        reference: String,
        inputs: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reuse: Option<ReuseAsk>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context: Vec<ScriptContext>,
    },
    /// `ctx.tool(name, inputs)`: a tool by name.
    Tool {
        name: String,
        inputs: serde_json::Value,
    },
    /// `ctx.operation("<connector>/<operation>", inputs, { idempotency_key, connector, claim, act })`.
    Operation {
        operation: String,
        inputs: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        /// The connector a requirement chosen per run names, which the
        /// kernel checks against the requirement's `from`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connector: Option<String>,
        /// The record a write claims before it acts, `{stream, key,
        /// expected_version, type, data}`, which the kernel checks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim: Option<Box<serde_json::Value>>,
        /// The act the call performs, `{form, purpose, reason, target}`,
        /// which the kernel checks and a person approving it is shown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        act: Option<Box<serde_json::Value>>,
        /// A recorded skill decision that this operation acts on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<ScriptCallReceipt>,
    },
    /// `ctx.now()`, and what it read.
    Now { millis: i64 },
    /// `ctx.wait({ until })`, in the milliseconds `ctx.now()` reads. It
    /// resolves to the time it settled.
    Wait { until: i64 },
    /// `ctx.read(reference)`, of a reference a call's result gave the
    /// script, by its artifact's digest. It resolves to the value.
    Read { digest: String },
}

/// A context entry a script gives a skill call's child run: text, with a
/// line that says what it is. runx makes the entry its child's turns read,
/// with its own labels and origin, so a script states no trust.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptContext {
    /// What the entry is, in a line, as an index lists it.
    pub summary: String,
    /// Its text.
    pub content: String,
}

/// What a skill call asks of reuse (reuse, D32): a result made at most
/// `max_age_seconds` ago, counted from its original source, and, when it
/// names one, only by `model`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReuseAsk {
    pub max_age_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// How a pass ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScriptEnding {
    /// The function returned `output`.
    Returned { output: serde_json::Value },
    /// The function returned an output of `size_bytes` of JSON, past what an
    /// answer carries: the host reads it in parts, with `OutputPart`.
    ReturnedInParts { size_bytes: u64 },
    /// The function threw, or its promise rejected. When what it threw is a
    /// call's own rejection, the very object the script was given, `call`
    /// is that call's position: its failure passed on.
    Threw {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<u32>,
    },
    /// The function waits on calls that haven't settled.
    Waiting,
    /// A recorded settlement names a position the script didn't call: replay
    /// went another way, and nothing may act on it.
    Diverged { position: u32 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerRequest {
    /// The handshake, read under [`HANDSHAKE_FRAME_BYTES`]: every frame after
    /// it holds at most `frame_bytes`.
    Hello {
        protocol_version: u16,
        frame_bytes: usize,
    },
    Invoke(Box<WorkerInvocationRequest>),
    /// A script run from the beginning against its record. One still waiting
    /// stays live on the worker until the next request that isn't its
    /// settlement.
    Pass(Box<ScriptPassRequest>),
    Settle(Box<ScriptSettleRequest>),
    OutputPart(Box<ScriptOutputPartRequest>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerResponse {
    Ready {
        protocol_version: u16,
        /// The digest of the sources the worker was built from, which a run
        /// records, and a runtime built beside it expects.
        source_digest: crate::schema::NonEmptyString,
    },
    Result {
        protocol_version: u16,
        invocation_id: String,
        output: serde_json::Value,
    },
    /// A script pass or settlement: the calls made since the last report,
    /// in position order, and how the script stands.
    Passed {
        protocol_version: u16,
        invocation_id: String,
        calls: Vec<ScriptCall>,
        ending: ScriptEnding,
    },
    /// A part of a script's output, as `OutputPart` asked for it.
    OutputPart {
        protocol_version: u16,
        invocation_id: String,
        json: String,
    },
    Failure {
        protocol_version: u16,
        invocation_id: Option<String>,
        code: WorkerFailureCode,
        message: String,
        fate: WorkerFate,
    },
}

/// What becomes of the worker after a call: reused for the next, or discarded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerFate {
    Reuse,
    Discard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerFailureCode {
    InvalidProtocol,
    InvalidRequest,
    ResourceLimit,
    ModuleRejected,
    ExecutionFailed,
    OutputRejected,
    InternalFailure,
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("worker frame I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("worker frame length {actual} exceeds limit {maximum}")]
    FrameTooLarge { actual: usize, maximum: usize },
    #[error("worker frame JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("worker invocation limits are under what an invocation needs")]
    InvalidLimits,
}

pub fn write_frame<T: Serialize>(
    writer: &mut impl Write,
    value: &T,
    maximum: usize,
) -> Result<(), ProtocolError> {
    let mut frame = Vec::with_capacity(128);
    frame.extend_from_slice(&[0; 4]);
    serde_json::to_writer(&mut frame, value)?;
    let payload_len = frame.len() - 4;
    if payload_len > maximum {
        return Err(ProtocolError::FrameTooLarge {
            actual: payload_len,
            maximum,
        });
    }
    let length = u32::try_from(payload_len).map_err(|_| ProtocolError::FrameTooLarge {
        actual: payload_len,
        maximum,
    })?;
    frame[..4].copy_from_slice(&length.to_be_bytes());
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

pub fn read_frame<T: DeserializeOwned>(
    reader: &mut impl Read,
    maximum: usize,
) -> Result<Option<T>, ProtocolError> {
    let mut payload = Vec::new();
    if !read_frame_payload(reader, maximum, &mut payload)? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&payload)?))
}

/// Read the body of a complete frame into the receiver's reusable buffer.
pub fn read_frame_payload(
    reader: &mut impl Read,
    maximum: usize,
    payload: &mut Vec<u8>,
) -> Result<bool, ProtocolError> {
    let mut length = [0_u8; 4];
    let mut read = 0usize;
    while read < length.len() {
        match reader.read(&mut length[read..])? {
            0 if read == 0 => return Ok(false),
            0 => {
                return Err(ProtocolError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated worker frame length",
                )));
            }
            count => read += count,
        }
    }
    // runx release targets are 32-bit or wider, so every frame's u32 length
    // is representable as usize.
    let length = u32::from_be_bytes(length) as usize;
    if length > maximum {
        return Err(ProtocolError::FrameTooLarge {
            actual: length,
            maximum,
        });
    }
    payload.resize(length, 0);
    reader.read_exact(payload)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip_is_length_delimited() -> Result<(), ProtocolError> {
        let request = WorkerRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            frame_bytes: frame_bytes(DEFAULT_IO_BYTES),
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &request, HANDSHAKE_FRAME_BYTES)?;
        let decoded = read_frame::<WorkerRequest>(&mut bytes.as_slice(), HANDSHAKE_FRAME_BYTES)?;
        assert_eq!(decoded, Some(request));
        Ok(())
    }

    #[test]
    fn frame_reader_rejects_oversized_length_before_allocating() {
        let bytes = u32::MAX.to_be_bytes();
        let error = read_frame::<WorkerRequest>(&mut bytes.as_slice(), 1024)
            .err()
            .map(|error| error.to_string());
        assert!(error.is_some_and(|message| message.contains("exceeds limit")));
    }

    /// Limits are of any size, from what an invocation needs, and its frames
    /// hold what they carry.
    #[test]
    fn invocation_limits_are_of_any_size_from_what_an_invocation_needs() {
        let wide = InvocationLimits {
            input_bytes: 64 * DEFAULT_IO_BYTES,
            stack_bytes: 16 * DEFAULT_STACK_BYTES,
            ..InvocationLimits::default()
        };
        assert!(wide.validate().is_ok());
        assert!(wide.frame_bytes() > wide.input_bytes);
        for narrow in [
            InvocationLimits {
                output_bytes: 0,
                ..InvocationLimits::default()
            },
            InvocationLimits {
                stack_bytes: MIN_STACK_BYTES - 1,
                ..InvocationLimits::default()
            },
        ] {
            assert!(matches!(
                narrow.validate(),
                Err(ProtocolError::InvalidLimits)
            ));
        }
        assert_eq!(InvocationLimits::default().frame_bytes(), 10 * 1024 * 1024);
    }
}
