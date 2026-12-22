//! The stored runs whose act was in flight when runx stopped
//! (run-across-upgrades §3, "The exception lifts"). Each was taken by one
//! build, killed at one uncertain moment of one act, staged and verified
//! before it was kept. A build that didn't take it holds it on the one that
//! did, as a run with an act in flight is held until stored runs lift the
//! exception; and each act is taken again fresh by this build and resumed,
//! so every build is checked on the whole recovery (§2's second check). What
//! reached the provider is checked request by request, as the provider logged
//! each one, never by what it deduplicated: an act sent twice under one key
//! is two requests, however many entries the provider keeps.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::{TestResult, checkpoint, corpus, private_home, receipts_verify, runx, store_verifies};
use crate::support::{copy_dir, temp_root};

/// What makes the act.
#[derive(Clone, Copy)]
enum Kind {
    /// A fixed operation step of the method.
    Step,
    /// A script step's call of the operation.
    ScriptCall,
    /// The append a script call's write makes to its package's own store,
    /// claiming the record its decision was made on, before the write.
    OwnAppend,
    /// A call an attached turn makes, its host driving it over `runx mcp`.
    TurnCall,
    /// A call a turn makes that runx drives itself, asking its model.
    DrivenTurnCall,
}

/// How the provider takes an act sent again.
#[derive(Clone, Copy)]
enum Provider {
    /// It finds an entry by the key it was posted under (`entry.post`, its
    /// readback `by_key`).
    FoundByKey,
    /// It finds nothing by key, and takes an entry sent again under the key
    /// it holds as the one it holds (`entry.send`, `provider_idempotency:
    /// enforced`), as most real providers do.
    ResentUnderKey,
}

/// Where the act stood when runx stopped.
#[derive(Clone, Copy)]
enum Moment {
    /// Claimed, its attempt not yet recorded.
    Claimed,
    /// Its attempt durable, and nothing sent.
    Attempted,
    /// The provider took it, and its answer isn't recorded.
    Accepted,
    /// Its answer recorded, and not yet read back.
    Acknowledged,
}

/// What else an act's stored state holds, besides the act stopped at its
/// moment (run-across-upgrades §3, "The exception lifts": "a missing or
/// mismatched link, … and a retry that crashes before its next attempt").
#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    /// Nothing else.
    Plain,
    /// The claim's link entry is lost, and its attempt is still in custody.
    Unlinked,
    /// The person's retry made a new claim, and runx stopped before its
    /// attempt.
    RetryStopped,
    /// The provider refused the act, custody recorded the refusal, and runx
    /// stopped before its run did.
    RefusedFirst,
    /// A later build keys the act otherwise than its claim's link names it.
    KeyedOtherwise,
    /// The attempt the claim's link names is gone from custody: committed
    /// data the store lost.
    AttemptMissing,
    /// The turn's model, asked again for a round runx recorded, would answer
    /// it differently.
    ModelChanges,
    /// The turn's write waits on the person's approval, nothing sent, and its
    /// model, asked again for a round runx recorded, would answer differently.
    Approved,
}

/// One act stored in flight: made by `kind`, through `provider`, stopped at
/// `moment`, its state holding `case` besides.
struct Act {
    kind: Kind,
    provider: Provider,
    moment: Moment,
    case: Case,
}

/// Every act the corpus keeps: each kind, through each provider, at each
/// moment. An own append's provider is the package's store, whatever its
/// write goes to, so its write goes through one.
fn acts() -> Vec<Act> {
    let both: &[Provider] = &[Provider::FoundByKey, Provider::ResentUnderKey];
    let mut acts = Vec::new();
    for (kind, providers) in [
        (Kind::Step, both),
        (Kind::ScriptCall, both),
        (Kind::OwnAppend, &[Provider::FoundByKey][..]),
        (Kind::TurnCall, both),
        (Kind::DrivenTurnCall, both),
    ] {
        for &provider in providers {
            for moment in [
                Moment::Claimed,
                Moment::Attempted,
                Moment::Accepted,
                Moment::Acknowledged,
            ] {
                acts.push(Act {
                    kind,
                    provider,
                    moment,
                    case: Case::Plain,
                });
            }
        }
    }
    for (case, moment) in [
        (Case::Unlinked, Moment::Attempted),
        (Case::RetryStopped, Moment::Attempted),
        (Case::RefusedFirst, Moment::Accepted),
        (Case::KeyedOtherwise, Moment::Attempted),
        (Case::AttemptMissing, Moment::Attempted),
    ] {
        acts.push(Act {
            kind: Kind::Step,
            provider: Provider::FoundByKey,
            moment,
            case,
        });
    }
    acts.push(Act {
        kind: Kind::DrivenTurnCall,
        provider: Provider::FoundByKey,
        moment: Moment::Accepted,
        case: Case::ModelChanges,
    });
    acts.push(Act {
        kind: Kind::DrivenTurnCall,
        provider: Provider::FoundByKey,
        moment: Moment::Claimed,
        case: Case::Approved,
    });
    acts
}

impl Act {
    fn name(&self) -> String {
        let kind = match self.kind {
            Kind::Step => "step",
            Kind::ScriptCall => "call",
            Kind::OwnAppend => "append",
            Kind::TurnCall => "turn",
            Kind::DrivenTurnCall => "driven",
        };
        let provider = match self.provider {
            Provider::FoundByKey => "found",
            Provider::ResentUnderKey => "resent",
        };
        let moment = match self.moment {
            Moment::Claimed => "claimed",
            Moment::Attempted => "attempted",
            Moment::Accepted => "accepted",
            Moment::Acknowledged => "acknowledged",
        };
        match self.case {
            Case::Plain => format!("act_{kind}_{provider}_{moment}"),
            Case::Unlinked => format!("act_{kind}_{provider}_unlinked"),
            Case::RetryStopped => format!("act_{kind}_{provider}_retry_stopped"),
            Case::RefusedFirst => format!("act_{kind}_{provider}_refused_first"),
            Case::KeyedOtherwise => format!("act_{kind}_{provider}_keyed_otherwise"),
            Case::AttemptMissing => format!("act_{kind}_{provider}_attempt_missing"),
            Case::ModelChanges => format!("act_{kind}_{provider}_model_changes"),
            Case::Approved => format!("act_{kind}_{provider}_approved"),
        }
    }

    fn run_id(&self) -> String {
        format!("run_corpus_{}", self.name())
    }

    /// The method that makes the act, and its skill.
    fn method(&self) -> String {
        let skill = match self.kind {
            Kind::Step => "poster",
            Kind::ScriptCall => "scripter",
            Kind::OwnAppend => "claimer",
            Kind::TurnCall => return "agent#write".to_owned(),
            Kind::DrivenTurnCall if self.case == Case::ModelChanges => {
                return "skills/turner#decide".to_owned();
            }
            Kind::DrivenTurnCall if self.case == Case::Approved => {
                return "skills/turner#decide_ask".to_owned();
            }
            Kind::DrivenTurnCall => "turner",
        };
        let method = match self.provider {
            Provider::FoundByKey => "post",
            Provider::ResentUnderKey => "send",
        };
        format!("skills/{skill}#{method}")
    }

