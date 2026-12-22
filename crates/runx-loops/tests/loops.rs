//! Loops over real runs: a skill's method, woken by the person, its clock
//! and its own proposals, the skill's one record whichever loop runs it,
//! its failures retried and then paused (the loop contract §5 to §8, §17).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use runx_contracts::views::{
    FailingWhat, HostStatus, LoopAction, LoopStateName, WaitsOn, WakeKind,
};
use runx_loops::{
    Edit, Ending, Host, LastCheck, LoopError, LoopName, Loops, PersonRunStart, Range, Status,
    Trouble,
};
use runx_runtime::orchestrator::LocalOrchestrator;
use runx_runtime::run_record::RunWaits;

/// A loop's day as a test reads it: at one moment of the loops' store.
fn today_part(
    loops: &Loops,
    workspace: &str,
    host: &Host,
    day: Range,
    seen: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<runx_contracts::views::TodayView, LoopError> {
    loops.moment(|read| runx_loops::today_part(loops, read, workspace, host, day, seen, now))
}

/// A loop in full as a test reads it: at one moment of the loops' store.
fn loop_view(
    loops: &Loops,
    workspace: &str,
    name: &LoopName,
    host: &Host,
    now: DateTime<Utc>,
) -> Result<runx_contracts::views::LoopView, LoopError> {
    loops.moment(|read| runx_loops::loop_view(loops, read, workspace, name, host, now))
}

/// The loops' lanes over `range` as a test reads them: at one moment.
fn schedule_lanes(
    loops: &Loops,
    workspace: &str,
    range: Range,
) -> Result<
    (
        runx_contracts::views::Position,
        Vec<runx_contracts::views::ScheduleLane>,
    ),
    LoopError,
> {
    loops.moment(|read| {
        runx_loops::schedule_lanes(loops, read, workspace, range, runx_loops::Coming::InRange)
    })
}

/// The person these tests act as, at this machine's terminal.
fn kam() -> runx_contracts::Actor {
    runx_contracts::Actor::person_at_terminal("kam".into())
}

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The always-on runx off, with nothing it can't do.
fn off() -> Host {
    Host {
        status: HostStatus {
            on: false,
            status: "runx is off".to_owned(),
        },
        troubles: Vec::new(),
    }
}

/// A skill whose `tick` counts what woke it in its own `ticks` stream and
/// proposes its next wake; `fail` fails when told to.
fn write_skill(root: &Path) -> TestResult {
    let dir = root.join("skills/ticker");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: ticker\ndescription: Counts what wakes it.\n---\n\nCounts.\n",
    )?;
    std::fs::write(
        dir.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  tick:
    answers: messages
    inputs:
      label: {type: string}
      fail: {type: boolean, optional: true}
      drift: {type: boolean, optional: true}
    steps:
      - id: tick
        script: {module: tick.mjs, export: tick}
        inputs: {label: $input.label, fail: $input.fail, drift: $input.drift}
        calls:
          operations: [store/key.inspect, store/events.append]
        max_calls: 20
        outputs:
          loop: {type: object}
          count: {type: integer}
          kinds: {type: array, items: {type: string}}
          brief: {type: string}
          late: {type: object, optional: true}
          last: {type: string, optional: true}
          said: {type: array, items: {type: string}, optional: true}
  tick_then_fail:
    inputs:
      label: {type: string}
    steps:
      - id: tick
        script: {module: tick.mjs, export: tick}
        inputs: {label: $input.label}
        calls:
          operations: [store/key.inspect, store/events.append]
        max_calls: 20
        outputs:
          loop: {type: object}
          count: {type: integer}
          kinds: {type: array, items: {type: string}}
          brief: {type: string}
          late: {type: object, optional: true}
          last: {type: string, optional: true}
          said: {type: array, items: {type: string}, optional: true}
      - id: fail
        script: {module: tick.mjs, export: tick}
        inputs: {label: $input.label, fail: true}
        max_calls: 1
        outputs:
          loop: {type: object}
"#,
    )?;
    std::fs::write(
        dir.join("tick.mjs"),
        r#"export async function tick(ctx, { label, fail, drift }) {
  if (fail) throw new Error("told to fail");
  const entries = ctx.context.current;
  const wake = entries.find((entry) => entry.type === "runx.loop.wake").data;
  const batch = entries.find((entry) => entry.type === "runx.loop.batch").data;
  const seen = (await ctx.operation("store/key.inspect", { stream: "ticks", key: label }))?.provider_operation?.result;
  let version = seen?.version ?? 0;
  for (const event of batch.events) {
    const appended = await ctx.operation(
      "store/events.append",
      { stream: "ticks", key: label, expected_version: version, type: "tick.counted", data: { kind: event.kind, identity: event.identity } },
      { idempotency_key: `tick:${label}:${event.identity}` },
    );
    version = appended?.provider_operation?.result?.version ?? version + 1;
  }
  const at = new Date(Date.parse(wake.now) + 10 * 60 * 1000).toISOString();
  // A skill that drifted from the loop result's shape: one notice, as an
  // older shape had it.
  if (drift) return { loop: { changed: true, notice: { text: `${label} counted ${version}` } }, count: version, kinds: [], brief: wake.brief };
  return {
    loop: {
      changed: true,
      wake: { at, why: "check again" },
      notices: [{ text: `${label} counted ${version}` }],
    },
    count: version,
    kinds: batch.events.map((event) => event.kind),
    brief: wake.brief,
    ...(wake.late ? { late: wake.late } : {}),
    last: entries[entries.length - 1].type,
    said: (entries.find((entry) => entry.type === "runx.loop.message")?.data.messages ?? []).map((message) => message.text),
  };
}
"#,
    )?;
    Ok(())
}

/// The workspace at `root`'s loops, its conversation `runx`, as runx opens
/// them.
/// A person's `loop.new` of `name` from the method it calls, its brief,
/// inputs and wakes, made the one way the control command makes it.
trait Calling {
    fn create_calling(
        &self,
        name: &LoopName,
        calls: &str,
        brief: &str,
        inputs: runx_contracts::JsonObject,
        on: Vec<runx_contracts::JsonValue>,
    ) -> Result<String, runx_loops::LoopError>;
}

impl Calling for Loops {
    fn create_calling(
        &self,
        name: &LoopName,
        calls: &str,
        brief: &str,
        inputs: runx_contracts::JsonObject,
        on: Vec<runx_contracts::JsonValue>,
    ) -> Result<String, runx_loops::LoopError> {
        let new = self.asked_loop(runx_loops::AskedLoop {
            name: name.as_str().to_owned(),
            calls: Some(calls.to_owned()),
            brief: Some(brief.to_owned()),
            inputs,
            on: Some(on),
            ..runx_loops::AskedLoop::default()
        })?;
        self.create(name, new)
    }
}

fn open(root: &Path) -> TestResult<Loops> {
    Ok(Loops::open(env(root), root, orchestrator()?)?.conversing(LoopName::new("runx")?))
}

fn write_loop(root: &Path, name: &str, body: &str) -> TestResult {
    std::fs::create_dir_all(root.join("loops"))?;
    std::fs::write(root.join("loops").join(format!("{name}.yaml")), body)?;
    Ok(())
}

fn env(root: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("RUNX_CWD".to_owned(), root.to_string_lossy().into_owned()),
        (
            "RUNX_HOME".to_owned(),
            root.join("home").to_string_lossy().into_owned(),
        ),
        // A local model, so unattended wakes may run; no step here asks it.
        ("RUNX_AGENT_PROVIDER".to_owned(), "local".to_owned()),
        (
            "RUNX_AGENT_DIALECT".to_owned(),
            "chat_completions".to_owned(),
        ),
        (
            "RUNX_AGENT_ENDPOINT_URL".to_owned(),
            "http://127.0.0.1:9/v1/chat/completions".to_owned(),
        ),
        ("RUNX_AGENT_MODEL".to_owned(), "local-model".to_owned()),
        ("RUNX_AGENT_AUTH_MODE".to_owned(), "local_none".to_owned()),
    ])
}

/// The orchestrator the CLI runs loops with: the runtime's local effects.
fn orchestrator() -> TestResult<LocalOrchestrator> {
    Ok(LocalOrchestrator::with_effects(
        runx_runtime::RuntimeEffectRegistry::local()?,
    ))
}

fn at(text: &str) -> TestResult<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(text)?.with_timezone(&Utc))
}

/// What run `run` of the ticker returned, read back by its id.
fn result(root: &Path, run: &str) -> TestResult<serde_json::Value> {
    sealed(root, run, "skills/ticker", "tick")
}

/// What run `run` of `method` of the skill at `skill` returned, read back by
/// its id.
fn sealed(root: &Path, run: &str, skill: &str, method: &str) -> TestResult<serde_json::Value> {
    let read = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
        &env(root),
        root,
    ))?
    .read(|read| runx_runtime::run_record::read_run(read, &env(root), root, run, None))?;
    assert_eq!(
        read.run.state,
        runx_contracts::RunState::Sealed,
        "{run} sealed"
    );
    assert_eq!(read.run.skill_path.as_str(), skill);
    assert_eq!(read.run.method.as_str(), method);
    Ok(serde_json::to_value(read.result.ok_or("no result")?)?)
}

#[test]
fn a_loop_view_reads_its_next_wake_at_the_same_moment_as_its_state() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\non: []\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let now = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), now)?;

    let earlier = loops.moment(|read| {
        loops.run_now(&acme, &kam())?;
        runx_loops::loop_view(&loops, read, "proof", &acme, &off(), now)
    })?;
    assert_eq!(earlier.summary.next_wake, None);
    let latest = loop_view(&loops, "proof", &acme, &off(), now)?;
    assert!(latest.summary.next_wake.is_some());
    Ok(())
}

#[test]
fn a_blocked_receipt_copy_does_not_repeat_or_prevent_settlement() -> TestResult {
    use runx_runtime::skill_front::{pending_receipt_exports, recover_receipt_export};
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "blocked",
        "calls: ./skills/ticker#tick\nbrief: Count ticks.\ninputs: {label: acme}\n",
    )?;
    let settings = env(root);
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(settings.clone())?;
    let copies = workspace.paths().receipts().to_owned();
    std::fs::create_dir_all(&copies)?;
    let loops = Loops::open(settings, root, orchestrator()?)?;
    let name = LoopName::new("blocked")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&name, &kam(), start)?;
    loops.run_now(&name, &kam())?;
    let lock = std::fs::File::create(copies.join(".receipt-store.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let passed = loops.pass(&name, start)?;
    let run = passed.woke.ok_or("missing wake")?;
    assert!(matches!(passed.settled.as_slice(),[(settled,Ending::Answered{..})] if *settled==run));
    assert_eq!(
        pending_receipt_exports(&workspace)?,
        std::slice::from_ref(&run)
    );
    assert_eq!(loops.state_now(&name)?.position, 1);
    drop(lock);
    let workspace = runx_runtime::WorkspaceEnv::from_admitted(env(root))?;
    assert!(recover_receipt_export(&workspace, &run)?);
    assert!(pending_receipt_exports(&workspace)?.is_empty());
    // A late, already-dispatched repair cannot undo expiration.
    let files = std::fs::read_dir(&copies)?
        .filter_map(Result::ok)
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|v| v == "json"))
        .collect::<Vec<_>>();
    assert!(!files.is_empty());
    for path in &files {
        std::fs::remove_file(path)?;
    }
    assert!(recover_receipt_export(&workspace, &run)?);
    let mut replay = runx_runtime::orchestrator::ResumeRequest {
        run_id: run.clone(),
        answers: runx_runtime::orchestrator::Answers {
            document: Default::default(),
            by: runx_contracts::Answerers::runx(),
        },
        receipt_dir: None,
        env: env(root),
        cwd: root.to_path_buf(),
        drive: runx_runtime::orchestrator::DrivePolicy::HostDriven,
        package_digest: None,
        closure_digest: None,
    };
    orchestrator()?.resume(&replay)?;
    assert!(files.iter().all(|p| !p.exists()));
    replay.answers.by.person = Some(kam());
    orchestrator()?.resume(&replay)?;
    assert!(files.iter().all(|p| p.is_file()));
    let again = loops.pass(&name, start + Duration::seconds(1))?;
    assert!(again.settled.is_empty() && again.woke.is_none());
    assert_eq!(loops.state_now(&name)?.position, 1);
    Ok(())
}

#[test]
fn a_loop_wakes_on_the_person_its_clock_and_its_own_proposal_and_owns_no_data() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\non: [{every: 1h}]\n",
    )?;
    write_loop(
        root,
        "beta",
        "calls: ./skills/ticker#tick\nbrief: Count Beta's ticks.\ninputs: {label: acme}\npolicy: {min_interval: 30m}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let beta = LoopName::new("beta")?;
    let start = at("2026-11-17T00:00:00Z")?;

    // Started, nothing has woken it: a pass anchors its clock and runs nothing.
    loops.start(&acme, &kam(), start)?;
    let first = loops.pass(&acme, start)?;
    assert_eq!(first.woke, None);
    let anchor = loops
        .state_now(&acme)?
        .frontiers
        .values()
        .next()
        .ok_or("missing clock")?
        .anchor;
    assert!(anchor >= start);
    assert_eq!(first.next, Some(anchor + Duration::hours(1)));

    // The person's "run now" wakes it once.
    loops.run_now(&acme, &kam())?;
    let manual = loops.pass(&acme, start + Duration::seconds(5))?;
    let run = manual
        .woke
        .clone()
        .ok_or_else(|| format!("no wake: {manual:?}"))?;
    assert!(
        matches!(manual.settled.as_slice(), [(settled, Ending::Answered { .. })] if *settled == run)
    );
    let told = result(root, &run)?;
    assert_eq!(told["count"], 1);
    assert_eq!(told["kinds"], serde_json::json!(["manual"]));
    assert_eq!(told["brief"], "Count Acme's ticks.");
    let state = loops.state_now(&acme)?;
    assert_eq!(state.position, 1);
    assert_eq!(
        state.notices.last().map(|notice| notice.text.as_str()),
        Some("acme counted 1")
    );
    // Its proposed wake waits for its time; the next pass before it runs nothing.
    assert_eq!(state.wakes.len(), 1);
    assert_eq!(loops.pass(&acme, start + Duration::minutes(5))?.woke, None);

    // Its own wake comes due: it's put in the inbox, claimed and run.
    let proposed = loops.pass(&acme, start + Duration::minutes(11))?;
    let run = proposed.woke.ok_or("its proposed wake didn't run")?;
    assert_eq!(result(root, &run)?["kinds"], serde_json::json!(["clock"]));
    assert_eq!(result(root, &run)?["count"], 2);

    // An hour after it started its clock comes due, as has the wake its last
    // run proposed: one wake takes both.
    let clock = loops.pass(&acme, start + Duration::minutes(61))?;
    let run = clock.woke.ok_or("its clock didn't run")?;
    let told = result(root, &run)?;
    assert_eq!(told["kinds"], serde_json::json!(["clock", "clock"]));
    assert_eq!(told["count"], 4);
    assert_eq!(loops.state_now(&acme)?.position, 4);

    // A loop owns no data (loop.md §13): another loop on the same skill,
    // writing the same key, reads and keeps the skill's one record, so it
    // counts on from acme's four.
    loops.start(&beta, &kam(), start)?;
    loops.run_now(&beta, &kam())?;
    let other = loops.pass(&beta, start + Duration::minutes(62))?;
    let run = other.woke.ok_or("beta didn't run")?;
    assert_eq!(result(root, &run)?["count"], 5);
    // It asked to wake in ten minutes; its min_interval paces it to thirty
    // after its run ended, when the wake was checked.
    let state = loops.state_now(&beta)?;
    let ended = chrono::DateTime::parse_from_rfc3339(&state.last().ok_or("beta's run")?.at)?
        .with_timezone(&chrono::Utc);
    let wakes: Vec<_> = state.wakes.into_values().map(|wake| wake.at).collect();
    assert_eq!(wakes, [ended + Duration::minutes(30)]);

    // Acme's host wasn't running across its next two hours: its clock's wake
    // comes late, and the wake is told why.
    let back = start + Duration::minutes(185);
    let loops = open(root)?.away(start + Duration::minutes(70), back);
    let late = loops.pass(&acme, back)?;
    let run = late.woke.ok_or("its late clock didn't run")?;
    let told = result(root, &run)?;
    assert_eq!(told["late"]["occurrences"], 2, "{told}");
    assert_eq!(
        told["late"]["away"],
        serde_json::json!({"from": "2026-11-17T01:10:00.000Z", "until": "2026-11-17T03:05:00.000Z"}),
        "{told}"
    );

    // The day as a schedule draws it: each wake by the first event of its
    // batch and how many it took, the late one with why, and what comes next.
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    let (_, lanes) = schedule_lanes(&loops, "work", day)?;
    // A wake that ran within its pass ends after it starts, never at once.
    assert!(
        lanes.iter().flat_map(|lane| &lane.wakes).any(|wake| wake
            .ended
            .as_ref()
            .is_some_and(|ended| ended.at.as_str() > wake.started.as_str())),
        "{lanes:?}"
    );
    let acme_lane = lanes
        .iter()
        .find(|lane| lane.name.as_str() == "acme")
        .ok_or("no acme lane")?;
    let kinds: Vec<_> = acme_lane
        .wakes
        .iter()
        .map(|wake| (wake.woken_by.kind, wake.woken_by.events))
        .collect();
    assert_eq!(
        kinds,
        [
            (WakeKind::Manual, 1),
            (WakeKind::Proposed, 1),
            (WakeKind::Clock, 2),
            (WakeKind::Clock, 2)
        ]
    );
    assert_eq!(
        acme_lane.wakes[1].woken_by.name.as_deref(),
        Some("check again")
    );
    assert_eq!(acme_lane.wakes[0].woken_by.by, Some(kam()));
    // Each wake says in a line what its run told the person.
    assert!(
        acme_lane.wakes.iter().all(|wake| wake
            .line
            .as_deref()
            .is_some_and(|line| line.contains(" counted "))),
        "{:?}",
        acme_lane
            .wakes
            .iter()
            .map(|wake| &wake.line)
            .collect::<Vec<_>>()
    );
    assert!(
        acme_lane
            .wakes
            .iter()
            .all(|wake| wake.ended.is_some() && wake.open.is_none())
    );
    let late = acme_lane.wakes[3]
        .late
        .as_ref()
        .ok_or("the late wake says nothing")?;
    assert_eq!(at(late.due.as_str())?, anchor + Duration::hours(3));
    let next_clock =
        (anchor + Duration::hours(4)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    assert_eq!(
        late.away.as_ref().map(|away| away.from.as_str()),
        Some("2026-11-17T01:10:00.000Z")
    );
    assert!(acme_lane.wakes[..3].iter().all(|wake| wake.late.is_none()));
    // Its last run, at five past three, proposed a wake ten minutes on, and
    // its clock comes every hour from four.
    let proposed = (at(acme_lane.wakes[3].started.as_str())? + Duration::minutes(10))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let coming: Vec<_> = acme_lane
        .coming
        .iter()
        .map(|wake| (wake.kind, wake.at.as_str()))
        .take(2)
        .collect();
    assert_eq!(
        coming,
        [
            (WakeKind::Proposed, proposed.as_str()),
            (WakeKind::Clock, next_clock.as_str())
        ]
    );
    assert_eq!(
        acme_lane
            .coming
            .iter()
            .filter(|wake| wake.kind == WakeKind::Clock)
            .count(),
        20
    );
    Ok(())
}

/// A wake that asks the person stays the loop's live wake, and says it waits
/// on them, so a listing tells them to answer it rather than that it works.
/// The person's message is the last thing its wake's run reads, as their
/// own mandate in their words, and never evidence in the batch beside a
/// feed's events: a model answers what it read last.
#[test]
fn a_persons_message_closes_what_the_run_it_wakes_reads() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\non: [{every: 1h}]\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.pass(&acme, start)?;

    loops.message(&acme, &kam(), "tell me a story")?;
    let woke = loops.pass(&acme, start + Duration::seconds(5))?;
    let run = woke
        .woke
        .clone()
        .ok_or_else(|| format!("no wake: {woke:?}"))?;
    let told = result(root, &run)?;
    assert_eq!(told["last"], "runx.loop.message", "{told}");
    assert_eq!(told["said"], serde_json::json!(["tell me a story"]));
    assert_eq!(told["kinds"], serde_json::json!([]), "{told}");

    loops.message(
        &acme,
        &runx_contracts::Actor::run("sender"),
        "a run's report",
    )?;
    let next = loops
        .pass(&acme, start + Duration::seconds(10))?
        .woke
        .ok_or("no second wake")?;
    let report = result(root, &next)?;
    assert_eq!(report["said"], serde_json::json!([]), "{report}");
    assert_eq!(report["kinds"], serde_json::json!(["message"]), "{report}");
    Ok(())
}

