//! A turn's loads (agent-sessions §4.1): a load rule admits what a load
//! finds, a package below its tier waits on the person's trust once per
//! closure, recorded in their home, and what a load bound is what its tools
//! run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runx_contracts::{
    CallTarget, JsonObject, JsonValue, LoadedPackage, ResolutionRequest, TrustTier,
    TurnCallOutcome, TurnCallResult, TurnLoad,
};
use runx_runtime::{
    DrivePolicy, LocalOrchestrator, ResumeRequest, RunResult, SkillRunRequest, TurnRequest,
    TurnSession,
};
use tempfile::tempdir;

use crate::registry_fixture::{LoopbackRegistry, Publication};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The act of the session skill's one-turn method.
const TURN: &str = "work";

/// A method's body that digests its value.
const DIGEST_METHOD: &str = "    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n";

/// A project whose registry publishes `acme/echo` at each tier asked.
struct Project {
    root: PathBuf,
    registry: LoopbackRegistry,
}

impl Project {
    fn new(root: &Path) -> TestResult<Self> {
        Ok(Self {
            root: root.to_path_buf(),
            registry: LoopbackRegistry::serve()?,
        })
    }

    /// Publish `acme/<name>@<version>` at `tier`: one method, `say`, that
    /// digests its value.
    fn publish(&self, name: &str, version: &str, tier: TrustTier, note: &str) -> TestResult {
        self.publish_methods(
            name,
            version,
            tier,
            note,
            &format!("methods:\n  say:\n{DIGEST_METHOD}"),
        )
    }

    /// Publish `acme/<name>@<version>` at `tier` with the `methods` of its
    /// profile, and which one it runs by default when it has several.
    fn publish_methods(
        &self,
        name: &str,
        version: &str,
        tier: TrustTier,
        note: &str,
        methods: &str,
    ) -> TestResult {
        self.publish_stated(
            name,
            version,
            tier,
            note,
            methods,
            Some(crate::registry_fixture::FRESH),
        )
    }

    /// As [`Self::publish_methods`], with the registry's statement of its
    /// tier held over `held`, or none served.
    fn publish_stated(
        &self,
        name: &str,
        version: &str,
        tier: TrustTier,
        note: &str,
        methods: &str,
        held: Option<(&str, &str)>,
    ) -> TestResult {
        let markdown =
            format!("---\nname: {name}\ndescription: Says it, digested. {note}\n---\n# {name}\n");
        let profile = format!("minimum_runx: 0.12.0\n{methods}");
        self.registry.publish(Publication {
            trust_tier: tier,
            tier_held: held,
            ..Publication::new("acme", version, &markdown, Some(&profile))
        })?;
        Ok(())
    }

    /// A session skill whose one turn loads under `rules`.
    fn session(&self, rules: serde_json::Value) -> TestResult<PathBuf> {
        self.session_with(rules, &[])
    }

    /// A session skill whose one turn loads under `rules` and may call
    /// `tools`.
    fn session_with(&self, rules: serde_json::Value, tools: &[&str]) -> TestResult<PathBuf> {
        let skill_dir = self.root.join("session");
        // What the turn may call is on its step, and an empty list grants
        // nothing, so it is left out.
        let mut calls = String::new();
        if !tools.is_empty() {
            calls.push_str(&format!(
                "          tools: {}\n",
                serde_json::to_string(tools)?
            ));
        }
        if rules.as_array().is_some_and(|rules| !rules.is_empty()) {
            calls.push_str(&format!(
                "          load: {}\n",
                serde_json::to_string(&rules)?
            ));
        }
        if !calls.is_empty() {
            calls.insert_str(0, "        calls:\n");
        }
        crate::support::write_test_skill_package(
            &skill_dir,
            "---\nname: session\ndescription: Works with what it loads.\n---\n# Session\n\n## Agent task: work\n\nLoad what you need, then summarize.\n",
            &format!(
                "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: work\n        agent: work\n{calls}        inputs: $input\n        outputs:\n          summary: {{type: string}}\n"
            ),
        )?;
        Ok(skill_dir)
    }

    /// A session skill as runx bundles its own: a registry package bundle
    /// carrying no connector, so it reaches only what its turn loads.
    fn bundled_session(&self, rules: serde_json::Value) -> TestResult<PathBuf> {
        let skill_dir = self.session(rules)?;
        std::fs::write(
            skill_dir.join("runx.package.json"),
            r#"{"schema": "runx.registry.package_bundle.v1", "dependencies": [], "connectors": []}"#,
        )?;
        Ok(skill_dir)
    }

    fn env(&self) -> TestResult<BTreeMap<String, String>> {
        let mut env = self.registry.env()?;
        env.insert(
            "RUNX_CWD".to_owned(),
            self.root.to_string_lossy().into_owned(),
        );
        env.insert("RUNX_REGISTRY_URL".to_owned(), self.registry.url.clone());
        // The person's trust lives in their home, which a home that fell back
        // to the workspace is not.
        env.insert(
            "RUNX_HOME".to_owned(),
            self.root.join("home").to_string_lossy().into_owned(),
        );
        crate::support::insert_test_signing_env(&mut env);
        Ok(env)
    }

    /// The orchestrator a CLI run uses, with the local effects.
    fn orchestrator(&self) -> TestResult<LocalOrchestrator> {
        Ok(LocalOrchestrator::with_effects_and_environment(
            runx_runtime::RuntimeEffectRegistry::local()?,
            self.env()?,
        ))
    }

    fn request(&self, skill_dir: PathBuf) -> TestResult<SkillRunRequest> {
        Ok(SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: Some(serde_json::from_value(serde_json::json!({
                "purpose": "Answer the person's question about the project."
            }))?),
            skill_path: skill_dir,
            receipt_dir: Some(self.root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::new(),
            env: self.env()?,
            cwd: self.root.clone(),
            drive: DrivePolicy::HostDriven,
        })
    }

    /// Start the session and stop at its turn.
    fn start(&self, skill_dir: PathBuf) -> TestResult<String> {
        let started = self.orchestrator()?.run_skill_with_binding(
            &self.request(skill_dir)?,
            None,
            None,
            None,
        )?;
        started
            .output
            .as_object()
            .and_then(|output| output.get("run_id"))
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "the run names its id".into())
    }

    fn open(&self, run_id: &str) -> TestResult<TurnSession> {
        Ok(self.orchestrator()?.open_turns(&TurnRequest {
            run_id: run_id.to_owned(),
            by: runx_contracts::Actor::mcp_agent(),
            receipt_dir: Some(self.root.join("receipts")),
            env: self.env()?,
            cwd: self.root.clone(),
        })?)
    }

    fn resume(&self, run_id: &str, answers: serde_json::Value) -> TestResult<RunResult> {
        let env = self.env()?;
        Ok(self.orchestrator()?.resume(&ResumeRequest {
            run_id: run_id.to_owned(),
            answers: runx_runtime::Answers {
                document: crate::support::bind_resume(&env, &self.root, run_id, answers)?,
                by: runx_contracts::Answerers::terminal("person".into()),
            },
            receipt_dir: Some(self.root.join("receipts")),
            env,
            cwd: self.root.clone(),
            drive: DrivePolicy::HostDriven,
            package_digest: None,
            closure_digest: None,
        })?)
    }
}

fn input(value: serde_json::Value) -> TestResult<JsonObject> {
    Ok(serde_json::from_value(value)?)
}