    /// The operation step the act runs as: the fixed step; the script's
    /// first call; or its write's claim, once that is past its own claim.
    fn step(&self) -> &'static str {
        match (self.kind, self.provider, self.moment) {
            (Kind::Step, Provider::FoundByKey, _) => "post",
            (Kind::Step, Provider::ResentUnderKey, _) => "send",
            (Kind::ScriptCall, ..) | (Kind::OwnAppend, _, Moment::Claimed) => "write/0",
            (Kind::OwnAppend, ..) => "write/0.claim",
            (Kind::TurnCall, ..) => "write/1",
            (Kind::DrivenTurnCall, ..) => "write/0",
        }
    }

    /// The tool an attached turn calls the act with.
    fn tool(&self) -> &'static str {
        match self.provider {
            Provider::FoundByKey => "fixture_ledger__entry_post",
            Provider::ResentUnderKey => "fixture_ledger__entry_send",
        }
    }

    /// The role the act's attempts are linked to its claim under.
    fn role(&self) -> &'static str {
        match self.kind {
            Kind::OwnAppend => "append",
            _ => "act",
        }
    }

    /// The operation the provider logs the act under.
    fn operation(&self) -> &'static str {
        match self.provider {
            Provider::FoundByKey => "entry.post",
            Provider::ResentUnderKey => "entry.send",
        }
    }

    /// Where the build that takes it stops.
    fn crash(&self) -> String {
        if self.case == Case::RefusedFirst {
            return format!("after_rejection@{}", self.step());
        }
        let boundary = match self.moment {
            Moment::Claimed => "after_admission",
            Moment::Attempted => "after_attempt",
            Moment::Accepted => "before_acknowledgement",
            Moment::Acknowledged => "after_acknowledgement",
        };
        format!("{boundary}@{}", self.step())
    }

    /// What the provider is asked, in order, from the take through the run's
    /// end, as the contract says recovery goes:
    /// - claimed: the claim says its kind links, and it holds no attempt, so
    ///   it's sent for the first time;
    /// - attempted, found by key: nothing is found, so it waits on the
    ///   person's retry, their word that it didn't take effect, which proves
    ///   nothing at the provider: it's looked up again, and sent only when
    ///   it still isn't there;
    /// - attempted, resent under key: nothing settles it with nobody asked,
    ///   so it waits, sending nothing, and their retry sends it;
    /// - accepted, found by key: what the provider holds under the key is its
    ///   answer, and it's never sent again;
    /// - accepted, resent under key: only sending it again under its key can
    ///   show the provider has it, so it waits, and their retry sends it again;
    /// - acknowledged: it's read back, never sent again.
    ///
    /// A claim whose link is lost joins the attempt custody holds, and goes
    /// as that attempt would; a retry stopped before its attempt keeps the
    /// uncertainty its claim carries, looked up again before the person's
    /// next retry, and again once that retry says it didn't take effect.
    ///
    /// An own append in flight is settled by the store, by its key, with
    /// nobody asked, before its write goes: the write is sent for the first
    /// time.
    fn asked(&self) -> &'static [&'static str] {
        if let Kind::OwnAppend = self.kind {
            return &["perform", "readback"];
        }
        if self.case == Case::RetryStopped {
            return &["lookup", "lookup", "lookup", "perform", "readback"];
        }
        // A refusal custody proved settles the act, and a missing attempt
        // stops everything: neither sends again.
        if self.case == Case::RefusedFirst {
            return &["perform"];
        }
        if self.case == Case::AttemptMissing {
            return &[];
        }
        match (self.provider, self.moment) {
            (_, Moment::Claimed | Moment::Acknowledged) => &["perform", "readback"],
            (Provider::FoundByKey, Moment::Attempted) => {
                &["lookup", "lookup", "perform", "readback"]
            }
            (Provider::FoundByKey, Moment::Accepted) => &["perform", "lookup", "readback"],
            (Provider::ResentUnderKey, Moment::Attempted) => &["perform", "readback"],
            (Provider::ResentUnderKey, Moment::Accepted) => &["perform", "perform", "readback"],
        }
    }

    /// Whether its run waits on the person's retry before it goes on.
    fn waits_on_retry(&self) -> bool {
        !matches!(self.kind, Kind::OwnAppend)
            && matches!(
                (self.provider, self.moment),
                (_, Moment::Attempted) | (Provider::ResentUnderKey, Moment::Accepted)
            )
    }

    /// What custody settles refused on the way: the person's retry of an act
    /// that can't be sent again unseen is their word that it didn't take
    /// effect (`untaken`); one the provider takes again under its key needs
    /// no such word.
    fn refused(&self) -> &'static [&'static str] {
        match (self.kind, self.provider, self.moment) {
            (Kind::OwnAppend, ..) => &[],
            (_, Provider::FoundByKey, Moment::Attempted) => &["untaken"],
            _ => &[],
        }
    }

    /// What the provider had been asked when runx stopped.
    fn asked_before(&self) -> &'static [&'static str] {
        if self.case == Case::RetryStopped {
            return &["lookup"];
        }
        match self.moment {
            _ if matches!(self.kind, Kind::OwnAppend) => &[],
            Moment::Claimed | Moment::Attempted => &[],
            Moment::Accepted | Moment::Acknowledged => &["perform"],
        }
    }
}