/// A skill whose `count` answers no message, and one whose `converse` does:
/// it replies with what it was told, what was said before and the loops it
/// sees.
fn write_quiet_and_talker(root: &Path) -> TestResult {
    let quiet = root.join("skills/quiet");
    std::fs::create_dir_all(&quiet)?;
    std::fs::write(
        quiet.join("SKILL.md"),
        "---\nname: quiet\ndescription: Counts and says nothing.\n---\n\nCounts.\n",
    )?;
    std::fs::write(
        quiet.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  count:\n    steps:\n      - id: count\n        tool: data.digest\n        inputs: {value: 1}\n",
    )?;
    let talker = root.join("skills/talker");
    std::fs::create_dir_all(&talker)?;
    std::fs::write(
        talker.join("SKILL.md"),
        "---\nname: talker\ndescription: Answers what it's told.\n---\n\nAnswers.\n",
    )?;
    std::fs::write(
        talker.join("run.yaml"),
        r#"minimum_runx: 0.12.0
methods:
  converse:
    answers: messages
    steps:
      - id: converse
        script: {module: talker.mjs, export: converse}
        calls:
          skills: [runx/memory#index]
        max_calls: 4
        outputs:
          loop: {type: object}
          before: {type: array, items: {type: string}}
          loops: {type: array, items: {type: string}}
          about: {type: array}
          changes_to: {type: array}
          heading: {type: [string, "null"]}
          given: {type: array}
          runs: {type: array}
          order: {type: array, items: {type: string}}
"#,
    )?;
    std::fs::write(
        talker.join("talker.mjs"),
        r#"export async function converse(ctx) {
  // The person's memory, as the loop's file lets its runs read it.
  await ctx.skill("runx/memory#index", { levels: [{ level: "personal" }] });
  const entries = ctx.context.current;
  const said = entries.find((entry) => entry.type === "runx.loop.message").data.messages;
  const before = entries.find((entry) => entry.type === "runx.loop.exchanges").data.exchanges;
  const workspace = entries.find((entry) => entry.type === "runx.loop.workspace").data;
  const order = workspace.loops.map((line) => line.split(/[ :(]/)[0]);
  const loops = [...order, ...(workspace.also ?? [])];
  const text = said.map((message) => message.text).join(" / ");
  // Each loop what they said is about, as a turn acts on it: given whole.
  const given = entries
    .filter((entry) => entry.type === "runx.loop.about")
    .map((entry) => ({ loop: entry.data.loop, calls: entry.data.written?.calls ?? null, ran: Boolean(entry.data.last), counted: entry.data.returned?.result?.count ?? null }));
  // Each run what they said was said looking at.
  const runs = entries
    .filter((entry) => entry.type === "runx.run.about")
    .map((entry) => ({ run: entry.data.run?.run_id ?? entry.data.run, found: entry.data.found ?? true, state: entry.data.run?.state ?? null }));
  const said_before = (exchange) => {
    if (exchange.proposed) return `${exchange.from} proposed a ${exchange.proposal.kind} to ${exchange.proposal.loop}${exchange.waits ? ", waiting" : ""}`;
    if (exchange.answered) return `${exchange.from} ${exchange.accepted ? "accepted" : exchange.changes ? "asked for changes to" : "declined"} it: ${exchange.words}`;
    return `${exchange.from}: ${exchange.text}`;
  };
  return {
    loop: { reply: `you said: ${text}` },
    before: before.map(said_before),
    loops: [...loops].sort(),
    about: said.map((message) => message.about ?? null),
    changes_to: said.map((message) => message.changes_to ?? null),
    heading: entries.find((entry) => entry.type === "runx.loop.message").summary ?? null,
    given,
    runs,
    order,
  };
}
"#,
    )?;
    Ok(())
}

/// What a loop's lane holds of its messages: each one's text, what it's
/// about, and how it's answered.
fn messages_of(loops: &Loops, name: &str, range: Range) -> TestResult<Vec<serde_json::Value>> {
    let (_, lanes) = schedule_lanes(loops, "ws", range)?;
    let lane = lanes
        .into_iter()
        .find(|lane| lane.name.as_str() == name)
        .ok_or_else(|| format!("no lane {name}"))?;
    Ok(lane
        .messages
        .iter()
        .map(|message| {
            let mut held = serde_json::json!({
                "text": message.text,
                "about": message.about,
                "answer": message.answer,
            });
            if let Some(run) = &message.run {
                held["run"] = serde_json::json!(run);
            }
            held
        })
        .collect())
}

/// A loop's memory is its file's to declare, and becomes its runs' terms on
/// memory's own streams in its workspace alone, for its package and memory
/// alone: what it reads at each level, the person's words it keeps only at
/// those levels, and what it observes in the workspace's and each brand's or
/// project's it reads. Declaring it widens what the loop does.
#[test]
fn a_loops_memory_is_its_runs_terms_for_its_package_and_memory_alone() -> TestResult {
    let file = runx_loops::LoopFile::parse(
        b"calls: runx/agent#converse\nbrief: Answer.\nmemory:\n  read: [personal, workspace]\n  keep: [said, observed]\n",
    )?;
    // The person's own code, runx's and the workspace's, at any depth: the
    // loop's own skill is runx's here, so it needs no naming of its own.
    let packages = serde_json::json!(["runx/*", "project:*"]);
    assert_eq!(
        serde_json::json!(file.memory.terms("runx/agent", Some("ws_1"))),
        serde_json::json!([
            {"verbs": ["read"], "bounds": {"operations": ["private/*"], "scopes": ["store.read"], "packages": packages, "targets": [
                "runx/memory/said:personal", "runx/memory/observed:personal",
                "runx/memory/said:workspace:ws_1", "runx/memory/observed:workspace:ws_1",
            ]}},
            {"verbs": ["write"], "bounds": {"operations": ["private/*"], "scopes": ["store.append"], "packages": packages, "targets": [
                "runx/memory/said:personal", "runx/memory/said:workspace:ws_1", "runx/memory/observed:workspace:ws_1",
            ]}},
        ])
    );
    // A home with no workspace id gives the person's own alone.
    assert_eq!(
        serde_json::json!(file.memory.terms("runx/agent", None)),
        serde_json::json!([
            {"verbs": ["read"], "bounds": {"operations": ["private/*"], "scopes": ["store.read"], "packages": packages, "targets": [
                "runx/memory/said:personal", "runx/memory/observed:personal",
            ]}},
            {"verbs": ["write"], "bounds": {"operations": ["private/*"], "scopes": ["store.append"], "packages": packages, "targets": [
                "runx/memory/said:personal",
            ]}},
        ])
    );
    let bare = runx_loops::LoopFile::parse(b"calls: runx/agent#converse\nbrief: Answer.\n")?;
    assert!(bare.memory.terms("runx/agent", Some("ws_1")).is_empty());
    assert!(bare.widened_by(&file));
    Ok(())
}

/// A loop's memory names a brand's or a project's in its workspace, or `*`
/// for every one: its runs read and keep there, observe there too, and work
/// there when a read names no level, `*` never being one place.
#[test]
fn a_loops_memory_names_a_brand_or_every_one_in_its_workspace() -> TestResult {
    let file = runx_loops::LoopFile::parse(
        b"calls: ./skills/outreach#cycle\nbrief: Write.\nmemory:\n  read: [personal, workspace, {brand: shipwright}]\n  keep: [said, observed]\n",
    )?;
    assert_eq!(
        file.memory
            .place()
            .iter()
            .map(runx_loops::MemoryLevel::as_memory)
            .collect::<Vec<_>>(),
        vec![
            serde_json::json!({"level": "personal"}),
            serde_json::json!({"level": "workspace"}),
            serde_json::json!({"level": "brand", "brand": "shipwright"}),
        ]
    );
    let terms = serde_json::json!(file.memory.terms("project:outreach", Some("ws_1")));
    assert_eq!(
        terms[1]["bounds"]["targets"],
        serde_json::json!([
            "runx/memory/said:personal",
            "runx/memory/said:workspace:ws_1",
            "runx/memory/said:brand:ws_1:shipwright",
            "runx/memory/observed:workspace:ws_1",
            "runx/memory/observed:brand:ws_1:shipwright",
        ])
    );
    // Another publisher's skill reads it only as the loop's own skill, which
    // the person chose; a writer it composes is the person's own code.
    let theirs = serde_json::json!(file.memory.terms("acme/outreach", Some("ws_1")));
    assert_eq!(
        theirs[0]["bounds"]["packages"],
        serde_json::json!(["acme/outreach", "runx/*", "project:*"])
    );
    // Another publisher's package it composes reads and keeps it once the
    // file names it, `*` naming every one of a publisher's.
    let named = runx_loops::LoopFile::parse(
        b"calls: acme/outreach#cycle\nbrief: Write.\nmemory: {read: [workspace], keep: [observed], packages: [acme/*, vendor/writer]}\n",
    )?;
    let terms = serde_json::json!(named.memory.terms("acme/outreach", Some("ws_1")));
    for term in [&terms[0], &terms[1]] {
        assert_eq!(
            term["bounds"]["packages"],
            serde_json::json!(["runx/*", "project:*", "acme/*", "vendor/writer"])
        );
    }
    for (wrong, why) in [
        (
            "{read: [workspace], packages: [\"*/writer\"]}",
            "packages name the publisher whose code reaches the person's memory",
        ),
        ("{packages: [acme/*]}", "it reads and keeps nothing"),
    ] {
        let refused = runx_loops::LoopFile::parse(
            format!("calls: runx/agent#converse\nbrief: Answer.\nmemory: {wrong}\n").as_bytes(),
        )
        .err()
        .ok_or_else(|| format!("{wrong} was taken"))?;
        assert!(refused.to_string().contains(why), "{wrong}: {refused}");
    }
    let every = runx_loops::LoopFile::parse(
        b"calls: runx/agent#converse\nbrief: Answer.\nmemory: {read: [personal, workspace, {brand: \"*\"}, {project: \"*\"}], keep: [said]}\n",
    )?;
    assert_eq!(every.memory.place().len(), 2, "every brand is no one place");
    assert_eq!(
        serde_json::json!(every.memory.terms("runx/agent", Some("ws_1")))[0]["bounds"]["targets"],
        serde_json::json!([
            "runx/memory/said:personal",
            "runx/memory/observed:personal",
            "runx/memory/said:workspace:ws_1",
            "runx/memory/observed:workspace:ws_1",
            "runx/memory/said:brand:ws_1:*",
            "runx/memory/observed:brand:ws_1:*",
            "runx/memory/said:project:ws_1:*",
            "runx/memory/observed:project:ws_1:*",
        ])
    );
    for wrong in ["{brand: \"Ship wright\"}", "brand", "{team: shipwright}"] {
        let refused = runx_loops::LoopFile::parse(
            format!("calls: runx/agent#converse\nbrief: Answer.\nmemory: {{read: [{wrong}]}}\n")
                .as_bytes(),
        )
        .err()
        .ok_or_else(|| format!("{wrong} was read as a level of memory"))?;
        assert!(
            refused.to_string().contains("level of memory")
                || refused.to_string().contains("brand's or a project's name"),
            "{wrong}: {refused}"
        );
    }
    Ok(())
}

/// A message to a loop whose method answers none goes to the conversation
/// its host names, about that loop; both lanes show the message, waiting on
/// the conversation. Loops whose host names no conversation refuse it.
#[test]
fn a_message_to_a_loop_that_answers_none_goes_to_the_conversation_its_host_names() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_quiet_and_talker(root)?;
    write_loop(
        root,
        "tidy",
        "calls: ./skills/quiet#count\nbrief: Count the notes.\non: [{every: 1h}]\n",
    )?;
    write_loop(
        root,
        "runx",
        "calls: ./skills/talker#converse\nbrief: Answer the person.\n",
    )?;
    let tidy = LoopName::new("tidy")?;
    let runx = LoopName::new("runx")?;
    let alone = Loops::open(env(root), root, orchestrator()?)?;
    let refused = alone
        .message(&tidy, &kam(), "tidy's notices are noise")
        .err()
        .ok_or("a message no loop answers")?;
    assert!(
        refused.to_string().contains("names no conversation"),
        "{refused}"
    );
    let loops = open(root)?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&tidy, &kam(), start)?;
    loops.start(&runx, &kam(), start)?;

    let told = loops.message(&tidy, &kam(), "tidy's notices are noise")?;
    assert_eq!(told.to, runx);
    assert_eq!(told.about, Some(tidy.clone()));

    let range = Range {
        from: start - Duration::days(1),
        until: runx_loops::now() + Duration::days(1),
    };
    let expected = vec![serde_json::json!({
        "text": "tidy's notices are noise",
        "about": "tidy",
        "answer": null,
    })];
    assert_eq!(messages_of(&loops, "tidy", range)?, expected);
    assert_eq!(messages_of(&loops, "runx", range)?, expected);
    // A message with nothing in it is refused, naming its field.
    let empty = loops
        .message(&tidy, &kam(), "  ")
        .err()
        .ok_or("an empty message")?;
    assert_eq!(empty.field(), Some("/text"));
    Ok(())
}

/// A proposal asked for changes is answered as a no that asks, and what
/// made it is told: the conversation's next turn reads the person's words
/// with the proposal as it stood, under a heading that says so, and its
/// history says they asked for changes, not that they declined (control.md
/// 5b). A start, a removal or a done holds nothing to change.
#[test]
fn a_proposal_asked_for_changes_goes_back_to_what_made_it_with_the_words() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_quiet_and_talker(root)?;
    write_loop(
        root,
        "runx",
        "calls: ./skills/talker#converse\nbrief: Answer the person.\nmemory: {read: [personal], keep: [said]}\n",
    )?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\n",
    )?;
    let (runx, acme) = (LoopName::new("runx")?, LoopName::new("acme")?);
    let loops = open(root)?.identified("ws".to_owned());
    let start = runx_loops::now();
    for name in [&runx, &acme] {
        loops.start(name, &kam(), start)?;
    }
    loops.message(&runx, &kam(), "count acme twice")?;
    let first = loops
        .pass(&runx, start + Duration::seconds(1))?
        .woke
        .ok_or("the conversation didn't wake")?;
    let revision = loops
        .state_now(&acme)?
        .active
        .ok_or("acme runs no revision")?;
    let proposed = loops.propose_change(
        (&runx, &first),
        &acme,
        &revision,
        &Edit {
            brief: Some("Count Acme's ticks twice."),
            ..Edit::default()
        },
        "they asked for two counts",
        start + Duration::seconds(2),
    )?;

    // Only the person asks: the words would reach what made it as theirs.
    // Refused, nothing is answered and no one is told.
    for by in [
        runx_contracts::Actor::run(first.as_str()),
        runx_contracts::Actor::mcp_agent(),
    ] {
        assert!(
            loops
                .ask_changes(&runx, &proposed, &by, "never mind", start)
                .is_err()
        );
    }
    assert!(loops.state_now(&runx)?.proposals.contains_key(&proposed));
    assert!(
        loops
            .pass(&runx, start + Duration::seconds(2))?
            .woke
            .is_none(),
        "a refused ask told the conversation"
    );

    let told = loops.ask_changes(
        &runx,
        &proposed,
        &kam(),
        "three times, not twice",
        start + Duration::seconds(3),
    )?;
    assert_eq!(told.to, runx);
    // Answered, so it no longer waits on the person.
    assert!(!loops.state_now(&runx)?.proposals.contains_key(&proposed));
    let second = loops
        .pass(&runx, start + Duration::seconds(4))?
        .woke
        .ok_or("the conversation didn't wake on the changes")?;
    let said = sealed(root, &second, "skills/talker", "converse")?;
    assert_eq!(
        said["heading"],
        "What the person said to loop runx, asking for changes to a proposal"
    );
    let changes_to = &said["changes_to"][0];
    assert_eq!(changes_to["loop"], "runx");
    assert_eq!(changes_to["proposal"], proposed.as_str());
    assert_eq!(changes_to["was"]["kind"], "change");
    assert_eq!(changes_to["was"]["brief"], "Count Acme's ticks twice.");
    let before = said["before"].as_array().ok_or("no before")?;
    assert!(
        before.contains(&serde_json::json!(
            "person asked for changes to it: three times, not twice"
        )),
        "{before:?}"
    );

    // A removal holds nothing to change: it's accepted or declined.
    let removal = loops.propose_start_or_removal(
        (&runx, &second),
        &acme,
        None,
        (true, "they're done with it"),
        start + Duration::seconds(5),
    )?;
    let refused = loops
        .ask_changes(
            &runx,
            &removal,
            &kam(),
            "keep going",
            start + Duration::seconds(6),
        )
        .err()
        .ok_or("a removal asked for changes")?;
    assert!(
        refused
            .to_string()
            .contains("only a proposed change or a new loop"),
        "{refused}"
    );
    Ok(())
}

/// The conversation's run reads what the person said now, what was said
/// before and the workspace's loops; its reply is the message's answer, in
/// the lane of the loop the message was about too.
#[test]
fn the_conversation_answers_from_what_was_said_before() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_quiet_and_talker(root)?;
    write_loop(
        root,
        "runx",
        "calls: ./skills/talker#converse\nbrief: Answer the person.\nmemory: {read: [personal], keep: [said]}\n",
    )?;
    write_loop(
        root,
        "tidy",
        "calls: ./skills/quiet#count\nbrief: Count the notes.\n",
    )?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\n",
    )?;
    let (runx, tidy, acme) = (
        LoopName::new("runx")?,
        LoopName::new("tidy")?,
        LoopName::new("acme")?,
    );
    let loops = open(root)?.identified("ws".to_owned());
    let start = runx_loops::now();
    for name in [&runx, &tidy, &acme] {
        loops.start(name, &kam(), start)?;
    }

    loops.message(&runx, &kam(), "hello")?;
    let first = loops
        .pass(&runx, start + Duration::seconds(1))?
        .woke
        .ok_or("the conversation didn't wake")?;
    let said = sealed(root, &first, "skills/talker", "converse")?;
    assert_eq!(said["before"], serde_json::json!([]));
    // It read the person's memory under its file's terms: no call refused.
    let read = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
        &env(root),
        root,
    ))?
    .read(|read| runx_runtime::run_record::read_run(read, &env(root), root, &first, None))?;
    let refused: Vec<_> = read
        .events
        .iter()
        .filter(|record| {
            serde_json::to_value(&record.event)
                .is_ok_and(|event| event["outcome"]["status"] == "refused")
        })
        .collect();
    assert!(refused.is_empty(), "{refused:?}");
    // Every loop but the conversation itself, whose words are its exchanges.
    assert_eq!(said["loops"], serde_json::json!(["acme", "tidy"]));

    loops.message(&tidy, &kam(), "why so quiet?")?;
    let second = loops
        .pass(&runx, start + Duration::seconds(2))?
        .woke
        .ok_or("the conversation didn't wake again")?;
    let said = sealed(root, &second, "skills/talker", "converse")?;
    assert_eq!(
        said["before"],
        serde_json::json!(["person: hello", "runx: you said: hello"])
    );
    assert_eq!(said["about"], serde_json::json!(["tidy"]));
    // What's said about a loop is given that loop, whole, as a turn acts on
    // it, and its line leads the workspace's.
    assert_eq!(
        said["given"],
        serde_json::json!([{"loop": "tidy", "calls": "./skills/quiet#count", "ran": false, "counted": null}])
    );
    assert_eq!(said["order"][0], "tidy", "{said}");

    // So is a loop they only name, in their own words, by its whole name:
    // "acmes" names none. It holds its last run.
    loops.run_now(&acme, &kam())?;
    let ticked = loops
        .pass(&acme, start + Duration::seconds(3))?
        .woke
        .ok_or("acme didn't wake")?;
    loops.message(&runx, &kam(), "And how is Acme doing? Not the acmes.")?;
    let third = loops
        .pass(&runx, start + Duration::seconds(4))?
        .woke
        .ok_or("the conversation didn't wake a third time")?;
    let said = sealed(root, &third, "skills/talker", "converse")?;
    assert_eq!(said["about"], serde_json::json!([null]));
    // With what its last run returned: what it found.
    assert_eq!(
        said["given"],
        serde_json::json!([{"loop": "acme", "calls": "./skills/ticker#tick", "ran": true, "counted": 1}])
    );
    assert_eq!(said["order"][0], "acme", "{said}");

    // What the conversation proposed is in what it reads next, waiting on
    // the person until they answer it, and then with their words, in the
    // order it all happened.
    let revision = loops
        .state_now(&acme)?
        .active
        .ok_or("acme runs no revision")?;
    let proposed = loops.propose_change(
        (&runx, &third),
        &acme,
        &revision,
        &Edit {
            brief: Some("Count Acme's ticks twice."),
            ..Edit::default()
        },
        "they asked for two counts",
        start + Duration::seconds(5),
    )?;
    loops.message(&runx, &kam(), "Did you change it?")?;
    let fourth = loops
        .pass(&runx, start + Duration::seconds(6))?
        .woke
        .ok_or("the conversation didn't wake a fourth time")?;
    let said = sealed(root, &fourth, "skills/talker", "converse")?;
    assert_eq!(
        said["before"].as_array().and_then(|before| before.last()),
        Some(&serde_json::json!(
            "runx proposed a change to acme, waiting"
        )),
        "{said}"
    );
    loops.decline(
        &runx,
        &proposed,
        &kam(),
        Some("Keep it to one count"),
        start + Duration::seconds(7),
    )?;
    loops.message(&runx, &kam(), "What would you change instead?")?;
    let fifth = loops
        .pass(&runx, start + Duration::seconds(8))?
        .woke
        .ok_or("the conversation didn't wake a fifth time")?;
    let said = sealed(root, &fifth, "skills/talker", "converse")?;
    let before = said["before"].as_array().ok_or("no before")?;
    assert_eq!(
        before[before.len() - 4..],
        [
            serde_json::json!("runx proposed a change to acme"),
            serde_json::json!("person: Did you change it?"),
            serde_json::json!("runx: you said: Did you change it?"),
            serde_json::json!("person declined it: Keep it to one count"),
        ],
        "{said}"
    );

    let range = Range {
        from: start - Duration::days(1),
        until: start + Duration::days(1),
    };
    let tidy_lane = messages_of(&loops, "tidy", range)?;
    assert_eq!(tidy_lane.len(), 1, "{tidy_lane:?}");
    assert_eq!(tidy_lane[0]["answer"]["as"], "replied");
    assert_eq!(tidy_lane[0]["answer"]["loop"], "runx");
    assert_eq!(tidy_lane[0]["answer"]["text"], "you said: why so quiet?");
    // A reply is read in the thread, so it's no notice; the person's day
    // says in a line what each answered, in their own words.
    assert!(loops.state_now(&runx)?.notices.is_empty());
    let today = today_part(
        &loops,
        "work",
        &off(),
        range,
        None,
        start + Duration::seconds(5),
    )?;
    let changed: BTreeSet<_> = today
        .changed
        .iter()
        .map(|changed| (changed.loop_name.as_str(), changed.text.as_str()))
        .collect();
    assert_eq!(
        changed,
        BTreeSet::from([
            ("acme", "acme counted 1"),
            ("runx", "Replied to “And how is Acme doing? Not the acmes.”"),
            ("runx", "Replied to “Did you change it?”"),
            ("runx", "Replied to “What would you change instead?”"),
            ("runx", "Replied to “hello”"),
            ("runx", "Replied to “why so quiet?”")
        ])
    );

    // A message said looking at a run is given that run: "this run" is the
    // one on their screen. A run the workspace's record doesn't hold is
    // said to be none.
    loops.message_about_run(&runx, &kam(), "Why did this run count 1?", &ticked)?;
    loops.message_about_run(&runx, &kam(), "And this one?", "run_unknown")?;
    let looked = loops
        .pass(&runx, start + Duration::seconds(9))?
        .woke
        .ok_or("the conversation didn't wake on a message about a run")?;
    let said = sealed(root, &looked, "skills/talker", "converse")?;
    assert_eq!(
        said["runs"],
        serde_json::json!([
            {"run": ticked, "found": true, "state": "sealed"},
            {"run": "run_unknown", "found": false, "state": null},
        ]),
        "{said}"
    );
    let lane = messages_of(&loops, "runx", range)?;
    assert_eq!(
        lane.last().map(|message| &message["run"]),
        Some(&serde_json::json!("run_unknown"))
    );
    Ok(())
}