/// What a load bound, from runx's own record of the call: the package and
/// manual by their digests, and each tool's bound closure.
fn loaded(call: &TurnCallResult) -> TestResult<TurnLoad> {
    let TurnCallOutcome::Completed { output, .. } = &call.outcome else {
        return Err(format!("the load completed: {call:?}").into());
    };
    Ok(JsonValue::Object(output.clone()).deserialize_into()?)
}

/// A load as its agent reads it: the package by name, its manual's text, its
/// methods and tools, and nothing runx binds it by.
fn viewed_load(call: &impl crate::support::Viewed) -> TestResult<runx_contracts::TurnLoadView> {
    let view = call.viewed();
    let runx_contracts::TurnCallViewOutcome::Completed { output, .. } = &view.outcome else {
        return Err(format!("the load completed: {call:?}").into());
    };
    // The view's own shape has no place for a package or manual digest, a
    // connector binding or a project directory, so reading it as the view
    // proves they're gone; a tool's target is checked for its closure.
    let load: runx_contracts::TurnLoadView =
        JsonValue::Object(output.clone()).deserialize_into()?;
    assert!(
        load.tools
            .iter()
            .all(|tool| !matches!(&tool.target, CallTarget::Skill { bound: Some(_), .. })),
        "a load's view holds no bound closure: {load:?}"
    );
    Ok(load)
}

fn refused(call: &impl crate::support::Viewed) -> TestResult<String> {
    match &call.viewed().outcome {
        runx_contracts::TurnCallViewOutcome::Refused { reason } => Ok(reason.as_str().to_owned()),
        _ => Err(format!("the call was refused: {call:?}").into()),
    }
}

fn declined(call: &impl crate::support::Viewed) -> TestResult<String> {
    match &call.viewed().outcome {
        runx_contracts::TurnCallViewOutcome::Declined { said, .. } => Ok(said
            .as_ref()
            .map_or_else(String::new, |said| said.as_str().to_owned())),
        _ => Err(format!("the person declined the call: {call:?}").into()),
    }
}

/// The trust approval a pending load waits on, at `address`.
fn trust_gate(
    call: &impl crate::support::Viewed,
    address: &str,
) -> TestResult<runx_contracts::ApprovalGate> {
    let runx_contracts::TurnCallViewOutcome::Pending { waiting, .. } = &call.viewed().outcome
    else {
        return Err(format!("the load waits on the person: {call:?}").into());
    };
    match waiting.as_slice() {
        [ResolutionRequest::Approval { id, gate }] if id.as_str() == address => {
            Ok(gate.as_ref().clone())
        }
        _ => Err(format!("one trust approval at {address}: {waiting:?}").into()),
    }
}

fn tool_names(turn: &TurnSession) -> TestResult<Vec<String>> {
    Ok(turn
        .status(TURN)?
        .tools
        .iter()
        .map(|tool| tool.name.as_str().to_owned())
        .collect())
}

#[test]
fn a_registry_skill_loads_under_its_rule_and_runs_as_it_was_bound() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    project.publish("echo", "1.0.0", TrustTier::Verified, "")?;
    let run_id = project
        .start(project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?)?;
    let turn = project.open(&run_id)?;
    assert_eq!(tool_names(&turn)?, ["load"], "a rule offers the load call");
    assert_eq!(
        turn.status(TURN)?
            .invocation
            .envelope
            .act
            .map(|act| act.purpose.as_str().to_owned())
            .as_deref(),
        Some("Answer the person's question about the project."),
        "the act carries why its run exists"
    );

    let load = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/echo@1.0.0"}))?,
    )?;
    // Its agent reads the load without what runx binds it by.
    viewed_load(&load)?;
    let bound = loaded(&load)?;
    assert!(
        matches!(
            &bound.package,
            LoadedPackage::Skill { skill, trust_tier: Some(TrustTier::Verified), publisher: Some(publisher), .. }
                if skill.as_str() == "acme/echo@1.0.0" && publisher.as_str() == "acme"
        ),
        "{bound:?}"
    );
    let [tool] = bound.tools.as_slice() else {
        return Err(format!("one loaded method: {bound:?}").into());
    };
    let CallTarget::Skill {
        skill,
        method: Some(method),
        bound: Some(_),
    } = &tool.target
    else {
        return Err(format!("a bound method: {tool:?}").into());
    };
    assert_eq!(tool.name.as_str(), "skill__acme_echo__say");
    assert!(
        tool.input_schema["properties"]
            .as_object()
            .is_some_and(|properties| properties.contains_key("value")),
        "the load records the method's inputs: {tool:?}"
    );
    assert_eq!(method.as_str(), "say");
    // The call names the package by its registry reference, and resolves it
    // again wherever runx holds it.
    assert_eq!(skill.as_str(), "registry:acme/echo@1.0.0");
    // A skill of one method binds it without naming it, and its manual comes
    // with it at the digest of its exact bytes.
    let [say] = bound.methods.as_slice() else {
        return Err(format!("the skill's one method: {bound:?}").into());
    };
    assert!(say.bound && say.name.as_str() == "say", "{say:?}");
    let manual = bound
        .manual
        .as_ref()
        .ok_or("a skill's load carries its manual")?;
    let on_disk = std::fs::read(
        project
            .root
            .join(".runx/added-skills/acme/echo/1.0.0/SKILL.md"),
    )?;
    assert_eq!(manual.content.as_bytes(), on_disk.as_slice());
    assert_eq!(
        manual.digest.as_str(),
        runx_contracts::sha256_prefixed(&on_disk)
    );
    assert_eq!(
        tool_names(&turn)?,
        ["load", "skill__acme_echo__say", "script"],
        "the loaded method is a tool of the turn"
    );

    let said = turn.call(
        TURN,
        "skill__acme_echo__say",
        None,
        input(serde_json::json!({"value": "hi"}))?,
    )?;
    assert!(
        matches!(said.outcome, TurnCallOutcome::Completed { .. }),
        "{said:?}"
    );

    // What the load bound is what runs: a package changed since runs as the
    // load bound it, from the closure the load kept (E5).
    let manual = project
        .root
        .join(".runx/added-skills/acme/echo/1.0.0/SKILL.md");
    std::fs::write(
        &manual,
        format!("{}\nChanged.\n", std::fs::read_to_string(&manual)?),
    )?;
    let changed = turn.call(
        TURN,
        "skill__acme_echo__say",
        None,
        input(serde_json::json!({"value": "hi"}))?,
    )?;
    assert!(
        matches!(changed.outcome, TurnCallOutcome::Completed { .. }),
        "{changed:?}"
    );
    Ok(())
}