/// Every act in flight, resumed by the build that stopped it, settles once,
/// with the provider asked exactly what the contract says, and its store and
/// receipts verifying: each stored act where this build took it, and each
/// taken again fresh by this build. A stored act a build didn't take stays
/// on the one that did, as a run with an act in flight does until stored
/// runs lift the exception (Kam's decision of 20 November): its restart is
/// refused, and nothing more reaches the provider.
#[test]
fn every_act_stored_in_flight_reaches_its_provider_as_it_should_and_settles_once() -> TestResult {
    let builds = (this_build(false)?, this_build(true)?);
    // Each act is its own case: one that fails doesn't hide what the others do.
    let mut failed = Vec::new();
    for act in &acts() {
        let fresh = temp_root(&format!("runx-corpus-fresh-{}", act.name()));
        if let Err(error) = taken(act, &fresh).and_then(|()| resumed(act, &fresh, &builds)) {
            failed.push(format!(
                "the act {} taken by this build: {error}",
                act.name()
            ));
        }
        let stored = corpus().join(act.name());
        assert!(
            stored.is_dir(),
            "no run is stored at {}: run `cargo test -p runx-cli --test integration \
             corpus::acts::take -- --ignored` with this build",
            stored.display()
        );
        let root = temp_root(&format!("runx-corpus-{}", act.name()));
        copy_dir(&stored, &root)?;
        keyed_home(&root)?;
        super::confirm_restored_workspace(&root, &act.run_id())?;
        if let Err(error) = resumed(act, &root, &builds) {
            failed.push(format!("the stored act {}: {error}", act.name()));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n").into())
    }
}

/// Take each act this build doesn't store yet: its workspace is made in a
/// scratch root, its run killed at its moment, and what that left verified
/// before it's copied into the corpus. A run stored already is never taken
/// again.
#[test]
#[ignore = "takes the acts stored in flight: run it once, with --ignored, when one is added or STORE_VERSION moves"]
fn take() -> TestResult {
    for act in &acts() {
        let at = corpus().join(act.name());
        if at.exists() {
            continue;
        }
        let root = temp_root(&format!("runx-corpus-take-{}", act.name()));
        taken(act, &root)?;
        // The home's key is the corpus's, written again where it's resumed.
        fs::remove_dir_all(root.join("home/keys"))?;
        checkpoint(&root)?;
        copy_dir(&root, &at)?;
    }
    Ok(())
}

/// The act's workspace made at `root`, its run stopped at its moment by
/// this build, and what that left verified.
fn taken(act: &Act, root: &Path) -> TestResult {
    workspace(root)?;
    keyed_home(root)?;
    if act.case == Case::RefusedFirst {
        fs::create_dir_all(root.join("provider"))?;
        fs::write(root.join("provider/refuse"), "ann@example.test\n")?;
    }
    if act.case == Case::Approved {
        // No crash: the pass ends on the person, its write waiting on them.
        let waits = output(with_model(act, ledger_runx(root))?.args(start(act)))?;
        if waits["status"] == "sealed" {
            return Err(format!("its write went with nobody asked: {waits}").into());
        }
        return staged(act, root);
    }
    match act.kind {
        Kind::TurnCall => {
            turn_started(act, root)?;
            // The server answered its host's greeting, and stopped before it
            // answered the call.
            let (answered, ended) = turn_call(act, root, Some(&act.crash()))?;
            if ended.status.success() || answered.is_some() {
                return Err(format!(
                    "{} went on past its crash point: {ended:?} answered {answered:?}",
                    act.name()
                )
                .into());
            }
        }
        _ => crate::crash_points::crashed(
            &with_model(act, ledger_runx(root))?
                .args(start(act))
                .env("RUNX_CRASH_AT", act.crash())
                .output()?,
        ),
    }
    match act.case {
        Case::Plain => {}
        Case::Unlinked => {
            // The claim's link stream is lost whole, every other stream's
            // chain as it was.
            checkpoint(root)?;
            let store = rusqlite::Connection::open(root.join(".runx/kernel-v2.sqlite"))?;
            store.execute("DELETE FROM kernel_events WHERE stream = 'claim_link'", [])?;
            store.execute("DELETE FROM kernel_keys WHERE stream = 'claim_link'", [])?;
        }
        Case::RefusedFirst | Case::KeyedOtherwise | Case::ModelChanges | Case::Approved => {}
        Case::AttemptMissing => {
            // Custody's stream is lost whole, the link naming its attempt
            // and every other stream's chain as they were.
            checkpoint(root)?;
            let store = rusqlite::Connection::open(root.join(".runx/kernel-v2.sqlite"))?;
            store.execute("DELETE FROM kernel_events WHERE stream = 'effect'", [])?;
            store.execute("DELETE FROM kernel_keys WHERE stream = 'effect'", [])?;
        }
        Case::RetryStopped => {
            // Started again, it waits on the person's retry; their retry makes
            // a new claim, and runx stops before that claim's attempt.
            let again = output(ledger_runx(root).args(start(act)))?;
            if again["status"] == "sealed" {
                return Err(format!("it went on with nobody asked: {again}").into());
            }
            let answers = retry_answers(act, root)?;
            crate::crash_points::crashed(
                &ledger_runx(root)
                    .args(["resume", &act.run_id()])
                    .arg(&answers)
                    .arg("--json")
                    .env("RUNX_CRASH_AT", format!("after_admission@{}", act.step()))
                    .output()?,
            );
        }
    }
    staged(act, root)
        .map_err(|error| format!("{} didn't stop where it should: {error}", act.name()).into())
}

/// What the take left, before it's kept: a store whose every chain and blob
/// verifies, the run's claim made with links, and the act standing at its
/// moment, in its link and in custody, with the provider asked only what it
/// had been by then.
fn staged(act: &Act, root: &Path) -> TestResult {
    store_verifies(root)?;
    if act.case == Case::Approved {
        let read = output(act_runx(act, root)?.args(["history", &act.run_id(), "--json"]))?;
        let approvals = read["waiting"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|waited| waited["request"]["kind"] == "approval")
            .count();
        let reached = of(&events(root)?, "effect").len() + of(&events(root)?, "claim_link").len();
        if approvals != 1 || reached != 0 {
            return Err(format!(
                "it waits on {approvals} approvals with {reached} custody and link events"
            )
            .into());
        }
        return provider_asked_before(act, root);
    }
    let events = events(root)?;
    let claim = claim(act, &events)?;
    let effects = of(&events, "effect");
    let links = of(&events, "claim_link");
    match act.case {
        Case::Plain | Case::KeyedOtherwise | Case::ModelChanges | Case::Approved => {}
        Case::RefusedFirst | Case::AttemptMissing => {
            let custody = links
                .first()
                .map(|link| link.data["custody"].clone())
                .ok_or("the claim links nothing")?;
            let expected = json!({
                "event": "attempt", "claim_stream": claim.0, "claim_version": claim.1,
                "role": "act", "custody": custody, "attempted": 1, "sequence": 0,
            });
            let types = effects
                .iter()
                .map(|event| event.event_type.as_str())
                .collect::<Vec<_>>();
            let standing: &[&str] = match act.case {
                Case::RefusedFirst => &["attempted", "rejected"],
                _ => &[],
            };
            if links.len() != 1 || links[0].data != expected || types != standing {
                return Err(format!(
                    "it links {} entries and custody stands {types:?}",
                    links.len()
                )
                .into());
            }
            if act.case == Case::RefusedFirst && effects[1].data["code"] != "tool_refused" {
                return Err(format!("custody holds the refusal {}", effects[1].data).into());
            }
            return provider_asked_before(act, root);
        }
        Case::Unlinked => {
            let types = effects
                .iter()
                .map(|event| event.event_type.as_str())
                .collect::<Vec<_>>();
            if !links.is_empty() || types != ["attempted"] {
                return Err(format!("it holds links {} and custody {types:?}", links.len()).into());
            }
            return provider_asked_before(act, root);
        }
        Case::RetryStopped => {
            let custody = one_act(&effects)?;
            let types = effects
                .iter()
                .map(|event| event.event_type.as_str())
                .collect::<Vec<_>>();
            if types != ["attempted", "attempted", "unknown"] {
                return Err(format!("custody stands {types:?}").into());
            }
            // The new claim carries every attempt the claim it retries named.
            let carried = links
                .iter()
                .find(|link| {
                    link.data["event"] == "carried" && link.data["claim_version"] == claim.1
                })
                .ok_or("the new claim carries nothing")?;
            let attempts = carried.data["attempts"].as_array().map_or(0, Vec::len);
            if carried.data["role"] != "act"
                || attempts != 2
                || carried.data["attempts"][0]["custody"] != custody
            {
                return Err(format!("the new claim carries {}", carried.data).into());
            }
            return provider_asked_before(act, root);
        }
    }
    match act.moment {
        Moment::Claimed => {
            if !effects.is_empty() || !links.is_empty() {
                return Err(format!(
                    "a claim with no attempt has {} custody events and {} link entries",
                    effects.len(),
                    links.len()
                )
                .into());
            }
        }
        Moment::Attempted | Moment::Accepted | Moment::Acknowledged => {
            let custody = one_act(&effects)?;
            let last = effects
                .last()
                .map(|event| event.event_type.as_str())
                .unwrap_or_default();
            let standing = match act.moment {
                Moment::Acknowledged => "acknowledged",
                _ => "attempted",
            };
            if last != standing {
                return Err(
                    format!("custody stands {last}, where it should stand {standing}").into(),
                );
            }
            let attempted = effects
                .iter()
                .find(|event| event.event_type == "attempted")
                .ok_or("custody holds no attempt")?;
            let [link] = links.as_slice() else {
                return Err(format!("the claim has {} link entries, not one", links.len()).into());
            };
            let expected = json!({
                "event": "attempt",
                "claim_stream": claim.0,
                "claim_version": claim.1,
                "role": act.role(),
                "custody": custody,
                "attempted": attempted.version,
                "sequence": 0,
            });
            if link.data != expected {
                return Err(format!("its link entry is {}, not {expected}", link.data).into());
            }
        }
    }
    provider_asked_before(act, root)
}

/// The provider was asked only what it had been when runx stopped.
fn provider_asked_before(act: &Act, root: &Path) -> TestResult {
    let asked = requests(root)?;
    let phases = asked
        .iter()
        .map(|request| request.phase.as_str())
        .collect::<Vec<_>>();
    if phases != act.asked_before() {
        return Err(format!("the provider was asked {phases:?} before runx stopped").into());
    }
    Ok(())
}

/// The stored act resumed: started again by its id, as a crash's recovery
/// starts it, and answered with the person's retry where it waits on one.
/// It settles once, the provider asked exactly what [`Act::asked`] says,
/// under the key its attempt recorded, and keeping one entry.
fn resumed(act: &Act, root: &Path, builds: &(Value, Value)) -> TestResult {
    store_verifies(root).map_err(|error| format!("as stored: {error}"))?;
    let run = act.run_id();
    let started = events(root)?
        .into_iter()
        .find(|event| event.stream == "run" && event.key == run && event.event_type == "started")
        .ok_or("the run never started")?
        .data["implementation"]
        .clone();
    let this = if started.get("worker").is_some() {
        &builds.1
    } else {
        &builds.0
    };
    // A pass that ended on the person's approval holds no act in flight, so
    // it goes on under any build.
    if started != *this && act.case != Case::Approved {
        return kept_on_its_build(act, root);
    }
    let ended = match act.kind {
        Kind::TurnCall => turned(act, root)?,
        _ if act.case == Case::Approved => approved(act, root)?,
        _ => {
            let again = output(act_runx(act, root)?.args(start(act)))?;
            match act.case {
                Case::RefusedFirst => return settled_refused(act, root, &again),
                Case::AttemptMissing => return stopped_loudly(act, root, &again),
                _ => {}
            }
            if !act.waits_on_retry() {
                again
            } else if again["status"] == "sealed" {
                return Err(format!("it ended without the person's retry: {again}").into());
            } else {
                retried(act, root)?
            }
        }
    };
    if ended["status"] != "sealed" || ended["outcome"] != "completed" {
        return Err(format!("it ended {} {}: {ended}", ended["status"], ended["outcome"]).into());
    }
    let events = events(root)?;
    if let Kind::OwnAppend = act.kind {
        // The claim's append settled once: the record moved by one event, and
        // its custody settled with nothing refused.
        let appended = linked(&events, "append")?;
        let types = of(&events, "effect")
            .into_iter()
            .filter(|event| event.key == appended)
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>();
        if types.last() != Some(&"finalized") || types.contains(&"rejected") {
            return Err(format!("the claim's append went {types:?}").into());
        }
        let claimed = rusqlite::Connection::open(root.join(".runx/store.sqlite"))?.query_row(
            "SELECT count(*) FROM store_events WHERE stream = 'project:claimer/entries' AND key = 'ann'",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        if claimed != 1 {
            return Err(format!("the claimed record holds {claimed} events, not one").into());
        }
    }
    let custody = linked(&events, "act")?;
    let effects = of(&events, "effect")
        .into_iter()
        .filter(|event| event.key == custody)
        .collect::<Vec<_>>();
    let types = effects
        .iter()
        .map(|event| event.event_type.as_str())
        .collect::<Vec<_>>();
    // Only the person's retry of an act that can't go again unseen settles
    // anything refused, and only as their word that it didn't take effect,
    // which proves nothing at the provider: one resent under its key needs no
    // such word.
    let refused = effects
        .iter()
        .filter(|event| event.event_type == "rejected")
        .map(|event| event.data["code"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    if types.last() != Some(&"finalized") || refused != act.refused() {
        return Err(format!("custody {custody} went {types:?}, refused {refused:?}").into());
    }
    // Every attempt custody holds went under one key, the provider's.
    let keys = effects
        .iter()
        .filter(|event| event.event_type == "attempted")
        .map(|event| event.data["idempotency_key"].as_str().unwrap_or_default())
        .collect::<std::collections::BTreeSet<_>>();
    let [key] = keys.iter().copied().collect::<Vec<_>>()[..] else {
        return Err(format!("its attempts went under keys {keys:?}").into());
    };
    let asked = requests(root)?;
    let phases = asked
        .iter()
        .map(|request| request.phase.as_str())
        .collect::<Vec<_>>();
    if phases != act.asked() {
        return Err(format!("the provider was asked {phases:?}, not {:?}", act.asked()).into());
    }
    for request in &asked {
        if request.operation != act.operation()
            || request.key != key
            || request.to != "ann@example.test"
            || request.body != "stored"
        {
            return Err(format!(
                "the provider was asked {request:?}, not {} under {key} for ann@example.test",
                act.operation()
            )
            .into());
        }
    }
    if act.case == Case::Unlinked {
        // The claim joined the attempt custody held, linking it again.
        let joined = of(&events, "claim_link").into_iter().any(|link| {
            link.data["event"] == "attempt"
                && link.data["custody"] == custody
                && link.data["attempted"] == 1
        });
        if !joined {
            return Err("the claim never joined the attempt custody held".into());
        }
    }
    if act.case == Case::KeyedOtherwise {
        // Found through its link: custody holds the act only where the link
        // recorded it, never where this build keys it.
        let streams = of(&events, "effect")
            .iter()
            .map(|event| event.key.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if streams.len() != 1 {
            return Err(format!("custody holds the act in {} streams", streams.len()).into());
        }
    }
    let held = fs::read_to_string(root.join("provider/held"))?;
    if held.lines().count() != 1 {
        return Err(format!("the provider keeps {held:?}").into());
    }
    store_verifies(root).map_err(|error| format!("as resumed: {error}"))?;
    receipts_verify(root, &run)
}

/// Under a build other than the one that took it: the act stays on that
/// build, its restart refused for its act in flight, nothing more reaching
/// the provider, and its store as sound as it was.
fn kept_on_its_build(act: &Act, root: &Path) -> TestResult {
    let refused = match act.kind {
        Kind::TurnCall => {
            let (answered, ended) = turn_call(act, root, None)?;
            format!("{answered:?} {}", String::from_utf8_lossy(&ended.stderr))
        }
        _ => output(act_runx(act, root)?.args(start(act)))?.to_string(),
    };
    if !refused.contains("an act of its was under way")
        && !refused.contains(
            "a run with an act in flight resumes only under the implementation that started it",
        )
    {
        return Err(format!("another build took it further: {refused}").into());
    }
    let asked = requests(root)?;
    let phases = asked
        .iter()
        .map(|request| request.phase.as_str())
        .collect::<Vec<_>>();
    if phases != act.asked_before() {
        return Err(format!("another build asked the provider {phases:?}").into());
    }
    store_verifies(root)
}

/// The implementation a run of the corpus's workspace starts on with this
/// build, `worker` saying whether its method runs JavaScript: a fresh run's,
/// in a scratch workspace, of the poster's fixed step or the scripter's
/// script.
pub(super) fn this_build(worker: bool) -> TestResult<Value> {
    let root = temp_root("runx-corpus-this-build");
    workspace(&root)?;
    keyed_home(&root)?;
    let method = if worker {
        "skills/scripter#post"
    } else {
        "skills/poster#post"
    };
    output(ledger_runx(&root).args([
        "skill",
        method,
        "-i",
        "value=stored",
        "--run-id",
        "run_this_build",
        "--json",
    ]))?;
    let read = output(ledger_runx(&root).args(["history", "run_this_build", "--json"]))?;
    let implementation = read["events"][0]["event"]["implementation"].clone();
    if implementation.is_null() {
        return Err(format!("a fresh run says no implementation: {read}").into());
    }
    Ok(implementation)
}

/// The person's `{"retry": true}` to every retry run `run` waits on, as they
/// answer once they know the act may go again, written for a resume to bring.
fn retry_answers(act: &Act, root: &Path) -> TestResult<std::path::PathBuf> {
    let read = output(act_runx(act, root)?.args(["history", &act.run_id(), "--json"]))?;
    let mut approvals = serde_json::Map::new();
    for waited in read["waiting"].as_array().into_iter().flatten() {
        match waited["request"]["kind"].as_str() {
            Some("retry") => {}
            // An attached turn waits on its host as well, which goes on with it.
            Some("turn") => continue,
            _ => return Err(format!("it waits on something besides its retry: {waited}").into()),
        }
        let address = waited["address"].as_str().ok_or("a wait has no address")?;
        approvals.insert(address.to_owned(), json!({"value": {"retry": true}}));
    }
    if approvals.is_empty() {
        return Err(format!("it waits on no retry: {read}").into());
    }
    let answers = root.join("retry.json");
    fs::write(
        &answers,
        crate::support::bind_resume(&read, json!({"approvals": approvals}))?.to_string(),
    )?;
    Ok(answers)
}

/// Resume run `run` with the person's `{"retry": true}` to every retry it
/// waits on.
fn retried(act: &Act, root: &Path) -> TestResult<Value> {
    let answers = retry_answers(act, root)?;
    output(
        act_runx(act, root)?
            .args(["resume", &act.run_id()])
            .arg(&answers)
            .args(matches!(act.kind, Kind::DrivenTurnCall).then_some("--drive"))
            .arg("--json"),
    )
}

/// Approve every approval run `run` waits on, as the person does, and drive
/// it on.
fn approved(act: &Act, root: &Path) -> TestResult<Value> {
    let read = output(act_runx(act, root)?.args(["history", &act.run_id(), "--json"]))?;
    let approvals = read["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|waited| waited["request"]["kind"] == "approval")
        .filter_map(|waited| waited["address"].as_str())
        .map(|address| (address.to_owned(), Value::Bool(true)))
        .collect::<serde_json::Map<_, _>>();
    let answers = root.join("approved.json");
    fs::write(
        &answers,
        crate::support::bind_resume(&read, json!({"approvals": approvals}))?.to_string(),
    )?;
    output(
        act_runx(act, root)?
            .args(["resume", &act.run_id()])
            .arg(&answers)
            .args(["--drive", "--json"]),
    )
}

/// The attached turn's run started, its host's agent at `write` with its
/// writes allowed, and the ledger loaded into its turn once the person trusts
/// it, as a host's agent loads a project's own connector.
fn turn_started(act: &Act, root: &Path) -> TestResult {
    let run = act.run_id();
    let started = output(ledger_runx(root).args([
        "skill",
        "agent#write",
        "--run-authority",
        r#"{"effects":"allow","reach":"workspace"}"#,
        "--run-id",
        &run,
        "--json",
    ]))?;
    if started["status"] != "needs_agent" {
        return Err(format!("the turn didn't wait on its host: {started}").into());
    }
    let load = || {
        turn_tool(
            root,
            &run,
            "turn_call",
            json!({"turn": "write", "tool": "load", "call_id": "load", "input": {"connector": "fixture/ledger"}}),
            None,
        )
    };
    load()?;
    let read = output(ledger_runx(root).args(["history", &run, "--json"]))?;
    let trusted = read["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|waited| waited["request"]["kind"] == "approval")
        .filter_map(|waited| waited["address"].as_str())
        .map(|address| (address.to_owned(), Value::Bool(true)))
        .collect::<serde_json::Map<_, _>>();
    let answers = root.join("trust.json");
    fs::write(
        &answers,
        crate::support::bind_resume(&read, json!({"approvals": trusted}))?.to_string(),
    )?;
    output(
        ledger_runx(root)
            .args(["resume", &run])
            .arg(&answers)
            .arg("--json"),
    )?;
    fs::remove_file(&answers)?;
    let (loaded, _) = load()?;
    match loaded {
        Some(loaded) if loaded["outcome"]["status"] == "completed" => Ok(()),
        loaded => Err(format!("the ledger didn't load: {loaded:?}").into()),
    }
}

/// The turn's call of the act, as its host makes it, on its own
/// `runx mcp --run`, stopping at `crash` when given.
fn turn_call(
    act: &Act,
    root: &Path,
    crash: Option<&str>,
) -> TestResult<(Option<Value>, std::process::Output)> {
    turn_tool(
        root,
        &act.run_id(),
        "turn_call",
        json!({
            "turn": "write",
            "tool": act.tool(),
            "call_id": "entry",
            "input": {"idempotency_key": "entry-1", "input": {"to": "ann@example.test", "body": "stored"}},
        }),
        crash,
    )
}

/// One `tool` the host calls on its own `runx mcp --run` for run `run`, at
/// `crash` when given: what it answered, if it did, and how the server
/// ended.
fn turn_tool(
    root: &Path,
    run: &str,
    tool: &str,
    arguments: Value,
    crash: Option<&str>,
) -> TestResult<(Option<Value>, std::process::Output)> {
    use std::io::Write as _;
    use std::process::Stdio;

    let mut command = ledger_runx(root);
    command
        .args(["mcp", "--run", run])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(crash) = crash {
        command.env("RUNX_CRASH_AT", crash);
    }
    let mut server = command.spawn()?;
    let mut stdin = server.stdin.take().ok_or("the server takes no input")?;
    for message in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "corpus", "version": "1"},
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}),
    ] {
        writeln!(stdin, "{message}")?;
    }
    drop(stdin);
    let ended = server.wait_with_output()?;
    let answered = String::from_utf8_lossy(&ended.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|message| message["id"] == 2)
        .map(|message| message["result"]["structuredContent"].clone());
    Ok((answered, ended))
}

/// The attached turn after runx stopped: its host makes the same call again,
/// as a host does once runx is back, the person answering its retry where it
/// waits on one and the host calling again, and then completes the turn. Its
/// run's end, as `runx skill` says one.
fn turned(act: &Act, root: &Path) -> TestResult<Value> {
    let call = || -> TestResult<Value> {
        turn_call(act, root, None)?
            .0
            .map(|called| called["outcome"].clone())
            .ok_or_else(|| "the host's call went unanswered".into())
    };
    let mut outcome = call()?;
    if act.waits_on_retry() {
        if outcome["status"] == "completed" {
            return Err(format!("it went on without the person's retry: {outcome}").into());
        }
        retried(act, root)?;
        outcome = call()?;
    }
    if outcome["status"] != "completed" {
        return Err(format!("the turn's call came to {outcome}").into());
    }
    let (completed, _) = turn_tool(
        root,
        &act.run_id(),
        "turn_complete",
        json!({"turn": "write", "output": {"summary": "Wrote ann's entry to the ledger."}}),
        None,
    )?;
    let runx = completed
        .map(|completed| completed["runx"].clone())
        .unwrap_or_default();
    Ok(json!({"status": runx["status"], "outcome": runx["outcome"], "turn": runx}))
}

/// A refusal custody proved before its run recorded it settles the act,
/// with nobody asked: its run ends failed with the provider's refusal, and
/// nothing more is sent.
fn settled_refused(act: &Act, root: &Path, ended: &Value) -> TestResult {
    if ended["status"] != "sealed"
        || ended["outcome"] != "failed"
        || !ended.to_string().contains("tool_refused")
    {
        return Err(format!("the provider's refusal didn't settle it: {ended}").into());
    }
    let types = of(&events(root)?, "effect")
        .iter()
        .map(|event| event.event_type.clone())
        .collect::<Vec<_>>();
    if types != ["attempted", "rejected"] {
        return Err(format!("custody went {types:?}").into());
    }
    provider_asked_before(act, root)?;
    store_verifies(root)?;
    receipts_verify(root, &act.run_id())
}

/// The attempt a claim's link names, gone from custody, is committed data
/// the store lost: the restart says so and sends nothing, the run stays
/// claimed, and the person's retry gets the same words. Their answer is kept,
/// as every answer is before the run goes further, and no new claim follows
/// it.
fn stopped_loudly(act: &Act, root: &Path, again: &Value) -> TestResult {
    let lost = "custody holds no attempt at version 1";
    if again["status"] == "sealed" || !again.to_string().contains(lost) {
        return Err(format!("the lost attempt wasn't said: {again}").into());
    }
    let answered = retried(act, root)?;
    if !answered.to_string().contains(lost) {
        return Err(format!("the person's retry wasn't told it: {answered}").into());
    }
    let restarted = output(act_runx(act, root)?.args(start(act)))?;
    if restarted["status"] == "sealed" || !restarted.to_string().contains(lost) {
        return Err(format!("a later restart didn't say it again: {restarted}").into());
    }
    let run = act.run_id();
    let kinds = events(root)?
        .into_iter()
        .filter(|event| event.stream == "run" && event.key == run)
        .map(|event| {
            (
                event.event_type,
                event.data["hold"]["kind"].as_str().map(str::to_owned),
            )
        })
        .collect::<Vec<_>>();
    let answer = kinds
        .iter()
        .position(|(kind, _)| kind == "answered")
        .ok_or("the person's answer wasn't kept")?;
    if kinds[answer..]
        .iter()
        .any(|(kind, hold)| kind == "sealed" || hold.as_deref() == Some("claimed"))
    {
        return Err(format!("the run went on after the answer: {kinds:?}").into());
    }
    provider_asked_before(act, root)?;
    store_verifies(root)
}

/// runx resuming `act`: the ledger's token, and for an act a later build
/// keys otherwise, that build's keys.
fn act_runx(act: &Act, root: &Path) -> TestResult<std::process::Command> {
    let mut command = with_model(act, ledger_runx(root))?;
    if act.case == Case::KeyedOtherwise {
        command.env("RUNX_SIMULATE_ANOTHER_BUILDS_ACT_KEY", "a later build");
    }
    Ok(command)
}

/// `command` asking the corpus's scripted model, where runx drives the act's
/// turn itself.
fn with_model(act: &Act, mut command: std::process::Command) -> TestResult<std::process::Command> {
    if let Kind::DrivenTurnCall = act.kind {
        command.envs(runx_runtime::scripted_model::drive_env(&model()?, "corpus"));
    }
    Ok(command)
}

/// Where the corpus's scripted model serves, one for the whole test process.
/// On a first round it calls the ledger's tool the turn offers, under
/// entry-1, and once it sees the call's result it completes the turn. A turn
/// that chooses its own key gets another each later time its task asks a
/// first round, as a model asked again can answer differently; each such task
/// is counted on its own, as one act's runs ask it.
fn model() -> TestResult<String> {
    static MODEL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut model = MODEL
        .lock()
        .map_err(|_| "the scripted model's lock is poisoned")?;
    if let Some(endpoint) = model.as_ref() {
        return Ok(endpoint.clone());
    }
    let asked = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let served =
        runx_runtime::scripted_model::ScriptedModel::serve(move |request| answer(request, &asked))?;
    let endpoint = served.endpoint().to_owned();
    // It serves until the test process ends.
    std::mem::forget(served);
    *model = Some(endpoint.clone());
    Ok(endpoint)
}

/// The scripted model's answer to `request`.
fn answer(
    request: &Value,
    asked: &std::sync::Mutex<std::collections::BTreeMap<&'static str, usize>>,
) -> Value {
    use runx_runtime::scripted_model::{complete, tool_call};

    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    if messages.iter().any(|message| message["role"] == "tool") {
        return complete("done", &json!({"entry": "ledger://entry"}));
    }
    let tool = request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .find(|name| name.starts_with("fixture_ledger__"))
        .unwrap_or("fixture_ledger__entry_post");
    let chooses = ["choosing its key yourself", "choosing the key yourself"]
        .into_iter()
        .find(|task| {
            messages
                .iter()
                .any(|message| message["content"].to_string().contains(task))
        });
    let earlier = chooses.map_or(0, |task| {
        let mut asked = asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = asked.entry(task).or_insert(0);
        *count += 1;
        *count - 1
    });
    let key = if earlier > 0 { "entry-2" } else { "entry-1" };
    tool_call(
        "call-1",
        tool,
        &json!({"idempotency_key": key, "input": {"to": "ann@example.test", "body": "stored"}}),
    )
}

/// The act's claim, as its stream and the version it was committed at: a
/// fixed step's is its run's hold `claimed`, the run's last event; a call's
/// is its `call` event with the outcome `claimed`, on its step's calls
/// stream. Either is made with links.
fn claim(act: &Act, events: &[Event]) -> TestResult<(String, u64)> {
    let run = act.run_id();
    let (claimed, made) = match act.kind {
        Kind::Step => {
            let last = events
                .iter()
                .rfind(|event| event.stream == "run" && event.key == run)
                .ok_or("the run has no events")?;
            let hold = &last.data["hold"];
            let made = last.event_type == "suspended"
                && hold["kind"] == "claimed"
                && hold["links"] == true
                && last.data["step_id"] == act.step();
            (last, made)
        }
        Kind::ScriptCall | Kind::OwnAppend | Kind::TurnCall | Kind::DrivenTurnCall => {
            // A script's call is its first; a turn's follows its load.
            let calls = format!("{run}/write@1");
            let index = if let Kind::TurnCall = act.kind { 1 } else { 0 };
            let call = events
                .iter()
                .rfind(|event| {
                    event.stream == "run" && event.key == calls && event.data["index"] == index
                })
                .ok_or("the act's call was never made")?;
            let outcome = &call.data["outcome"];
            let made = call.event_type == "call"
                && outcome["kind"] == "claimed"
                && outcome["links"] == true;
            (call, made)
        }
    };
    if made {
        Ok((claimed.key.clone(), claimed.version))
    } else {
        Err(format!("the act stands {}, not claimed with links", claimed.data).into())
    }
}

/// The one act custody holds under `role` for the run's claims, as their
/// link entries name it: each attempt's own entry, and those a retry's claim
/// carries.
pub(super) fn linked(events: &[Event], role: &str) -> TestResult<String> {
    let mut named = std::collections::BTreeSet::new();
    for link in of(events, "claim_link") {
        if link.data["role"] != role {
            continue;
        }
        match link.data["event"].as_str() {
            Some("attempt") => {
                named.insert(link.data["custody"].as_str().unwrap_or_default().to_owned());
            }
            Some("carried") => {
                for attempt in link.data["attempts"].as_array().into_iter().flatten() {
                    named.insert(attempt["custody"].as_str().unwrap_or_default().to_owned());
                }
            }
            _ => return Err(format!("a link entry reads {}", link.data).into()),
        }
    }
    match named.into_iter().collect::<Vec<_>>()[..] {
        [ref custody] => Ok(custody.clone()),
        ref named => Err(format!("its claims link {role} to {named:?}, not one act").into()),
    }
}

/// The one act custody holds: every custody event's stream key.
fn one_act(effects: &[&Event]) -> TestResult<String> {
    let keys = effects
        .iter()
        .map(|event| event.key.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    match keys.into_iter().collect::<Vec<_>>()[..] {
        [key] => Ok(key.to_owned()),
        ref keys => Err(format!("custody holds {} acts, not one", keys.len()).into()),
    }
}

/// One event of the store.
pub(super) struct Event {
    pub(super) stream: String,
    pub(super) key: String,
    pub(super) version: u64,
    pub(super) event_type: String,
    pub(super) data: Value,
}

/// Every event of the store at `root`, in the order it was committed.
pub(super) fn events(root: &Path) -> TestResult<Vec<Event>> {
    let store = rusqlite::Connection::open(root.join(".runx/kernel-v2.sqlite"))?;
    let mut rows = store.prepare(
        "SELECT stream, key, version, event_type, data FROM kernel_events ORDER BY sequence",
    )?;
    let events = rows
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Vec<u8>>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    events
        .into_iter()
        .map(|(stream, key, version, event_type, data)| {
            Ok(Event {
                stream,
                key,
                version: u64::try_from(version)?,
                event_type,
                data: serde_json::from_slice(&data)?,
            })
        })
        .collect()
}

/// The events of the store's streams of `kind`.
pub(super) fn of<'a>(events: &'a [Event], kind: &str) -> Vec<&'a Event> {
    events.iter().filter(|event| event.stream == kind).collect()
}

/// One request the provider was asked, as it logged it.
#[derive(Debug)]
struct Request {
    operation: String,
    phase: String,
    key: String,
    to: String,
    body: String,
}

/// Every request the provider was asked, in order.
fn requests(root: &Path) -> TestResult<Vec<Request>> {
    let log = match fs::read_to_string(root.join("provider/requests")) {
        Ok(log) => log,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    log.lines()
        .map(|line| match line.split('\t').collect::<Vec<_>>()[..] {
            [operation, phase, key, to, body] => Ok(Request {
                operation: operation.to_owned(),
                phase: phase.to_owned(),
                key: key.to_owned(),
                to: to.to_owned(),
                body: body.to_owned(),
            }),
            _ => Err(format!("the provider logged {line:?}").into()),
        })
        .collect()
}

/// The arguments that start the act's run, and start it again by its id.
fn start(act: &Act) -> Vec<String> {
    let drive = matches!(act.kind, Kind::DrivenTurnCall).then(|| "--drive".to_owned());
    ["skill".to_owned()]
        .into_iter()
        .chain(drive)
        .chain(start_rest(act))
        .collect()
}

/// The arguments that follow `skill` and its `--drive`.
fn start_rest(act: &Act) -> Vec<String> {
    vec![
        act.method(),
        "-i".to_owned(),
        "value=stored".to_owned(),
        "--run-id".to_owned(),
        act.run_id(),
        "--json".to_owned(),
    ]
}

/// What a `runx` command printed, as JSON.
pub(super) fn output(command: &mut std::process::Command) -> TestResult<Value> {
    let ran = command.output()?;
    Ok(serde_json::from_slice(&ran.stdout).map_err(|error| {
        format!(
            "{error}: {}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        )
    })?)
}

/// The key the corpus's homes key a credential's fingerprint with: a
/// fixture's, as the receipts' signing key is, so no stored home keeps a key
/// of its own. An attempt pins the fingerprint of the credential it went
/// with, so a resumed run's home holds the key its attempt was keyed under.
const HOME_KEY: &str = "Q0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0M";

/// The home at `root` holding [`HOME_KEY`], the person's own as runx keeps it.
pub(super) fn keyed_home(root: &Path) -> TestResult {
    let keys = root.join("home/keys");
    fs::create_dir_all(&keys)?;
    fs::write(keys.join("local-config-secret"), HOME_KEY)?;
    private_home(&root.join("home"))
}

/// The ledger's token, which every run of the workspace presents.
const LEDGER_TOKEN: &str = "ledger-token";

/// runx in the stored workspace, with the ledger's token.
fn ledger_runx(root: &Path) -> std::process::Command {
    let mut command = runx(root);
    command.env("LEDGER_TOKEN", LEDGER_TOKEN);
    command
}

/// The workspace the acts run in: the ledger, the skill whose fixed steps
/// write to it, and the one whose script does.
fn workspace(root: &Path) -> TestResult {
    for (path, contents) in [
        ("connectors/fixture/ledger/connector.yaml", LEDGER),
        (
            "connectors/fixture/ledger/tools/ledger/post/manifest.json",
            &tool(
                "post",
                "Post one entry, read a posted one back, or find one by its key.",
            ),
        ),
        (
            "connectors/fixture/ledger/tools/ledger/post/ledger.sh",
            LEDGER_SH,
        ),
        (
            "connectors/fixture/ledger/tools/ledger/send/manifest.json",
            &tool("send", "Send one entry, or read a sent one back."),
        ),
        (
            "connectors/fixture/ledger/tools/ledger/send/ledger.sh",
            LEDGER_SH,
        ),
        ("skills/poster/SKILL.md", POSTER_SKILL_MD),
        ("skills/poster/run.yaml", POSTER_RUN_YAML),
        ("skills/scripter/SKILL.md", SCRIPTER_SKILL_MD),
        ("skills/scripter/run.yaml", SCRIPTER_RUN_YAML),
        ("skills/scripter/write.mjs", SCRIPTER_WRITE),
        ("skills/claimer/SKILL.md", CLAIMER_SKILL_MD),
        ("skills/claimer/run.yaml", CLAIMER_RUN_YAML),
        ("skills/claimer/write.mjs", CLAIMER_WRITE),
        ("skills/turner/SKILL.md", TURNER_SKILL_MD),
        ("skills/turner/run.yaml", TURNER_RUN_YAML),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().ok_or("a workspace file has no directory")?)?;
        fs::write(path, contents)?;
    }
    Ok(())
}

/// The ledger's `ledger.<verb>` tool, run as `entry.<verb>`.
fn tool(verb: &str, description: &str) -> String {
    json!({
        "schema": "runx.tool.manifest.v1",
        "name": format!("ledger.{verb}"),
        "version": "0.1.0",
        "description": description,
        "process": {"command": "sh", "args": ["./ledger.sh", format!("entry.{verb}")]},
        "inputs": {
            "to": {"type": "string", "description": "The account."},
            "body": {"type": "string", "description": "The entry."},
            "phase": {"type": "string", "description": "perform, readback or lookup."},
            "idempotency_key": {"type": "string", "description": "The key the entry goes under."},
            "acknowledgement": {"type": "object", "optional": true, "description": "What the write answered."}
        }
    })
    .to_string()
}

const LEDGER: &str = r#"schema: runx.connector.v1
name: fixture/ledger
title: Fixture Ledger
description: Write entries to a ledger fixture, which keeps each once under its key.
auth:
  credentials:
    ledger_key:
      kind: api_key
      fields:
        - {name: token, label: ledger token}
      delivery: {env: LEDGER_TOKEN}
      audience: ["*.ledger.fixture.invalid"]
placements:
  local:
    auth: [credentials]
operations:
  entry.post:
    description: Post one entry for one account. The ledger finds a posted entry by its key.
    verb: write
    scopes: [entry.post]
    credentials: [ledger_key]
    target:
      template: {"$argument": "/to"}
    result_fields: [entry_ref, to]
    implementation:
      process:
        tool: ledger.post
        readback:
          by_key: true
          matches:
            - expected: {source: argument, path: to}
              observed: to
  entry.send:
    description: Send one entry for one account. The ledger finds nothing by key, and keeps one entry sent again under its key as the one it holds.
    verb: write
    scopes: [entry.send]
    credentials: [ledger_key]
    target:
      template: {"$argument": "/to"}
    guarantees:
      provider_idempotency: enforced
    result_fields: [entry_ref, to]
    implementation:
      process:
        tool: ledger.send
        readback:
          matches:
            - expected: {source: argument, path: to}
              observed: to
"#;

/// The ledger: every request it's asked is logged whole, in order. A sent
/// entry is kept once under its key however many times it's sent, as
/// `entry.send` declares; a posted one is kept each time it's posted, as
/// `entry.post` promises nothing.
const LEDGER_SH: &str = r#"#!/bin/sh
set -eu
book="$RUNX_CWD/provider"
mkdir -p "$book"
touch "$book/requests" "$book/held"
operation="$1"
key="$RUNX_INPUT_IDEMPOTENCY_KEY"
to="${RUNX_INPUT_TO:-}"
printf '%s\t%s\t%s\t%s\t%s\n' "$operation" "$RUNX_INPUT_PHASE" "$key" "$to" "${RUNX_INPUT_BODY:-}" >> "$book/requests"
held() {
  while read -r held_key held_to; do
    if [ "$held_key" = "$key" ]; then
      printf '{"entry_ref":"ledger://%s","to":"%s"}\n' "$key" "$held_to"
      return 0
    fi
  done < "$book/held"
  return 1
}
case "$RUNX_INPUT_PHASE" in
  lookup) held || echo null ;;
  readback) held || { echo "the ledger keeps no entry under this key" >&2; exit 1; } ;;
  perform)
    if [ -f "$book/refuse" ] && grep -qx "$to" "$book/refuse"; then
      printf '{"refused":"the ledger refuses entries for %s"}\n' "$to"
      exit 0
    fi
    # entry.send's provider keeps a write sent again under its key as the one
    # it holds; entry.post's declares nothing of the kind, so keeps each.
    case "$operation" in
      entry.send) held > /dev/null || printf '%s %s\n' "$key" "$to" >> "$book/held" ;;
      *) printf '%s %s\n' "$key" "$to" >> "$book/held" ;;
    esac
    held ;;