#[test]
fn a_wake_that_asks_the_person_waits_on_them() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let dir = root.join("skills/asker");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: asker\ndescription: Writes once it's approved.\n---\n\nWrites.\n",
    )?;
    std::fs::write(
        dir.join("run.yaml"),
        "minimum_runx: 0.12.0\nmethods:\n  write:\n    inputs:\n      message: {type: string, optional: true}\n    effects: ask\n    steps:\n      - id: write\n        tool: fs.write\n        inputs: {path: told.txt, contents: told}\n",
    )?;
    write_loop(
        root,
        "asking",
        "calls: ./skills/asker#write\nbrief: Write it.\nauthority: bounded\npolicy: {spend: {per_day_usd: 1}}\n",
    )?;
    runx_runtime::saved_authorities::save(
        &env(root),
        root,
        "bounded",
        runx_runtime::RunAuthority {
            max_spend_micro_usd: Some(100_000),
            ..Default::default()
        },
        &[],
        false,
        "2026-11-17T00:00:00Z",
    )?;
    let loops = open(root)?;
    let asking = LoopName::new("asking")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&asking, &kam(), start)?;
    loops.run_now(&asking, &kam())?;

    let passed = loops.pass(&asking, start + Duration::seconds(5))?;
    let run = passed
        .woke
        .clone()
        .ok_or_else(|| format!("no wake: {passed:?}"))?;
    assert!(passed.settled.is_empty(), "{passed:?}");
    assert_eq!(passed.waiting, Some(RunWaits::Person));
    assert_eq!(
        loops.state_now(&asking)?.live.map(|live| live.run),
        Some(run.clone())
    );
    assert_eq!(
        loops.moment(|read| loops.waiting(read, &run))?,
        RunWaits::Person
    );
    assert!(!root.join("told.txt").exists());
    let state = loops.state_now(&asking)?;
    assert_eq!(
        state.reservations[&run].micro_usd, 100_000,
        "a waiting wake reserves only what its authority lets it spend"
    );
    loops.person_run(
        &asking,
        "write",
        serde_json::Map::new(),
        &kam(),
        start + Duration::seconds(10),
    )?;
    let state = loops.state_now(&asking)?;
    let person_run = &state.people["write"].run;
    assert_eq!(
        loops.moment(|read| loops.waiting(read, person_run))?,
        RunWaits::Person
    );
    let reopened = open(root)?;
    let while_waiting = start + Duration::seconds(11);
    std::fs::rename(&dir, root.join("aside"))?;
    assert_eq!(
        reopened.person_start(
            &asking,
            "write",
            serde_json::Map::new(),
            &kam(),
            while_waiting
        )?,
        PersonRunStart::Opened(person_run.clone())
    );
    let changed = serde_json::Map::from_iter([("message".to_owned(), "different".into())]);
    let Err(error) = reopened.person_start(&asking, "write", changed, &kam(), while_waiting) else {
        return Err("a different request opened the earlier approval".into());
    };
    assert!(error.to_string().contains(person_run), "{error}");
    assert_eq!(
        reopened.state_now(&asking)?.people["write"].run,
        *person_run
    );
    std::fs::rename(root.join("aside"), &dir)?;
    assert_eq!(state.reservations[person_run].micro_usd, 100_000);
    assert_eq!(state.left_today(1_000_000, "2026-11-17"), 800_000);

    // Its view says both wait on the person, at the store's latest commit.
    let view = loop_view(
        &loops,
        "work",
        &asking,
        &off(),
        start + Duration::seconds(10),
    )?;
    let summary = &view.summary;
    assert_eq!(summary.state, LoopStateName::Running);
    assert_eq!(
        summary.live.as_ref().map(|live| live.waits_on),
        Some(WaitsOn::Person)
    );
    assert_eq!(summary.open[0].waits_on, WaitsOn::Person);
    assert_eq!(summary.waiting, 2);
    assert_eq!(
        summary.can,
        [LoopAction::Stop, LoopAction::RunNow, LoopAction::Message],
        "a running loop isn't started again"
    );
    assert_eq!(
        view.at.values().copied().collect::<Vec<_>>(),
        [loops.position(loops.store())?.1]
    );

    // A schedule shows the wake open on the person since it asked, and the
    // person's run beside it. A run's own events carry the time they
    // committed, so the range reaches today as well as the loop's times.
    let day = Range {
        from: start,
        until: Utc::now() + Duration::days(1),
    };
    let lane = |loops: &Loops| -> TestResult<runx_contracts::views::ScheduleLane> {
        let (_, mut lanes) = schedule_lanes(loops, "work", day)?;
        Ok(lanes.remove(0))
    };
    // The person's day has both runs waiting on them, under their loop,
    // each request whole with when it began waiting.
    let today = today_part(
        &loops,
        "work",
        &off(),
        day,
        None,
        start + Duration::seconds(15),
    )?;
    let asked: Vec<_> = today
        .waiting
        .iter()
        .map(|waiting| (waiting.loop_name.as_deref(), waiting.requests.len()))
        .collect();
    assert_eq!(asked, [(Some("asking"), 1), (Some("asking"), 1)]);
    assert!(matches!(
        today.waiting[0].requests[0].waited.request,
        runx_contracts::ResolutionRequest::Approval { .. }
    ));
    assert_eq!(today.tally.waiting, 2);
    // Each request is one notice, its own and the same on every read.
    let notices = |today: &runx_contracts::views::TodayView| {
        today
            .waiting
            .iter()
            .flat_map(|run| {
                run.requests
                    .iter()
                    .map(|request| request.notice.to_string())
            })
            .collect::<Vec<_>>()
    };
    let first = notices(&today);
    assert_ne!(first[0], first[1]);
    assert_eq!(
        notices(&today_part(&loops, "work", &off(), day, None, Utc::now())?),
        first
    );
    let waiting = lane(&loops)?;
    assert_eq!(waiting.wakes[0].open, Some(WaitsOn::Person));
    assert!(waiting.wakes[0].waiting_since.is_some());
    assert_eq!(waiting.wakes[1].woken_by.kind, WakeKind::Person);
    assert_eq!(waiting.wakes[1].woken_by.name.as_deref(), Some("write"));

    // The person approves the wake's write: it waited, and they said so.
    // Their answer goes to the run's inbox alone, as the app's does, and the
    // driver that would take it never comes, as when the always-on stops
    // first: the next pass finds it answered and drives it on.
    let read = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
        &env(root),
        root,
    ))?
    .read(|read| runx_runtime::run_record::read_run(read, &env(root), root, &run, None))?;
    let position = || {
        runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(&env(root), root))?
            .read(|read| runx_runtime::run_record::run_progress(read, &run))
    };
    let before = position()?;
    assert!(before.1);
    let held = runx_runtime::run_record::DriverLock::acquire(
        &runx_runtime::RunxPaths::resolve(&env(root), root),
        &run,
    )?;
    let checked = start + Duration::seconds(16);
    let pass = loops.pass(&asking, checked)?;
    assert_eq!(pass.waiting, Some(RunWaits::Driving));
    assert!(
        pass.next
            .is_some_and(|due| due > checked && due < checked + Duration::seconds(65)),
        "{pass:?}"
    );
    drop(held);
    assert_eq!(
        loops.moment(|read| loops.waiting(read, &run))?,
        RunWaits::Person
    );
    let asked = &read.waiting[0];
    let approval = runx_contracts::BoundApproval {
        request_digest: asked.request_digest.clone(),
        approved: Some(true),
        reason: Some("write it".into()),
        choice: None,
        revise: None,
        changes: None,
        value: None,
    };
    orchestrator()?.deliver(&runx_runtime::orchestrator::ResumeRequest {
        run_id: run.clone(),
        answers: runx_runtime::orchestrator::Answers {
            document: runx_contracts::ResumeDocument {
                approvals: BTreeMap::from([(asked.address.to_string(), approval)]),
                ..Default::default()
            },
            by: runx_contracts::Answerers {
                person: Some(kam()),
                agent: runx_contracts::Actor::agent_at_terminal(),
            },
        },
        receipt_dir: None,
        env: env(root),
        cwd: root.to_path_buf(),
        drive: runx_runtime::orchestrator::DrivePolicy::HostDriven,
        package_digest: None,
        closure_digest: None,
    })?;
    assert_eq!(
        loop_view(
            &loops,
            "work",
            &asking,
            &off(),
            start + Duration::seconds(20)
        )?
        .summary
        .live
        .map(|live| live.waits_on),
        Some(WaitsOn::Nothing),
        "answered, it no longer waits on the person"
    );
    let mut unreadable = Vec::new();
    assert!(
        runx_loops::ready_standalone_runs(
            &loops,
            |_| false,
            |run, why| {
                unreadable.push(format!("{run:?}: {why}"));
            }
        )?
        .is_empty(),
        "a loop's own run is its pass's to drive"
    );
    assert!(unreadable.is_empty(), "{unreadable:?}");
    // An inbox delivery and a pass which could not reserve the run
    // do not resolve the warning or move its progress version.
    assert_eq!(position()?, before);
    let host = Host {
        troubles: vec![Trouble {
            location: runx_runtime::WorkspaceLocation::served(&env(root), root)?,
            loop_name: None,
            feed: None,
            feed_activation: None,
            run: Some(run.clone()),
            run_progress: Some(before.0),
            unheard: None,
            why: "earlier drive failed".to_owned(),
            since: start.to_rfc3339(),
        }],
        ..off()
    };
    let loops = loops.observing_drives(|_| None);
    loops.pass(&asking, start + Duration::seconds(19))?;
    assert_eq!(position()?, before);
    let held = loop_view(
        &loops,
        "work",
        &asking,
        &host,
        start + Duration::seconds(19),
    )?;
    assert_eq!(
        held.summary
            .failing
            .iter()
            .filter(|failure| failure.why == "earlier drive failed")
            .count(),
        1
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let loops = loops.observing_drives(move |id| {
        let id = id.to_owned();
        let tx = tx.clone();
        Some(Box::new(move |result| {
            let _ = tx.send((id, result));
        }))
    });
    loops.pass(&asking, start + Duration::seconds(20))?;
    assert_eq!(rx.try_recv()?, (run.clone(), Ok(())));
    assert!(position()?.0 > before.0);
    assert!(!position()?.1);
    let settled = loop_view(
        &loops,
        "work",
        &asking,
        &host,
        start + Duration::seconds(20),
    )?;
    assert_eq!(
        settled
            .summary
            .failing
            .iter()
            .filter(|failure| failure.why == "earlier drive failed")
            .count(),
        1
    );
    let answered = lane(&loops)?;
    let wake = &answered.wakes[0];
    assert!(wake.ended.is_some() && wake.open.is_none(), "{wake:?}");
    assert_eq!(wake.waiting_since, None);
    assert_eq!(wake.waited.len(), 1);
    let said: Vec<_> = answered
        .answers
        .iter()
        .map(|answer| (answer.run.as_deref(), answer.said.as_str(), &answer.by))
        .collect();
    assert_eq!(said, [(Some(run.as_str()), "approved", &kam())]);
    assert!(root.join("told.txt").exists());
    // Answered, only the person's own run waits, and the wake ran.
    let today = today_part(&loops, "work", &off(), day, None, Utc::now())?;
    assert_eq!(today.waiting.len(), 1);
    assert_eq!(today.waiting[0].run.as_str(), person_run.as_str());
    assert_eq!(today.tally.ran, 1);
    // What they decided stays in their day: the request as it was asked,
    // what they said, and that the run finished.
    assert_eq!(today.decided.len(), 1, "{:?}", today.decided);
    let decided = &today.decided[0];
    assert_eq!(decided.loop_name.as_deref(), Some("asking"));
    assert_eq!(decided.by, kam());
    let runx_contracts::views::DecidedWhat::Answer {
        run: decided_run,
        waited,
        said,
        value,
        after,
        ..
    } = &decided.what
    else {
        return Err(format!("{:?}", decided.what).into());
    };
    assert_eq!(decided_run.as_str(), run.as_str());
    assert_eq!(waited.request_digest, asked.request_digest);
    assert_eq!(waited.request, asked.request);
    assert_eq!(said.as_str(), "approved");
    assert_eq!(
        value,
        &serde_json::from_value::<runx_contracts::JsonValue>(
            serde_json::json!({"approved": true, "reason": "write it"})
        )?
    );
    assert!(
        matches!(
            after,
            runx_contracts::views::RunAfter::Ended {
                outcome: runx_contracts::RunOutcome::Completed,
                ..
            }
        ),
        "{after:?}"
    );
    // They close their own run where it stands, and that is in their day
    // too, before any pass settles it.
    orchestrator()?.resume(&runx_runtime::orchestrator::ResumeRequest {
        run_id: person_run.clone(),
        answers: runx_runtime::orchestrator::Answers {
            document: runx_contracts::ResumeDocument {
                close: Some(runx_contracts::RunClose {
                    outcome: runx_contracts::CloseOutcome::Declined,
                }),
                ..Default::default()
            },
            by: runx_contracts::Answerers {
                person: Some(kam()),
                agent: runx_contracts::Actor::agent_at_terminal(),
            },
        },
        receipt_dir: None,
        env: env(root),
        cwd: root.to_path_buf(),
        drive: runx_runtime::orchestrator::DrivePolicy::HostDriven,
        package_digest: None,
        closure_digest: None,
    })?;
    let today = today_part(&loops, "work", &off(), day, None, Utc::now())?;
    let closed = today
        .decided
        .iter()
        .filter_map(|decided| match &decided.what {
            runx_contracts::views::DecidedWhat::Close { run, outcome, .. } => {
                Some((run.as_str(), *outcome, &decided.by))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        closed,
        [(
            person_run.as_str(),
            runx_contracts::RunOutcome::Declined,
            &kam()
        )]
    );
    assert_eq!(today.decided.len(), 2, "{:?}", today.decided);
    Ok(())
}

/// A change a run proposes that would leave the loop's file as it is isn't
/// put to the person: it's refused, and only one that changes the file waits
/// on them.
#[test]
fn a_change_that_changes_nothing_waits_on_no_one() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count acme's ticks, 1 so far.\ninputs: {label: acme}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    let now = start + Duration::hours(1);
    let run = loops.pass(&acme, now)?.woke.ok_or("no wake")?;
    let revision = loops.state_now(&acme)?.active.ok_or("no revision")?;
    let propose = |brief: &str| {
        loops.propose_change(
            (&acme, &run),
            &acme,
            &revision,
            &Edit {
                brief: Some(brief),
                ..Edit::default()
            },
            "it has counted more",
            now,
        )
    };
    let same = propose("Count acme's ticks, 1 so far.")
        .err()
        .ok_or("the brief it proposes is the file's")?;
    assert!(same.to_string().contains("changes nothing"), "{same}");
    // A field of the edit given among the method's inputs goes beside them.
    let misplaced = loops
        .propose_change(
            (&acme, &run),
            &acme,
            &revision,
            &Edit {
                inputs: Some(serde_json::from_value(
                    serde_json::json!({"label": "acme", "per_day_usd": 5}),
                )?),
                ..Edit::default()
            },
            "they asked for a limit",
            now,
        )
        .err()
        .ok_or("a daily spend given as an input")?;
    assert!(
        misplaced.to_string().contains(
            "per_day_usd is the edit's own field, not one of tick's inputs: give it beside inputs"
        ),
        "{misplaced}"
    );
    assert!(loops.state_now(&acme)?.proposals.is_empty());
    propose("Count acme's ticks, 2 so far.")?;
    assert_eq!(loops.state_now(&acme)?.proposals.len(), 1);
    Ok(())
}

/// What only the person sets is a run's to propose: a daily spend and what
/// wakes it wait on the person as one change, which holds only what it
/// changes, and accepting it writes them as the person's own edit does.
#[test]
fn a_run_proposes_what_the_person_sets_and_accepting_writes_it() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\non:\n  - {every: 1d}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    let now = start + Duration::hours(1);
    let run = loops.pass(&acme, now)?.woke.ok_or("no wake")?;
    let revision = loops.state_now(&acme)?.active.ok_or("no revision")?;
    let id = loops.propose_change(
        (&acme, &run),
        &acme,
        &revision,
        &Edit {
            brief: Some("Count Acme's ticks."),
            on: Some(vec![serde_json::from_value(
                serde_json::json!({"every": "1h"}),
            )?]),
            per_day_usd: Some(5.0),
            ..Edit::default()
        },
        "they asked for hourly counts within $5 a day",
        now,
    )?;
    let state = loops.state_now(&acme)?;
    let pending = state.proposals.get(&id).ok_or("no proposal")?;
    let runx_loops::Proposal::Change {
        brief,
        on,
        per_day_usd,
        ..
    } = &pending.proposal
    else {
        return Err(format!("not a change: {:?}", pending.proposal).into());
    };
    assert_eq!(brief, &None, "the brief it gave is the file's own");
    assert_eq!(on.as_ref().map(Vec::len), Some(1));
    assert_eq!(*per_day_usd, Some(5.0));
    assert!(!loops.outdated(&state, pending)?);
    let path = root.join("loops/acme.yaml");
    let original = std::fs::read(&path)?;
    std::fs::write(&path, "invalid: [")?;
    assert!(loops.outdated(&state, pending)?);
    let _ = loop_view(&loops, "work", &acme, &off(), now)?;
    std::fs::write(&path, original)?;
    loops.accept(&acme, &id, &kam(), None, now)?;
    let written = std::fs::read_to_string(root.join("loops/acme.yaml"))?;
    assert!(written.contains("every: 1h"), "{written}");
    assert!(written.contains("per_day_usd: 5"), "{written}");
    Ok(())
}

/// A day's decisions hold an answer its loop's history let go to keep within
/// its bound: what the history no longer holds is read from the record.
#[test]
fn a_days_decisions_hold_an_answer_its_history_let_go() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\non:\n  - {every: 1d}\n",
    )?;
    let mut held = env(root);
    held.insert("RUNX_MAX_HISTORY_KEPT".to_owned(), "1".to_owned());
    let loops = Loops::open(held, root, orchestrator()?)?.conversing(LoopName::new("runx")?);
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    let mut answered = Vec::new();
    for day in 0..3 {
        let now = start + Duration::days(day) + Duration::hours(1);
        loops.run_now(&acme, &kam())?;
        let run = loops.pass(&acme, now)?.woke.ok_or("no wake")?;
        let revision = loops.state_now(&acme)?.active.ok_or("no revision")?;
        let id = loops.propose_change(
            (&acme, &run),
            &acme,
            &revision,
            &Edit {
                per_day_usd: Some(f64::from(u32::try_from(day)?) + 1.0),
                ..Edit::default()
            },
            "a budget for the day",
            now,
        )?;
        // Declined, so the file each day's run proposes against stays as it is.
        loops.decline(&acme, &id, &kam(), Some("not today"), now)?;
        answered.push(id);
    }
    let first_day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    let decided = today_part(
        &loops,
        "work",
        &off(),
        first_day,
        None,
        start + Duration::days(3),
    )?
    .decided
    .into_iter()
    .filter_map(|decided| match decided.what {
        runx_contracts::views::DecidedWhat::Proposal { proposal, .. } => {
            Some(proposal.id.to_string())
        }
        _ => None,
    })
    .collect::<Vec<_>>();
    assert_eq!(decided, [answered[0].to_string()], "the first day's answer");
    Ok(())
}

