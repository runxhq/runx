#![allow(clippy::expect_used, clippy::unwrap_used)]

use serde::{Deserialize, Serialize};

use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Ledger {
    Opened { owner: String },
    Moved { amount: u64 },
}

impl StreamEvent for Ledger {
    const KIND: &'static str = "test-ledger";

    fn event_type(&self) -> &'static str {
        match self {
            Self::Opened { .. } => "opened",
            Self::Moved { .. } => "moved",
        }
    }
}

fn store() -> (tempfile::TempDir, Arc<KernelStore>) {
    let root = tempfile::tempdir().expect("tempdir");
    let store = KernelStore::open(root.path()).expect("open");
    (root, store)
}

/// Another process's commit is told wherever it falls among this
/// process's own, by its sequence, however this process's commits land
/// around a look; this process's own never are. A store that went back is
/// another history.
#[test]
fn another_processs_commit_is_told_wherever_it_falls_among_ours() {
    let (_root, store) = store();
    let opened = Ledger::Opened {
        owner: "kam".to_owned(),
    };
    let ours = |keys: &[&str]| {
        store
            .append(
                keys.iter()
                    .map(|&key| Append::kernel(key, Expected::Absent, &opened).unwrap())
                    .collect(),
            )
            .unwrap();
    };
    // Another process's commit, as another writer makes it.
    let theirs = || {
        rusqlite::Connection::open(store.path())
            .unwrap()
            .execute(
                "INSERT INTO kernel_events
                   (stream, key, version, event_type, data, chain, committed_at, sequence, tree)
                 SELECT stream, key || '-elsewhere', version, event_type, data, chain, committed_at,
                        (SELECT MAX(sequence) + 1 FROM kernel_events), tree
                   FROM kernel_events LIMIT 1",
                [],
            )
            .unwrap();
    };
    assert!(!store.moved_elsewhere(0, 0));
    ours(&["a", "b"]);
    ours(&["c"]);
    assert!(!store.moved_elsewhere(0, 3), "three of ours");
    // Ours, then theirs, then ours, all between two looks.
    ours(&["d"]);
    theirs();
    ours(&["e"]);
    assert_eq!(store.position().unwrap(), 6);
    assert!(store.moved_elsewhere(3, 6), "the fifth is theirs");
    assert!(!store.moved_elsewhere(5, 6), "the sixth is ours");
    assert!(store.moved_elsewhere(6, 2), "a store that went back");
}

#[test]
fn appends_read_back_in_order_with_versions() {
    let (_root, store) = store();
    let opened = Ledger::Opened {
        owner: "kam".to_owned(),
    };
    let moved = Ledger::Moved { amount: 5 };
    assert_eq!(
        store
            .append(vec![
                Append::kernel("a", Expected::Absent, &opened).unwrap()
            ])
            .unwrap(),
        vec![1]
    );
    assert_eq!(
        store
            .append(vec![
                Append::kernel("a", Expected::Version(1), &moved).unwrap()
            ])
            .unwrap(),
        vec![2]
    );
    let events = store.read_stream::<Ledger>("a").unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event.event.clone())
            .collect::<Vec<_>>(),
        vec![opened, moved.clone()]
    );
    assert_eq!(store.version::<Ledger>("a").unwrap(), 2);
    assert_eq!(store.version::<Ledger>("missing").unwrap(), 0);
    assert_eq!(store.latest::<Ledger>("a").unwrap().unwrap().event, moved);
    assert!(store.latest::<Ledger>("missing").unwrap().is_none());
}

/// The store's position, read within `depth` more reads, each held while
/// the next begins.
fn within(store: &Arc<KernelStore>, depth: usize) -> u64 {
    store
        .read(|read| {
            Ok::<_, KernelStoreError>(if depth == 0 {
                read.at()
            } else {
                within(store, depth - 1)
            })
        })
        .unwrap()
}

/// A read never waits on another: with more reads held at once than the
/// machine has cores, the next still begins. Two loop passes on a two-core
/// host each held a read and asked for another, and waited on each other
/// for good, and every read after them with them.
#[test]
fn a_read_begins_however_many_reads_are_held() {
    let (_root, store) = store();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
        ])
        .unwrap();
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    assert_eq!(within(&store, cores + 1), store.position().unwrap());
}