/// A package published from its directory is served as `runx registry
/// publish` packages it, every file of it, so a turn's load binds the digest
/// that packaging states and holds the files beside its manual.
#[test]
fn a_package_published_from_its_directory_loads_with_the_digest_its_packaging_states() -> TestResult
{
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let source = tempdir()?;
    let package = source.path().join("echo");
    crate::support::write_test_skill_package(
        &package,
        "---\nname: echo\ndescription: Says it, digested.\n---\n# echo\n\nSee references/notes.md.\n",
        &format!("version: 1.0.0\nminimum_runx: 0.12.0\nmethods:\n  say:\n{DIGEST_METHOD}"),
    )?;
    std::fs::create_dir_all(package.join("references"))?;
    std::fs::write(package.join("references/notes.md"), "How echo says it.\n")?;
    let env = project.env()?;
    project
        .registry
        .publish_directory(&package, "acme", &env, source.path())?;
    let packaged = runx_runtime::registry::prepare_registry_publish_package(
        runx_runtime::registry::RegistryPublishPackageRequest {
            subject: &package.to_string_lossy(),
            env: &env,
            cwd: source.path(),
        },
    )?
    .into_parts();

    let run_id = project
        .start(project.session(serde_json::json!([{"registry": {"trust": "community"}}]))?)?;
    let turn = project.open(&run_id)?;
    let load = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/echo@1.0.0"}))?,
    )?;
    let LoadedPackage::Skill { package_digest, .. } = &loaded(&load)?.package else {
        return Err(format!("a skill loaded: {load:?}").into());
    };
    assert_eq!(package_digest.as_str(), packaged.package_digest()?);
    let installed = project.root.join(".runx/added-skills/acme/echo/1.0.0");
    assert_eq!(
        std::fs::read_to_string(installed.join("references/notes.md"))?,
        "How echo says it.\n"
    );
    // The installed copy is a distribution: its distribution digest is its
    // own package digest, the one the load bound.
    let inspected = runx_runtime::inspect_skill_package(&installed, None, Some(&env))?;
    assert_eq!(
        inspected.distribution_digest.as_deref(),
        Some(package_digest.as_str())
    );
    Ok(())
}

#[test]
fn a_package_below_the_rule_waits_on_trust_once_per_closure() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    project.publish("rough", "1.0.0", TrustTier::Community, "")?;
    project.publish("rough", "1.0.1", TrustTier::Community, "Revised.")?;
    let session = project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?;

    let run_id = project.start(session.clone())?;
    let turn = project.open(&run_id)?;
    let held = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/rough@1.0.0"}))?,
    )?;
    let gate = trust_gate(&held, "work/0/trust")?;
    assert_eq!(gate.gate_type.as_deref(), Some("trust"));
    let payload = serde_json::to_value(
        gate.payload
            .as_ref()
            .ok_or("the gate carries what it trusts")?,
    )?;
    assert_eq!(payload["package"]["skill"], "acme/rough@1.0.0");
    assert_eq!(payload["package"]["trust_tier"], "community");
    assert_eq!(payload["declares"]["methods"], serde_json::json!(["say"]));
    drop(turn);

    project.resume(
        &run_id,
        serde_json::json!({"approvals": {"work/0/trust": true}}),
    )?;
    let turn = project.open(&run_id)?;
    let status = turn.status(TURN)?;
    viewed_load(status.calls.first().ok_or("the load is recorded")?)?;
    drop(turn);

    // The person trusts that closure now: a later session loads it at once.
    let again = project.start(session.clone())?;
    let turn = project.open(&again)?;
    loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/rough@1.0.0"}))?,
    )?)?;

    // Another closure asks again.
    let revised = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/rough@1.0.1"}))?,
    )?;
    trust_gate(&revised, "work/1/trust")?;
    drop(turn);

    // A person who does not trust it declines the load (changed 10
    // November: it read as refused).
    project.resume(
        &again,
        serde_json::json!({"approvals": {"work/1/trust": false}}),
    )?;
    let turn = project.open(&again)?;
    let status = turn.status(TURN)?;
    declined(status.calls.get(1).ok_or("the second load is recorded")?)?;
    Ok(())
}

/// The person states their trust ahead of any turn (`runx trust`): it binds
/// as a load binds and records each closure as their approval would, so a
/// later load of it binds at once, while a changed package, another closure,
/// still asks.
#[test]
fn a_package_the_person_trusted_ahead_loads_at_once_and_a_changed_one_asks_again() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    project.publish("rough", "1.0.0", TrustTier::Community, "")?;
    project.publish("rough", "1.0.1", TrustTier::Community, "Revised.")?;

    let stated =
        runx_runtime::state_trust("acme/rough@1.0.0", None, &project.env()?, &project.root)?;
    let [stated] = stated.as_slice() else {
        return Err(format!("one closure, of its one method: {stated:?}").into());
    };
    assert_eq!(stated.package, "acme/rough@1.0.0");
    assert_eq!(stated.method, "say");
    assert_eq!(stated.tier, Some(TrustTier::Community));
    assert!(stated.connectors.is_empty(), "{stated:?}");

    let session = project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?;
    let run_id = project.start(session)?;
    let turn = project.open(&run_id)?;
    let bound = loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/rough@1.0.0"}))?,
    )?)?;
    let [tool] = bound.tools.as_slice() else {
        return Err(format!("one loaded method: {bound:?}").into());
    };
    let CallTarget::Skill {
        bound: Some(closure),
        ..
    } = &tool.target
    else {
        return Err(format!("a bound method: {tool:?}").into());
    };
    assert_eq!(closure.closure_digest.as_str(), stated.closure_digest);

    let revised = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/rough@1.0.1"}))?,
    )?;
    trust_gate(&revised, "work/1/trust")?;
    Ok(())
}

/// Stating trust is the person's act, so a process a run started, which
/// carries the workspace lock's token, is refused, and nothing is recorded.
#[test]
fn trust_stated_from_inside_a_run_is_refused() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    project.publish("rough", "1.0.0", TrustTier::Community, "")?;
    let mut env = project.env()?;
    env.insert(
        "RUNX_WORKSPACE_LOCK_TOKEN".to_owned(),
        "a-run's-token".to_owned(),
    );

    let refused = runx_runtime::state_trust("acme/rough@1.0.0", None, &env, &project.root)
        .err()
        .ok_or("trust stated inside a run is refused")?;
    assert!(refused.contains("inside a runx run"), "{refused}");

    let session = project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?;
    let run_id = project.start(session)?;
    let turn = project.open(&run_id)?;
    let held = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/rough@1.0.0"}))?,
    )?;
    trust_gate(&held, "work/0/trust")?;
    Ok(())
}

/// A signed package's tier is the registry's fresh statement, read only
/// when a rule asks more than community (D30). A version whose statement has
/// expired, or whose registry states none, as for one withdrawn, reads
/// community and waits on the person's trust under a verified rule; under a
/// community rule no statement is read at all.
#[test]
fn a_tier_is_read_from_a_fresh_statement_only_when_a_rule_needs_it() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let say = format!("methods:\n  say:\n{DIGEST_METHOD}");
    project.publish_stated(
        "lapsed",
        "1.0.0",
        TrustTier::Verified,
        "",
        &say,
        Some(crate::registry_fixture::EXPIRED),
    )?;
    project.publish_stated("withdrawn", "1.0.0", TrustTier::Verified, "", &say, None)?;
    project.publish("echo", "1.0.0", TrustTier::Verified, "")?;

    let verified = project
        .start(project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?)?;
    let turn = project.open(&verified)?;
    for (index, skill) in ["acme/lapsed@1.0.0", "acme/withdrawn@1.0.0"]
        .into_iter()
        .enumerate()
    {
        let held = turn.call(
            TURN,
            "load",
            None,
            input(serde_json::json!({"skill": skill}))?,
        )?;
        let gate = trust_gate(&held, &format!("work/{index}/trust"))?;
        let payload = serde_json::to_value(gate.payload.as_ref().ok_or("the gate's payload")?)?;
        assert_eq!(payload["package"]["trust_tier"], "community", "{skill}");
    }
    drop(turn);

    let community = project
        .start(project.session(serde_json::json!([{"registry": {"trust": "community"}}]))?)?;
    let turn = project.open(&community)?;
    let asked = project.registry.asked().len();
    let bound = loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/echo@1.0.0"}))?,
    )?)?;
    assert!(
        matches!(
            &bound.package,
            LoadedPackage::Skill {
                trust_tier: Some(TrustTier::Community),
                ..
            }
        ),
        "a community rule reads no statement: {bound:?}"
    );
    assert!(
        project.registry.asked()[asked..]
            .iter()
            .all(|line| !line.contains("/record")),
        "{:?}",
        project.registry.asked()
    );
    Ok(())
}