/// A change is accepted only on the revision its run ran under: one proposed
/// before a change the person accepted can't undo it, and is only declined.
#[test]
fn an_older_proposal_can_t_undo_a_change_accepted_since() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    let mut proposed = Vec::new();
    for hours in [1, 2] {
        loops.run_now(&acme, &kam())?;
        let now = start + Duration::hours(hours);
        let run = loops.pass(&acme, now)?.woke.ok_or("no wake")?;
        let revision = loops.state_now(&acme)?.active.ok_or("no revision")?;
        proposed.push(loops.propose_change(
            (&acme, &run),
            &acme,
            &revision,
            &Edit {
                brief: Some(&format!("Count Acme's ticks, {hours} hours in.")),
                ..Edit::default()
            },
            "it has counted more",
            now,
        )?);
    }
    let brief = |id: &str| -> TestResult<String> {
        match &loops
            .state_now(&acme)?
            .proposals
            .get(id)
            .ok_or("no proposal")?
            .proposal
        {
            runx_loops::Proposal::Change { brief, .. } => Ok(brief.clone().ok_or("no brief")?),
            other => Err(format!("{other:?}").into()),
        }
    };
    let (older, newer) = (proposed[0].as_str(), proposed[1].as_str());
    let accepted = brief(newer)?;
    assert_ne!(brief(older)?, accepted);

    let now = start + Duration::hours(3);
    loops.accept(&acme, newer, &kam(), None, now)?;
    let file = || std::fs::read_to_string(root.join("loops/acme.yaml"));
    assert!(file()?.contains(&accepted), "{}", file()?);
    let state = loops.state_now(&acme)?;
    assert!(loops.outdated(&state, state.proposals.get(older).ok_or("no proposal")?)?);
    let view = loop_view(&loops, "work", &acme, &off(), now)?;
    assert_eq!(
        view.summary
            .proposals
            .iter()
            .map(|pending| (pending.id.as_str(), pending.outdated))
            .collect::<Vec<_>>(),
        [(older, true)]
    );

    let refused = loops
        .accept(&acme, older, &kam(), None, now)
        .err()
        .ok_or("the older proposal was accepted")?;
    assert!(refused.to_string().contains("no longer runs"), "{refused}");
    assert!(file()?.contains(&accepted), "{}", file()?);
    loops.decline(&acme, older, &kam(), Some("it's out of date"), now)?;
    assert!(loops.state_now(&acme)?.proposals.is_empty());
    // Both answers stay in the person's day, with their words.
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    let decided = today_part(&loops, "work", &off(), day, None, now)?
        .decided
        .into_iter()
        .map(|decided| match decided.what {
            runx_contracts::views::DecidedWhat::Proposal {
                proposal,
                accepted,
                words,
                ..
            } => Ok((proposal.id.to_string(), accepted, words)),
            other => Err(format!("{other:?}")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(decided.len(), 2, "{decided:?}");
    assert!(
        decided.contains(&(newer.to_owned(), true, None)),
        "{decided:?}"
    );
    assert!(
        decided.contains(&(older.to_owned(), false, Some("it's out of date".to_owned()))),
        "{decided:?}"
    );
    Ok(())
}

/// A run that answers its loop in another shape than runx/loop.result.v1
/// failed as the loop's run: it's on the retry ladder and the person's day
/// as failing, saying why, and nothing it said is enacted or told.
#[test]
fn a_wake_whose_loop_output_doesnt_read_fails_saying_why() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Drift.\ninputs: {label: acme, drift: true}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    let passed = loops.pass(&acme, start)?;
    let [(_, Ending::Failed { why: Some(why), .. })] = passed.settled.as_slice() else {
        return Err(format!("it failed: {passed:?}").into());
    };
    assert!(why.contains("isn't runx/loop.result.v1"), "{why}");
    assert!(why.contains("notice"), "it names what didn't read: {why}");
    let state = loops.state_now(&acme)?;
    assert_eq!(state.failures, 1);
    assert!(state.notices.is_empty(), "{:?}", state.notices);
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    assert_eq!(
        today_part(&loops, "work", &off(), day, None, start)?
            .failing
            .len(),
        1,
        "the person's day shows it failing"
    );
    Ok(())
}

#[test]
fn a_failing_wake_is_tried_again_on_the_ladder_and_pauses_after_three() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Fail.\ninputs: {label: acme, fail: true}\npolicy: {retry: [1m, 5m]}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    let failed = loops.pass(&acme, start)?;
    assert!(failed.woke.is_some(), "{failed:?}");
    let [(_, Ending::Failed { why: Some(why), .. })] = failed.settled.as_slice() else {
        return Err(format!("it failed: {failed:?}").into());
    };
    // Why, in the failure's own words: what decided it and where are its
    // run's view's, never the person's line.
    assert_eq!(why, "told to fail");
    let state = loops.state_now(&acme)?;
    assert_eq!(
        (state.failures, state.position),
        (1, 0),
        "a failure keeps its events"
    );
    // The person's day lists it failing, as one notice for the whole run of
    // failures.
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    let failing = |now| -> TestResult<Vec<(String, bool)>> {
        Ok(today_part(&loops, "work", &off(), day, None, now)?
            .failing
            .into_iter()
            .map(|failing| (failing.notice.to_string(), failing.paused))
            .collect())
    };
    let episode = failing(start)?;
    assert!(matches!(episode.as_slice(), [(_, false)]), "{episode:?}");
    // Not before its retry time.
    assert_eq!(loops.pass(&acme, start + Duration::seconds(30))?.woke, None);
    // The person's "run now" since is their act, and wakes it at once.
    loops.run_now(&acme, &kam())?;
    assert!(
        loops
            .pass(&acme, start + Duration::seconds(40))?
            .woke
            .is_some()
    );
    let ladder = loops
        .pass(&acme, start + Duration::minutes(8))?
        .woke
        .ok_or("the ladder tried it again")?;
    let state = loops.state_now(&acme)?;
    assert!(
        matches!(&state.status, Status::Paused { why, .. } if why.starts_with("3 failures in a row")),
        "{:?}",
        state.status
    );
    // Paused, it waits on the person, still in their day under the same
    // notice: the failures it paused for are the ones they were told of.
    assert_eq!(
        failing(start + Duration::minutes(8))?,
        [(episode[0].0.clone(), true)]
    );
    let paused = loop_view(&loops, "work", &acme, &off(), start + Duration::minutes(8))?.summary;
    assert_eq!(paused.state, LoopStateName::Paused);
    assert!(
        paused
            .why
            .as_deref()
            .is_some_and(|why| why.starts_with("3 failures in a row"))
    );
    assert!(matches!(
        paused.last.map(|last| last.ending),
        Some(Ending::Failed { .. })
    ));
    assert_eq!(
        paused.can,
        [
            LoopAction::Start,
            LoopAction::Stop,
            LoopAction::RunNow,
            LoopAction::Message,
            LoopAction::Retry,
            LoopAction::Skip
        ]
    );
    // Paused, it runs nothing; the person's retry gives the batch a new attempt.
    assert_eq!(loops.pass(&acme, start + Duration::hours(1))?.woke, None);
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Fail.\ninputs: {label: acme}\npolicy: {retry: [1m, 5m]}\n",
    )?;
    loops.retry(&acme, &kam(), start + Duration::hours(1))?;
    let again = loops.pass(&acme, start + Duration::hours(2))?;
    assert!(
        matches!(again.settled.as_slice(), [(_, Ending::Answered { .. })]),
        "{again:?}"
    );
    // The wake the retry started names who retried; the ladder's own names
    // no one.
    let retried_by = |run: &str| -> TestResult<Option<runx_contracts::Actor>> {
        // Its wake, read from any time on.
        Ok(loops
            .moment(|read| {
                runx_loops::run_wake(&loops, read, "work", run, "", None).map(|(wake, _)| wake)
            })?
            .ok_or("no wake")?
            .woken_by
            .retried_by)
    };
    assert_eq!(retried_by(&again.settled[0].0)?, Some(kam()));
    assert_eq!(retried_by(&ladder)?, None);
    // Both of the person's wakes are answered.
    assert_eq!(loops.state_now(&acme)?.position, 2);
    assert!(failing(start + Duration::hours(2))?.is_empty());
    Ok(())
}

/// Only a run that answered proposes. One whose first step returned a wake
/// and a notice and whose next step failed has no answer: the loop enacts
/// neither, and tries it again on its ladder (Codex, upgrade review,
/// finding 13).
#[test]
fn a_run_that_failed_after_a_step_returned_its_loop_result_proposes_nothing() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick_then_fail\nbrief: Count, then fail.\ninputs: {label: acme}\npolicy: {retry: [1m]}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    let failed = loops.pass(&acme, start)?;
    assert!(
        matches!(failed.settled.as_slice(), [(_, Ending::Failed { .. })]),
        "{failed:?}"
    );
    let state = loops.state_now(&acme)?;
    assert!(state.notices.is_empty(), "{:?}", state.notices);
    assert!(state.wakes.is_empty(), "{:?}", state.wakes);
    assert!(state.proposals.is_empty());
    assert!(state.retry_at.is_some(), "it's tried again on its ladder");
    Ok(())
}

/// The loop runs the file as written now: going back to an earlier revision
/// runs it again, and a file that doesn't validate starts nothing, the
/// revision before it included, until it's fixed, which clears its
/// couldn't-run (Codex, review 3, finding 11).
#[test]
fn the_loop_runs_its_file_as_written_now_and_an_invalid_one_starts_nothing() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    let a = "calls: ./skills/ticker#tick\nbrief: A.\ninputs: {label: a}\n";
    let b = "calls: ./skills/ticker#tick\nbrief: B.\ninputs: {label: b}\n";
    write_loop(root, "acme", a)?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    let first = loops.state_now(&acme)?.active;
    write_loop(root, "acme", b)?;
    loops.pass(&acme, start)?;
    assert_ne!(loops.state_now(&acme)?.active, first, "B is the loop's now");
    write_loop(root, "acme", a)?;
    loops.pass(&acme, start)?;
    assert_eq!(
        loops.state_now(&acme)?.active,
        first,
        "back to A, A runs again"
    );

    write_loop(root, "acme", "calls: [not a skill\n")?;
    loops.run_now(&acme, &kam())?;
    let invalid = loops.pass(&acme, start + Duration::minutes(1))?;
    assert_eq!(
        invalid.woke, None,
        "nothing starts on a file that doesn't validate"
    );
    assert!(loops.state_now(&acme)?.couldnt.is_some());
    let not_ready = loop_view(&loops, "work", &acme, &off(), start + Duration::minutes(1))?.summary;
    assert_eq!(not_ready.state, LoopStateName::NotReady);
    assert!(
        not_ready
            .why
            .as_deref()
            .is_some_and(|why| why.contains("doesn't validate")),
        "{not_ready:?}"
    );
    assert!(!not_ready.can.contains(&LoopAction::Start));
    write_loop(root, "acme", a)?;
    let restarted = loops.start(&acme, &kam(), start + Duration::minutes(2))?;
    assert!(!restarted.invalid_file);
    let fixed = loops.pass(&acme, start + Duration::minutes(2))?;
    assert!(
        fixed.woke.is_some(),
        "the person's run now goes once it's fixed"
    );
    assert_eq!(loops.state_now(&acme)?.couldnt, None);
    Ok(())
}

/// A mail connector whose inbox is a feed, served over HTTP.
const MAIL: &str = r#"
schema: runx.connector.v1
name: example/mail
title: Example Mail
description: Mail with an inbox feed.
auth: {none: {}}
placements: {local: {auth: [none]}}
feeds:
  inbox:
    description: Replies, bounces and unsubscribes, oldest first.
    operation: inbox.read
    cursor: {input: after, result: cursor}
    events: {result: events, id: id}
    more: more
    wait: wait
    gap: gap
operations:
  inbox.read:
    description: Read what arrived after a cursor.
    verb: read
    scopes: [mail.read]
    target: {template: "https://mail.example.com/inbox"}
    input_schema:
      type: object
      additionalProperties: false
      properties:
        after: {type: string}
        wait: {type: integer, minimum: 0, maximum: 60}
    result_fields: [events, cursor, more, gap]
    cost: {usd_micro: 0, per: request, source: docs, source_url: "https://mail.example.com/pricing"}
    implementation:
      http:
        allowed_hosts: [mail.example.com]
        requests:
          - http_method: GET
            url: "https://mail.example.com/inbox"
            query: {after: {"$argument": "/after"}, wait: {"$argument": "/wait"}}
        result_paths: {events: acknowledgement.events, cursor: acknowledgement.cursor, more: acknowledgement.more, gap: acknowledgement.gap}
"#;

/// The mail provider's wire: it answers each read with the next page it was
/// given, the last one again once they run out, and keeps each URL it got.
#[derive(Clone, Default)]
struct Wire {
    during: Option<std::sync::Arc<dyn Fn() -> TestResult + Send + Sync>>,
    pages: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    sent: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl runx_runtime::RuntimeHttpTransport for Wire {
    fn send(
        &self,
        request: runx_runtime::RuntimeHttpRequest,
    ) -> Result<runx_runtime::RuntimeHttpResponse, runx_runtime::RuntimeHttpError> {
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(request.url);
        }
        if let Some(during) = &self.during {
            during().map_err(|e| runx_runtime::RuntimeHttpError::Transport {
                message: e.to_string(),
            })?;
        }
        let mut pages =
            self.pages
                .lock()
                .map_err(|_| runx_runtime::RuntimeHttpError::Transport {
                    message: "the wire's pages are poisoned".to_owned(),
                })?;
        let page = if pages.len() > 1 {
            pages.remove(0)
        } else {
            pages[0].clone()
        };
        Ok(runx_runtime::RuntimeHttpResponse::new(
            200,
            page.to_string(),
        ))
    }
}

#[test]
fn a_provider_returning_after_removal_cannot_deliver_to_an_identical_replacement() -> TestResult {
    const SOURCE: &str = "calls: ./skills/ticker#tick\nbrief: Count mail.\ninputs: {label: acme}\non: [{feed: example/mail/inbox}]\n";
    for failure in [false, true] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write_skill(root)?;
        std::fs::create_dir_all(root.join("connectors/example/mail"))?;
        std::fs::write(root.join("connectors/example/mail/connector.yaml"), MAIL)?;
        write_loop(root, "acme", SOURCE)?;
        let workspace = root.to_path_buf();
        let wire = Wire {
            during: Some(std::sync::Arc::new(move || {
                let second = open(&workspace)?;
                let name = LoopName::new("acme")?;
                second.remove(&name, &kam(), Utc::now())?;
                write_loop(&workspace, "acme", SOURCE)?;
                second.start(&name, &kam(), Utc::now())?;
                if failure {
                    return Err("old provider failed".into());
                }
                Ok(())
            })),
            ..Default::default()
        };
        wire.pages.lock().map_err(|_|"poisoned")?.push(serde_json::json!({"events":[{"id":"late","type":"reply"}],"cursor":"late","more":false,"gap":true}));
        let effects = runx_runtime::RuntimeEffectRegistry::with_effect(
            runx_runtime::OperationEffect::with_http_transport(wire),
        )?;
        let loops = Loops::open(env(root), root, LocalOrchestrator::with_effects(effects))?;
        let name = LoopName::new("acme")?;
        loops.start(&name, &kam(), Utc::now())?;
        let before = loops.state_now(&name)?.version;
        let feed = loops.sources(&name)?.feeds.remove(0);
        let result = loops.poll(&name, &feed, std::time::Duration::from_secs(50));
        assert!(result?.superseded);
        let next = loops.sources(&name)?.feeds.remove(0);
        assert_ne!(feed, next);
        assert!(
            loops
                .poll(&name, &feed, std::time::Duration::ZERO)?
                .superseded
        );
        let after = loops.state_now(&name)?;
        assert!(after.version > before && !after.removed);
        assert!(after.cursors.is_empty() && after.feeds_failing.is_empty());
        assert!(loops.pass(&name, Utc::now())?.woke.is_none());
    }
    Ok(())
}

/// What a feed answers is taken into the loop's inbox once, under each
/// event's provider id, its cursor moving after it; a poll that finds
/// nothing appends nothing; and the wake it causes has the events in its
/// batch. A provider that can't replay from the cursor wakes it with a gap.
#[test]
fn a_feed_s_events_go_into_the_inbox_once_and_wake_the_loop_with_them() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    std::fs::create_dir_all(root.join("connectors/example/mail"))?;
    std::fs::write(root.join("connectors/example/mail/connector.yaml"), MAIL)?;
    let wire = Wire::default();
    let reply = serde_json::json!({"id": "m1", "type": "reply", "from": "ana@example.org"});
    let bounce = serde_json::json!({"id": "m2", "type": "bounce"});
    wire.pages.lock().map_err(|_| "poisoned")?.extend([
        serde_json::json!({"events": [reply], "cursor": "1", "more": true, "gap": false}),
        serde_json::json!({"events": [bounce], "cursor": "2", "more": false, "gap": false}),
        // Read again after a crash, before its cursor moved: nothing twice.
        serde_json::json!({"events": [bounce], "cursor": "2", "more": false, "gap": false}),
        serde_json::json!({"events": [], "cursor": "2", "more": false, "gap": false}),
        serde_json::json!({"events": [], "cursor": "9", "more": false, "gap": true}),
    ]);
    let effects = runx_runtime::RuntimeEffectRegistry::with_effect(
        runx_runtime::OperationEffect::with_http_transport(wire.clone()),
    )?;
    let loops = Loops::open(env(root), root, LocalOrchestrator::with_effects(effects))?
        .conversing(LoopName::new("runx")?);
    let acme = LoopName::new("acme")?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's mail.\ninputs: {label: acme}\non: [{feed: example/mail/outbox}]\n",
    )?;
    let refused = loops
        .start(&acme, &kam(), Utc::now())
        .err()
        .map(|error| error.to_string());
    assert!(
        refused
            .as_deref()
            .is_some_and(|why| why.contains("connector example/mail offers no feed outbox")),
        "{refused:?}"
    );
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's mail.\ninputs: {label: acme}\non: [{feed: example/mail/inbox}]\n",
    )?;
    loops.start(&acme, &kam(), Utc::now())?;
    let feeds = loops.sources(&acme)?.feeds;
    assert_eq!(feeds.len(), 1);
    let wait = std::time::Duration::from_secs(50);

    let first = loops.poll(&acme, &feeds[0], wait)?;
    assert_eq!((first.taken, first.more), (1, true));
    let second = loops.poll(&acme, &feeds[0], wait)?;
    assert_eq!((second.taken, second.more), (1, false));
    assert_eq!(
        loops.poll(&acme, &feeds[0], wait)?.taken,
        0,
        "nothing twice"
    );
    let inbox = loops.state_now(&acme)?;
    assert_eq!(
        inbox.cursors.get("example/mail/inbox").map(String::as_str),
        Some("\"2\"")
    );
    let before = loops.state_now(&acme)?.version;
    assert_eq!(loops.poll(&acme, &feeds[0], wait)?.taken, 0);
    assert_eq!(
        loops.state_now(&acme)?.version,
        before,
        "a poll that finds nothing records nothing"
    );
    let sent = wire.sent.lock().map_err(|_| "poisoned")?.clone();
    assert!(
        !sent[0].contains("after="),
        "from the feed's start: {}",
        sent[0]
    );
    assert!(
        sent[1].contains("after=1") && sent[1].contains("wait=50"),
        "{}",
        sent[1]
    );
    assert!(sent[3].contains("after=2"), "{}", sent[3]);

    let woke = loops.pass(&acme, Utc::now())?;
    let run = woke
        .woke
        .clone()
        .ok_or_else(|| format!("the feed's events didn't wake it: {woke:?}"))?;
    assert_eq!(
        result(root, &run)?["kinds"],
        serde_json::json!(["feed", "feed"])
    );

    let gap = loops.poll(&acme, &feeds[0], wait)?;
    assert_eq!(gap.taken, 1);
    assert_eq!(
        loops
            .state_now(&acme)?
            .cursors
            .get("example/mail/inbox")
            .map(String::as_str),
        Some("\"9\""),
        "read on from where the provider can replay"
    );
    let woke = loops.pass(&acme, Utc::now())?;
    let run = woke.woke.ok_or("the gap didn't wake it")?;
    assert_eq!(result(root, &run)?["kinds"], serde_json::json!(["gap"]));
    Ok(())
}

/// A feed that can't be read says so on the loop's record, once for each
/// reason however often it's tried, so a loop that can't hear its feed never
/// looks well; a read that works clears it.
#[test]
fn a_feed_that_can_t_be_read_says_so_on_the_loop_until_it_reads_again() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    std::fs::create_dir_all(root.join("connectors/example/mail"))?;
    std::fs::write(root.join("connectors/example/mail/connector.yaml"), MAIL)?;
    let wire = Wire::default();
    wire.pages.lock().map_err(|_| "poisoned")?.extend([
        serde_json::json!({"nothing": "a feed reads"}),
        serde_json::json!({"nothing": "a feed reads"}),
        serde_json::json!({"events": [], "cursor": "1", "more": false, "gap": false}),
        serde_json::json!({"nothing": "a feed reads"}),
    ]);
    let effects = runx_runtime::RuntimeEffectRegistry::with_effect(
        runx_runtime::OperationEffect::with_http_transport(wire.clone()),
    )?;
    let loops = Loops::open(env(root), root, LocalOrchestrator::with_effects(effects))?
        .conversing(LoopName::new("runx")?);
    let acme = LoopName::new("acme")?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's mail.\ninputs: {label: acme}\non: [{feed: example/mail/inbox}]\n",
    )?;
    loops.start(&acme, &kam(), Utc::now())?;
    let feeds = loops.sources(&acme)?.feeds;
    let wait = std::time::Duration::from_secs(50);
    let refused = loops
        .poll(&acme, &feeds[0], wait)
        .err()
        .ok_or("a page with no events read")?;
    let failing = loops
        .state_now(&acme)?
        .feeds_failing
        .get("example/mail/inbox")
        .cloned()
        .ok_or("the failure isn't on the loop")?;
    assert_eq!(failing.why, refused.to_string());
    // Its view says so once, beside what the always-on runx can't do for it.
    let host = Host {
        troubles: vec![
            Trouble {
                location: runx_runtime::WorkspaceLocation {
                    workspace: root.canonicalize()?,
                    project: None,
                    receipts: None,
                },
                feed_activation: Some(feeds[0].activation.clone()),
                loop_name: Some("acme".to_owned()),
                feed: Some("example/mail/inbox".to_owned()),
                run_progress: None,
                run: None,
                unheard: None,
                why: "the same feed".to_owned(),
                since: "2026-11-17T00:00:00Z".to_owned(),
            },
            Trouble {
                location: runx_runtime::WorkspaceLocation {
                    workspace: root.canonicalize()?,
                    project: None,
                    receipts: None,
                },
                feed_activation: None,
                loop_name: Some("acme".to_owned()),
                feed: None,
                run_progress: None,
                run: None,
                unheard: None,
                why: "its host is gone".to_owned(),
                since: "2026-11-17T00:00:00Z".to_owned(),
            },
        ],
        ..off()
    };
    let view = loop_view(&loops, "work", &acme, &host, Utc::now())?;
    assert_eq!(
        view.summary
            .failing
            .iter()
            .map(|failing| (failing.what, failing.why.as_str()))
            .collect::<Vec<_>>(),
        [
            (FailingWhat::Feed, refused.to_string().as_str()),
            (FailingWhat::Host, "its host is gone")
        ]
    );
    let version = loops.state_now(&acme)?.version;
    assert!(loops.poll(&acme, &feeds[0], wait).is_err());
    assert_eq!(
        loops.state_now(&acme)?.version,
        version,
        "the same reason is said once"
    );
    loops.poll(&acme, &feeds[0], wait)?;
    assert!(
        loops.state_now(&acme)?.feeds_failing.is_empty(),
        "a read that works clears it"
    );
    let mut host = host;
    let unavailable = loop_view(&loops, "work", &acme, &host, Utc::now())?;
    assert_eq!(unavailable.summary.failing.len(), 2);
    host.troubles[0].feed_activation = Some("retired".into());
    let mut other = host.troubles[1].clone();
    other.location.project = Some(root.join("different"));
    host.troubles.push(other);
    let cleared = loop_view(&loops, "work", &acme, &host, Utc::now())?;
    assert_eq!(cleared.summary.failing.len(), 1);
    assert_eq!(cleared.summary.failing[0].what, FailingWhat::Host);
    assert!(loops.poll(&acme, &feeds[0], wait).is_err());
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count mail.\ninputs: {label: acme}\n",
    )?;
    loops.start(&acme, &kam(), Utc::now())?;
    assert!(loops.state_now(&acme)?.feeds_failing.is_empty());
    assert!(loops.sources(&acme)?.feeds.is_empty());
    assert!(loops.poll(&acme, &feeds[0], wait)?.superseded);
    let after = loop_view(&loops, "work", &acme, &host, Utc::now())?;
    assert_eq!(after.summary.failing.len(), 1);
    assert_eq!(after.summary.failing[0].what, FailingWhat::Host);
    Ok(())
}