/// However many reads were held at once, as many readers stay idle as the
/// machine runs threads at once, and a sweep closes them once no read took
/// one since the sweep before.
#[test]
fn as_many_readers_stay_idle_as_the_machine_runs_at_once_until_none_is_taken() {
    let (_root, store) = store();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
        ])
        .unwrap();
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    within(&store, cores + 3);
    assert_eq!(store.readers.idle_count(), cores);
    store.sweep();
    assert_eq!(
        store.readers.idle_count(),
        cores,
        "taken since the sweep before"
    );
    store.sweep();
    assert_eq!(store.readers.idle_count(), 0);
    within(&store, 0);
    assert_eq!(store.readers.idle_count(), 1);
}

#[test]
fn a_read_sees_committed_state_while_the_local_writer_holds_a_transaction() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (_root, store) = store();
    let append =
        |expected, amount| Append::kernel("a", expected, &Ledger::Moved { amount }).unwrap();
    store.append(vec![append(Expected::Absent, 1)]).unwrap();

    std::thread::scope(|scope| {
        let mut writer = store.lock();
        let pending = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        pending
            .execute("UPDATE kernel_keys SET version = 2 WHERE key = 'a'", [])
            .unwrap();

        let (send, received) = mpsc::channel();
        let store = &store;
        scope.spawn(move || {
            let _ = send.send(store.version::<Ledger>("a"));
        });
        let read = received.recv_timeout(Duration::from_secs(2));
        pending.rollback().unwrap();
        drop(writer);
        assert_eq!(
            read.expect("the read must not wait for the writer")
                .unwrap(),
            1
        );
    });

    store.append(vec![append(Expected::Version(1), 2)]).unwrap();
    assert_eq!(
        store.latest::<Ledger>("a").unwrap().unwrap().event,
        Ledger::Moved { amount: 2 }
    );
}

#[test]
fn a_conflicting_stream_refuses_the_whole_batch() {
    let (_root, store) = store();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
        ])
        .unwrap();
    let error = store
        .append(vec![
            Append::kernel("b", Expected::Absent, &Ledger::Moved { amount: 2 }).unwrap(),
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 3 }).unwrap(),
        ])
        .expect_err("stale expectation");
    assert!(matches!(
        error,
        KernelStoreError::Conflict {
            actual: 1,
            expected: 0,
            ..
        }
    ));
    assert_eq!(
        store.version::<Ledger>("b").unwrap(),
        0,
        "nothing committed"
    );
}

#[test]
fn each_commit_and_driver_here_is_told_with_what_it_wrote_and_a_refused_batch_is_not() {
    let root = tempfile::tempdir().expect("tempdir");
    let paths = crate::paths::RunxPaths::resolve(&Default::default(), root.path());
    let store = KernelStore::for_project(&paths).expect("open");
    // Every store in the process tells one hook: this one hears its own.
    let heard = Arc::new(Mutex::new(Vec::new()));
    {
        let (heard, mine, store) = (
            Arc::clone(&heard),
            store.path().to_path_buf(),
            Arc::clone(&store),
        );
        KernelStore::on_moved(move |path, wrote| {
            if path == mine {
                // Told once the commit is made and its writer let go, so
                // whatever it tells may write at once.
                let free = store.writer.try_lock().is_ok();
                let wrote = wrote
                    .iter()
                    .map(|wrote| (wrote.kind.clone(), wrote.key.clone(), wrote.opened))
                    .collect::<Vec<_>>();
                heard.lock().unwrap().push((free, wrote));
            }
        });
    }
    let moved =
        |key, expected, amount| Append::kernel(key, expected, &Ledger::Moved { amount }).unwrap();
    store.append(vec![moved("a", Expected::Absent, 1)]).unwrap();
    store
        .append(vec![moved("a", Expected::Absent, 2)])
        .expect_err("stale expectation");
    store
        .append(vec![
            moved("a", Expected::Version(1), 3),
            moved("b", Expected::Absent, 4),
        ])
        .unwrap();
    let driver = crate::execution::run_record::DriverLock::acquire(&paths, "run_a").unwrap();
    drop(driver);
    let wrote = |kind: &str, key: &str, opened| (kind.to_owned(), key.to_owned(), opened);
    assert_eq!(
        *heard.lock().unwrap(),
        [
            (true, vec![wrote(Ledger::KIND, "a", true)]),
            (
                true,
                vec![
                    wrote(Ledger::KIND, "a", false),
                    wrote(Ledger::KIND, "b", true)
                ]
            ),
            (true, vec![wrote("run", "run_a", false)]),
            (true, vec![wrote("run", "run_a", false)]),
        ],
        "one telling each commit and each driver's beginning and end, with what moved, none for the refused batch"
    );
}