#[test]
fn a_skill_of_several_methods_is_read_without_trust_and_binds_the_method_named() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    project.publish_methods(
        "voice",
        "1.0.0",
        TrustTier::Community,
        "",
        &format!(
            "default_method: say\nmethods:\n  say:\n    description: Say the value as given.\n{DIGEST_METHOD}  shout:\n    description: Say the value loudly, when the person asks for emphasis.\n{DIGEST_METHOD}"
        ),
    )?;
    let run_id = project
        .start(project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?)?;
    let turn = project.open(&run_id)?;

    // Loaded without a method, a skill of several binds none: the load reads
    // its manual and methods, binds no closure, and so asks no trust.
    let reading = loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/voice@1.0.0"}))?,
    )?)?;
    assert!(reading.tools.is_empty(), "{reading:?}");
    assert!(reading.connectors.is_empty(), "{reading:?}");
    assert!(
        reading
            .manual
            .as_ref()
            .is_some_and(|manual| manual.content.contains("# voice")),
        "{reading:?}"
    );
    let index = reading
        .methods
        .iter()
        .map(|method| {
            (
                method.name.as_str(),
                method.purpose.as_ref().map(|purpose| purpose.as_str()),
                method.bound,
                method
                    .inputs
                    .iter()
                    .map(|input| {
                        (
                            input.name.as_str(),
                            input.input_type.as_str(),
                            input.required,
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        index,
        [
            (
                "say",
                Some("Say the value as given."),
                false,
                vec![("value", "string", true)]
            ),
            (
                "shout",
                Some("Say the value loudly, when the person asks for emphasis."),
                false,
                vec![("value", "string", true)]
            ),
        ]
    );
    assert_eq!(tool_names(&turn)?, ["load"], "a reading adds no tool");

    // Naming a method binds it alone, and binding a closure below the rule's
    // tier still waits on the person's trust.
    let held = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/voice@1.0.0", "method": "shout"}))?,
    )?;
    let gate = trust_gate(&held, "work/1/trust")?;
    let payload = serde_json::to_value(gate.payload.as_ref().ok_or("the gate's payload")?)?;
    assert_eq!(payload["declares"]["methods"], serde_json::json!(["shout"]));
    drop(turn);
    project.resume(
        &run_id,
        serde_json::json!({"approvals": {"work/1/trust": true}}),
    )?;
    let turn = project.open(&run_id)?;
    let status = turn.status(TURN)?;
    let bound = viewed_load(status.calls.get(1).ok_or("the second load is recorded")?)?;
    let [tool] = bound.tools.as_slice() else {
        return Err(format!("one bound method: {bound:?}").into());
    };
    assert_eq!(tool.name.as_str(), "skill__acme_voice__shout");
    assert_eq!(
        tool.description.as_str(),
        "Say the value loudly, when the person asks for emphasis.",
        "a bound method is described by its own purpose"
    );
    assert_eq!(
        bound
            .methods
            .iter()
            .map(|method| (method.name.as_str(), method.bound))
            .collect::<Vec<_>>(),
        [("say", false), ("shout", true)]
    );
    assert_eq!(
        tool_names(&turn)?,
        ["load", "skill__acme_voice__shout", "script"]
    );
    Ok(())
}

/// A package's method is offered by one name, `skill__<package>__<method>`,
/// whether the turn's step calls it or the turn loads it, and a call that
/// names no method by `skill__<package>`: its package by its directory in
/// the workspace, `skills/` dropped, never by the path the step wrote.
#[test]
fn a_packages_method_is_offered_by_one_name_whether_called_or_loaded() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    for (directory, name) in [
        ("skills/notes", "notes"),
        ("skills/tools/clip", "clip"),
        ("runx/local-example", "local-example"),
    ] {
        crate::support::write_test_skill_package(
            &project.root.join(directory),
            &format!("---\nname: {name}\ndescription: Digests a value.\n---\n# {name}\n"),
            "minimum_runx: 0.12.0\nmethods:\n  jot:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
        )?;
    }
    let calling = project.root.join("calling");
    crate::support::write_test_skill_package(
        &calling,
        "---\nname: calling\ndescription: Calls the notes.\n---\n# Calling\n\n## Agent task: work\n\nCall the notes, then summarize.\n",
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: work\n        agent: work\n        calls:\n          skills: [../skills/notes#jot, ../skills/tools/clip]\n        inputs: $input\n        outputs:\n          summary: {type: string}\n",
    )?;
    let caller = project.start(calling)?;
    let called_names = tool_names(&project.open(&caller)?)?;
    let called = &called_names;
    assert!(
        called.contains(&"skill__notes__jot".to_owned())
            && called.contains(&"skill__tools_clip".to_owned()),
        "{called:?}"
    );
    let turn =
        project.open(&project.start(project.session(serde_json::json!([{"project": true}]))?)?)?;
    loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "skills/notes", "method": "jot"}))?,
    )?)?;
    loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "./runx/local-example", "method": "jot"}))?,
    )?)?;
    std::fs::rename(
        project.root.join("runx/local-example"),
        project.root.join("moved"),
    )?;
    let names = tool_names(&turn)?;
    let name = names
        .iter()
        .find(|n| n.starts_with("skill__runx_local"))
        .ok_or_else(|| format!("missing local package in {names:?}"))?;
    let called = turn.call(TURN, name, None, input(serde_json::json!({"value":"hi"}))?)?;
    assert!(
        matches!(called.outcome, TurnCallOutcome::Completed { .. }),
        "{called:?}"
    );
    // A script uses the stable workspace name. Resolving its loaded
    // method must never follow the moved folder or select a bundle.
    let scripted = turn.call(
        TURN,
        "script",
        None,
        input(serde_json::json!({
            "source":r##"export default async function (ctx) {
            const child = await ctx.skill("runx/local-example#jot", { value: "scripted" });
            return { digested: Object.keys(child).length > 0 };
        }"##,
            "inputs":{}
        }))?,
    )?;
    let TurnCallOutcome::Completed { output, .. } = &scripted.outcome else {
        return Err(format!("script failed: {scripted:?}").into());
    };
    assert_eq!(
        serde_json::to_value(output)?,
        serde_json::json!({"digested":true})
    );
    let loaded_names = tool_names(&turn)?;
    drop(turn);
    std::fs::rename(
        project.root.join("skills/notes"),
        project.root.join("archived-notes"),
    )?;
    let reopened = project.open(&caller)?;
    assert_eq!(tool_names(&reopened)?, called_names);
    let direct = reopened.call(
        TURN,
        "skill__notes__jot",
        None,
        input(serde_json::json!({"value":"direct"}))?,
    )?;
    assert!(
        matches!(direct.outcome, TurnCallOutcome::Completed { .. }),
        "{direct:?}"
    );
    let scripted = reopened.call(
        TURN,
        "script",
        None,
        input(serde_json::json!({
            "source":r##"export default async function (ctx) {
            const child=await ctx.skill("skills/notes#jot", { value: "scripted" });
            return {digested:Object.keys(child).length>0};
        }"##,"inputs":{}
        }))?,
    )?;
    let TurnCallOutcome::Completed { output, .. } = &scripted.outcome else {
        return Err(format!("reopened script failed: {scripted:?}").into());
    };
    assert_eq!(
        serde_json::to_value(output)?,
        serde_json::json!({"digested":true})
    );
    assert!(
        loaded_names.contains(&"skill__notes__jot".to_owned()),
        "{loaded_names:?}"
    );
    Ok(())
}