/// A webhook whose trigger names its sender's delivery header knows each
/// delivery by it: a retry with another body is the delivery it repeats,
/// another id is another event, and a request without the header is refused.
#[test]
fn a_webhook_knows_each_delivery_by_its_sender_s_header() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's mail.\ninputs: {label: acme}\non: [{webhook: inbound, delivery: X-Delivery-Id}]\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let token = runx_loops::digest(b"token");
    loops.rotate_token(&acme, None, &token)?;
    loops.start(&acme, &kam(), Utc::now())?;
    let delivered = |id: &str| vec![("X-Delivery-Id".to_owned(), id.to_owned())];
    assert!(loops.take_webhook(&acme, "inbound", &token, &delivered("d1"), br#"{"n": 1}"#)?);
    assert!(
        !loops.take_webhook(
            &acme,
            "inbound",
            &token,
            &delivered("d1"),
            br#"{"n": 1, "retried": true}"#
        )?,
        "a retry is the delivery it repeats"
    );
    assert!(
        loops.take_webhook(&acme, "inbound", &token, &delivered("d2"), br#"{"n": 1}"#)?,
        "another delivery is another event"
    );
    let path = acme.path(root);
    let bytes = std::fs::read(&path)?;
    loops.remove(&acme, &kam(), Utc::now())?;
    assert!(loops.rotate_token(&acme, None, &token).is_err());
    std::fs::write(&path, bytes)?;
    loops.start(&acme, &kam(), Utc::now())?;
    assert!(loops.sources(&acme)?.webhooks.is_empty());
    loops.rotate_token(&acme, None, &token)?;
    assert!(loops.take_webhook(&acme, "inbound", &token, &delivered("d1"), br#"{"n": 1}"#)?);
    let reopened = open(root)?;
    assert!(!reopened.take_webhook(&acme, "inbound", &token, &delivered("d1"), b"{}")?);
    let bytes = std::fs::read(&path)?;
    reopened.remove(&acme, &kam(), Utc::now())?;
    std::fs::write(&path, bytes)?;
    reopened.rotate_token(&acme, None, &token)?;
    reopened.start(&acme, &kam(), Utc::now())?;
    assert!(loops.take_webhook(&acme, "inbound", &token, &delivered("d1"), b"{}")?);
    let missing = loops
        .take_webhook(&acme, "inbound", &token, &[], br#"{"n": 3}"#)
        .err()
        .map(|error| error.to_string());
    assert_eq!(
        missing.as_deref(),
        Some(
            "webhook inbound knows each delivery by its x-delivery-id header, which this request doesn't carry"
        )
    );
    let malformed = runx_loops::LoopFile::parse(
        b"calls: ./skills/ticker#tick\nbrief: Count.\non: [{webhook: inbound, delivery: \"not a header\"}]\n",
    )
    .err()
    .map(|error| error.to_string());
    assert!(
        malformed.is_some_and(|why| why.contains("isn't a header name")),
        "a header name is a token"
    );
    Ok(())
}

/// A webhook's token routes a request to its loop while the loop takes it;
/// each payload goes in the inbox once, by its body, and wakes the loop with
/// it in the batch; a new token retires the one before.
#[test]
fn a_webhook_s_payload_goes_into_the_inbox_once_and_a_new_token_retires_the_old() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's mail.\ninputs: {label: acme}\non: [{webhook: inbound}]\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let first = runx_loops::digest(b"first-token");
    assert_eq!(loops.rotate_token(&acme, None, &first)?, "inbound");
    let refused = loops
        .rotate_token(&acme, Some("outbound"), &first)
        .err()
        .map(|error| error.to_string());
    assert_eq!(
        refused.as_deref(),
        Some("loop acme takes no webhook outbound; its file names webhook inbound")
    );
    // Not started, it takes nothing.
    assert!(loops.sources(&acme)?.webhooks.is_empty());
    loops.start(&acme, &kam(), Utc::now())?;
    let webhooks = loops.sources(&acme)?.webhooks;
    assert_eq!(
        webhooks.get("inbound"),
        Some(&first),
        "its token routes to it"
    );
    let body = br#"{"id": "m1", "type": "reply", "from": "ana@example.org"}"#;
    assert!(loops.take_webhook(&acme, "inbound", &first, &[], body)?);
    assert!(
        !loops.take_webhook(&acme, "inbound", &first, &[], body)?,
        "the same payload once"
    );
    let invalid = loops
        .take_webhook(&acme, "inbound", &first, &[], b"not json")
        .err()
        .map(|error| error.to_string());
    assert!(invalid.is_some_and(|why| why.starts_with("a webhook's payload is JSON")));

    let woke = loops.pass(&acme, Utc::now())?;
    let run = woke
        .woke
        .clone()
        .ok_or_else(|| format!("the payload didn't wake it: {woke:?}"))?;
    assert_eq!(result(root, &run)?["kinds"], serde_json::json!(["webhook"]));

    let second = runx_loops::digest(b"second-token");
    loops.rotate_token(&acme, Some("inbound"), &second)?;
    assert_eq!(
        loops.sources(&acme)?.webhooks.get("inbound"),
        Some(&second),
        "the new token routes to it"
    );
    assert!(
        loops
            .take_webhook(&acme, "inbound", &first, &[], br#"{"id": "m2"}"#)
            .is_err(),
        "the old token is taken nowhere"
    );
    loops.stop(&acme, &kam(), "done", Utc::now())?;
    assert!(
        loops.sources(&acme)?.webhooks.is_empty(),
        "a stopped loop takes nothing"
    );
    Ok(())
}

#[test]
fn two_creates_publish_one_loop_and_return_only_its_revision() -> TestResult {
    let temp = tempfile::tempdir()?;
    write_skill(temp.path())?;
    let loops = open(temp.path())?;
    let name = LoopName::new("acme")?;
    let inputs = serde_json::from_value::<runx_contracts::JsonObject>(
        serde_json::json!({ "label": "acme" }),
    )?;
    let barrier = std::sync::Barrier::new(2);
    let create = |brief: &str| {
        barrier.wait();
        loops.create_calling(
            &name,
            "./skills/ticker#tick",
            brief,
            inputs.clone(),
            Vec::new(),
        )
    };
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| create("First draft."));
        let second = scope.spawn(|| create("Second draft."));
        (first.join(), second.join())
    });
    let first = first.map_err(|_| "first writer panicked")?;
    let second = second.map_err(|_| "second writer panicked")?;
    let written = loops.written_file(&name)?.ok_or("the winning loop")?;
    let (revision, loser) = match (first, second) {
        (Ok(revision), Err(loser)) | (Err(loser), Ok(revision)) => (revision, loser),
        _ => return Err("exactly one writer must publish".into()),
    };
    assert_eq!(revision, written.revision);
    assert_eq!(loser.field(), Some("/loop"));
    Ok(())
}

#[test]
fn discarding_a_loop_invalidates_actions_for_an_identical_replacement() -> TestResult {
    let temp = tempfile::tempdir()?;
    write_skill(temp.path())?;
    let loops = open(temp.path())?;
    let name = LoopName::new("acme")?;
    let make = || {
        loops
            .create_calling(
                &name,
                "./skills/ticker#tick",
                "Count once.",
                serde_json::from_value(serde_json::json!({"label": "acme"}))?,
                Vec::new(),
            )
            .map_err(Box::<dyn std::error::Error>::from)
    };
    let now = at("2026-11-17T00:01:00Z")?;
    let discarded = make()?;
    loops.remove_revision(&name, &kam(), now, Some(&discarded), true)?;
    let replacement = make()?;
    assert_ne!(discarded, replacement);
    assert_eq!(
        loops.written_file(&name)?.ok_or("replacement")?.revision,
        replacement
    );
    assert_eq!(loops.inspect_setup(&name, now)?.revision, replacement);
    assert!(loops.setup_at(&name, &discarded, now).is_err());
    assert!(matches!(
        loops.start_revision(&name, &kam(), now, Some(&discarded)),
        Err(LoopError::Moved(_))
    ));
    assert!(matches!(
        loops.remove_revision(&name, &kam(), now, Some(&discarded), true),
        Err(LoopError::Moved(_))
    ));
    loops.start_revision(&name, &kam(), now, Some(&replacement))?;
    assert!(matches!(
        loops.remove_revision(&name, &kam(), now, Some(&replacement), true),
        Err(LoopError::Refused(_))
    ));
    assert_eq!(loops.state_now(&name)?.status, Status::Running);
    Ok(())
}

#[test]
fn activation_and_discard_of_one_draft_cannot_both_commit() -> TestResult {
    let temp = tempfile::tempdir()?;
    write_skill(temp.path())?;
    let loops = open(temp.path())?;
    let name = LoopName::new("acme")?;
    let revision = loops.create_calling(
        &name,
        "./skills/ticker#tick",
        "Count once.",
        serde_json::from_value(serde_json::json!({"label": "acme"}))?,
        Vec::new(),
    )?;
    let now = at("2026-11-17T00:01:00Z")?;
    let barrier = std::sync::Barrier::new(2);
    let (start, discard) = std::thread::scope(|scope| {
        let start = scope.spawn(|| {
            barrier.wait();
            loops.start_revision(&name, &kam(), now, Some(&revision))
        });
        let discard = scope.spawn(|| {
            barrier.wait();
            loops.remove_revision(&name, &kam(), now, Some(&revision), true)
        });
        (start.join(), discard.join())
    });
    let start = start.map_err(|_| "activation thread panicked")?;
    let discard = discard.map_err(|_| "discard thread panicked")?;
    assert_ne!(start.is_ok(), discard.is_ok(), "{start:?}, {discard:?}");
    assert_eq!(name.path(temp.path()).exists(), start.is_ok());
    Ok(())
}

/// A skill `acme` at `root` that ships a loop with a goal: its cycle counts
/// a label it's given and one it keeps, measure judges it and strategise
/// revises it.
fn write_shipping_skill(root: &Path) -> TestResult {
    let dir = root.join("skills/acme");
    std::fs::create_dir_all(dir.join("loops"))?;
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: acme\ndescription: Ships its own loop.\n---\n\nCounts.\n",
    )?;
    let step = "    steps:\n      - id: count\n        tool: data.digest\n        inputs: {value: counted}\n";
    std::fs::write(
        dir.join("run.yaml"),
        format!(
            "minimum_runx: 0.12.0\nmethods:\n  cycle:\n    inputs:\n      label: {{type: string}}\n      keep: {{type: string}}\n{step}  measure:\n{step}  strategise:\n{step}"
        ),
    )?;
    std::fs::write(
        dir.join("loops/acme.yaml"),
        "calls: .#cycle\nbrief: Count what wakes it.\ninputs: {label: shipped, keep: kept}\non: [{every: 1d}]\ngoal: {says: Ten counts a fortnight., evaluator: .#measure, window: 14d, revise: .#strategise}\n",
    )?;
    Ok(())
}

/// A loop that starts as a skill's own loop is that loop's file: what it
/// calls and its goal's check and revise named as the skill it's made from,
/// its inputs with each one asked for in place of its own. Asking it to call
/// another method, or to start as a skill that ships no loop, is refused at
/// the field it's about, and a loop no skill's loop starts needs what it
/// calls.
#[test]
fn a_loop_starts_as_a_skills_own_loop_with_what_is_asked_in_its_place() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_shipping_skill(root)?;
    let loops = open(root)?;
    let asked = |inputs: serde_json::Value| -> TestResult<runx_loops::AskedLoop> {
        Ok(runx_loops::AskedLoop {
            name: "counts".to_owned(),
            from: Some("./skills/acme".to_owned()),
            inputs: serde_json::from_value(inputs)?,
            ..runx_loops::AskedLoop::default()
        })
    };
    let counts = LoopName::new("counts")?;
    loops.create(
        &counts,
        loops.asked_loop(asked(serde_json::json!({"label": "asked"}))?)?,
    )?;
    let file = runx_loops::LoopFile::parse(&std::fs::read(counts.path(root))?)?;
    assert_eq!(file.calls.to_string(), "./skills/acme#cycle");
    let goal = file.goal.ok_or("the skill's loop has a goal")?;
    assert_eq!(goal.evaluator.to_string(), "./skills/acme#measure");
    assert_eq!(goal.revise.as_deref(), Some("strategise"));
    assert_eq!(
        serde_json::json!(file.inputs),
        serde_json::json!({"label": "asked", "keep": "kept"})
    );
    assert_eq!(file.on.len(), 1);
    // Where its runs work in memory is said as it's made, in place of the
    // memory its skill's loop ships with, and checked as its file is.
    let branded = LoopName::new("branded")?;
    let mut with_memory = asked(serde_json::json!({}))?;
    with_memory.name = "branded".to_owned();
    with_memory.memory = Some(serde_json::from_value(serde_json::json!({
        "read": ["personal", "workspace", {"brand": "acme"}],
        "keep": ["said", "observed"],
    }))?);
    loops.create(&branded, loops.asked_loop(with_memory.clone())?)?;
    let file = runx_loops::LoopFile::parse(&std::fs::read(branded.path(root))?)?;
    assert_eq!(
        serde_json::json!(
            file.memory
                .place()
                .iter()
                .map(runx_loops::MemoryLevel::as_memory)
                .collect::<Vec<_>>()
        ),
        serde_json::json!([{"level": "personal"}, {"level": "workspace"}, {"level": "brand", "brand": "acme"}])
    );
    with_memory.name = "wrongly".to_owned();
    with_memory.memory = Some(serde_json::from_value(
        serde_json::json!({"read": [{"team": "acme"}]}),
    )?);
    let wrongly = loops.create(&LoopName::new("wrongly")?, loops.asked_loop(with_memory)?);
    assert!(
        wrongly
            .err()
            .is_some_and(|error| error.to_string().contains("level of memory")),
        "a level memory doesn't have is refused"
    );

    let field = |made: Result<runx_loops::NewLoop, runx_loops::LoopError>| {
        made.err()
            .map(|error| (error.field().map(str::to_owned), error.to_string()))
    };
    let mut another = asked(serde_json::json!({}))?;
    another.calls = Some("./skills/acme#measure".to_owned());
    let refused = field(loops.asked_loop(another)).ok_or("another method is refused")?;
    assert_eq!(refused.0.as_deref(), Some("/calls"), "{refused:?}");
    let mut none = asked(serde_json::json!({}))?;
    none.from = Some("./skills/ticker".to_owned());
    let refused = field(loops.asked_loop(none)).ok_or("a skill with no loop is refused")?;
    assert_eq!(refused.0.as_deref(), Some("/from"), "{refused:?}");
    assert!(refused.1.contains("ships no loop"), "{refused:?}");
    let bare = runx_loops::AskedLoop {
        name: "bare".to_owned(),
        ..runx_loops::AskedLoop::default()
    };
    let refused = field(loops.asked_loop(bare)).ok_or("a loop with nothing to call is refused")?;
    assert_eq!(refused.0.as_deref(), Some("/calls"), "{refused:?}");
    Ok(())
}

/// A run's new loop that starts as a skill's own loop waits for the person
/// with that loop's whole file, its goal included, and accepting it writes
/// that file: nothing is read from the package again.
#[test]
fn a_runs_new_loop_from_a_skills_own_loop_waits_with_its_whole_file() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_shipping_skill(root)?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    loops.create_calling(
        &acme,
        "./skills/ticker#tick",
        "Count Acme's ticks.",
        serde_json::from_value(serde_json::json!({"label": "acme"}))?,
        Vec::new(),
    )?;
    let now = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), now)?;
    let revision = loops
        .state_now(&acme)?
        .active
        .ok_or("acme runs a revision")?;
    let new = loops.asked_loop(runx_loops::AskedLoop {
        name: "counts".to_owned(),
        from: Some("./skills/acme".to_owned()),
        why: "So the counts are judged.".to_owned(),
        ..runx_loops::AskedLoop::default()
    })?;
    loops.run_now(&acme, &kam())?;
    let run = loops.pass(&acme, now)?.woke.ok_or("no proposer")?;
    let id = loops.propose_new_loop((&acme, &run, &revision), new, now)?;
    let pending = loops
        .state_now(&acme)?
        .proposals
        .get(&id)
        .cloned()
        .ok_or("it waits")?;
    let runx_loops::Proposal::NewLoop { from, template, .. } = pending.proposal else {
        return Err("a new loop is proposed".into());
    };
    assert_eq!(from.as_deref(), Some("./skills/acme"));
    assert!(template.contains_key("goal"), "{template:?}");
    // The package changes, and what's accepted is what was proposed.
    std::fs::remove_file(root.join("skills/acme/loops/acme.yaml"))?;
    loops.accept(&acme, &id, &kam(), None, now)?;
    let counts = LoopName::new("counts")?;
    let file = runx_loops::LoopFile::parse(&std::fs::read(counts.path(root))?)?;
    assert_eq!(
        file.goal.map(|goal| goal.evaluator.to_string()).as_deref(),
        Some("./skills/acme#measure")
    );
    Ok(())
}