#[test]
fn a_read_notes_what_it_read_of_a_store_so_only_a_commit_there_moves_it() {
    let (_root, store) = store();
    let moved =
        |key, expected, amount| Append::kernel(key, expected, &Ledger::Moved { amount }).unwrap();
    store
        .append(vec![moved("a/1", Expected::Absent, 1)])
        .unwrap();
    let wrote = |key: &str, opened| {
        [Wrote {
            kind: Ledger::KIND.to_owned(),
            key: key.to_owned(),
            opened,
        }]
    };
    let read = |read: &dyn Fn(&Read<'_>) -> Result<(), KernelStoreError>| {
        let (done, noted) = noting(|| store.read(|at| read(at)));
        done.unwrap();
        noted
            .by_store()
            .remove(&store.key())
            .expect("the store was read")
    };
    let tree = read(&|at| at.version::<Ledger>("a/1").map(drop));
    assert!(tree.moved_by(&wrote("a/2", true)), "its tree moved");
    assert!(!tree.moved_by(&wrote("b", true)), "another tree moved");
    let kind = read(&|at| at.heads::<Ledger>(None, 10).map(drop));
    assert!(
        kind.moved_by(&wrote("b", false)),
        "a head of its kind moved"
    );
    let placed = read(&|_| Ok(()));
    assert!(placed.is_empty() && !placed.moved_by(&wrote("a/1", false)));
    // Nothing asks outside: a read notes nothing.
    assert!(noting(|| ()).1.by_store().is_empty());
}

#[test]
fn a_batch_spans_streams_atomically() {
    let (_root, store) = store();
    let versions = store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
            Append::kernel("b", Expected::Absent, &Ledger::Moved { amount: 2 }).unwrap(),
        ])
        .unwrap();
    assert_eq!(versions, vec![1, 1]);
    let heads = store.heads::<Ledger>(None, 10).unwrap();
    assert_eq!(
        heads
            .iter()
            .map(|head| head.key.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
}

#[test]
fn rewritten_history_fails_the_chain() {
    let (_root, store) = store();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
        ])
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE kernel_events SET data = ?1 WHERE key = 'a'",
            params![br#"{"type":"moved","amount":999}"#.to_vec()],
        )
        .unwrap();
    assert!(matches!(
        store.read_stream::<Ledger>("a"),
        Err(KernelStoreError::Integrity { version: 1, .. })
    ));
    assert!(matches!(
        store.latest::<Ledger>("a"),
        Err(KernelStoreError::Integrity { version: 1, .. })
    ));
}

#[test]
fn an_event_type_must_match_its_typed_payload() {
    let (_root, store) = store();
    let mut append = Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap();
    append.event_type = "opened".into();
    store.append(vec![append]).unwrap();
    assert!(matches!(
        store.latest::<Ledger>("a"),
        Err(KernelStoreError::Integrity { version: 1, .. })
    ));
    assert!(matches!(
        store.read_stream::<Ledger>("a"),
        Err(KernelStoreError::Integrity { version: 1, .. })
    ));
}

#[test]
fn a_single_decision_can_cover_a_full_batch_of_requests() {
    let (_root, store) = store();
    let batch = (0..=super::MAX_BATCH)
        .map(|index| {
            let expected = if index == 0 {
                Expected::Absent
            } else {
                Expected::Version(index as u64)
            };
            Append::kernel("run", expected, &Ledger::Moved { amount: 1 }).unwrap()
        })
        .collect();
    let written = store
        .append_series_while::<Ledger>("inbox", 0, batch, super::Durability::Durable)
        .unwrap();
    assert_eq!(written.len(), super::MAX_BATCH + 1);
    assert_eq!(
        store.version::<Ledger>("run").unwrap(),
        written.len() as u64
    );
}