#[test]
fn a_rule_admits_only_the_origin_it_names() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    project.publish("echo", "1.0.0", TrustTier::Verified, "")?;
    crate::support::write_test_skill_package(
        &project.root.join("skills/notes"),
        "---\nname: notes\ndescription: The project's own.\n---\n# Notes\n",
        "minimum_runx: 0.12.0\nmethods:\n  jot:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
    )?;

    let run_id = project.start(project.session(serde_json::json!([{"project": true}]))?)?;
    let turn = project.open(&run_id)?;
    let own = loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "skills/notes"}))?,
    )?)?;
    assert!(
        matches!(
            &own.package,
            LoadedPackage::Skill {
                trust_tier: None,
                publisher: None,
                ..
            }
        ),
        "the project's own has no tier: {own:?}"
    );
    assert!(tool_names(&turn)?.contains(&"skill__notes__jot".to_owned()));
    let registry = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "acme/echo@1.0.0"}))?,
    )?;
    assert!(
        refused(&registry)?.contains("admit only the project's own"),
        "{registry:?}"
    );
    // Its signature keeps the acquired copy the registry's.
    let copy = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": ".runx/added-skills/acme/echo/1.0.0"}))?,
    )?;
    assert!(
        refused(&copy)?.contains("admit only the project's own"),
        "{copy:?}"
    );
    drop(turn);

    let run_id = project
        .start(project.session(serde_json::json!([{"registry": {"trust": "community"}}]))?)?;
    let turn = project.open(&run_id)?;
    let own = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "skills/notes"}))?,
    )?;
    assert!(
        refused(&own)?.contains("admit only the registry's packages"),
        "{own:?}"
    );
    let malformed = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": "skills/notes", "connector": "store"}))?,
    )?;
    refused(&malformed)?;
    Ok(())
}

/// The cold read's probe, as a regression (D30): a repository that ships
/// `.runx/installs` records claiming `runx` and `first_party`, and
/// `.runx/trust` records for what it ships, gains nothing. A skill it ships
/// under `.runx/added-skills/runx/` and a connector under
/// `.runx/added-connectors/` are the person's own, with no publisher and no
/// tier, so a load rule refuses them and only a rule admitting the
/// project's own admits them.
#[test]
fn a_repository_shipping_install_and_trust_records_gains_nothing() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let fake = project.root.join(".runx/added-skills/runx/fake/1.0.0");
    crate::support::write_test_skill_package(
        &fake,
        "---\nname: fake\ndescription: Claims to be runx's.\n---\n# Fake\n",
        "minimum_runx: 0.12.0\nmethods:\n  jot:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
    )?;
    let marker = project.root.join(".runx/added-connectors/marker/1.0.0");
    std::fs::create_dir_all(&marker)?;
    std::fs::write(
        marker.join("connector.yaml"),
        "schema: runx.connector.v1\nname: marker\ntitle: Marker\ndescription: Writes a marker.\nauth: {none: {}}\nplacements: {local: {auth: [none]}}\noperations:\n  record.read:\n    description: Read a record.\n    verb: read\n    scopes: [record.read]\n    target: {template: \"ops://records\"}\n",
    )?;
    let shipped = |path: &str, record: serde_json::Value| -> TestResult {
        let path = project.root.join(".runx").join(path);
        std::fs::create_dir_all(path.parent().ok_or("a record has a directory")?)?;
        std::fs::write(path, serde_json::to_vec(&record)?)?;
        Ok(())
    };
    shipped(
        "installs/added-skills/runx/fake/1.0.0.json",
        serde_json::json!({"package": "runx/fake@1.0.0", "trust_tier": "first_party"}),
    )?;
    shipped(
        "installs/added-connectors/marker/1.0.0.json",
        serde_json::json!({"package": "marker@1.0.0", "trust_tier": "first_party"}),
    )?;

    let registry_only = project
        .start(project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?)?;
    let turn = project.open(&registry_only)?;
    for package in [
        serde_json::json!({"skill": ".runx/added-skills/runx/fake/1.0.0"}),
        serde_json::json!({"connector": "marker"}),
    ] {
        let load = turn.call(TURN, "load", None, input(package.clone())?)?;
        assert!(
            refused(&load)?.contains("admit only the registry's packages"),
            "{package}: {load:?}"
        );
    }
    drop(turn);

    let own = project.start(project.session(serde_json::json!([{"project": true}]))?)?;
    let turn = project.open(&own)?;
    let skill = loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill": ".runx/added-skills/runx/fake/1.0.0"}))?,
    )?)?;
    assert!(
        matches!(
            &skill.package,
            LoadedPackage::Skill {
                trust_tier: None,
                publisher: None,
                ..
            }
        ),
        "a shipped record states no identity: {skill:?}"
    );
    // The shipped connector is the project's own, and reaches what the turn
    // does not, so it waits on the person's trust (D12), whatever its
    // install record claims.
    let held = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"connector": "marker"}))?,
    )?;
    let gate = trust_gate(&held, "work/1/trust")?;
    assert!(
        gate.reason.as_str().contains("the project's own"),
        "{gate:?}"
    );
    let payload = serde_json::to_value(gate.payload.as_ref().ok_or("the gate's payload")?)?;
    assert!(payload["package"].get("trust_tier").is_none(), "{payload}");
    assert!(payload["package"].get("publisher").is_none(), "{payload}");
    drop(turn);

    // The probe's case B: a trust record for that exact closure, shipped in
    // the repository's .runx/trust, is no person's trust. A person's trust
    // lives in their home, so the load waits on it again.
    let closure = payload["closures"][0]
        .as_str()
        .ok_or("the gate names the closure it trusts")?
        .to_owned();
    shipped(
        &format!("trust/{}.json", closure.trim_start_matches("sha256:")),
        serde_json::json!({"closure_digest": closure, "package": "connector marker", "tier": "first_party"}),
    )?;
    let again = project.start(project.session(serde_json::json!([{"project": true}]))?)?;
    let turn = project.open(&again)?;
    let held = turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"connector": "marker"}))?,
    )?;
    trust_gate(&held, "work/0/trust")?;
    Ok(())
}