#[test]
fn a_person_makes_edits_and_removes_a_loop_and_an_edit_of_a_file_read_before_it_changed_is_refused()
-> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let inputs = |label: &str| -> TestResult<runx_contracts::JsonObject> {
        Ok(serde_json::from_value(
            serde_json::json!({ "label": label }),
        )?)
    };
    let on = vec![serde_json::from_value(serde_json::json!({"every": "1d"}))?];
    // Each refusal names the field of what the person wrote it's about, and
    // nothing is written: inputs the method doesn't take, and a wake that
    // isn't one.
    let field = |made: Result<String, runx_loops::LoopError>| {
        made.err()
            .and_then(|error| error.field().map(str::to_owned))
    };
    let unfit: runx_contracts::JsonObject =
        serde_json::from_value(serde_json::json!({"colour": "red"}))?;
    let refused = loops.create_calling(
        &acme,
        "./skills/ticker#tick",
        "Count Acme's ticks.",
        unfit,
        on.clone(),
    );
    assert_eq!(field(refused).as_deref(), Some("/inputs/colour"));
    let refused = loops.create_calling(
        &acme,
        "./skills/ticker#tick",
        "Count Acme's ticks.",
        inputs("acme")?,
        vec![
            serde_json::from_value(serde_json::json!({"every": "1d"}))?,
            serde_json::from_value(serde_json::json!({"every": "soon"}))?,
        ],
    );
    assert_eq!(field(refused).as_deref(), Some("/on/1"));
    assert!(!root.join("loops/acme.yaml").exists());
    loops.create_calling(
        &acme,
        "./skills/ticker#tick",
        "Count Acme's ticks.",
        inputs("acme")?,
        on.clone(),
    )?;
    assert_eq!(
        field(loops.create_calling(&acme, "./skills/ticker#tick", "Again.", inputs("acme")?, on))
            .as_deref(),
        Some("/loop"),
        "a name already taken is refused"
    );
    let read = loops.written_file(&acme)?.ok_or("acme's file")?;
    let edited = loops.edit(
        &acme,
        &read.revision,
        runx_loops::Edit {
            brief: Some("Count every tick."),
            ..Default::default()
        },
    )?;
    let file = loops.written_file(&acme)?.ok_or("acme's file")?;
    assert_eq!(file.revision, edited);
    assert_eq!(file.document["brief"], "Count every tick.");
    assert_eq!(file.document["inputs"]["label"], "acme");
    // An edit of the file as it was before that one is refused.
    let stale = loops.edit(
        &acme,
        &read.revision,
        runx_loops::Edit {
            brief: Some("Count nothing."),
            ..Default::default()
        },
    );
    assert_eq!(
        stale
            .err()
            .and_then(|error| error.field().map(str::to_owned))
            .as_deref(),
        Some("/revision")
    );
    loops.start(&acme, &kam(), at("2026-11-17T00:00:00Z")?)?;
    let funded = loops.edit(
        &acme,
        &file.revision,
        runx_loops::Edit {
            authority: Some("fixture"),
            per_day_usd: Some(2.50),
            ..Default::default()
        },
    )?;
    let now = at("2026-11-17T00:00:01Z")?;
    loops.pass(&acme, now)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.pending.as_deref(), Some(funded.as_str()));
    let active = loops.file(&acme, &state)?.ok_or("active file")?;
    assert!(active.authority.is_none());
    assert_eq!(active.policy.spend.per_day_micro_usd(), None);
    assert!(
        loops
            .start(&acme, &runx_contracts::Actor::run("test"), now)
            .is_err()
    );
    let Err(missing) = loops.start(&acme, &kam(), now) else {
        return Err("the named authority is missing".into());
    };
    assert!(
        missing
            .to_string()
            .contains("no saved authority is named fixture")
    );
    assert_eq!(loops.state_now(&acme)?.active, state.active);
    runx_runtime::saved_authorities::save(
        &env(root),
        root,
        "fixture",
        runx_runtime::RunAuthority::default(),
        &[],
        false,
        &runx_loops::stamp(now),
    )?;
    let state = loops.start(&acme, &kam(), now)?;
    let active = loops.file(&acme, &state)?.ok_or("funded file")?;
    assert_eq!(active.authority.as_deref(), Some("fixture"));
    assert_eq!(active.policy.spend.per_day_micro_usd(), Some(2_500_000));
    // A lower limit is the one it runs under from its next pass; turning
    // metering off lets it spend without one, so that waits for a start.
    let limit = |usd: f64| -> Result<String, Box<dyn std::error::Error>> {
        let read = loops.written_file(&acme)?.ok_or("acme's file")?;
        let revision = loops.edit(
            &acme,
            &read.revision,
            runx_loops::Edit {
                per_day_usd: Some(usd),
                ..Default::default()
            },
        )?;
        loops.pass(&acme, now)?;
        Ok(revision)
    };
    let lowered = limit(1.0)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(
        (state.active.as_deref(), state.pending.as_deref()),
        (Some(lowered.as_str()), None)
    );
    let unmetered = limit(0.0)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.pending.as_deref(), Some(unmetered.as_str()));
    let active = loops.file(&acme, &state)?.ok_or("lowered file")?;
    assert_eq!(active.policy.spend.per_day_micro_usd(), Some(1_000_000));
    // Written while runx was off, so no pass has kept it: removed, its record
    // keeps it as it went.
    let last = format!(
        "{}\n# written while runx was off\n",
        std::fs::read_to_string(root.join("loops/acme.yaml"))?
    );
    std::fs::write(root.join("loops/acme.yaml"), &last)?;
    let last = runx_loops::digest(last.as_bytes());
    assert!(!loops.state_now(&acme)?.revisions.contains_key(&last));
    loops.run_now(&acme, &kam())?;
    loops.remove(&acme, &kam(), at("2026-11-17T00:01:00Z")?)?;
    assert!(!root.join("loops/acme.yaml").exists());
    assert!(loops.state_now(&acme)?.revisions.contains_key(&last));
    // Its record stays, stopped, and it leaves the listing; its name is free
    // again.
    assert!(matches!(
        loops.state_now(&acme)?.status,
        Status::Stopped { .. }
    ));
    assert!(!loops.names_now()?.contains(&acme));
    assert!(loops.run_now(&acme, &kam()).is_err());
    loops.create_calling(
        &acme,
        "./skills/ticker#tick",
        "Count again.",
        inputs("acme")?,
        vec![],
    )?;
    assert!(loops.names_now()?.contains(&acme));
    // Creating writes the new file. The host selects it at the next pass,
    // without granting the old file another activation in the meantime.
    let pass = loops.pass(&acme, at("2026-11-17T00:02:00Z")?)?;
    assert!(pass.woke.is_none());
    let recreated = loops.state_now(&acme)?;
    assert!(recreated.pending.is_none());
    let bytes = std::fs::read(root.join("loops/acme.yaml"))?;
    assert_eq!(recreated.active, Some(runx_loops::digest(&bytes)));
    Ok(())
}

/// A served workspace as a home reads it: by its id, or where it lies and
/// why it didn't load there.
type ServedRead = Result<(String, runx_runtime::WorkspaceEnv), (String, String)>;

/// A home serving `workspaces`, each opened as these tests open loops.
struct Serving(Vec<ServedRead>, BTreeMap<String, String>);

impl runx_loops::home::Home for Serving {
    fn env(&self) -> &BTreeMap<String, String> {
        &self.1
    }

    fn served(&self) -> Result<Vec<(String, runx_runtime::WorkspaceEnv)>, String> {
        Ok(self.0.iter().filter_map(|read| read.clone().ok()).collect())
    }

    fn unread(&self) -> Result<Vec<(String, String)>, String> {
        Ok(self
            .0
            .iter()
            .filter_map(|read| read.clone().err())
            .collect())
    }

    fn loops(&self, workspace: &runx_runtime::WorkspaceEnv) -> Result<Loops, String> {
        let root = workspace.cwd();
        open(root).map_err(|error| error.to_string())
    }

    fn host(&self, _: &runx_runtime::WorkspaceEnv) -> Host {
        off()
    }

    fn seen(
        &self,
        _: &runx_runtime::Read<'_>,
        _: &runx_runtime::WorkspaceEnv,
        _: &runx_contracts::Actor,
    ) -> Result<Option<DateTime<Utc>>, String> {
        Ok(None)
    }
}

/// A served workspace runx can't read is Not ready in the person's day, and
/// every other workspace's day is read as before: a store that can't be
/// read by the workspace's id, naming no loop; a workspace that doesn't
/// load where it lies, by where it lies, with why and each loop whose file
/// is still there.
#[test]
fn a_served_workspace_runx_cant_read_is_not_ready_and_the_rest_of_the_day_reads() -> TestResult {
    let temp = tempfile::tempdir()?;
    let dir = |name: &str| temp.path().join(name);
    let (work, broken, moved, misread) = (dir("work"), dir("broken"), dir("moved"), dir("misread"));
    write_skill(&work)?;
    std::fs::create_dir_all(broken.join("loops"))?;
    std::fs::create_dir_all(broken.join(".runx"))?;
    std::fs::write(broken.join(".runx/kernel-v2.sqlite"), "no store")?;
    for workspace in [&moved, &misread] {
        std::fs::create_dir_all(workspace.join("loops"))?;
        std::fs::write(
            workspace.join("loops/tally.yaml"),
            "calls: ./skills/tally#count\n",
        )?;
    }
    std::fs::write(misread.join(".env"), "RUNX_HOME=/elsewhere\n")?;
    let location = |root: &Path| runx_runtime::WorkspaceLocation {
        workspace: root.to_path_buf(),
        project: None,
        receipts: None,
    };
    let read = |id: &str, root: &Path| -> ServedRead {
        runx_runtime::WorkspaceEnv::load_located(&location(root))
            .map(|workspace| (id.to_owned(), workspace))
            .map_err(|why| (root.display().to_string(), why.to_string()))
    };
    std::fs::rename(&moved, dir("elsewhere"))?;
    let home = Serving(
        vec![
            read("broken", &broken),
            read("work", &work),
            read("moved", &moved),
            read("misread", &misread),
        ],
        env(&work),
    );
    let now = at("2026-11-17T00:00:00Z")?;
    let (today, _) = runx_loops::home::today(&home, None, runx_loops::home::day_of(now), now)?;
    let unready: Vec<_> = today
        .unready
        .iter()
        .map(|unready| {
            let loops: Vec<_> = unready.loops.iter().map(|name| name.as_str()).collect();
            (unready.what, unready.name.as_str(), loops)
        })
        .collect();
    let (moved_at, misread_at) = (moved.display().to_string(), misread.display().to_string());
    let tally = format!("{misread_at}/tally");
    assert_eq!(
        unready,
        [
            (runx_contracts::views::UnreadyWhat::Store, "broken", vec![]),
            (
                runx_contracts::views::UnreadyWhat::Workspace,
                moved_at.as_str(),
                vec![]
            ),
            (
                runx_contracts::views::UnreadyWhat::Workspace,
                misread_at.as_str(),
                vec![tally.as_str()]
            ),
        ],
        "{today:?}"
    );
    assert!(!today.unready[0].why.is_empty());
    assert_eq!(
        today.unready[1].why.as_str(),
        format!(
            "{moved_at} is gone, so runx runs nothing there: run `runx workspace rebind {moved_at}` where it is now, or `runx workspace forget {moved_at}`"
        )
    );
    assert!(!moved.exists(), "nothing is made where it was");
    assert_eq!(today.tally.unready, 3);
    assert_eq!(today.at.len(), 1, "the readable workspace's day is read");
    Ok(())
}

/// A run starts a loop again only on the revision it already runs: one never
/// started, or whose file now says more than it ran with, is the person's to
/// start, since a start is how what a file widens is approved.
#[test]
fn a_run_starts_a_loop_only_on_the_revision_it_runs() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let run = runx_contracts::Actor::run("run_skills-boss_01");
    let start = at("2026-11-17T00:00:00Z")?;
    let never = loops
        .start(&acme, &run, start)
        .err()
        .ok_or("a run started a loop no one had")?;
    assert!(
        never.to_string().contains("the person starts it"),
        "{never}"
    );
    loops.start(&acme, &kam(), start)?;
    loops.stop(&acme, &kam(), "wait", start)?;
    loops.start(&acme, &run, start)?;
    loops.stop(&acme, &kam(), "wait", start)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\nmemory: {read: [workspace]}\n",
    )?;
    let widened = loops
        .start(&acme, &run, start)
        .err()
        .ok_or("a run started a loop on a file that widens it")?;
    assert!(
        widened.to_string().contains("the person starts it"),
        "{widened}"
    );
    loops.start(&acme, &kam(), start)?;
    Ok(())
}

/// A loop's commands are runx's own connector's operations: one it doesn't
/// have is refused at its place in the file, naming those it has, and each
/// granted becomes a term with the verb and scopes its operation declares,
/// for that operation alone: a read of one loop gives no read of the day.
#[test]
fn a_loops_commands_are_runxs_own_operations() -> TestResult {
    let wrong = runx_loops::LoopFile::parse(
        b"calls: runx/agent#converse\nbrief: Answer.\ncommands: {give: [loop.read, proposal.accept]}\n",
    )
    .err()
    .ok_or("a grant of no operation validated")?;
    assert_eq!(wrong.field(), Some("/commands/give/1"));
    assert!(
        wrong.to_string().contains("loop.run_now"),
        "it names the operations runx has: {wrong}"
    );
    let file = runx_loops::LoopFile::parse(
        b"calls: runx/agent#converse\nbrief: Answer.\ncommands: {give: [loop.read, loop.message]}\n",
    )?;
    let terms = file.commands.terms("runx/agent")?;
    assert_eq!(
        serde_json::json!(terms),
        serde_json::json!([
            {"verbs": ["read"], "bounds": {"operations": ["runx/loop.read"], "scopes": ["runx.loop.read"], "targets": ["*"], "packages": ["runx/agent"]}},
            {"verbs": ["write"], "bounds": {"operations": ["runx/loop.message"], "scopes": ["runx.loop.message"], "targets": ["*"], "packages": ["runx/agent"]}},
        ])
    );
    Ok(())
}

/// A skill whose `tick` counts each wake in its own `ticks` stream and says
/// what its wake was told of its goal; whose `measure` judges, changing
/// nothing, whether a loop has ticked `target` times; and whose `revise`
/// says it was told a miss.
fn write_counter(root: &Path, measure_effects: &str) -> TestResult {
    let dir = root.join("skills/counter");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: counter\ndescription: Counts its wakes and judges the count.\n---\n\nCounts.\n",
    )?;
    std::fs::write(
        dir.join("run.yaml"),
        format!(
            r#"minimum_runx: 0.12.0
methods:
  tick:
    inputs:
      label: {{type: string}}
    steps:
      - id: tick
        script: {{module: counter.mjs, export: tick}}
        inputs: {{label: $input.label}}
        calls:
          operations: [store/key.inspect, store/events.append]
        max_calls: 4
        outputs:
          loop: {{type: object}}
          count: {{type: integer}}
          goal: {{type: object, optional: true}}
  measure:
    effects: {measure_effects}
    inputs:
      label: {{type: string}}
      target: {{type: integer}}
      subject: {{type: object}}
      window: {{type: object}}
      wrong_subject: {{type: boolean, optional: true}}
      drift: {{type: boolean, optional: true}}
    steps:
      - id: count
        script: {{module: counter.mjs, export: count}}
        inputs: {{label: $input.label, target: $input.target, drift: $input.drift}}
        calls:
          operations: [store/key.inspect]
          tools: [verdict.criteria]
        max_calls: 4
        outputs:
          count: {{type: integer}}
          criteria: {{type: object}}
      - id: verdict
        tool: {{module: counter.mjs, export: verdict}}
        inputs: {{count: $steps.count.count, criteria: $steps.count.criteria, target: $input.target, subject: $input.subject, wrong_subject: $input.wrong_subject}}
        outputs:
          verdict: {{packet: runx.verdict.v1}}
  measure_asking:
    effects: none
    inputs:
      label: {{type: string}}
      target: {{type: integer}}
      subject: {{type: object}}
      window: {{type: object}}
    steps:
      - id: ask
        ask: {{gate: counter.judge, reason: "Is it going well?"}}
      - id: count
        script: {{module: counter.mjs, export: count}}
        inputs: {{label: $input.label, target: $input.target}}
        calls:
          operations: [store/key.inspect]
          tools: [verdict.criteria]
        max_calls: 4
        outputs:
          count: {{type: integer}}
          criteria: {{type: object}}
      - id: verdict
        tool: {{module: counter.mjs, export: verdict}}
        inputs: {{count: $steps.count.count, criteria: $steps.count.criteria, target: $input.target, subject: $input.subject}}
        outputs:
          verdict: {{packet: runx.verdict.v1}}
  revise:
    inputs:
      label: {{type: string}}
      missed: {{type: object, optional: true}}
    steps:
      - id: revise
        script: {{module: counter.mjs, export: revise}}
        inputs: {{label: $input.label, missed: $input.missed}}
        max_calls: 1
        outputs:
          loop: {{type: object}}
          missed: {{type: object, optional: true}}
  propose:
    inputs:
      label: {{type: string}}
      done: {{type: string, optional: true}}
      wake_at: {{type: string, optional: true}}
    steps:
      - id: propose
        tool: {{module: counter.mjs, export: propose}}
        inputs: {{done: $input.done, wake_at: $input.wake_at}}
        outputs:
          loop: {{type: object}}
"#
        ),
    )?;
    std::fs::write(
        dir.join("counter.mjs"),
        r#"const seen = async (ctx, label) =>
  (await ctx.operation("store/key.inspect", { stream: "ticks", key: label }))?.provider_operation?.result?.version ?? 0;

export async function tick(ctx, { label }) {
  const wake = ctx.context.current.find((entry) => entry.type === "runx.loop.wake").data;
  // How the goal was last checked is a run's finding, apart from the
  // person's mandate.
  const checked = ctx.context.current.find((entry) => entry.type === "runx.loop.goal");
  const version = await seen(ctx, label);
  const appended = await ctx.operation(
    "store/events.append",
    { stream: "ticks", key: label, expected_version: version, type: "tick.counted", data: { at: wake.now } },
    { idempotency_key: `tick:${label}:${wake.now}` },
  );
  const count = appended?.provider_operation?.result?.version ?? version + 1;
  const goal = wake.goal ? { ...wake.goal, last_check: checked?.data.last_check ?? null, trust: checked?.labels.trust ?? null } : null;
  return { loop: { changed: true }, count, ...(goal ? { goal } : {}) };
}

export async function count(ctx, { label, target, drift }) {
  const count = await seen(ctx, label);
  const question = drift ? `Has it ticked ${target} times, ${count} so far?` : `Has it ticked ${target} times?`;
  const { criteria } = await ctx.tool("verdict.criteria", { criteria: [{ id: "ticked", required: true, question }] });
  return { count, criteria };
}

export function verdict({ count, criteria, target, subject, wrong_subject }) {
  const met = count >= target;
  return {
    verdict: {
      schema: "runx.verdict.v1",
      verdict: met ? "met" : "not_met",
      subject: wrong_subject ? { ref: "runx:loop:another", revision: subject.revision } : subject,
      criteria_set: { ref: "counter.ticks", revision: criteria.revision },
      assessments: [
        met
          ? { id: "ticked", verdict: "met", evidence: [] }
          : { id: "ticked", verdict: "not_met", evidence: [], failure: { expected: `${target} ticks`, actual: `${count} ticks`, where: "ticks" } },
      ],
    },
  };
}

export function propose({ done, wake_at }) {
  return {
    loop: {
      changed: false,
      ...(done ? { done: { why: done } } : {}),
      ...(wake_at ? { wake: { at: wake_at, why: "later" } } : {}),
    },
  };
}

export function revise(ctx, { label, missed }) {
  const told = ctx.context.current.find((entry) => entry.type === "runx.loop.missed")?.data;
  if (!missed || !told) throw new Error("its revise wasn't given the miss");
  return { loop: { changed: false, notices: [{ text: `${label} revised after a miss: ${missed.failures[0].actual}` }] }, missed };
}
"#,
    )?;
    Ok(())
}

/// A loop on the counter whose goal is three ticks a day.
fn counter_loop(goal_inputs: &str, met: &str) -> String {
    format!(
        "calls: ./skills/counter#tick\nbrief: Tick for Acme.\ninputs: {{label: acme}}\ngoal:\n  says: Three ticks a day.\n  evaluator: ./skills/counter#measure\n  inputs: {{label: acme, target: 3{goal_inputs}}}\n  window: 1d\n  met: {met}\n  revise: ./skills/counter#revise\n"
    )
}

#[test]
fn a_loops_goal_is_judged_apart_from_its_work_and_a_miss_starts_its_revision() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(root, "acme", &counter_loop("", "go_on"))?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;

    // Started, nothing has woken it: nothing is checked, and it's first due
    // a window on.
    loops.start(&acme, &kam(), start)?;
    loops.pass(&acme, start)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.goal.last, None);
    let view = loop_view(&loops, "ws", &acme, &off(), start)?;
    let goal = view.summary.goal.ok_or("its view shows its goal")?;
    assert_eq!(goal.says, "Three ticks a day.");
    assert_eq!(
        goal.standing,
        runx_contracts::views::GoalStanding::Unchecked
    );
    assert_eq!(goal.next_check.as_deref(), Some("2026-11-18T00:00:00.000Z"));

    // A wake that answers is checked by a run of its own: not met, with what
    // was expected and what happened. The check took no event and moved no
    // position, and it isn't the loop's last run.
    loops.run_now(&acme, &kam())?;
    let first = loops.pass(&acme, start + Duration::seconds(5))?;
    let wake = first.woke.clone().ok_or("no wake")?;
    let state = loops.state_now(&acme)?;
    let last = state.goal.last.clone().ok_or("no check")?;
    assert_eq!(last.answer(), "not_met", "{last:?}");
    assert_eq!(last.failures.len(), 1);
    assert_eq!(last.failures[0].expected.as_deref(), Some("3 ticks"));
    assert_eq!(last.failures[0].actual.as_deref(), Some("1 ticks"));
    assert_eq!(state.position, 1);
    assert_eq!(
        state.last().map(|last| last.run.as_str()),
        Some(wake.as_str())
    );
    assert!(state.goal.checking.is_none());
    // Its run ran with nothing it may change.
    assert_eq!(
        sealed(root, &last.run, "skills/counter", "measure")?["verdict"]["verdict"],
        "not_met"
    );
    // Its runs show the check as one, and the day counts the loop's work
    // alone.
    let now = start + Duration::seconds(10);
    let view = loop_view(&loops, "ws", &acme, &off(), now)?;
    let kinds = view
        .wakes
        .iter()
        .map(|wake| wake.woken_by.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [WakeKind::Manual, WakeKind::Check],
        "{:?}",
        view.wakes
    );
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    assert_eq!(
        today_part(&loops, "ws", &off(), day, None, now)?.tally.ran,
        1
    );

    // The next wake is told how the last check came out.
    loops.run_now(&acme, &kam())?;
    let second = loops.pass(&acme, start + Duration::hours(2))?;
    let wake = second.woke.ok_or("no second wake")?;
    let told = sealed(root, &wake, "skills/counter", "tick")?;
    assert_eq!(told["count"], 2);
    assert_eq!(told["goal"]["says"], "Three ticks a day.");
    assert_eq!(told["goal"]["last_check"]["answer"], "not_met");
    assert_eq!(told["goal"]["trust"], "untrusted_evidence");
    assert_eq!(
        told["goal"]["last_check"]["failures"][0]["actual"],
        "1 ticks"
    );
    // And checked again, an hour on: still not met.
    let state = loops.state_now(&acme)?;
    assert_eq!(
        state
            .goal
            .last
            .as_ref()
            .map(|last| last.failures[0].actual.clone()),
        Some(Some("2 ticks".to_owned()))
    );

    // A day with no wake is still checked once the window is up, and the
    // checks since the first span it with none met: the goal was missed,
    // told once, and its revision started once, told the miss.
    let missed_at = start + Duration::hours(26) + Duration::minutes(1);
    loops.pass(&acme, missed_at)?;
    let state = loops.state_now(&acme)?;
    assert!(state.goal.missed.is_some(), "{:?}", state.goal);
    let missed = state
        .notices
        .iter()
        .filter(|notice| notice.text.starts_with("acme missed its goal"))
        .collect::<Vec<_>>();
    assert_eq!(missed.len(), 1, "{:?}", state.notices);
    assert!(
        missed[0]
            .text
            .contains("ticked: expected 3 ticks, got 2 ticks")
    );
    assert_eq!(state.goal.revise_owed, None);
    // Its host's next pass drives the revision.
    loops.pass(&acme, missed_at + Duration::seconds(5))?;
    let state = loops.state_now(&acme)?;
    assert!(
        state
            .notices
            .iter()
            .any(|notice| notice.text == "acme revised after a miss: 2 ticks"),
        "{:?}",
        state.notices
    );
    assert_eq!(state.status, Status::Running);
    // A second pass starts no second revision for the same miss.
    loops.pass(&acme, missed_at + Duration::seconds(10))?;
    assert_eq!(
        loops
            .state_now(&acme)?
            .notices
            .iter()
            .filter(|notice| notice.text.starts_with("acme revised after a miss"))
            .count(),
        1
    );

    // A third tick meets it, and the loop works on.
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, missed_at + Duration::hours(2))?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.goal.last.as_ref().map(LastCheck::answer), Some("met"));
    assert_eq!(state.status, Status::Running);
    // Its first met is news, told once; the next met isn't.
    let met = |state: &runx_loops::LoopState| {
        state
            .notices
            .iter()
            .filter(|notice| notice.text.starts_with("acme met its goal"))
            .map(|notice| notice.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        met(&state),
        ["acme met its goal: Three ticks a day. It keeps working: stop it if it's done."]
    );
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, missed_at + Duration::hours(4))?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.goal.last.as_ref().map(LastCheck::answer), Some("met"));
    assert_eq!(met(&state).len(), 1, "{:?}", state.notices);
    let view = loop_view(&loops, "ws", &acme, &off(), missed_at + Duration::hours(2))?;
    assert_eq!(
        view.summary.goal.ok_or("goal")?.standing,
        runx_contracts::views::GoalStanding::Met
    );
    Ok(())
}