esac
"#;

const POSTER_SKILL_MD: &str = "---\nname: poster\ndescription: Writes one entry to the ledger.\n---\n# Poster\n\nWrite the entry.\n";

const POSTER_RUN_YAML: &str = "minimum_runx: 0.12.0
methods:
  post:
    inputs:
      value: {type: string}
    steps:
      - id: post
        operation: fixture/ledger/entry.post
        idempotency_key: entry-1
        inputs: {to: ann@example.test, body: $input.value}
  send:
    inputs:
      value: {type: string}
    steps:
      - id: send
        operation: fixture/ledger/entry.send
        idempotency_key: entry-1
        inputs: {to: ann@example.test, body: $input.value}
";

const SCRIPTER_SKILL_MD: &str = "---\nname: scripter\ndescription: Writes one entry to the ledger from a script.\n---\n# Scripter\n\nWrite the entry.\n";

const SCRIPTER_RUN_YAML: &str = "minimum_runx: 0.12.0
methods:
  post:
    inputs:
      value: {type: string}
    steps:
      - id: write
        script: {module: write.mjs}
        inputs: {value: $input.value, operation: fixture/ledger/entry.post}
        calls:
          operations: [fixture/ledger/entry.post]
        max_calls: 1
        outputs:
          entry: {type: string}
  send:
    inputs:
      value: {type: string}
    steps:
      - id: write
        script: {module: write.mjs}
        inputs: {value: $input.value, operation: fixture/ledger/entry.send}
        calls:
          operations: [fixture/ledger/entry.send]
        max_calls: 1
        outputs:
          entry: {type: string}