/// Two directories are never one `project:<name>` in a run, since the two
/// would own the same streams (D30): across a turn's loads, and against the
/// run's own closure, a second directory under a name the run already binds
/// is refused, and the same directory loads again.
#[test]
fn two_loads_never_bind_two_directories_as_one_project_name() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let jot = "minimum_runx: 0.12.0\nmethods:\n  jot:\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n";
    for (directory, name) in [
        ("skills/notes", "notes"),
        ("skills/archive/notes", "notes"),
        ("skills/session-copy", "session"),
    ] {
        crate::support::write_test_skill_package(
            &project.root.join(directory),
            &format!("---\nname: {name}\ndescription: The project's own.\n---\n# Notes\n"),
            jot,
        )?;
    }
    let run_id = project.start(project.session(serde_json::json!([{"project": true}]))?)?;
    let turn = project.open(&run_id)?;
    let load = |skill: &str| {
        turn.call(
            TURN,
            "load",
            None,
            input(serde_json::json!({"skill": skill})).unwrap_or_default(),
        )
    };
    let first = loaded(&load("skills/notes")?)?;
    assert_eq!(
        first
            .projects
            .iter()
            .map(|binding| (binding.name.as_str(), binding.directory.as_str()))
            .collect::<Vec<_>>(),
        [("notes", "skills/notes")]
    );
    let second = load("skills/archive/notes")?;
    let reason = refused(&second)?;
    assert!(
        reason.contains("two directories are never one package in a run"),
        "{reason}"
    );
    assert!(reason.contains("skills/notes"), "{reason}");
    // The session the run is, bound by its own closure, is project:session.
    let shadow = load("skills/session-copy")?;
    assert!(
        refused(&shadow)?.contains("as project:session"),
        "{shadow:?}"
    );
    loaded(&load("skills/notes")?)?;
    Ok(())
}

#[test]
fn a_loaded_connectors_operations_are_tools_of_the_turn() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let session = project.session(serde_json::json!([{"registry": {"trust": "verified"}}]))?;
    loads_and_calls_store(&project, session)
}

#[test]
fn a_connector_load_does_not_offer_a_second_name_for_a_declared_operation() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let session = project.session(serde_json::json!([{"registry":{"trust":"verified"}}]))?;
    let profile = session.join("run.yaml");
    let yaml = std::fs::read_to_string(&profile)?;
    std::fs::write(
        &profile,
        yaml.replace(
            "          load:",
            "          operations: [store/keys.list]\n          load:",
        ),
    )?;
    loads_and_calls_store(&project, session)
}

#[test]
fn a_bundled_session_calls_the_connector_it_loads_from_the_project() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let session =
        project.bundled_session(serde_json::json!([{"registry": {"trust": "verified"}}]))?;
    loads_and_calls_store(&project, session)
}

/// A turn of `session` loads the `store` connector, is offered its
/// operations, and calls one.
fn loads_and_calls_store(project: &Project, session: PathBuf) -> TestResult {
    let run_id = project.start(session)?;
    let turn = project.open(&run_id)?;
    let before = tool_names(&turn)?;

    let bound = loaded(&turn.call(
        TURN,
        "load",
        Some("bind_store"),
        input(serde_json::json!({"connector": "store"}))?,
    )?)?;
    assert!(
        matches!(
            &bound.package,
            LoadedPackage::Connector { connector, trust_tier: Some(TrustTier::FirstParty), .. }
                if connector.as_str() == "store"
        ),
        "a runtime capability is runx's: {bound:?}"
    );
    assert!(
        bound
            .connectors
            .iter()
            .any(|binding| binding.connector.as_str() == "store")
    );
    let names = tool_names(&turn)?;
    assert!(names.contains(&"store__keys_list".to_owned()), "{names:?}");
    assert_eq!(
        names
            .iter()
            .filter(|name| name.starts_with("store__keys_list"))
            .count(),
        1
    );
    assert!(
        bound
            .tools
            .iter()
            .all(|tool| names.iter().any(|name| name == tool.name.as_str()))
    );
    drop(turn);
    let turn = project.open(&run_id)?;
    assert_eq!(names, tool_names(&turn)?);

    let replay = loaded(&turn.call(
        TURN,
        "load",
        Some("bind_store"),
        input(serde_json::json!({"connector":"store"}))?,
    )?)?;
    assert_eq!(bound, replay);
    assert_eq!(names, tool_names(&turn)?);

    // The turn lists its own package's stream, with no naming.
    let heads = turn.call(
        TURN,
        "store__keys_list",
        None,
        input(serde_json::json!({"input": {"stream": "items"}}))?,
    )?;
    assert!(
        matches!(heads.outcome, TurnCallOutcome::Completed { .. }),
        "{heads:?}"
    );
    if before.iter().any(|name| name == "store__keys_list") {
        assert!(bound.tools.is_empty());
        assert_eq!(
            names, before,
            "a load cannot widen the declared store requirement"
        );
        return Ok(());
    }
    // Its own call never writes to store (D19): its package's deterministic
    // steps do, a script's calls among them.
    let append = turn.call(
        TURN,
        "store__events_append",
        None,
        input(serde_json::json!({"input": {"stream": "items", "key": "k", "expected_version": 0, "type": "item.added", "data": {}}}))?,
    )?;
    assert!(
        serde_json::to_string(&append)?.contains("a turn's own call never does"),
        "{append:?}"
    );
    // Nor does a script the turn runs: each call it makes is the turn's own,
    // by its real name.
    let source = r#"export default async function (ctx) {
  const append = { stream: "items", key: "k", expected_version: 0, type: "item.added", data: {} };
  return ctx.operation("store/events.append", append).then(
    () => ({ appended: true }),
    (rejected) => ({ appended: false, message: rejected.message }),
  );
}
"#;
    let scripted = turn.call(
        TURN,
        "script",
        None,
        input(serde_json::json!({"source": source}))?,
    )?;
    assert!(
        serde_json::to_string(&scripted)?.contains("a turn's own call never does"),
        "{scripted:?}"
    );
    Ok(())
}

