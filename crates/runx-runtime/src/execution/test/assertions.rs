use runx_contracts::{JsonValue, Receipt, ReceiptSchema, RunOutcome, SealReason};
use runx_receipts::{
    ReceiptProofContextProvider, canonical_receipt_body_digest, canonical_receipt_digest,
    verify_receipt_proof,
};

use crate::execution::test::fixtures::{ReceiptExpectation, TestExpectedStatus};
use crate::execution::test::json_assertions::assert_json_expectation;
use crate::execution::test::replay::{TestReplayError, TestReplayOutput};
use crate::receipts::{RuntimeReceiptProofContextProvider, RuntimeReceiptSignaturePolicy};

mod replayed_answers;

use replayed_answers::assert_host_answers_replayed;

#[derive(Clone, Debug, PartialEq)]
pub struct TestReplayReceipt {
    pub receipt_id: String,
    pub subject_uri: String,
    pub state: String,
    pub outcome: RunOutcome,
    pub reason: Option<SealReason>,
    pub act_ids: Vec<String>,
    pub decision_ids: Vec<String>,
    pub child_receipt_uris: Vec<String>,
    pub verification_uris: Vec<String>,
}

pub(super) fn assert_expectations(
    output: &TestReplayOutput,
    signature_policy: RuntimeReceiptSignaturePolicy<'_>,
) -> Result<(), TestReplayError> {
    if let Some(expected_status) = &output.fixture.expect.status {
        // A run that stopped short for a request the case did not answer
        // names it.
        let (expected, actual) = (expected_status.as_str(), output.status.as_str());
        if expected != actual {
            let actual = match output.unanswered.as_slice() {
                [] => actual.to_owned(),
                open => format!("{actual} (unanswered: {})", open.join(", ")),
            };
            assert_equal("expect.status", expected, actual)?;
        }
    }
    if let Some(expected_receipt) = &output.fixture.expect.receipt {
        assert_receipt_expectation(expected_receipt, &output.receipt, signature_policy)?;
    }
    if let Some(expected) = &output.fixture.expect.steps {
        let actual = output
            .steps
            .iter()
            .map(|step| step.step_id.clone())
            .collect::<Vec<_>>();
        assert_list("expect.steps", expected, &actual)?;
    }
    assert_host_answers_replayed(output)?;
    if let Some(expected) = &output.fixture.expect.http_request_counts {
        assert_equal(
            "expect.http_request_counts",
            format!("{expected:?}"),
            format!("{:?}", output.http_request_counts),
        )?;
    }
    if let Some(expectation) = &output.fixture.expect.output {
        let actual = output
            .skill_output
            .as_ref()
            .map_or(JsonValue::Null, |skill_output| skill_output.value.clone());
        assert_json_expectation(expectation, &actual, "expect.output")?;
    }
    for (step_id, expectation) in &output.fixture.expect.step_outputs {
        let actual = output
            .steps
            .iter()
            .find(|step| step.step_id == *step_id)
            .map_or(JsonValue::Null, |step| JsonValue::Object(step.values()));
        assert_json_expectation(
            expectation,
            &actual,
            &format!("expect.step_outputs.{step_id}"),
        )?;
    }
    assert_exchanges_requested(&output.unrequested)
}

/// A case declares only the exchanges its run makes. An exchange no request
/// asked for is a read or a write the case claims and the run never proved,
/// as when a skill skips a write but reads its resource twice.
pub(crate) fn assert_exchanges_requested(unrequested: &[String]) -> Result<(), TestReplayError> {
    if unrequested.is_empty() {
        return Ok(());
    }
    Err(TestReplayError::Mismatch {
        field: "providers.http".to_owned(),
        expected: "every declared exchange requested".to_owned(),
        actual: format!("never requested: {}", unrequested.join(", ")),
    })
}

