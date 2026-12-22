//! A run's answer inbox (vocabulary-and-loops.md, "Answers reach a busy run
//! through an inbox"). A person's answer needs the run's driver, which a
//! session working another lead's turn holds, so a resume brought while a
//! driver lives writes its answers here, and the driver applies them between
//! its actions. Each delivery is checked against what the run waits on, its
//! digests and lanes, as it's written and again as it's applied.

use crate::kernel::store::Source;
use serde::{Deserialize, Serialize};

use crate::execution::orchestrator::Answers;

use crate::kernel::store::{Append, Expected, KernelStore, KernelStoreError, StreamEvent, tree_of};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum InboxEvent {
    /// A resume's answers, as its host bound them to what the run waited
    /// on, and who they came from.
    Delivered { answers: Box<Answers> },
}

impl StreamEvent for InboxEvent {
    const KIND: &'static str = "inbox";

    fn event_type(&self) -> &'static str {
        "delivered"
    }
}

/// Deliver `answers` to run `run_id`'s inbox, after every delivery before
/// it, only while the run's tree stands at `standing`, its last commit as the
/// waits the answers were checked against were read. Anything committed to
/// the run since, its driver moving on, its seal or its close, refuses the
/// delivery as moved.
pub(crate) fn deliver(
    store: &KernelStore,
    run_id: &str,
    answers: &Answers,
    standing: u64,
) -> Result<(), KernelStoreError> {
    let expected = match store.version::<InboxEvent>(run_id)? {
        0 => Expected::Absent,
        version => Expected::Version(version),
    };
    store.append_while::<super::RunEvent>(
        tree_of(run_id),
        standing,
        vec![Append::kernel(
            run_id,
            expected,
            &InboxEvent::Delivered {
                answers: Box::new(answers.clone()),
            },
        )?],
    )?;
    Ok(())
}

/// What was delivered to run `run_id` after version `after`, in the order
/// it was delivered, and the version read through.
pub(crate) fn delivered_after(
    store: &impl Source,
    run_id: &str,
    after: u64,
) -> Result<(u64, Vec<(u64, Answers)>), KernelStoreError> {
    let delivered = store.read_all_after::<InboxEvent>(run_id, after)?;
    let through = delivered.last().map_or(after, |recorded| recorded.version);
    Ok((
        through,
        delivered
            .into_iter()
            .map(|recorded| match recorded.event {
                InboxEvent::Delivered { answers } => (recorded.sequence, *answers),
            })
            .collect(),
    ))
}

/// A fresh driver rereads the inbox. A later direct decision for one
/// request must not discard the other decisions in the same envelope.
#[derive(Default)]
pub(crate) struct DecisionOrder {
    pub(crate) requests: std::collections::BTreeMap<(String, String), u64>,
    pub(crate) standing: u64,
}

pub(crate) fn decision_order(
    store: &impl Source,
    root: &str,
) -> Result<DecisionOrder, KernelStoreError> {
    use super::RunEvent;
    let mut order = DecisionOrder::default();
    for key in store.tree_keys_with::<RunEvent>(root, super::ANSWERED)? {
        for recorded in store.read_stream::<RunEvent>(&key)? {
            if let RunEvent::Answered(answer) = recorded.event {
                order.requests.insert(
                    (answer.request_id, answer.request_digest),
                    recorded.sequence,
                );
            }
        }
    }
    if !store
        .tree_keys_with::<RunEvent>(root, "standing")?
        .is_empty()
    {
        for recorded in store.read_stream::<RunEvent>(root)? {
            if matches!(recorded.event, RunEvent::Standing(_)) {
                order.standing = recorded.sequence;
            }
        }
    }
    Ok(order)
}