/// A batch made on what a stream tree held commits only while the tree
/// stands where it was read: a commit anywhere in it since, a child's
/// stream among them, refuses the batch as moved and writes none of it.
#[test]
fn a_batch_made_on_a_tree_commits_only_while_the_tree_stands_where_it_was_read() {
    let (_root, store) = store();
    let opened = Ledger::Opened {
        owner: "kam".to_owned(),
    };
    store
        .append(vec![
            Append::kernel("run_a", Expected::Absent, &opened).unwrap(),
        ])
        .unwrap();
    let read = store.tree_sequence::<Ledger>("run_a").unwrap();
    store
        .append(vec![
            Append::kernel("run_a/child", Expected::Absent, &opened).unwrap(),
        ])
        .unwrap();
    let moved = Ledger::Moved { amount: 1 };
    let made_on_the_read = || {
        store.append_while::<Ledger>(
            "run_a",
            read,
            vec![Append::kernel("run_a", Expected::Version(1), &moved).unwrap()],
        )
    };
    assert!(matches!(
        made_on_the_read(),
        Err(KernelStoreError::Moved { .. })
    ));
    assert_eq!(
        store.version::<Ledger>("run_a").unwrap(),
        1,
        "nothing was written"
    );
    let now = store.tree_sequence::<Ledger>("run_a").unwrap();
    assert_eq!(
        store
            .append_while::<Ledger>(
                "run_a",
                now,
                vec![Append::kernel("run_a", Expected::Version(1), &moved).unwrap()],
            )
            .unwrap(),
        vec![2]
    );
}

#[test]
fn a_foreign_database_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(KERNEL_STORE_FILE);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("CREATE TABLE runx_events (id INTEGER PRIMARY KEY);")
        .unwrap();
    drop(connection);
    assert!(matches!(
        KernelStore::open(root.path()),
        Err(KernelStoreError::Foreign { .. })
    ));
}

/// A `kernel.sqlite` beside the store is a file this runx never opens. Its
/// store is `KERNEL_STORE_FILE`, opened and written as though the other
/// weren't there, and the other is left as it was, with nothing beside it.
/// It isn't a database at all here, so any open of it would fail.
#[test]
fn a_kernel_sqlite_beside_the_store_is_never_opened() {
    let root = tempfile::tempdir().unwrap();
    let other = root.path().join("kernel.sqlite");
    std::fs::write(&other, "not a database").unwrap();

    let store = KernelStore::open(root.path()).unwrap();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
        ])
        .unwrap();

    assert_eq!(store.path().file_name().unwrap(), KERNEL_STORE_FILE);
    assert_eq!(store.version::<Ledger>("a").unwrap(), 1);
    assert_eq!(std::fs::read(&other).unwrap(), b"not a database");
    let beside = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("kernel.sqlite"))
        .collect::<Vec<_>>();
    assert_eq!(beside, ["kernel.sqlite"]);
}

#[test]
fn receipt_destination_does_not_split_workspace_state() {
    let workspace = tempfile::tempdir().unwrap();
    let mut first_env = std::collections::BTreeMap::new();
    first_env.insert(
        crate::paths::RUNX_RECEIPT_DIR_ENV.to_owned(),
        workspace
            .path()
            .join("first-receipts")
            .display()
            .to_string(),
    );
    let first = KernelStore::for_project(&crate::paths::RunxPaths::resolve(
        &first_env,
        workspace.path(),
    ))
    .unwrap();
    first
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
        ])
        .unwrap();

    let mut second_env = first_env;
    second_env.insert(
        crate::paths::RUNX_RECEIPT_DIR_ENV.to_owned(),
        workspace
            .path()
            .join("second-receipts")
            .display()
            .to_string(),
    );
    let second = KernelStore::for_project(&crate::paths::RunxPaths::resolve(
        &second_env,
        workspace.path(),
    ))
    .unwrap();
    assert_eq!(first.path(), second.path());
    assert_eq!(second.version::<Ledger>("a").unwrap(), 1);
    assert_eq!(
        first.path(),
        workspace
            .path()
            .canonicalize()
            .unwrap()
            .join(".runx/kernel-v2.sqlite")
    );
}

#[test]
fn blobs_commit_with_their_event_and_are_stored_once() {
    let (_root, store) = store();
    let blob = Blob::json(&serde_json::json!({"step": "plan", "output": [1, 2, 3]})).unwrap();
    let digest = blob.digest().to_owned();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 })
                .unwrap()
                .with_blobs([blob.clone()]),
            Append::kernel("b", Expected::Absent, &Ledger::Moved { amount: 2 })
                .unwrap()
                .with_blobs([blob]),
        ])
        .unwrap();
    let value: serde_json::Value = store.blob_json(&digest).unwrap();
    assert_eq!(value["step"], "plan");
    let bytes = store.blob(&digest).unwrap();
    let size = i64::try_from(bytes.len()).unwrap();
    assert_eq!(store.blob_up_to(&digest, size - 1).unwrap(), None);
    assert_eq!(store.blob_up_to(&digest, size).unwrap(), Some(bytes));

    let count: i64 = store
        .lock()
        .query_row("SELECT count(*) FROM kernel_blobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn a_refused_batch_stores_no_blob() {
    let (_root, store) = store();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
        ])
        .unwrap();
    let blob = Blob::new(b"orphan".to_vec());
    let digest = blob.digest().to_owned();
    assert!(matches!(
        store.append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 2 })
                .unwrap()
                .with_blobs([blob]),
        ]),
        Err(KernelStoreError::Conflict { .. })
    ));
    assert!(matches!(
        store.blob(&digest),
        Err(KernelStoreError::BlobIntegrity { .. })
    ));
}