#[test]
fn a_goal_met_stops_a_loop_that_stops_on_it_and_the_person_checks_it_now() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(
        root,
        "acme",
        &counter_loop(", target: 1", "stop").replace("target: 3, ", ""),
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;

    // The person's check, before anything ticked: not met, and the loop runs.
    let checked = loops.check_now(&acme, &kam(), start)?.ok_or("no check")?;
    assert_eq!(checked.answer(), "not_met");
    assert_eq!(loops.state_now(&acme)?.status, Status::Running);

    // One tick meets it, and a loop that stops on its goal stops, saying so.
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, start + Duration::hours(2))?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.goal.last.as_ref().map(LastCheck::answer), Some("met"));
    assert_eq!(
        state.status,
        Status::Stopped {
            why: "its goal is met: Three ticks a day.".to_owned(),
            by: runx_contracts::Actor::Runx,
        }
    );
    // An ending the person didn't make is told them once, as runx's own.
    let told = state.notices.last().ok_or("its stop wasn't told")?;
    assert_eq!(
        told.text,
        "acme met its goal and stopped: Three ticks a day."
    );
    assert_eq!(told.run, None);
    Ok(())
}

#[test]
fn a_verdict_for_another_subject_or_criteria_set_couldnt_check_and_the_wakes_go_on() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(
        root,
        "acme",
        &counter_loop(", wrong_subject: true", "go_on"),
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    let woke = loops.pass(&acme, start + Duration::seconds(5))?;
    assert!(woke.woke.is_some());
    let state = loops.state_now(&acme)?;
    let last = state.goal.last.clone().ok_or("no check")?;
    assert_eq!(last.answer(), "couldnt_check");
    assert!(
        last.couldnt
            .as_deref()
            .is_some_and(|why| why.contains("judges runx:loop:another")),
        "{last:?}"
    );
    // Told once, and its wakes go on.
    let told = |state: &runx_loops::LoopState| {
        state
            .notices
            .iter()
            .filter(|notice| notice.text.starts_with("acme couldn't check its goal"))
            .count()
    };
    assert_eq!(told(&state), 1);
    assert_eq!(state.status, Status::Running);
    assert_eq!(state.failures, 0);
    // Tried again on the retry ladder, not told again.
    loops.run_now(&acme, &kam())?;
    let again = loops.pass(&acme, start + Duration::minutes(3))?;
    assert!(again.woke.is_some());
    let state = loops.state_now(&acme)?;
    assert_eq!(state.goal.couldnts, 2, "{:?}", state.goal);
    assert_eq!(told(&state), 1);

    // An evaluator whose criteria move under one revision is refused on its
    // second check: the first fixed the set.
    // The other loop has already written two ticks. Give this test its
    // own stream key even when their wake timestamps differ.
    write_loop(
        root,
        "drift",
        &counter_loop(", drift: true", "go_on").replace("label: acme", "label: drift"),
    )?;
    let drift = LoopName::new("drift")?;
    loops.start(&drift, &kam(), start)?;
    loops.run_now(&drift, &kam())?;
    loops.pass(&drift, start + Duration::seconds(5))?;
    assert_eq!(
        loops
            .state_now(&drift)?
            .goal
            .last
            .as_ref()
            .map(LastCheck::answer),
        Some("not_met")
    );
    loops.run_now(&drift, &kam())?;
    loops.pass(&drift, start + Duration::hours(2))?;
    let last = loops
        .state_now(&drift)?
        .goal
        .last
        .ok_or("no second check")?;
    assert!(
        last.couldnt
            .as_deref()
            .is_some_and(|why| why.contains("this revision's checks answer")),
        "{last:?}"
    );
    Ok(())
}

#[test]
fn a_goal_whose_evaluator_can_change_things_leaves_its_loop_not_ready() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "ask")?;
    write_loop(root, "acme", &counter_loop("", "go_on"))?;
    let loops = open(root)?;
    let refused = loops
        .start(&LoopName::new("acme")?, &kam(), at("2026-11-17T00:00:00Z")?)
        .err()
        .ok_or("it started")?
        .to_string();
    assert!(
        refused.contains("it must declare effects: none"),
        "{refused}"
    );
    // A goal's inputs can't name what each check gives its evaluator, and a
    // run's edit of a loop can't name its goal at all.
    let named = runx_loops::LoopFile::parse(counter_loop(", window: {}", "go_on").as_bytes())
        .err()
        .ok_or("parsed")?
        .to_string();
    assert!(
        named.contains("window is runx's to give each check"),
        "{named}"
    );
    Ok(())
}

#[test]
fn a_person_sets_and_takes_away_a_loops_goal_and_one_that_cant_be_checked_is_refused() -> TestResult
{
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/counter#tick\nbrief: Tick for Acme.\ninputs: {label: acme}\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let goal = |evaluator: &str| -> TestResult<runx_loops::Edit<'static>> {
        let goal = serde_json::json!({
            "says": "Three ticks a day.",
            "evaluator": evaluator,
            "inputs": {"label": "acme", "target": 3},
            "window": "1d",
        });
        Ok(runx_loops::Edit {
            goal: Some(Some(goal.as_object().cloned().ok_or("a map")?)),
            ..runx_loops::Edit::default()
        })
    };
    // An evaluator its loop couldn't check is refused where it's written.
    let revision = loops.written_file(&acme)?.ok_or("its file")?.revision;
    let refused = loops
        .edit(&acme, &revision, goal("./skills/counter#tick")?)
        .err()
        .ok_or("an unjudgeable goal was written")?;
    assert_eq!(refused.field(), Some("/goal"));
    assert!(refused.to_string().contains("effects: none"), "{refused}");
    // One it can check is written, and its view shows it.
    loops.edit(&acme, &revision, goal("./skills/counter#measure")?)?;
    let file = runx_loops::LoopFile::parse(&std::fs::read(root.join("loops/acme.yaml"))?)?;
    assert_eq!(
        file.goal.as_ref().map(|goal| goal.says.as_str()),
        Some("Three ticks a day.")
    );
    // Taken away, the loop has none.
    let revision = loops.written_file(&acme)?.ok_or("its file")?.revision;
    loops.edit(
        &acme,
        &revision,
        runx_loops::Edit {
            goal: Some(None),
            ..runx_loops::Edit::default()
        },
    )?;
    let file = runx_loops::LoopFile::parse(&std::fs::read(root.join("loops/acme.yaml"))?)?;
    assert!(file.goal.is_none());
    Ok(())
}

#[test]
fn runx_off_longer_than_a_window_starts_the_miss_count_again() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(root, "acme", &counter_loop("", "go_on"))?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, start + Duration::seconds(5))?;
    assert_eq!(
        loops
            .state_now(&acme)?
            .goal
            .last
            .as_ref()
            .map(LastCheck::answer),
        Some("not_met")
    );

    // runx was off for three days: the next check judges only the window
    // ending at it, and nothing judged the days between, so no miss is told.
    let back = start + Duration::days(3);
    loops.pass(&acme, back)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(
        state.goal.last.as_ref().map(LastCheck::answer),
        Some("not_met")
    );
    assert_eq!(state.goal.missed, None, "{:?}", state.goal);
    assert!(
        !state
            .notices
            .iter()
            .any(|notice| notice.text.contains("missed its goal")),
        "{:?}",
        state.notices
    );

    // Its checks a window apart, within its grace, span the window: a day
    // on, with none met, it's missed.
    loops.pass(&acme, back + Duration::days(1) + Duration::minutes(1))?;
    let state = loops.state_now(&acme)?;
    assert!(state.goal.missed.is_some(), "{:?}", state.goal);
    Ok(())
}

#[test]
fn a_check_that_waits_on_a_person_is_closed_and_the_next_one_runs() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(
        root,
        "acme",
        &counter_loop("", "go_on").replace("counter#measure", "counter#measure_asking"),
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, start + Duration::seconds(5))?;
    let state = loops.state_now(&acme)?;
    // Nobody watches a check: one that asks is closed where it stands, and
    // couldn't check, saying why; nothing is left open to hold the next.
    let last = state.goal.last.clone().ok_or("no check")?;
    assert_eq!(last.answer(), "couldnt_check");
    assert!(
        last.couldnt
            .as_deref()
            .is_some_and(|why| why.contains("waited on a person")),
        "{last:?}"
    );
    assert!(state.goal.checking.is_none());
    assert!(state.people.is_empty());
    // The wakes go on, and the next check is tried on the retry ladder.
    assert_eq!(state.status, Status::Running);
    loops.run_now(&acme, &kam())?;
    let again = loops.pass(&acme, start + Duration::minutes(3))?;
    assert!(again.woke.is_some());
    assert_eq!(loops.state_now(&acme)?.goal.couldnts, 2);
    Ok(())
}

#[test]
fn an_edited_goal_is_judged_afresh_and_a_new_evaluator_waits_for_a_start() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(root, "acme", &counter_loop("", "go_on"))?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, start + Duration::seconds(5))?;
    assert_eq!(
        loops
            .state_now(&acme)?
            .goal
            .last
            .as_ref()
            .map(LastCheck::answer),
        Some("not_met")
    );

    // The person rewords the goal: it's another goal, which no check has
    // judged, so its view and its next wake say nothing of the last.
    write_loop(
        root,
        "acme",
        &counter_loop("", "go_on").replace("Three ticks a day.", "Three good ticks a day."),
    )?;
    loops.pass(&acme, start + Duration::minutes(1))?;
    let now = start + Duration::minutes(2);
    let view = loop_view(&loops, "ws", &acme, &off(), now)?;
    let goal = view.summary.goal.ok_or("its goal")?;
    assert_eq!(goal.says, "Three good ticks a day.");
    assert_eq!(
        goal.standing,
        runx_contracts::views::GoalStanding::Unchecked
    );
    loops.run_now(&acme, &kam())?;
    let woke = loops.pass(&acme, now)?.woke.ok_or("no wake")?;
    let told = sealed(root, &woke, "skills/counter", "tick")?;
    assert_eq!(told["goal"]["says"], "Three good ticks a day.");
    assert_eq!(told["goal"]["last_check"], serde_json::Value::Null);

    // Another evaluator runs under the loop's authority: it waits for a
    // start, and the checks go on with the one it runs.
    write_loop(
        root,
        "acme",
        &counter_loop("", "go_on")
            .replace("Three ticks a day.", "Three good ticks a day.")
            .replace("counter#measure", "counter#measure_asking"),
    )?;
    loops.pass(&acme, now + Duration::minutes(1))?;
    let state = loops.state_now(&acme)?;
    assert!(
        state.pending.is_some(),
        "a new evaluator didn't wait for a start"
    );
    Ok(())
}

#[test]
fn a_met_check_of_a_loop_never_started_leaves_it_as_it_is() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(
        root,
        "acme",
        &counter_loop(", target: 1", "stop").replace("target: 3, ", ""),
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    // The person's "run now" wakes a loop never started; nothing checks it
    // by itself, and the person's own check, met, stops nothing.
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, start)?;
    assert_eq!(loops.state_now(&acme)?.goal.last, None);
    let checked = loops.check_now(&acme, &kam(), start + Duration::minutes(1))?;
    assert_eq!(checked.as_ref().map(LastCheck::answer), Some("met"));
    assert_eq!(loops.state_now(&acme)?.status, Status::New);
    Ok(())
}

/// A loop on the counter's `propose`, which says what its inputs tell it to.
fn propose_loop(inputs: &str, rest: &str) -> String {
    format!(
        "calls: ./skills/counter#propose\nbrief: Propose for Acme.\ninputs: {{label: acme{inputs}}}\n{rest}"
    )
}

#[test]
fn a_runs_done_asks_the_person_and_only_their_answer_ends_the_loop() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(
        root,
        "acme",
        &propose_loop(", done: nothing left to tick", ""),
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;

    // A run that says its loop's job is done pauses the loop and asks the
    // person: it doesn't stop it.
    loops.run_now(&acme, &kam())?;
    let woke = loops
        .pass(&acme, start + Duration::seconds(5))?
        .woke
        .ok_or("no wake")?;
    let id = format!("{woke}/done");
    let state = loops.state_now(&acme)?;
    assert_eq!(
        state.status,
        Status::Paused {
            why: "its run says it's done: nothing left to tick".to_owned(),
            asks: Some(id.clone()),
        }
    );
    assert!(state.proposals.contains_key(&id), "{:?}", state.proposals);
    // Today has it among what waits on the person, never as failing.
    let now = start + Duration::seconds(10);
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    let today = today_part(&loops, "ws", &off(), day, None, now)?;
    assert_eq!(today.proposals.len(), 1);
    assert_eq!(today.proposals[0].proposal.id.as_str(), id);
    assert!(today.failing.is_empty(), "{:?}", today.failing);
    // It wakes no more by itself while it asks.
    assert!(
        loops
            .pass(&acme, start + Duration::hours(1))?
            .woke
            .is_none()
    );

    // A person's run that says done too waits beside the pause: declining
    // it leaves the loop paused on the first.
    loops.person_run(&acme, "propose", serde_json::Map::new(), &kam(), now)?;
    loops.pass(&acme, now)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.proposals.len(), 2, "{:?}", state.proposals);
    let second = state
        .proposals
        .keys()
        .find(|key| **key != id)
        .cloned()
        .ok_or("the second done")?;
    loops.decline(&acme, &second, &kam(), None, now)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.asks().map(|asks| asks.id.clone()), Some(id.clone()));
    assert!(loops.retry(&acme, &kam(), now).is_err());
    assert_eq!(loops.state_now(&acme)?.version, state.version);
    assert!(
        !loop_view(&loops, "ws", &acme, &off(), now)?
            .summary
            .can
            .contains(&LoopAction::Retry)
    );

    // Declined, the loop goes on.
    loops.decline(&acme, &id, &kam(), Some("there's more to do"), now)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.status, Status::Running);
    assert!(state.proposals.is_empty());

    // Asked again and accepted, the person stops it with the run's reason,
    // and isn't told what they did themselves.
    loops.run_now(&acme, &kam())?;
    let later = start + Duration::hours(2);
    let woke = loops.pass(&acme, later)?.woke.ok_or("no second wake")?;
    loops.accept(&acme, &format!("{woke}/done"), &kam(), None, later)?;
    let state = loops.state_now(&acme)?;
    assert_eq!(
        state.status,
        Status::Stopped {
            why: "nothing left to tick".to_owned(),
            by: kam(),
        }
    );
    assert!(state.notices.is_empty(), "{:?}", state.notices);

    // On a stopped loop, the person's run now still runs, and its done
    // changes nothing.
    loops.run_now(&acme, &kam())?;
    assert!(
        loops
            .pass(&acme, start + Duration::hours(3))?
            .woke
            .is_some()
    );
    let state = loops.state_now(&acme)?;
    assert!(matches!(state.status, Status::Stopped { .. }));
    assert!(state.proposals.is_empty(), "{:?}", state.proposals);

    // The person's own stop answers a done that waits.
    let again = start + Duration::hours(4);
    loops.start(&acme, &kam(), again)?;
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, again + Duration::seconds(5))?;
    assert!(loops.state_now(&acme)?.asks().is_some());
    loops.stop(
        &acme,
        &kam(),
        "the person stopped it",
        again + Duration::minutes(1),
    )?;
    assert!(loops.state_now(&acme)?.proposals.is_empty());

    // A stop the person didn't make is told them once, naming who made it.
    loops.start(&acme, &kam(), again + Duration::minutes(2))?;
    loops.stop(
        &acme,
        &runx_contracts::Actor::run("run_other"),
        "it gave no reason",
        again + Duration::minutes(3),
    )?;
    let state = loops.state_now(&acme)?;
    let told = state.notices.last().ok_or("no stop told")?;
    assert_eq!(
        told.text,
        "acme was stopped by run run_other: it gave no reason"
    );
    assert_eq!(told.run.as_deref(), Some("run_other"));
    Ok(())
}

#[test]
fn a_loop_stops_at_its_end_tells_the_person_once_and_runs_no_more() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    let body = |ends: &str| {
        propose_loop(
            ", wake_at: \"2026-11-17T13:00:00Z\"",
            &format!("on: [{{every: 1h}}]\nends: {ends}\n"),
        )
    };
    write_loop(root, "acme", &body("2026-11-17T12:00:00Z"))?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    let end = at("2026-11-17T12:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    let passed = loops.pass(&acme, start)?;
    assert!(passed.next.is_some_and(|next| next <= end), "{passed:?}");
    let view = loop_view(&loops, "ws", &acme, &off(), start)?;
    let ends = view.summary.ends.ok_or("its view shows its end")?;
    assert_eq!(ends.written.as_str(), "2026-11-17T12:00:00Z");
    assert_eq!(ends.at.as_str(), "2026-11-17T12:00:00.000Z");
    // Nothing is shown coming past its end.
    let (_, lanes) = schedule_lanes(
        &loops,
        "ws",
        Range {
            from: start,
            until: start + Duration::days(1),
        },
    )?;
    let coming = lanes
        .iter()
        .flat_map(|lane| &lane.coming)
        .filter_map(|wake| at(wake.at.as_str()).ok())
        .collect::<Vec<_>>();
    assert!(!coming.is_empty());
    assert!(coming.iter().all(|wake| *wake < end), "{coming:?}");

    // A wake its run proposes for after its end is refused.
    loops.run_now(&acme, &kam())?;
    assert!(
        loops
            .pass(&acme, start + Duration::seconds(5))?
            .woke
            .is_some()
    );
    assert!(loops.state_now(&acme)?.wakes.is_empty());

    // runx off past its end: the first pass back stops it before any late
    // clock time runs, and tells the person once, no run named.
    let back = at("2026-11-17T18:00:00Z")?;
    assert!(loops.pass(&acme, back)?.woke.is_none());
    loops.pass(&acme, back + Duration::hours(1))?;
    let state = loops.state_now(&acme)?;
    assert_eq!(
        state.status,
        Status::Stopped {
            why: "it reached its end, 2026-11-17T12:00:00Z".to_owned(),
            by: runx_contracts::Actor::Runx,
        }
    );
    let told = state
        .notices
        .iter()
        .filter(|notice| notice.text.starts_with("acme reached its end"))
        .collect::<Vec<_>>();
    assert_eq!(told.len(), 1, "{:?}", state.notices);
    assert_eq!(told[0].text, "acme reached its end, 2026-11-17T12:00:00Z.");
    assert_eq!(told[0].run, None);
    let today = today_part(
        &loops,
        "ws",
        &off(),
        Range {
            from: start,
            until: start + Duration::days(1),
        },
        None,
        back,
    )?;
    assert!(
        today
            .changed
            .iter()
            .any(|changed| changed.text == told[0].text && changed.run.is_none()),
        "{:?}",
        today.changed
    );

    // It won't start past its end; moved later, a start takes it.
    let refused = loops
        .start(&acme, &kam(), back)
        .err()
        .ok_or("started past its end")?;
    assert!(
        refused.to_string().contains("move or remove its `ends`"),
        "{refused}"
    );
    // The person moves it, by an edit that refuses an end it can't read.
    let revision = loops.written_file(&acme)?.ok_or("acme's file")?.revision;
    let unread = loops.edit(
        &acme,
        &revision,
        runx_loops::Edit {
            ends: Some(Some("next march")),
            ..Default::default()
        },
    );
    assert_eq!(
        unread
            .err()
            .and_then(|error| error.field().map(str::to_owned))
            .as_deref(),
        Some("/ends")
    );
    loops.edit(
        &acme,
        &revision,
        runx_loops::Edit {
            ends: Some(Some("2026-11-18T12:00:00Z")),
            ..Default::default()
        },
    )?;
    loops.pass(&acme, back)?;
    assert!(
        loops.state_now(&acme)?.pending.is_some(),
        "a later end widens it"
    );
    loops.start(&acme, &kam(), back)?;
    assert_eq!(loops.state_now(&acme)?.status, Status::Running);
    Ok(())
}

