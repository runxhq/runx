use runx_contracts::AuthorityVerb;
use thiserror::Error;

#[derive(Debug, Error, PartialEq)]
pub enum RuntimeEffectError {
    #[error("effect family {family} is already configured")]
    DuplicateFamily { family: String },
    #[error("effect family {family} is not configured")]
    MissingFamily { family: String },
    #[error("effect family {family} is invalid: {message}")]
    InvalidMetadata { family: String, message: String },
    #[error("effect family {family} rejected {verb:?}: {message}")]
    Denied {
        family: String,
        verb: AuthorityVerb,
        message: String,
    },
    #[error("a connection needs setup before this call")]
    Setup {
        readiness: Box<runx_contracts::Readiness>,
    },
    /// No connector of a slot can serve the call, and connecting any one of
    /// them would let it: the run waits on the person connecting one.
    #[error("no connector of a slot can serve its call until one is connected")]
    SlotSetup {
        requirement: Box<runx_contracts::SetupRequirement>,
    },
    /// A person declined the approval the call waited on.
    #[error("effect family {family}: {}", no.told("the call"))]
    Declined {
        family: String,
        no: crate::approval::No,
    },
    /// An unsettled attempt of the act, of another intent, holds the call:
    /// it waits on its retry while that attempt, `plan_digest`, settles.
    #[error("effect family {family}: the call is held: {message}")]
    Held {
        family: String,
        plan_digest: String,
        idempotency_key: String,
        message: String,
    },
    /// The provider refused, before it executed, the attempt the call's
    /// claim made (`code`): the call settles refused, and nothing is sent.
    #[error("effect family {family}: its provider refused the attempt ({code}): {message}")]
    Rejected {
        family: String,
        plan_digest: String,
        idempotency_key: String,
        code: String,
        message: String,
    },
    /// The run's money limit doesn't cover the call: it would spend more
    /// than is left, its cost can't be counted, or it quotes a charge in a
    /// run that states no limit.
    #[error("effect family {family} refused a call for its cost: {message}")]
    CostLimitExceeded { family: String, message: String },
    #[error("effect family {family} failed during {operation}: {message}")]
    Failed {
        family: String,
        operation: &'static str,
        message: String,
    },
}
