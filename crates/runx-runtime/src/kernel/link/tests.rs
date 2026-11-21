#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;

fn store() -> (tempfile::TempDir, std::sync::Arc<KernelStore>) {
    let root = tempfile::tempdir().expect("tempdir");
    let store = KernelStore::open(root.path()).expect("store");
    (root, store)
}

fn claim(stream: &str, version: u64) -> ClaimId {
    ClaimId {
        stream: stream.to_owned(),
        version,
        links: true,
    }
}

fn entry(custody: &str, attempted: u64) -> Entry {
    Entry {
        custody: custody.to_owned(),
        attempted,
        sequence: attempted - 1,
    }
}

#[test]
fn a_claim_reads_back_each_attempt_it_linked_in_order() {
    let (_root, store) = store();
    let held = claim("run-1", 3);
    for linked in [entry("sha256:act", 1), entry("sha256:act", 2)] {
        let append = attempted(&store, &held, Role::Act, &linked).unwrap();
        store.append(vec![append]).unwrap();
    }
    assert_eq!(
        entries(&store, &held, Role::Act).unwrap(),
        [entry("sha256:act", 1), entry("sha256:act", 2)]
    );
    // Another claim in the same slot, at a later version, holds none of them.
    assert!(
        entries(&store, &claim("run-1", 5), Role::Act)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_retry_carries_what_its_predecessor_linked_and_appends_after_it() {
    let (_root, store) = store();
    let first = claim("run-1/calls/send@1", 2);
    let append = attempted(&store, &first, Role::Act, &entry("sha256:act", 1)).unwrap();
    store.append(vec![append]).unwrap();
    let retry = claim("run-1/calls/send@1", 4);
    store
        .append(inherited(&store, &first, &retry).unwrap())
        .unwrap();
    assert_eq!(
        entries(&store, &retry, Role::Act).unwrap(),
        [entry("sha256:act", 1)]
    );
    let next = attempted(&store, &retry, Role::Act, &entry("sha256:act", 3)).unwrap();
    store.append(vec![next]).unwrap();
    assert_eq!(
        entries(&store, &retry, Role::Act).unwrap(),
        [entry("sha256:act", 1), entry("sha256:act", 3)]
    );
    // The predecessor's own link is as it was.
    assert_eq!(
        entries(&store, &first, Role::Act).unwrap(),
        [entry("sha256:act", 1)]
    );
}

/// A retry of a claim whose link holds several attempts carries them all in
/// the new claim's one batch, as one event: the store takes one append to
/// each stream in a batch.
#[test]
fn a_retry_carries_several_attempts_in_one_batch() {
    let (_root, store) = store();
    let first = claim("run-1", 2);
    for linked in [entry("sha256:act", 1), entry("sha256:act", 2)] {
        let append = attempted(&store, &first, Role::Act, &linked).unwrap();
        store.append(vec![append]).unwrap();
    }
    let retry = claim("run-1", 4);
    store
        .append(inherited(&store, &first, &retry).unwrap())
        .unwrap();
    assert_eq!(
        entries(&store, &retry, Role::Act).unwrap(),
        [entry("sha256:act", 1), entry("sha256:act", 2)]
    );
    let next = attempted(&store, &retry, Role::Act, &entry("sha256:act", 3)).unwrap();
    store.append(vec![next]).unwrap();
    assert_eq!(entries(&store, &retry, Role::Act).unwrap().len(), 3);
}

#[test]
fn a_link_is_keyed_within_the_stores_limit_however_long_the_claims_stream() {
    let (_root, store) = store();
    let long = claim(&format!("run-1/{}", "x".repeat(600)), 1);
    let append = attempted(&store, &long, Role::Act, &entry("sha256:act", 1)).unwrap();
    store.append(vec![append]).unwrap();
    assert_eq!(entries(&store, &long, Role::Act).unwrap().len(), 1);
}

#[test]
fn a_second_writer_at_the_same_position_is_refused() {
    let (_root, store) = store();
    let held = claim("run-1", 3);
    let one = attempted(&store, &held, Role::Act, &entry("sha256:act", 1)).unwrap();
    let two = attempted(&store, &held, Role::Act, &entry("sha256:act", 2)).unwrap();
    store.append(vec![one]).unwrap();
    assert!(matches!(
        store.append(vec![two]),
        Err(KernelStoreError::Conflict { .. })
    ));
}