pub(super) fn status_from_outcome(
    outcome: &RunOutcome,
    waiting: &[crate::execution::run_record::PendingRequest],
) -> TestExpectedStatus {
    match outcome {
        RunOutcome::Completed => TestExpectedStatus::Sealed,
        RunOutcome::Deferred
            if crate::execution::skill_front::requests_need_setup(
                waiting.iter().map(|request| &request.value),
            ) =>
        {
            TestExpectedStatus::NeedsSetup
        }
        RunOutcome::Deferred
            if crate::execution::skill_front::requests_need_approval(
                waiting.iter().map(|request| &request.value),
            ) =>
        {
            TestExpectedStatus::NeedsApproval
        }
        RunOutcome::Deferred => TestExpectedStatus::NeedsAgent,
        RunOutcome::Blocked => TestExpectedStatus::PolicyDenied,
        RunOutcome::Declined => TestExpectedStatus::Declined,
        RunOutcome::TimedOut | RunOutcome::Failed | RunOutcome::Killed | RunOutcome::Superseded => {
            TestExpectedStatus::Failure
        }
    }
}

pub(crate) fn assert_receipt_expectation(
    expected: &ReceiptExpectation,
    actual: &Receipt,
    signature_policy: RuntimeReceiptSignaturePolicy<'_>,
) -> Result<(), TestReplayError> {
    assert_receipt_proof(actual, signature_policy)?;
    assert_equal(
        "expect.receipt.schema",
        schema_name(&expected.schema),
        schema_name(&actual.schema),
    )?;
    if let Some(expected_id) = &expected.receipt_id {
        assert_equal("expect.receipt.receipt_id", expected_id, &actual.id)?;
    }
    let summary = summarize_receipt(actual);
    assert_receipt_identity(expected, &summary)?;
    assert_receipt_lists(expected, &summary)?;
    if let Some(expected_count) = expected.child_receipt_count {
        assert_equal(
            "expect.receipt.child_receipt_count",
            expected_count.to_string(),
            summary.child_receipt_uris.len().to_string(),
        )?;
    }
    assert_receipt_digests(expected, actual)
}

fn assert_receipt_identity(
    expected: &ReceiptExpectation,
    summary: &TestReplayReceipt,
) -> Result<(), TestReplayError> {
    if let Some(expected_subject_uri) = &expected.subject_uri {
        assert_equal(
            "expect.receipt.subject_uri",
            expected_subject_uri,
            &summary.subject_uri,
        )?;
    }
    if let Some(expected_state) = &expected.state {
        assert_equal(
            "expect.receipt.state",
            expected_state.as_str(),
            summary.state.as_str(),
        )?;
    }
    if let Some(expected_outcome) = expected.outcome {
        assert_equal(
            "expect.receipt.outcome",
            expected_outcome.label(),
            summary.outcome.label(),
        )?;
    }
    if let Some(expected_reason) = expected.reason {
        assert_equal(
            "expect.receipt.reason",
            expected_reason.label(),
            summary.reason.map_or("none", SealReason::label),
        )?;
    }
    Ok(())
}

fn assert_receipt_lists(
    expected: &ReceiptExpectation,
    summary: &TestReplayReceipt,
) -> Result<(), TestReplayError> {
    for (field, expected, actual) in [
        (
            "expect.receipt.act_ids",
            &expected.act_ids,
            &summary.act_ids,
        ),
        (
            "expect.receipt.decision_ids",
            &expected.decision_ids,
            &summary.decision_ids,
        ),
        (
            "expect.receipt.child_receipt_uris",
            &expected.child_receipt_uris,
            &summary.child_receipt_uris,
        ),
        (
            "expect.receipt.verification_uris",
            &expected.verification_uris,
            &summary.verification_uris,
        ),
    ] {
        if let Some(expected) = expected {
            assert_list(field, expected, actual)?;
        }
    }
    Ok(())
}