#[test]
fn a_goal_missed_two_windows_in_a_row_pauses_its_loop_and_asks() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(root, "acme", &counter_loop("", "go_on"))?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    let hours =
        |hours: i64, minutes: i64| start + Duration::hours(hours) + Duration::minutes(minutes);

    // The first window is missed, and its plan revised.
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, start + Duration::seconds(5))?;
    loops.run_now(&acme, &kam())?;
    loops.pass(&acme, hours(2, 0))?;
    loops.pass(&acme, hours(26, 1))?;
    loops.pass(&acme, hours(26, 1) + Duration::seconds(5))?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.goal.missed_in_a_row, 1, "{:?}", state.goal);
    assert_eq!(state.status, Status::Running);
    let revised = |state: &runx_loops::LoopState| {
        state
            .notices
            .iter()
            .filter(|notice| notice.text.starts_with("acme revised after a miss"))
            .count()
    };
    assert_eq!(revised(&state), 1);

    // Missed again over the next window: the loop pauses and asks, and its
    // plan isn't revised a second time.
    loops.pass(&acme, hours(27, 2))?;
    loops.pass(&acme, hours(51, 3))?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.goal.missed_in_a_row, 2, "{:?}", state.goal);
    assert_eq!(
        state.status,
        Status::Paused {
            why: "it missed its goal over 2 windows in a row: keep it going, change the goal, or stop it"
                .to_owned(),
            asks: None,
        }
    );
    assert!(state.people.is_empty(), "{:?}", state.people);
    loops.pass(&acme, hours(51, 4))?;
    assert_eq!(revised(&loops.state_now(&acme)?), 1);
    let missed = state
        .notices
        .iter()
        .rev()
        .find(|notice| notice.text.starts_with("acme missed its goal"))
        .ok_or("no miss told")?;
    assert!(
        missed
            .text
            .ends_with("That's 2 windows in a row, so runx paused it: keep it going, change the goal, or stop it."),
        "{}",
        missed.text
    );
    let today = today_part(
        &loops,
        "ws",
        &off(),
        Range {
            from: hours(48, 0),
            until: hours(72, 0),
        },
        None,
        hours(51, 4),
    )?;
    let failing = today.failing.first().ok_or("not on Today")?;
    assert!(failing.paused);
    assert_eq!(failing.in_a_row, 2);

    // The person resumes it: the count starts again.
    loops.retry(&acme, &kam(), hours(51, 5))?;
    let state = loops.state_now(&acme)?;
    assert_eq!(state.status, Status::Running);
    assert_eq!(state.goal.missed_in_a_row, 0);
    Ok(())
}

/// Every view of a loop, read from the models of its history folded on as
/// it moves, is the view worked out whole from its record at every point:
/// its lanes, its own view and its part of the day.
#[test]
fn a_loops_views_from_its_models_are_its_views_worked_out_whole() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\non: [{every: 1h}]\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    // Kept across every point, so each read folds on from the one before.
    let store = loops.store();
    store.keep_models();
    let views = |now: DateTime<Utc>, kept: bool| -> TestResult<String> {
        let read = |read: &runx_runtime::Read<'_>| {
            let (_, lanes) =
                runx_loops::schedule_lanes(&loops, read, "work", day, runx_loops::Coming::InRange)?;
            let view = runx_loops::loop_view(&loops, read, "work", &acme, &off(), now)?;
            let today = runx_loops::today_part(&loops, read, "work", &off(), day, None, now)?;
            serde_json::to_string(&(lanes, view, today))
                .map_err(|error| LoopError::Invalid(error.to_string()))
        };
        Ok(if kept {
            loops.moment(read)?
        } else {
            store.read_afresh(read)?
        })
    };
    let same = |now: DateTime<Utc>, when: &str| -> TestResult {
        let held = views(now, true)?;
        assert!(store.models_kept() > 0, "{when}: the models are kept");
        assert_eq!(held, views(now, false)?, "{when}");
        Ok(())
    };
    loops.start(&acme, &kam(), start)?;
    same(start, "started")?;
    loops.run_now(&acme, &kam())?;
    same(start, "a wake is put")?;
    let ran = start + Duration::seconds(5);
    loops.pass(&acme, ran)?;
    same(ran, "the person's wake ran")?;
    let proposed = start + Duration::minutes(11);
    loops.pass(&acme, proposed)?;
    same(proposed, "its own proposed wake ran")?;
    let clock = start + Duration::minutes(61);
    loops.pass(&acme, clock)?;
    same(clock, "its clock ran")?;
    Ok(())
}

/// What a second read of a day with `wakes` wakes in it reads of the store,
/// once its first read worked out the models it reads, with nothing moved
/// between.
fn second_day_read(wakes: usize) -> TestResult<u64> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_skill(root)?;
    write_loop(
        root,
        "acme",
        "calls: ./skills/ticker#tick\nbrief: Count Acme's ticks.\ninputs: {label: acme}\non: [{every: 1h}]\n",
    )?;
    let loops = open(root)?;
    let acme = LoopName::new("acme")?;
    let start = at("2026-11-17T00:00:00Z")?;
    loops.start(&acme, &kam(), start)?;
    for wake in 0..wakes {
        loops.run_now(&acme, &kam())?;
        let minutes = i64::try_from(wake)?;
        loops.pass(
            &acme,
            start + Duration::minutes(minutes) + Duration::seconds(5),
        )?;
    }
    let day = Range {
        from: start,
        until: start + Duration::days(1),
    };
    let now = start + Duration::hours(2);
    // The day's models are kept between its reads, as the always-on keeps
    // them.
    loops.store().keep_models();
    let read = || {
        loops.moment(|read| runx_loops::today_part(&loops, read, "work", &off(), day, None, now))
    };
    let first = read()?;
    let before = runx_runtime::work_counts::snapshot().store_reads;
    let again = read()?;
    let reads = runx_runtime::work_counts::snapshot().store_reads - before;
    assert_eq!(again, first, "the day read again shows the same");
    Ok(reads)
}

/// A second read of the day with nothing moved reads only the store's
/// listings, however many wakes the day holds: what the day shows of each
/// is kept, and nothing moved it. Measured in a process of its own, since
/// the counts are the process's.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test reads the environment it runs in, never a run's"
)]
fn a_day_read_again_with_nothing_moved_reads_the_same_however_long_its_history() -> TestResult {
    const MEASURING: &str = "RUNX_LOOPS_DAY_WAKES";
    const OUT: &str = "RUNX_LOOPS_DAY_OUT";
    if let Ok(wakes) = std::env::var(MEASURING) {
        let reads = second_day_read(wakes.parse()?)?;
        std::fs::write(std::env::var(OUT)?, reads.to_string())?;
        return Ok(());
    }
    let measure = |wakes: usize| -> TestResult<u64> {
        let out = tempfile::NamedTempFile::new()?;
        let ran = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "a_day_read_again_with_nothing_moved_reads_the_same_however_long_its_history",
                "--test-threads=1",
            ])
            .env(MEASURING, wakes.to_string())
            .env(OUT, out.path())
            .output()?;
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        Ok(std::fs::read_to_string(out.path())?.parse()?)
    };
    let (one, six) = (measure(1)?, measure(6)?);
    assert_eq!(
        one, six,
        "a day read again reads its listings, not its wakes: {one} reads, then {six}"
    );
    Ok(())
}
/// A request to a person belongs to its run. A new message isn't its
/// answer. Each run can settle later, including across host restarts.
#[test]
fn conversation_keeps_decisions_on_their_own_messages() -> TestResult {
    for (name, metered, queued) in [
        ("runx", false, false),
        ("another", false, false),
        ("runx", true, false),
        ("runx", false, true),
    ] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write_quiet_and_talker(root)?;
        let profile = root.join("skills/talker/run.yaml");
        let original = std::fs::read_to_string(&profile)?;
        std::fs::write(&profile,original.replace("      - id: converse", "      - id: confirm\n        ask: {gate: reply.confirm, reason: Reply now?}\n      - id: converse"))?;
        let policy = if metered {
            "policy: {spend: {per_day_usd: 1}}\n"
        } else {
            ""
        };
        write_loop(
            root,
            name,
            &format!(
                "calls: ./skills/talker#converse\nbrief: Answer the person.\nmemory: {{read: [personal], keep: [said]}}\n{policy}"
            ),
        )?;
        let conversation = LoopName::new(name)?;
        let now = runx_loops::now();
        let reopen = || -> TestResult<Loops> {
            let mut local = env(root);
            local.insert("RUNX_MAX_HISTORY_KEPT".to_owned(), "1".to_owned());
            Ok(Loops::open(local, root, orchestrator()?)?
                .conversing(LoopName::new("runx")?)
                .identified("ws".to_owned()))
        };
        let loops = reopen()?;
        loops.start(&conversation, &kam(), now)?;
        loops.message(&conversation, &kam(), "first")?;
        let pass = loops.pass(&conversation, now)?;
        assert_eq!(pass.waiting, Some(RunWaits::Person), "{pass:?}");
        let first = pass.woke.ok_or("missing first run")?;
        assert!(loops.pass(&conversation, now)?.woke.is_none());
        loops.message(&conversation, &kam(), "second")?;
        drop(loops);
        let loops = reopen()?;
        let second = loops.pass(&conversation, now)?;
        if name != "runx" {
            assert!(second.woke.is_none());
            continue;
        }
        if metered {
            let state = loops.state_now(&conversation)?;
            assert_eq!(state.reservations[&first].micro_usd, 1_000_000);
            assert!(second.woke.is_none());
            let next = loops.pass(&conversation, now + Duration::days(1))?;
            assert!(next.woke.is_some(), "{next:?}");
            continue;
        }
        let second = second
            .woke
            .ok_or("second message was blocked by a decision")?;
        assert_ne!(first, second);
        drop(loops);
        let loops = reopen()?;
        let view = loop_view(&loops, "ws", &conversation, &off(), now)?;
        assert_eq!(view.summary.waiting, 2);
        assert!(view.summary.open.is_empty());
        assert_eq!(view.answered_through, 0);
        assert!(loops.loop_of(&first)?.is_some());
        let range = Range {
            from: now - Duration::minutes(1),
            until: now + Duration::minutes(1),
        };
        let messages = messages_of(&loops, name, range)?;
        assert_eq!(messages[0]["answer"]["run"], first);
        assert_eq!(messages[1]["answer"]["run"], second);
        drop(loops);
        for run in [&second, &first] {
            if run == &first && queued {
                break;
            }
            let read = runx_runtime::KernelStore::for_project(&runx_runtime::RunxPaths::resolve(
                &env(root),
                root,
            ))?
            .read(|read| runx_runtime::run_record::read_run(read, &env(root), root, run, None))?;
            let asked = &read.waiting[0];
            let approval = runx_contracts::BoundApproval {
                request_digest: asked.request_digest.clone(),
                approved: Some(true),
                reason: Some("fixture reply".into()),
                choice: None,
                revise: None,
                changes: None,
                value: None,
            };
            orchestrator()?.deliver(&runx_runtime::orchestrator::ResumeRequest {
                run_id: run.clone(),
                answers: runx_runtime::orchestrator::Answers {
                    document: runx_contracts::ResumeDocument {
                        approvals: BTreeMap::from([(asked.address.to_string(), approval)]),
                        ..Default::default()
                    },
                    by: runx_contracts::Answerers {
                        person: Some(kam()),
                        agent: runx_contracts::Actor::agent_at_terminal(),
                    },
                },
                receipt_dir: None,
                env: env(root),
                cwd: root.to_path_buf(),
                drive: runx_runtime::orchestrator::DrivePolicy::HostDriven,
                package_digest: None,
                closure_digest: None,
            })?;
            if run == &first {
                // The admitted package is sufficient after a restart.
                std::fs::rename(&profile, root.join("old-skill.yaml"))?;
            }
            let loops = reopen()?;
            assert!(runx_loops::ready_standalone_runs(&loops, |_| false, |_, _| {})?.is_empty());
            let pass = loops.pass(&conversation, now)?;
            assert!(pass.woke.is_none(), "{pass:?}");
            assert_eq!(pass.settled.len(), 1, "{pass:?}");
            assert_eq!(pass.settled[0].0, *run);
            let view = loop_view(&loops, "ws", &conversation, &off(), now)?;
            assert_eq!(view.answered_through, if run == &second { 0 } else { 2 });
            if run == &second {
                assert_eq!(
                    loops.moment(|r| loops.waiting(r, &first))?,
                    RunWaits::Person
                );
                if queued {
                    loops.run_now(&conversation, &kam())?;
                    loops.message(&conversation, &kam(), "third")?;
                    assert!(loops.pass(&conversation, now)?.woke.is_none());
                    assert_eq!(
                        loops.moment(|r| loops.waiting(r, &first))?,
                        RunWaits::Person
                    );
                    continue;
                }
                let today = today_part(&loops, "ws", &off(), range, None, now)?;
                assert!(
                    today
                        .changed
                        .iter()
                        .any(|item| item.text.contains("second")),
                    "{:?}",
                    today.changed
                );
                assert_eq!(
                    messages_of(&loops, name, range)?[1]["answer"]["text"],
                    "you said: second"
                );
            }
        }
        if queued {
            continue;
        }
        let loops = reopen()?;
        let state = loops.state_now(&conversation)?;
        let today = today_part(&loops, "ws", &off(), range, None, now)?;
        for word in ["first", "second"] {
            assert!(
                today.changed.iter().any(|item| item.text.contains(word)),
                "{:?}",
                today.changed
            );
        }
        assert!(state.reservations.is_empty());
        assert_eq!(state.position, 2);
        assert!(loops.pass(&conversation, now)?.woke.is_none());
        assert_eq!(
            messages_of(&loops, name, range)?[0]["answer"]["text"],
            "you said: first"
        );
    }
    Ok(())
}

#[test]
fn a_recovered_check_uses_its_own_evaluator_and_only_its_own_goal() -> TestResult {
    for (superseded, manual, remove) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write_counter(root, "none")?;
        let file = counter_loop("", "stop").replace("target: 3", "target: 0");
        write_loop(root, "acme", &file)?;
        let acme = LoopName::new("acme")?;
        // Give the first host a time before the worker's wait. The
        // second host observes it due, independent of local build speed.
        let now = runx_loops::now() - Duration::minutes(5);
        // The skipped step declares an envelope. The producing step returns
        // plain criteria. Recovery must use its declaration from the package.
        let profile = root.join("skills/counter/run.yaml");
        let yaml = std::fs::read_to_string(&profile)?;
        std::fs::write(
            &profile,
            yaml.replacen(
                "      - id: verdict",
                r#"      - id: alternate
        when: {value: $steps.count.count, equals: -1}
        tool: {module: counter.mjs, export: count}
        outputs:
          criteria: {packet: runx.criteria.v1}
      - id: verdict"#,
                1,
            ),
        )?;
        let script = root.join("skills/counter/counter.mjs");
        let source = std::fs::read_to_string(&script)?;
        std::fs::write(
            &script,
            source.replace(
                "const count = await seen(ctx, label);",
                "await ctx.wait({ until: ctx.now() });\n  const count = await seen(ctx, label);",
            ),
        )?;
        let loops = open(root)?;
        loops.start(&acme, &kam(), now)?;
        assert!(loops.check_now(&acme, &kam(), now)?.is_none());
        let check = loops.state_now(&acme)?.goal.checking.ok_or("no check")?;
        if remove {
            // The runtime sealed the check but the host hasn't settled it.
            orchestrator()?.resume(&runx_runtime::orchestrator::ResumeRequest {
                run_id: check.run.clone(),
                answers: runx_runtime::orchestrator::Answers {
                    document: runx_contracts::ResumeDocument {
                        close: Some(runx_contracts::RunClose {
                            outcome: runx_contracts::CloseOutcome::Declined,
                        }),
                        ..Default::default()
                    },
                    by: runx_contracts::Answerers {
                        person: Some(kam()),
                        agent: runx_contracts::Actor::agent_at_terminal(),
                    },
                },
                receipt_dir: None,
                env: env(root),
                cwd: root.to_path_buf(),
                drive: runx_runtime::orchestrator::DrivePolicy::HostDriven,
                package_digest: None,
                closure_digest: None,
            })?;
            loops.remove(&acme, &kam(), runx_loops::now())?;
            drop(loops);
            let loops = open(root)?;
            let state = loops.state_now(&acme)?;
            assert!(state.removed && state.goal.checking.is_none());
            assert!(!state.reservations.contains_key(&check.run));
            assert!(state.goal.last.is_none());
            continue;
        }
        drop(loops);

        let loops = open(root)?;
        if superseded {
            write_loop(root, "acme", &counter_loop("", "go_on"))?;
            loops.start(&acme, &kam(), now)?;
        } else {
            std::fs::rename(root.join("skills/counter"), root.join("removed"))?;
        }
        if manual {
            let error = loops
                .check_now(&acme, &kam(), runx_loops::now())
                .err()
                .ok_or("expected superseded check")?;
            assert!(error.to_string().contains("superseded"), "{error}");
            let state = loops.state_now(&acme)?;
            assert!(state.goal.checking.is_none() && state.goal.last.is_none());
            assert!(!state.reservations.contains_key(&check.run));
            assert_eq!(state.status, Status::Running);
            continue;
        }
        let pass = loops.pass(&acme, runx_loops::now())?;
        let state = loops.state_now(&acme)?;
        assert!(state.goal.checking.is_none(), "{pass:?}");
        assert!(!state.reservations.contains_key(&check.run));
        assert_eq!(
            pass.settled
                .iter()
                .filter(|(run, _)| run == &check.run)
                .count(),
            1
        );
        if superseded {
            assert_eq!(state.status, Status::Running);
            assert!(state.goal.last.is_none());
        } else {
            assert_eq!(state.goal.last.as_ref().map(LastCheck::answer), Some("met"));
            assert!(matches!(state.status, Status::Stopped { .. }));
        }
    }
    Ok(())
}

#[test]
fn a_missing_evaluator_waits_for_its_own_retry_deadline() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    write_loop(root, "acme", &counter_loop("", "go_on"))?;
    let name = LoopName::new("acme")?;
    let loops = open(root)?;
    let now = runx_loops::now();
    loops.start(&name, &kam(), now)?;
    let due = now + Duration::days(1);
    std::fs::rename(root.join("skills/counter"), root.join("away"))?;
    let first = loops.pass(&name, due)?;
    let retry = first.next.ok_or("missing check retry")?;
    assert!(retry > due);
    let view = loop_view(&loops, "ws", &name, &off(), due)?;
    assert!(view.summary.retry_at.is_none());
    let goal = view.summary.goal.ok_or("missing goal")?;
    assert!(goal.why.is_some());
    let today = today_part(
        &loops,
        "ws",
        &off(),
        Range {
            from: now,
            until: due + Duration::days(1),
        },
        None,
        due,
    )?;
    let failure = today.failing.first().ok_or("missing check failure")?;
    assert_eq!(failure.in_a_row, 1);
    assert_eq!(failure.retry_at, goal.next_check);
    let version = loops.state_now(&name)?.version;
    drop(loops);
    let loops = open(root)?;
    std::fs::rename(root.join("away"), root.join("skills/counter"))?;
    assert_eq!(loops.pass(&name, due)?.next, Some(retry));
    assert_eq!(loops.state_now(&name)?.version, version);
    write_loop(
        root,
        "acme",
        &format!("# only a comment changed\n{}", counter_loop("", "go_on")),
    )?;
    assert_eq!(loops.pass(&name, due)?.next, Some(retry));
    let changed = loops.state_now(&name)?;
    assert!(changed.version > version);
    assert!(changed.goal.last.is_none());
    let stop = due + Duration::seconds(10);
    write_loop(
        root,
        "acme",
        &format!(
            "{}\nends: {}\n",
            counter_loop("", "go_on"),
            stop.to_rfc3339()
        ),
    )?;
    loops.pass(&name, due)?;
    let summary = loop_view(&loops, "ws", &name, &off(), due)?.summary;
    assert!(
        summary
            .goal
            .ok_or("goal missing after shortening")?
            .next_check
            .is_none()
    );
    write_loop(root, "acme", &counter_loop("", "go_on"))?;
    loops.start(&name, &kam(), due)?;
    assert_eq!(loops.pass(&name, due)?.next, Some(retry));
    loops.pass(&name, retry)?;
    assert!(loops.state_now(&name)?.goal.last.is_some());
    assert!(
        loop_view(&loops, "ws", &name, &off(), retry)?
            .summary
            .retry_at
            .is_none()
    );
    Ok(())
}

#[test]
fn an_edit_does_not_authorize_a_deferred_revision_of_the_previous_file() -> TestResult {
    for edit in [false, true] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write_counter(root, "none")?;
        let file = counter_loop("", "go_on");
        write_loop(root, "acme", &file)?;
        let loops = open(root)?;
        let name = LoopName::new("acme")?;
        let start = runx_loops::now();
        loops.start(&name, &kam(), start)?;
        let first = loops
            .check_now(&name, &kam(), start)?
            .ok_or("first window")?;
        let due = at(&first.window.until)? + Duration::days(1);
        loops.check_now(&name, &kam(), due)?;
        assert!(loops.state_now(&name)?.goal.revise_owed.is_some());
        drop(loops);
        if edit {
            write_loop(root, "acme", &file.replace("Tick for Acme.", "Tick again."))?;
        }
        let loops = open(root)?;
        for i in 1..=3 {
            loops.pass(&name, due + Duration::seconds(i))?;
        }
        let state = loops.state_now(&name)?;
        assert!(state.goal.revise_owed.is_none());
        assert_eq!(
            state
                .notices
                .iter()
                .filter(|n| n.text.starts_with("acme revised after a miss"))
                .count(),
            usize::from(!edit)
        );
    }
    Ok(())
}

#[test]
fn time_spent_continuing_a_check_counts_towards_the_end() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    write_counter(root, "none")?;
    let script = root.join("skills/counter/counter.mjs");
    let source = std::fs::read_to_string(&script)?;
    std::fs::write(
        &script,
        source.replace(
            "const count = await seen(ctx, label);",
            "await ctx.wait({ until: ctx.now() });\n  const count = await seen(ctx, label);",
        ),
    )?;
    let now = runx_loops::now() - Duration::minutes(5);
    let due = now + Duration::hours(1);
    let end = (due + Duration::milliseconds(1)).to_rfc3339();
    write_loop(
        root,
        "acme",
        &format!(
            "{}on: [{{every: 1h}}]\nends: {end}\n",
            counter_loop("", "go_on")
        ),
    )?;
    let name = LoopName::new("acme")?;
    let loops = open(root)?;
    loops.start(&name, &kam(), now)?;
    loops.pass(&name, now)?;
    assert!(loops.check_now(&name, &kam(), now)?.is_none());
    drop(loops);
    let loops = open(root)?;
    let pass = loops.pass(&name, due)?;
    let state = loops.state_now(&name)?;
    assert!(state.goal.last.is_some());
    assert!(matches!(state.status, Status::Stopped { .. }));
    assert!(pass.woke.is_none());
    Ok(())
}