#[test]
fn a_tampered_blob_fails_its_digest() {
    let (_root, store) = store();
    let blob = Blob::new(b"original".to_vec());
    let digest = blob.digest().to_owned();
    store
        .append(vec![
            Append::kernel("a", Expected::Absent, &Ledger::Moved { amount: 1 })
                .unwrap()
                .with_blobs([blob]),
        ])
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE kernel_blobs SET data = ?1 WHERE digest = ?2",
            params![b"tampered".to_vec(), digest],
        )
        .unwrap();
    assert!(matches!(
        store.blob(&digest),
        Err(KernelStoreError::BlobIntegrity { .. })
    ));
}

#[test]
fn recent_heads_page_newest_first() {
    let (_root, store) = store();
    for key in ["a", "b", "c"] {
        store
            .append(vec![
                Append::kernel(key, Expected::Absent, &Ledger::Moved { amount: 1 }).unwrap(),
            ])
            .unwrap();
    }
    store
        .append(vec![
            Append::kernel("a", Expected::Version(1), &Ledger::Moved { amount: 2 }).unwrap(),
        ])
        .unwrap();
    let first = store.recent_heads::<Ledger>(None, 2, None, false).unwrap();
    assert_eq!(
        first
            .iter()
            .map(|head| head.key.as_str())
            .collect::<Vec<_>>(),
        ["a", "c"]
    );
    let rest = store
        .recent_heads::<Ledger>(first.last(), 2, None, false)
        .unwrap();
    assert_eq!(
        rest.iter()
            .map(|head| head.key.as_str())
            .collect::<Vec<_>>(),
        ["b"]
    );
}

#[test]
fn heads_committed_in_one_instant_page_once_each_newest_first() {
    let (_root, store) = store();
    // One batch commits every append at the same instant, so the stamp ties;
    // the keys run against the commit order.
    store
        .append(
            ["m", "z", "a"]
                .into_iter()
                .map(|key| Append::kernel(key, Expected::Absent, &Ledger::Moved { amount: 1 }))
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
        )
        .unwrap();
    let mut paged = Vec::new();
    let mut before = None;
    loop {
        let page = store
            .recent_heads::<Ledger>(before.as_ref(), 1, None, false)
            .unwrap();
        let Some(head) = page.into_iter().next() else {
            break;
        };
        paged.push(head.key.clone());
        before = Some(head);
    }
    assert_eq!(paged, ["a", "z", "m"]);
}

#[test]
fn open_runs_use_a_partial_index_on_existing_stores() {
    use rusqlite::StatementStatus;

    let (root, store) = store();
    // Drop just the derived index to reproduce a version-5 database from an
    // older binary. Keep answers, child streams, and evaluations represented.
    store
        .lock()
        .execute_batch(
            "
        DROP INDEX kernel_open_runs;
        INSERT INTO kernel_keys VALUES
            ('run', 'queued', 1, 'started', '', '', 1),
            ('run', 'answered', 2, 'answered', '', '', 2),
            ('run', 'queued/child', 1, 'child_started', '', '', 3),
            ('run', 'fixture', 1, 'evaluation_started', '', '', 4);
        INSERT INTO kernel_events VALUES
            ('run', 'queued', 1, 'started', '', '', '', 1, 'queued'),
            ('run', 'answered', 1, 'started', '', '', '', 2, 'answered');
    ",
        )
        .unwrap();
    drop(store);
    let store = std::thread::scope(|scope| {
        let path = root.path();
        let first = scope.spawn(|| KernelStore::open(path));
        let second = KernelStore::open(path).unwrap();
        assert!(Arc::ptr_eq(&first.join().unwrap().unwrap(), &second));
        second
    });
    assert_eq!(store.open_run_keys().unwrap(), ["queued", "answered"]);
    let statement_work = || {
        let connection = store.lock();
        let mut statement = connection.prepare(OPEN_RUN_HEADS).unwrap();
        let keys = statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(keys, ["queued", "answered"]);
        statement.get_status(StatementStatus::VmStep)
    };
    let before = statement_work();
    store
        .lock()
        .execute_batch(
            "
        WITH RECURSIVE sealed(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM sealed WHERE n < 50000)
        INSERT INTO kernel_keys
        SELECT 'run', 'sealed-' || n, 2, 'sealed', '', '', 4 + n FROM sealed;
    ",
        )
        .unwrap();
    assert_eq!(
        statement_work(),
        before,
        "recovery performs no extra query work for sealed history"
    );
    assert_eq!(
        store
            .lock()
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        STORE_VERSION,
    );
    store
        .lock()
        .execute(
            "UPDATE kernel_keys SET event_type = 'sealed' WHERE stream = 'run' AND key = 'queued'",
            [],
        )
        .unwrap();
    assert_eq!(store.open_run_keys().unwrap(), ["answered"]);
}