fn assert_receipt_digests(
    expected: &ReceiptExpectation,
    actual: &Receipt,
) -> Result<(), TestReplayError> {
    if let Some(expected_body_digest) = &expected.body_digest {
        let body_digest = canonical_receipt_body_digest(actual).map_err(receipt_digest_error)?;
        assert_equal(
            "expect.receipt.body_digest",
            expected_body_digest,
            body_digest,
        )?;
    }
    if let Some(expected_digest) = &expected.receipt_digest {
        let receipt_digest = canonical_receipt_digest(actual).map_err(receipt_digest_error)?;
        assert_equal(
            "expect.receipt.receipt_digest",
            expected_digest,
            receipt_digest,
        )?;
    }
    Ok(())
}

fn assert_receipt_proof(
    receipt: &Receipt,
    signature_policy: RuntimeReceiptSignaturePolicy<'_>,
) -> Result<(), TestReplayError> {
    let proof_contexts = RuntimeReceiptProofContextProvider::new(signature_policy);
    let context = proof_contexts.proof_context(receipt);
    let verification = verify_receipt_proof(receipt, &context);
    if verification.valid {
        Ok(())
    } else {
        Err(TestReplayError::ReceiptProofInvalid {
            receipt_id: receipt.id.to_string(),
            findings: format!("{:?}", verification.findings),
        })
    }
}

fn receipt_digest_error(error: runx_receipts::ReceiptError) -> TestReplayError {
    TestReplayError::ReceiptDigest {
        message: error.to_string(),
    }
}

fn summarize_receipt(receipt: &Receipt) -> TestReplayReceipt {
    let state = if matches!(receipt.seal.outcome, RunOutcome::Deferred) {
        "deferred".to_owned()
    } else {
        "sealed".to_owned()
    };
    TestReplayReceipt {
        receipt_id: receipt.id.to_string(),
        subject_uri: receipt.subject.reference.uri.clone().into_string(),
        state,
        outcome: receipt.seal.outcome,
        reason: receipt.seal.reason,
        act_ids: receipt.acts.iter().map(|act| act.id.to_string()).collect(),
        decision_ids: receipt
            .decisions
            .iter()
            .map(|decision| decision.decision_id.as_str().to_owned())
            .collect(),
        child_receipt_uris: receipt
            .lineage
            .children
            .iter()
            .map(|reference| reference.uri.clone().into_string())
            .collect(),
        verification_uris: receipt
            .seal
            .criteria
            .iter()
            .flat_map(|binding| binding.verification_refs.iter())
            .map(|reference| reference.uri.clone().into_string())
            .collect(),
    }
}

/// A list asserted whole, in order: an empty expected list asserts there is
/// none.
fn assert_list(
    field: &'static str,
    expected: &[String],
    actual: &[String],
) -> Result<(), TestReplayError> {
    if expected == actual {
        return Ok(());
    }
    assert_equal(field, format!("{expected:?}"), format!("{actual:?}"))
}

fn assert_equal(
    field: impl Into<String>,
    expected: impl AsRef<str>,
    actual: impl AsRef<str>,
) -> Result<(), TestReplayError> {
    let expected = expected.as_ref();
    let actual = actual.as_ref();
    if expected == actual {
        return Ok(());
    }
    Err(TestReplayError::Mismatch {
        field: field.into(),
        expected: expected.to_owned(),
        actual: actual.to_owned(),
    })
}

fn schema_name(schema: &ReceiptSchema) -> &'static str {
    match schema {
        ReceiptSchema::V1 => "runx.receipt.v1",
    }
}

#[cfg(test)]
mod tests {
    use super::assert_list;

    #[test]
    fn an_empty_expected_list_asserts_there_is_none() {
        assert!(assert_list("expect.receipt.act_ids", &[], &[]).is_ok());
        assert!(assert_list("expect.receipt.act_ids", &[], &["act_step".to_owned()]).is_err());
        assert!(
            assert_list(
                "expect.receipt.act_ids",
                &["act_step".to_owned()],
                &["act_step".to_owned()]
            )
            .is_ok()
        );
    }
}