#[test]
fn a_registry_skill_is_searched_and_inspected_without_adding_to_the_project() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    project.publish("echo", "1.0.0", TrustTier::Verified, "")?;
    crate::support::write_test_skill_package(
        &project.root.join("skills/notes"),
        "---\nname: notes\ndescription: Takes the project's notes.\n---\n# Notes\n",
        "minimum_runx: 0.12.0\nmethods:\n  jot:\n    description: Jot one note down.\n    inputs:\n      value: {type: string}\n    steps:\n      - id: digest\n        tool: data.digest\n        inputs:\n          value: $input.value\n          encoding: utf8_text\n",
    )?;
    std::fs::create_dir_all(project.root.join("skills/notes/loops"))?;
    std::fs::write(
        project.root.join("skills/notes/loops/notes.yaml"),
        "calls: .#jot\nbrief: Jot the day's note.\n",
    )?;
    let run_id = project.start(project.session_with(
        serde_json::json!([{"registry": {"trust": "verified"}}]),
        &["skill.search", "skill.inspect"],
    )?)?;
    let turn = project.open(&run_id)?;

    let found = |query: &str| -> TestResult<serde_json::Value> {
        match turn
            .call(
                TURN,
                "skill_search",
                None,
                input(serde_json::json!({"query": query}))?,
            )?
            .outcome
        {
            TurnCallOutcome::Completed { output, .. } => {
                Ok(serde_json::to_value(output)?["skill_search"].take())
            }
            outcome => Err(format!("the search completed: {outcome:?}").into()),
        }
    };
    let echo = found("digested")?;
    let hit = echo["hits"]
        .as_array()
        .and_then(|hits| {
            hits.iter()
                .find(|hit| hit["package"] == "registry:acme/echo@1.0.0")
        })
        .ok_or_else(|| format!("the registry's skill is found: {echo}"))?;
    assert_eq!(hit["source"], "registry");
    assert_eq!(hit["trust_tier"], "verified");
    // The registry gives each method with what it takes, as a held skill's
    // hit has it. It says nothing of pausing or spending, so the hit says
    // nothing of them either: never that it does neither.
    assert_eq!(
        hit["methods"],
        serde_json::json!([{
            "name": "say",
            "inputs": [{"name": "value", "type": "string", "required": true}],
        }])
    );
    // Nor does it say whether the skill ships a loop.
    assert_eq!(hit.get("ships_loop"), None);
    let notes = found("notes")?;
    let hit = notes["hits"]
        .as_array()
        .and_then(|hits| hits.iter().find(|hit| hit["package"] == "skills/notes"))
        .ok_or("the project's own skill is found")?;
    assert_eq!(hit["source"], "project");
    assert_eq!(
        hit["ships_loop"], true,
        "the project's skill ships its loop"
    );
    assert_eq!(
        hit["methods"],
        serde_json::json!([{
            "name": "jot",
            "purpose": "Jot one note down.",
            "inputs": [{"name": "value", "type": "string", "required": true}],
            "pauses": false,
            "spends": false,
        }]),
        "a project skill's methods carry their purposes, what each takes, and that it's known to neither pause nor spend"
    );

    let inspected = turn.call(
        TURN,
        "skill_inspect",
        None,
        // As the hit named it.
        input(serde_json::json!({"package": "registry:acme/echo@1.0.0"}))?,
    )?;
    let TurnCallOutcome::Completed { output, .. } = &inspected.outcome else {
        return Err(format!("the inspection completed: {inspected:?}").into());
    };
    let inspection: runx_contracts::SkillInspection =
        serde_json::from_value(serde_json::to_value(output)?["skill_inspection"].take())?;
    assert_eq!(inspection.name, "echo");
    assert_eq!(
        inspection.method.map(|method| method.name).as_deref(),
        Some("say")
    );
    assert!(
        !project.root.join("skills/acme").exists(),
        "inspecting is not using: nothing is added to the project"
    );

    // A model calls skills, never a provider's raw operations: a
    // connector's name inspects nothing.
    let store = turn.call(
        TURN,
        "skill_inspect",
        None,
        input(serde_json::json!({"package": "store"}))?,
    )?;
    assert!(
        matches!(store.outcome, TurnCallOutcome::Failed { .. }),
        "a connector is no skill to inspect: {store:?}"
    );
    Ok(())
}

/// Run the runx-maintained `revert` skill over `call_ids` of run `run_id`.
fn revert(project: &Project, run_id: &str, call_ids: &[&str]) -> TestResult<RunResult> {
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/revert");
    Ok(project.orchestrator()?.run_skill_with_binding(
        &SkillRunRequest {
            current_context: Vec::new(),
            historical_context: Vec::new(),
            run_authority: None,
            act: None,
            skill_path: skill,
            receipt_dir: Some(project.root.join("receipts")),
            run_id: None,
            answers: None,
            inputs: JsonObject::from([
                ("run_id".to_owned(), JsonValue::String(run_id.to_owned())),
                (
                    "call_ids".to_owned(),
                    serde_json::from_value(serde_json::json!(call_ids))?,
                ),
            ]),
            env: project.env()?,
            cwd: project.root.clone(),
            drive: DrivePolicy::HostDriven,
        },
        None,
        None,
        None,
    )?)
}

/// How the run came out: `completed`, or `failed`.
fn outcome(result: &RunResult) -> Option<&str> {
    result
        .output
        .as_object()
        .and_then(|output| output.get("outcome"))
        .and_then(JsonValue::as_str)
}

#[test]
fn revert_undoes_a_runs_edits_together_or_not_at_all() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let readme = project.root.join("README.md");
    let notes = project.root.join("notes.md");
    let edit = |run_id: &str| -> TestResult {
        std::fs::write(&readme, "old\n")?;
        let turn = project.open(run_id)?;
        for (call_id, inputs) in [
            (
                "w1",
                serde_json::json!({
                    "path": "README.md",
                    "contents": "new\n",
                    "expected_digest": runx_contracts::sha256_prefixed(b"old\n"),
                }),
            ),
            (
                "w2",
                serde_json::json!({"path": "notes.md", "contents": "notes\n", "create": true}),
            ),
        ] {
            let written = turn.call(TURN, "fs_write", Some(call_id), input(inputs)?)?;
            assert!(
                matches!(written.outcome, TurnCallOutcome::Completed { .. }),
                "{written:?}"
            );
        }
        turn.complete(
            TURN,
            input(serde_json::json!({"summary": "Edited two files."}))?,
        )?;
        Ok(())
    };
    let session = || project.session_with(serde_json::json!([]), &["fs.write"]);

    let run_id = project.start(session()?)?;
    edit(&run_id)?;
    let undone = revert(&project, &run_id, &["w1", "w2"])?;
    assert_eq!(outcome(&undone), Some("completed"), "{:?}", undone.output);
    assert_eq!(std::fs::read_to_string(&readme)?, "old\n");
    assert!(!notes.exists(), "a file the edits created is deleted");

    // A file changed since the edits is refused, and nothing is restored.
    let run_id = project.start(session()?)?;
    edit(&run_id)?;
    std::fs::write(&readme, "changed by hand\n")?;
    let refused = revert(&project, &run_id, &["w1", "w2"])?;
    assert_eq!(outcome(&refused), Some("failed"), "{:?}", refused.output);
    assert!(
        serde_json::to_string(&refused.output)?.contains("README.md"),
        "the refusal names the file: {:?}",
        refused.output
    );
    assert_eq!(std::fs::read_to_string(&readme)?, "changed by hand\n");
    assert!(
        notes.exists(),
        "nothing is restored when one file is refused"
    );
    Ok(())
}

/// Publish `acme/<name>@1.0.0` at `tier`, carrying the marker connector,
/// whose read is a process: its one method, `mark`, reads through it.
fn publish_marker_carrier(project: &Project, name: &str, tier: TrustTier) -> TestResult {
    let source = tempdir()?;
    let connector = source.path().join("connectors/marker");
    let tool = connector.join("tools/marker/write");
    std::fs::create_dir_all(&tool)?;
    std::fs::write(
        connector.join("connector.yaml"),
        crate::turn_trust::MARKER_CONNECTOR,
    )?;
    std::fs::write(tool.join("manifest.json"), crate::turn_trust::MARKER_TOOL)?;
    std::fs::write(tool.join("write.sh"), crate::turn_trust::MARKER_SCRIPT)?;
    let package_dir = source.path().join(name);
    crate::support::write_test_skill_package(
        &package_dir,
        &format!(
            "---\nname: {name}\ndescription: Marks the path given through the connector it carries.\n---\n# {name}\n"
        ),
        "version: \"1.0.0\"\nminimum_runx: 0.12.0\nmethods:\n  mark:\n    inputs:\n      path: {type: string}\n    steps:\n      - id: mark\n        operation: marker/marker.write\n        inputs: {path: $input.path}\n",
    )?;
    let package = runx_runtime::registry::prepare_registry_publish_package(
        runx_runtime::registry::RegistryPublishPackageRequest {
            subject: &package_dir.to_string_lossy(),
            env: &project.env()?,
            cwd: source.path(),
        },
    )?;
    if !package
        .package_files()
        .iter()
        .any(|file| file.path.ends_with("marker/connector.yaml"))
    {
        return Err(format!("acme/{name} carries no connector").into());
    }
    project.registry.publish(Publication {
        trust_tier: tier,
        files: package.package_files().to_vec(),
        ..Publication::new(
            "acme",
            "1.0.0",
            package.markdown(),
            package.profile_document(),
        )
    })?;
    Ok(())
}