#[test]
fn a_store_closes_when_its_last_holder_drops_it() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let store = KernelStore::open(root.path())?;
    let shared = KernelStore::open(root.path())?;
    assert!(Arc::ptr_eq(&store, &shared), "holders share one connection");
    let closed = Arc::downgrade(&store);
    drop((store, shared));
    assert!(closed.upgrade().is_none(), "the cache keeps no store alive");
    let reopened = KernelStore::open(root.path())?;
    assert_eq!(reopened.path(), closed_path(&root)?);
    Ok(())
}

fn closed_path(root: &tempfile::TempDir) -> Result<PathBuf, std::io::Error> {
    Ok(root.path().canonicalize()?.join(KERNEL_STORE_FILE))
}

fn moves(store: &KernelStore, key: &str, count: u64) {
    for amount in 1..=count {
        let expected = match amount {
            1 => Expected::Absent,
            _ => Expected::Version(amount - 1),
        };
        store
            .append(vec![
                Append::kernel(key, expected, &Ledger::Moved { amount }).unwrap(),
            ])
            .unwrap();
    }
}

#[test]
fn a_ranged_read_returns_what_follows_its_anchor() {
    let (_root, store) = store();
    moves(&store, "a", 5);
    let versions = |events: Vec<Recorded<Ledger>>| {
        events.iter().map(|event| event.version).collect::<Vec<_>>()
    };
    assert_eq!(
        versions(store.read_after::<Ledger>("a", 0, 10).unwrap()),
        [1, 2, 3, 4, 5]
    );
    assert_eq!(
        versions(store.read_after::<Ledger>("a", 2, 10).unwrap()),
        [3, 4, 5]
    );
    assert_eq!(
        versions(store.read_after::<Ledger>("a", 2, 2).unwrap()),
        [3, 4]
    );
    assert!(store.read_after::<Ledger>("a", 5, 10).unwrap().is_empty());
    assert!(
        store
            .read_after::<Ledger>("missing", 0, 10)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        store.read_after::<Ledger>("a", 9, 10),
        Err(KernelStoreError::Integrity { version: 9, .. })
    ));
}