";

const SCRIPTER_WRITE: &str = r#"// Write one entry to ann's account under one key, and say which entry it is.
export default async function (ctx, { value, operation }) {
  const written = await ctx.operation(operation, { to: "ann@example.test", body: value }, { idempotency_key: "entry-1" });
  return { entry: written.provider_operation.result.entry_ref };
}
"#;

const CLAIMER_SKILL_MD: &str = "---\nname: claimer\ndescription: Claims ann's entry in its own record, then writes it to the ledger.\n---\n# Claimer\n\nClaim, then write the entry.\n";

const CLAIMER_RUN_YAML: &str = "minimum_runx: 0.12.0
methods:
  post:
    inputs:
      value: {type: string}
    steps:
      - id: write
        script: {module: write.mjs}
        inputs: {value: $input.value}
        calls:
          operations: [fixture/ledger/entry.post, store/events.append]
        max_calls: 1
        outputs:
          entry: {type: string}
";

const CLAIMER_WRITE: &str = r#"// Claim ann's entry in the package's own record, at the version it was decided at, then write it.
export default async function (ctx, { value }) {
  const written = await ctx.operation(
    "fixture/ledger/entry.post",
    { to: "ann@example.test", body: value },
    { idempotency_key: "entry-1", claim: { stream: "entries", key: "ann", expected_version: 0, type: "entry.writing", data: {} } },
  );
  return { entry: written.provider_operation.result.entry_ref };
}
"#;