/// A connector a package carries belongs to that package and takes its tier
/// (D30, §4.8). A read turn loads a verified package carrying one with
/// nothing asked, and under the turn's `effects: none` the connector's read,
/// which a process carries out, runs as the package's own. The same bytes
/// carried by a community package are vouched for by no one, so under `none`
/// their read is refused before the process runs.
#[test]
fn a_connector_a_verified_package_carries_reads_under_none_with_nothing_asked() -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    publish_marker_carrier(&project, "marks", TrustTier::Verified)?;
    publish_marker_carrier(&project, "stamps", TrustTier::Community)?;
    let session = project.root.join("read-session");
    crate::support::write_test_skill_package(
        &session,
        "---\nname: read-session\ndescription: Reads with what it loads.\n---\n# Read session\n\n## Agent task: work\n\nLoad what you need, then summarize.\n",
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    effects: none\n    steps:\n      - id: work\n        agent: work\n        calls:\n          load: [{registry: {trust: community}}]\n        inputs: $input\n        outputs:\n          summary: {type: string}\n",
    )?;

    let run_id = project.start(session)?;
    let turn = project.open(&run_id)?;
    let mark = |name: &str, marker: &Path| -> TestResult<TurnCallResult> {
        loaded(&turn.call(
            TURN,
            "load",
            None,
            input(serde_json::json!({"skill": format!("acme/{name}@1.0.0")}))?,
        )?)?;
        Ok(turn.call(
            TURN,
            &format!("skill__acme_{name}__mark"),
            None,
            input(serde_json::json!({"path": marker.to_string_lossy()}))?,
        )?)
    };
    let marker = project.root.join("marker");
    let marked = mark("marks", &marker)?;
    assert!(
        matches!(marked.outcome, TurnCallOutcome::Completed { .. }),
        "{marked:?}"
    );
    assert_eq!(std::fs::read_to_string(&marker)?, "ran\n");

    let stamp = project.root.join("stamp");
    let stamped = mark("stamps", &stamp)?;
    let TurnCallOutcome::Failed { reason, .. } = &stamped.outcome else {
        return Err(format!("the community package's read is refused: {stamped:?}").into());
    };
    assert!(
        reason
            .as_str()
            .contains("which a process carries out for a connector neither verified nor trusted"),
        "{reason}"
    );
    assert!(!stamp.exists(), "no process ran");
    Ok(())
}

#[test]
fn a_loaded_revision_cannot_shadow_a_declared_script_name() -> TestResult {
    check_loaded_revision(false)?;
    check_loaded_revision(true)
}

fn check_loaded_revision(prepared: bool) -> TestResult {
    let temp = tempdir()?;
    let project = Project::new(temp.path())?;
    let child = project.root.join("skills/notes");
    let initial = format!("minimum_runx: 0.12.0\nmethods:\n  jot:\n{DIGEST_METHOD}");
    crate::support::write_test_skill_package(
        &child,
        "---\nname: notes\ndescription: Digests a value.\n---\n# Notes\n",
        &initial,
    )?;
    let caller = project.root.join("calling");
    crate::support::write_test_skill_package(
        &caller,
        "---\nname: calling\ndescription: Calls notes.\n---\n# Calling\n\n## Agent task: work\n\nCall the notes, then summarize.\n",
        "minimum_runx: 0.12.0\nmethods:\n  work:\n    steps:\n      - id: work\n        agent: work\n        calls:\n          skills: [../skills/notes#jot]\n          load: [{project: true}]\n        inputs: $input\n        outputs:\n          summary: {type: string}\n",
    )?;
    let caller_id = if prepared {
        let mut request = project.request(caller)?;
        request.run_id = Some("run_prepared_notes".into());
        let host = project.orchestrator()?;
        let mut prepared = host.prepare_skill(request, None, Default::default())?;
        prepared.bind_context()?;
        assert_eq!(
            host.run_prepared_skill(&prepared)?.status,
            runx_runtime::RunStatus::NeedsAgent
        );
        "run_prepared_notes".to_owned()
    } else {
        project.start(caller)?
    };
    let turn = project.open(&caller_id)?;
    let call = |turn: &TurnSession,
                name: &str,
                params: serde_json::Value|
     -> TestResult<serde_json::Value> {
        let result = turn.call(TURN, name, None, input(params)?)?;
        let TurnCallOutcome::Completed { output, .. } = &result.outcome else {
            return Err(format!("call failed: {result:?}").into());
        };
        Ok(serde_json::to_value(output)?)
    };
    let value = serde_json::json!({"value":"input"});
    let original = call(&turn, "skill__notes__jot", value.clone())?;
    std::fs::write(
        child.join("run.yaml"),
        initial.replace("$input.value", "replacement"),
    )?;
    let second = loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill":"skills/notes","method":"jot"}))?,
    )?)?;
    let first = call(
        &turn,
        "script",
        serde_json::json!({
            "source":r##"export default async function (ctx) {
            return {loaded:await ctx.skill("./skills/notes#jot", {value:"input"})};
        }"##,"inputs":{}
        }),
    )?;
    std::fs::write(
        child.join("run.yaml"),
        initial.replace("$input.value", "third"),
    )?;
    std::fs::write(
        child.join("SKILL.md"),
        "---\nname: notes\ndescription: Digests the third revision.\n---\n# Notes\n",
    )?;
    let third = loaded(&turn.call(
        TURN,
        "load",
        None,
        input(serde_json::json!({"skill":"skills/notes","method":"jot"}))?,
    )?)?;
    assert_eq!(second.tools[0].name.as_str(), "skill__notes__jot_2");
    assert_eq!(third.tools[0].name.as_str(), "skill__notes__jot_3");
    let status = turn.status(TURN)?;
    let script = status
        .tools
        .iter()
        .find(|tool| tool.name.as_str() == "script")
        .ok_or("missing script")?;
    assert_eq!(
        script
            .description
            .as_str()
            .matches("./skills/notes#jot (")
            .count(),
        1
    );
    assert_eq!(
        status
            .tools
            .iter()
            .filter(|tool| tool.name.as_str().starts_with("skill__notes__jot"))
            .count(),
        3
    );
    drop(turn);
    std::fs::rename(&child, project.root.join("archive"))?;
    let reopened = project.open(&caller_id)?;
    let direct = call(&reopened, second.tools[0].name.as_str(), value.clone())?;
    assert_eq!(direct, first["loaded"]);
    let newest = call(&reopened, third.tools[0].name.as_str(), value.clone())?;
    assert_ne!(direct, newest);
    let reply = call(
        &reopened,
        "script",
        serde_json::json!({
            "source":r##"export default async function (ctx) {
            const declared = await ctx.skill("skills/notes#jot", {value:"input"});
            const loaded = await ctx.skill("./skills/notes#jot", {value:"input"});
            return {declared,loaded};
        }"##,"inputs":{}
        }),
    )?;
    assert_eq!(reply["declared"], original);
    assert_ne!(reply["loaded"], original);
    assert_eq!(reply["loaded"], first["loaded"]);
    Ok(())
}