#[test]
fn a_ranged_read_fails_a_rewritten_event_after_its_anchor() {
    let (_root, store) = store();
    moves(&store, "a", 3);
    store
        .lock()
        .execute(
            "UPDATE kernel_events SET data = ?1 WHERE key = 'a' AND version = 3",
            params![br#"{"type":"moved","amount":999}"#.to_vec()],
        )
        .unwrap();
    assert!(matches!(
        store.read_after::<Ledger>("a", 1, 10),
        Err(KernelStoreError::Integrity { version: 3, .. })
    ));
}

#[test]
fn a_tree_holds_its_root_and_descendants_only() {
    let (_root, store) = store();
    for key in [
        "run", "run/a", "run/a/0", "run/b", "run-x", "run.x", "run0", "runx", "ru",
    ] {
        moves(&store, key, 1);
    }
    let keys = store
        .tree_heads::<Ledger>("run")
        .unwrap()
        .into_iter()
        .map(|head| head.key)
        .collect::<Vec<_>>();
    assert_eq!(keys, ["run", "run/a", "run/a/0", "run/b"]);
    assert!(store.tree_heads::<Ledger>("missing").unwrap().is_empty());
}

/// A store a version 6 runx kept is carried forward when this runx opens it:
/// a copy of it as it stood is kept beside it, still version 6 and whole, its
/// rows read as they were, and opening it again keeps no second copy.
#[test]
fn a_store_an_earlier_runx_kept_is_carried_forward_with_a_copy_beside_it() {
    let root = tempfile::tempdir().unwrap();
    {
        let store = KernelStore::open(root.path()).unwrap();
        moves(&store, "a", 3);
    }
    let path = root.path().join(KERNEL_STORE_FILE);
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 6)
        .unwrap();
    let version = |path: &std::path::Path| -> i64 {
        rusqlite::Connection::open(path)
            .unwrap()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    };
    let copies = || {
        let mut copies = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(&format!("{KERNEL_STORE_FILE}.v")))
            .collect::<Vec<_>>();
        copies.sort();
        copies
    };

    {
        let store = KernelStore::open(root.path()).unwrap();
        assert_eq!(store.version::<Ledger>("a").unwrap(), 3);
        moves(&store, "b", 1);
    }
    assert_eq!(version(&path), STORE_VERSION);
    let kept = copies();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        kept[0].starts_with(&format!("{KERNEL_STORE_FILE}.v6-")),
        "{kept:?}"
    );
    let copy = root.path().join(&kept[0]);
    assert_eq!(version(&copy), 6);
    let rows: i64 = rusqlite::Connection::open(&copy)
        .unwrap()
        .query_row("SELECT count(*) FROM kernel_events", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 3, "the copy is the store as it stood");
    KernelStore::open(root.path()).unwrap();
    assert_eq!(
        copies(),
        kept,
        "a store carried already keeps no second copy"
    );
}

/// Several openers of one store a version 6 runx kept, as a busy
/// workspace's are, all open it carried forward, each reading its rows.
#[test]
fn openers_of_one_earlier_store_all_open_it_carried_forward() {
    let root = tempfile::tempdir().unwrap();
    {
        let store = KernelStore::open(root.path()).unwrap();
        moves(&store, "a", 2);
    }
    let path = root.path().join(KERNEL_STORE_FILE);
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 6)
        .unwrap();
    let together = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                together.wait();
                let store = KernelStore::open(root.path()).unwrap();
                assert_eq!(store.version::<Ledger>("a").unwrap(), 2);
            });
        }
    });
    let version: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, STORE_VERSION);
}

/// A store runx 0.11 wrote, version 2, is from before 0.12: it refuses to
/// open, says to move it aside, and is left as it was, its rows unread.
#[test]
fn a_store_from_before_0_12_refuses_to_open_and_is_left_as_it_was() {
    let root = tempfile::tempdir().unwrap();
    {
        let store = KernelStore::open(root.path()).unwrap();
        moves(&store, "a", 3);
    }
    let path = root.path().join(KERNEL_STORE_FILE);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "DROP INDEX kernel_keys_recent;
             ALTER TABLE kernel_keys RENAME COLUMN stream TO kind;
             ALTER TABLE kernel_events RENAME COLUMN stream TO kind;
             ALTER TABLE kernel_keys RENAME TO kernel_streams;
             CREATE INDEX kernel_streams_recent ON kernel_streams (kind, updated_at, key);
             PRAGMA user_version = 2;",
        )
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let refused = KernelStore::open(root.path()).err().unwrap();
    assert!(
        matches!(refused, KernelStoreError::BeforeThisRunx { .. }),
        "{refused}"
    );
    let message = refused.to_string();
    assert!(message.contains("earlier runx"), "{message}");
    assert!(message.contains("move it aside"), "{message}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "nothing is migrated");
}

#[test]
fn each_commit_is_one_durable_write_and_a_refused_batch_none() {
    let test = concat!(
        module_path!(),
        "::each_commit_is_one_durable_write_and_a_refused_batch_none"
    );
    let durable = crate::work_counts::alone(test, || {
        let (_root, store) = store();
        let opened = Ledger::Opened {
            owner: "kam".to_owned(),
        };
        let moved = Ledger::Moved { amount: 5 };
        let before = crate::work_counts::snapshot().durable_writes;
        store
            .append(vec![
                Append::kernel("a", Expected::Absent, &opened).unwrap(),
            ])
            .unwrap();
        store
            .append(vec![
                Append::kernel("a", Expected::Version(1), &moved).unwrap(),
                Append::kernel("b", Expected::Absent, &opened).unwrap(),
            ])
            .unwrap();
        let refused = store.append(vec![Append::kernel("a", Expected::Absent, &moved).unwrap()]);
        assert!(refused.is_err());
        crate::work_counts::snapshot().durable_writes - before
    });
    assert_eq!(
        durable, 2,
        "two commits, and the refused batch committed nothing"
    );
}