const TURNER_SKILL_MD: &str = "---\nname: turner\ndescription: Has its model write one entry to the ledger.\n---\n# Turner\n\n## Agent task: write\n\nWrite ann's entry to the ledger under the key entry-1, then say which entry it is.\n\n## Agent task: decide\n\nWrite ann's entry to the ledger, choosing its key yourself, then say which entry it is.\n\n## Agent task: decide_asked\n\nWrite ann's entry to the ledger, choosing the key yourself, then say which entry it is.\n";

const TURNER_RUN_YAML: &str = "minimum_runx: 0.12.0
methods:
  post:
    inputs:
      value: {type: string}
    steps:
      - id: write
        agent: write
        calls:
          operations: [fixture/ledger/entry.post]
        inputs: {value: $input.value}
        outputs:
          entry: {type: string}
  send:
    inputs:
      value: {type: string}
    steps:
      - id: write
        agent: write
        calls:
          operations: [fixture/ledger/entry.send]
        inputs: {value: $input.value}
        outputs:
          entry: {type: string}
  decide_ask:
    effects: ask
    inputs:
      value: {type: string}
    steps:
      - id: write
        agent: decide_asked
        calls:
          operations: [fixture/ledger/entry.post]
        inputs: {value: $input.value}
        outputs:
          entry: {type: string}
  decide:
    inputs:
      value: {type: string}
    steps:
      - id: write
        agent: decide
        calls:
          operations: [fixture/ledger/entry.post]
        inputs: {value: $input.value}
        outputs:
          entry: {type: string}
";