#[test]
fn the_store_syncs_its_commits_and_checkpoints_with_the_full_flush() {
    let (_root, store) = store();
    let connection = store.lock();
    for pragma in ["fullfsync", "checkpoint_fullfsync"] {
        let on: i64 = connection
            .pragma_query_value(None, pragma, |row| row.get(0))
            .unwrap();
        assert_eq!(on, 1, "{pragma}");
    }
}

/// Heads laid down straight in the store, `stream`'s `count` of them, the
/// `n`th committed `n`th and advanced `n` seconds into 2026.
fn heads(store: &KernelStore, stream: &str, count: u32) {
    store
        .lock()
        .execute(
            "WITH RECURSIVE n(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM n WHERE n < ?2)
             INSERT INTO kernel_keys
             SELECT ?1, 'run-' || n, 1, 'started', '',
                    strftime('%Y-%m-%dT%H:%M:%fZ', 1767225600 + n, 'unixepoch'), n FROM n",
            rusqlite::params![stream, count],
        )
        .unwrap();
}

/// A listing back to a time pages through the heads that advanced since
/// it, newest commit first, from the first commit of any of them: a head a
/// writer stamped before the time it committed after is passed over, and a
/// time no head advanced since lists none.
#[test]
fn a_listing_back_to_a_time_reads_the_heads_from_the_first_that_moved_since() {
    let (_root, store) = store();
    heads(&store, Ledger::KIND, 10);
    // Stamped at the third second, committed eighth.
    store
        .lock()
        .execute(
            "UPDATE kernel_keys SET updated_at = '2026-01-01T00:00:03.000Z' WHERE key = 'run-8'",
            [],
        )
        .unwrap();
    let since = store
        .moved_since::<Ledger>("2026-01-01T00:00:05.000Z")
        .unwrap();
    assert_eq!(since.from, Some(5));
    let mut listed = Vec::new();
    let mut cursor = None;
    loop {
        let page = store
            .recent_heads::<Ledger>(cursor.as_ref(), 2, Some(&since), false)
            .unwrap();
        let Some(last) = page.last().cloned() else {
            break;
        };
        listed.extend(page.into_iter().map(|head| head.sequence));
        cursor = Some(last);
    }
    assert_eq!(listed, [10, 9, 7, 6, 5]);
    let none = store
        .moved_since::<Ledger>("2026-01-02T00:00:00.000Z")
        .unwrap();
    assert_eq!(none.from, None);
    assert!(
        store
            .recent_heads::<Ledger>(None, 2, Some(&none), false)
            .unwrap()
            .is_empty()
    );
}

/// A page of heads is one range of them by commit: the last page of a long
/// history costs what the first does, and a listing back to a time reads no
/// head before the first that moved since it.
#[test]
fn a_page_of_heads_costs_the_same_however_deep_or_far_back() {
    use rusqlite::StatementStatus;
    let (_root, store) = store();
    heads(&store, Ledger::KIND, 20_000);
    let page_work = |from: i64, before: i64, since: Option<&str>| {
        let connection = store.lock();
        let mut statement = connection.prepare(RECENT_HEADS).unwrap();
        let rows = statement
            .query_map(
                rusqlite::params![Ledger::KIND, from, before, false, since, 200],
                |row| row.get::<_, i64>(4),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        (rows.len(), statement.get_status(StatementStatus::VmStep))
    };
    let (first, first_work) = page_work(0, i64::MAX, None);
    let (last, last_work) = page_work(0, 201, None);
    assert_eq!((first, last), (200, 200));
    assert_eq!(last_work, first_work, "the last page walks no newer head");
    let since = store
        .moved_since::<Ledger>("2026-01-01T05:30:00.000Z")
        .unwrap();
    let from = i64::try_from(since.from.unwrap()).unwrap();
    let (back, back_work) = page_work(from, i64::MAX, Some(since.at));
    assert_eq!(back, 200);
    assert!(
        back_work <= first_work * 2,
        "{back_work} against {first_work}"
    );
    let (rest, rest_work) = page_work(from, from + 50, Some(since.at));
    assert_eq!(rest, 50);
    assert!(rest_work < first_work, "the history before is never read");
}
